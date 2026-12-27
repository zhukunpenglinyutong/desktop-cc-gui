use super::*;

/// Apply the requested permission and model through the config surface
/// verified live on mcode 0.5.1: permission lives in the `permissionMode`
/// config option (`default`=Ask / `auto` / `bypassPermissions`), plan is a
/// session mode, and the `model` option only accepts values from its own
/// advertised list (`m:<provider>:<model>:v:<variant>` — friendly
/// `provider/model` ids are rejected with -32602). Everything resolves
/// against the session's own options; a build that offers none gets one
/// Warn and keeps its defaults instead of failing every send.
pub(super) async fn apply_session_config(
    acp: &mut AcpProcess,
    session_id: &str,
    session_result: &Value,
    req: &SendRequest,
    core: &TurnCore,
    state: &mut TurnState,
    killed: &AtomicBool,
) -> Result<(), String> {
    let requested =
        crate::engine::minimax::MiniMaxEngine.resolve_permission(req.permission.as_deref());
    if requested == "plan" {
        if let Some(mode) = mode_id(req.permission.as_deref(), session_result) {
            set_mode(acp, session_id, &mode, killed).await?;
        } else {
            core.dispatch_event(
                state,
                EngineEvent::Warn(
                    "MiniMax CLI 未暴露 Plan 会话模式，本次使用 CLI 自身默认权限策略".to_string(),
                ),
            );
        }
    } else {
        let value = permission_config_value(requested);
        match set_config_option(acp, session_id, "permissionMode", value, killed).await {
            Ok(()) => {}
            // A build without the option keeps its own policy; the CLI
            // default (`auto`) already matches the GUI's default mode.
            Err(error)
                if error.code == JSONRPC_METHOD_NOT_FOUND
                    || error.code == JSONRPC_INVALID_PARAMS =>
            {
                core.dispatch_event(
                    state,
                    EngineEvent::Warn(format!(
                        "MiniMax CLI 未提供权限模式配置项，本次使用 CLI 自身默认权限策略（请求 {value}）"
                    )),
                );
            }
            Err(error) => {
                return Err(format!(
                    "MiniMax permission mode `{value}` setup failed: {}",
                    error.message
                ));
            }
        }
    }

    if let Some(model) = req
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        match resolve_model_value(session_result, model, req.effort.as_deref()) {
            Some(value) => {
                if let Err(error) =
                    set_config_option(acp, session_id, "model", &value, killed).await
                {
                    return Err(format!(
                        "MiniMax model `{model}` setup failed: {}",
                        error.message
                    ));
                }
            }
            // Not in the CLI's own list (stale picker id or a custom model
            // this account cannot run): keep the CLI default, say so.
            None => {
                core.dispatch_event(
                    state,
                    EngineEvent::Warn(format!(
                        "MiniMax CLI 的模型列表中没有 {model}，本次使用 CLI 自身默认模型"
                    )),
                );
            }
        }
    }
    Ok(())
}

/// GUI permission mode → the verified `permissionMode` option values
/// (`default`=Ask / `auto` / `bypassPermissions`=Full access).
pub(super) fn permission_config_value(requested: &str) -> &'static str {
    match requested {
        "manual" => "default",
        "bypass" => "bypassPermissions",
        _ => "auto",
    }
}

/// One model option value `m:<provider>:<model>:v:<variant>` split into
/// (`provider/model`, variant). Non-conforming values are skipped.
pub(super) fn parse_model_option_value(value: &str) -> Option<(String, String)> {
    let mut parts = value.split(':');
    if parts.next()? != "m" {
        return None;
    }
    let provider = parts.next()?.trim();
    let model = parts.next()?.trim();
    let variant = match (parts.next(), parts.next()) {
        (Some("v"), Some(v)) => v.trim(),
        _ => "",
    };
    if provider.is_empty() || model.is_empty() {
        return None;
    }
    Some((format!("{provider}/{model}"), variant.to_string()))
}

/// Pick the model option value matching the requested `provider/model` id,
/// preferring the `thinking` variant unless the requested effort is off
/// (the CLI bakes thinking into the model variant; there is no separate
/// effort option). None when no advertised option matches — the caller
/// keeps the CLI's own default then.
pub(super) fn resolve_model_value(
    session_result: &Value,
    requested: &str,
    effort: Option<&str>,
) -> Option<String> {
    let base = requested.split('#').next().unwrap_or(requested).trim();
    let options = session_result["configOptions"]
        .as_array()?
        .iter()
        .find(|option| option["id"] == "model")?["options"]
        .as_array()?;
    let candidates: Vec<(String, String)> = options
        .iter()
        .filter_map(|option| {
            let value = option["value"].as_str()?;
            let (candidate, variant) = parse_model_option_value(value)?;
            candidate
                .eq_ignore_ascii_case(base)
                .then(|| (value.to_string(), variant))
        })
        .collect();
    let want_plain = matches!(effort, Some("off") | Some("none"));
    candidates
        .iter()
        .find(|(_, variant)| {
            if want_plain {
                variant.is_empty()
            } else {
                variant == "thinking"
            }
        })
        .or_else(|| candidates.first())
        .map(|(value, _)| value.clone())
}

async fn set_mode(
    acp: &mut AcpProcess,
    session_id: &str,
    mode: &str,
    killed: &AtomicBool,
) -> Result<(), String> {
    let outcome = acp
        .routed(
            "session/set_mode",
            json!({ "sessionId": session_id, "modeId": mode }),
            RPC_HANDSHAKE_TIMEOUT,
            killed,
            None,
            &mut |_| None,
        )
        .await;
    match outcome {
        Ok(_) => Ok(()),
        Err(error) if rpc_code(&error) == Some(JSONRPC_METHOD_NOT_FOUND) => {
            // The session advertised modes but this build rejects the
            // switch: keep the CLI default rather than failing the send.
            eprintln!("[minimax] session/set_mode unsupported on this build: {error}");
            Ok(())
        }
        Err(error) => Err(format!("MiniMax mode `{mode}` setup failed: {error}")),
    }
}

/// One `session/set_config_option` call, keeping the typed rpc error so the
/// caller can distinguish "this build has no such option" from a real
/// failure.
async fn set_config_option(
    acp: &mut AcpProcess,
    session_id: &str,
    config_id: &str,
    value: &str,
    killed: &AtomicBool,
) -> Result<(), crate::engine::qoder_session::AcpRpcError> {
    let outcome = acp
        .routed(
            "session/set_config_option",
            json!({ "sessionId": session_id, "configId": config_id, "value": value }),
            RPC_HANDSHAKE_TIMEOUT,
            killed,
            None,
            &mut |_| None,
        )
        .await;
    match outcome {
        Ok(_) => Ok(()),
        Err(error) => Err(rpc_error(&error, "session/set_config_option")),
    }
}

/// The routed error string embeds `rpc:{method}:{code}:{message}`; recover
/// the typed parts instead of string-matching the whole thing.
pub(super) fn rpc_error(raw: &str, method: &str) -> crate::engine::qoder_session::AcpRpcError {
    let code = rpc_code(raw).unwrap_or(crate::engine::qoder_session::JSONRPC_INTERNAL_ERROR);
    let message = raw
        .strip_prefix("rpc:")
        .and_then(|rest| rest.split_once(':'))
        .filter(|(seen_method, _)| *seen_method == method)
        .and_then(|(_, rest)| rest.split_once(':'))
        .map(|(_, message)| message.trim())
        .filter(|message| !message.is_empty())
        .unwrap_or(raw);
    crate::engine::qoder_session::AcpRpcError {
        code,
        message: message.to_string(),
    }
}

pub(super) fn rpc_code(raw: &str) -> Option<i64> {
    raw.strip_prefix("rpc:")?
        .split_once(':')?
        .1
        .split(':')
        .next()?
        .trim()
        .parse()
        .ok()
}

/// Permission → ACP session mode. Only the plan request routes here (the
/// other modes live in the `permissionMode` config option); matched
/// heuristically against the modes the session actually advertises, since
/// mode ids are CLI vocabulary. Object entries (`{id, name}`) and flat id
/// strings both match.
pub(super) fn mode_id(permission: Option<&str>, session_result: &Value) -> Option<String> {
    let modes = session_result["modes"]["availableModes"]
        .as_array()
        .or_else(|| session_result["availableModes"].as_array())?;
    let requested = crate::engine::minimax::MiniMaxEngine.resolve_permission(permission);
    let needle: &[&str] = match requested {
        "plan" => &["plan"],
        "bypass" => &["bypass", "full", "yolo", "danger"],
        "manual" => &["ask", "manual"],
        _ => &["auto", "accept", "smart"],
    };
    let object_match = modes.iter().find_map(|mode| {
        let object = mode.as_object()?;
        let id = object.get("id")?.as_str()?;
        let haystack = format!(
            "{} {}",
            id,
            object.get("name").and_then(Value::as_str).unwrap_or("")
        )
        .to_lowercase();
        needle
            .iter()
            .find(|word| haystack.contains(*word))
            .map(|_| id.to_string())
    });
    object_match.or_else(|| {
        modes
            .iter()
            .filter_map(|mode| mode.as_str())
            .find_map(|id| {
                let lowered = id.to_lowercase();
                needle
                    .iter()
                    .find(|word| lowered.contains(*word))
                    .map(|_| id.to_string())
            })
    })
}
