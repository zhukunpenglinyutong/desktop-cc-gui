//! Antigravity (`agy`) single-turn ACP driver (`agy acp --stdio`).
//!
//! Wire notes (live-verified against Antigravity ACP Server 1.6.7):
//! - `initialize` → `session/new { cwd, mcpServers, additionalDirectories? }`
//!   (or `session/load { sessionId, cwd, mcpServers }` to resume).
//! - `session/new` advertises `models.availableModels` with effort-suffixed
//!   slugs (`gemini-4-neon-high`, `claude-sonnet-5-5-high`) while
//!   `configOptions` splits `model` (`gemini-4-neon`, `claude-sonnet-5-5`)
//!   and `thought_level` (`low` | `medium` | `high` | `xhigh`), plus `mode`
//!   (`default` | `accept-edits` | `auto` | `plan`).
//! - Immediately after `session/new` and again at end-of-turn, the server
//!   pushes `session/update` with `sessionUpdate: "usage_update"` carrying
//!   `used`, `size` (real context window, e.g. 1_048_576), and end-of-turn
//!   `_meta.antigravity.turnUsage`.
//! - `session/prompt` returns `{ stopReason, usage: { inputTokens,
//!   outputTokens, cachedReadTokens, cachedWriteTokens, thoughtTokens,
//!   totalTokens } }` and supports native ACP image blocks
//!   (`promptCapabilities.image: true`).
//! - Conversations still persist to `~/.gemini/antigravity-cli/conversations/<id>.db`,
//!   so existing history reading in `history/agy.rs` works unchanged.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use serde_json::{json, Map, Value};

use super::agy::{normalized_additional_dirs, AgyEngine};
use super::images;
use super::minimax_acp;
use super::qoder_session::{
    answer_agent_request_with_roots, initialize_params, jsonrpc_result_response,
    project_session_update, prompt_blocks, AcpLine, AcpProcess, AcpTurnView, LineRouter,
    PROMPT_TIMEOUT, RPC_HANDSHAKE_TIMEOUT, SESSION_NEW_TIMEOUT, SESSION_RESUME_TIMEOUT,
};
use super::{Engine, EngineEvent, SendRequest, TurnCore, TurnState};

#[derive(Default)]
struct AgyTurnView {
    acp_view: AcpTurnView,
    context_window: Option<i64>,
    emitted_window: Option<i64>,
    context_usage: Option<Value>,
    meta_turn_usage: Option<Value>,
    headless_permission_cancelled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AgyCapabilities {
    load_session: bool,
    image_blocks: bool,
    additional_directories: bool,
}

impl Default for AgyCapabilities {
    fn default() -> Self {
        Self {
            load_session: true,
            image_blocks: true,
            additional_directories: true,
        }
    }
}

impl AgyCapabilities {
    fn from_initialize(result: &Value) -> Self {
        let Some(caps) = result
            .get("agentCapabilities")
            .or_else(|| result.get("agent_capabilities"))
            .filter(|v| v.is_object())
        else {
            return Self::default();
        };

        let session_caps = caps
            .get("sessionCapabilities")
            .or_else(|| caps.get("session_capabilities"))
            .and_then(Value::as_object);
        let load_cap_present = session_caps.is_some_and(|sc| {
            sc.get("load")
                .is_some_and(|v| !v.is_null() && v.as_bool() != Some(false))
        });
        let load_flag = caps
            .get("loadSession")
            .or_else(|| caps.get("load_session"))
            .and_then(Value::as_bool);
        let load_session = match load_flag {
            Some(flag) => flag || load_cap_present,
            None => {
                if let Some(sc) = session_caps {
                    sc.get("load")
                        .map(|v| !v.is_null() && v.as_bool() != Some(false))
                        .unwrap_or(true)
                } else {
                    true
                }
            }
        };

        let prompt_caps = caps
            .get("promptCapabilities")
            .or_else(|| caps.get("prompt_capabilities"));
        let image_blocks = prompt_caps
            .and_then(|pc| pc.get("image"))
            .and_then(Value::as_bool)
            .unwrap_or(true);

        let additional_directories = session_caps
            .and_then(|sc| {
                sc.get("additionalDirectories")
                    .or_else(|| sc.get("additional_directories"))
            })
            .map(|v| !v.is_null() && v.as_bool() != Some(false))
            .unwrap_or(true);

        Self {
            load_session,
            image_blocks,
            additional_directories,
        }
    }
}

fn looks_like_unsupported_acp_subcommand(error: &str, stderr_buf: &Mutex<String>) -> bool {
    let stderr = stderr_buf
        .lock()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let lower_err = error.to_ascii_lowercase();
    let combined = format!("{lower_err}\n{stderr}");
    combined.contains("unknown command")
        || combined.contains("unknown subcommand")
        || combined.contains("unrecognized subcommand")
        || combined.contains("invalid subcommand")
        || combined.contains("flag provided but not defined: -stdio")
        || combined.contains("unknown flag: --stdio")
}

fn build_prompt_blocks(req: &SendRequest, caps: AgyCapabilities) -> Result<Vec<Value>, String> {
    if req.images.is_empty() {
        return Ok(vec![json!({ "type": "text", "text": req.prompt })]);
    }
    if caps.image_blocks {
        // Send native ACP image blocks for visual understanding while keeping
        // lightweight `AGY_IMAGE_MARKER` + `<image path="...">` tags in the
        // companion text block so history reload/export recovers both mixed
        // and image-only user turns.
        let companion = images::agy_acp_text_with_image_refs(&req.prompt, &req.images, &req.workspace);
        prompt_blocks(&companion, &req.images, &req.workspace)
    } else {
        // Fallback for older ACP builds advertising `promptCapabilities.image: false`.
        let fallback = images::agy_prompt_with_images(&req.prompt, &req.images, &req.workspace);
        Ok(vec![json!({ "type": "text", "text": fallback })])
    }
}

fn pending_permission_cancel_frames(core: &TurnCore) -> Vec<Value> {
    let Some(entry) = core.registry.get(&core.run_id) else {
        return Vec::new();
    };
    let Ok(questions) = entry.questions.lock() else {
        return Vec::new();
    };
    questions
        .values()
        .filter_map(|input| input.pointer("/minimaxAcp/rpcId"))
        .filter(|id| !id.is_null())
        .map(|id| jsonrpc_result_response(id, json!({ "outcome": { "outcome": "cancelled" } })))
        .collect()
}

pub(super) async fn handshake_and_prompt(
    acp: &mut AcpProcess,
    core: &TurnCore,
    state: &mut TurnState,
    req: &SendRequest,
    killed: &AtomicBool,
    stderr_buf: &Mutex<String>,
) -> Result<Option<Value>, String> {
    let mut view = AgyTurnView::default();

    // Initialize before opening or resuming a session and inspect advertised capabilities.
    let init_result = match acp
        .routed(
            "initialize",
            initialize_params(),
            RPC_HANDSHAKE_TIMEOUT,
            killed,
            None,
            &mut |_| None,
        )
        .await
    {
        Ok(result) => result,
        Err(error) => {
            // When an older CLI exits immediately on an unknown `acp` subcommand,
            // stdout EOF can win the race against the background stderr reader by
            // a few milliseconds. Give the stderr capture a brief chance to land.
            for _ in 0..10 {
                if looks_like_unsupported_acp_subcommand(&error, stderr_buf) {
                    return Err("CCGUI_AGY_ACP_UNSUPPORTED".to_string());
                }
                let has_stderr = stderr_buf
                    .lock()
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false);
                if has_stderr {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            if looks_like_unsupported_acp_subcommand(&error, stderr_buf) {
                return Err("CCGUI_AGY_ACP_UNSUPPORTED".to_string());
            }
            return Err(error);
        }
    };
    let caps = AgyCapabilities::from_initialize(&init_result);

    let granted_dirs = normalized_additional_dirs(&req.workspace, &req.additional_dirs);
    let allowed_roots: Vec<PathBuf> = granted_dirs.iter().map(PathBuf::from).collect();

    let (session_id, mut config) =
        attach_session(acp, req, killed, &mut view, caps, &granted_dirs).await?;
    core.dispatch_event(state, EngineEvent::SessionId(session_id.clone()));
    flush_early_window(core, state, &mut view);

    configure_session(acp, core, state, req, &session_id, &mut config, killed, &mut view).await?;
    flush_early_window(core, state, &mut view);

    // Clear any prior-turn metadata before the active prompt turn starts.
    view.meta_turn_usage = None;

    let blocks = build_prompt_blocks(req, caps)?;
    let workspace = req.workspace.clone();
    let result = {
        let mut router = |line: &AcpLine| match line {
            AcpLine::Notification { method, params } if method == "session/update" => {
                // Record `usage_update` in turn view without emitting a
                // mid-turn token report (preventing addTurnUsage double-counting);
                // if this is the first window announcement (e.g. session/new
                // arrived with no config changes before prompt), emit a
                // window-only frame immediately.
                if record_usage_update(&mut view, params, true).is_some() {
                    flush_early_window(core, state, &mut view);
                    return None;
                }
                project_session_update(core, state, &mut view.acp_view, params);
                None
            }
            AcpLine::AgentRequest { id, method, params } => match method.as_str() {
                "session/request_permission" => {
                    if killed.load(Ordering::SeqCst) {
                        // Local stop already armed: reply cancelled immediately
                        // so a late permission ask never parks a zombie card.
                        Some(jsonrpc_result_response(
                            id,
                            json!({ "outcome": { "outcome": "cancelled" } }),
                        ))
                    } else if !core.sink.is_chat() {
                        // Headless runs (mission workbench, orchestrator, plugin)
                        // have no interactive approval UI: cancel immediately,
                        // never auto-approve and never hang until timeout.
                        view.headless_permission_cancelled = true;
                        core.dispatch_event(
                            state,
                            EngineEvent::Warn("CCGUI_AGY_HEADLESS_PERMISSION_CANCELLED".into()),
                        );
                        Some(jsonrpc_result_response(
                            id,
                            json!({ "outcome": { "outcome": "cancelled" } }),
                        ))
                    } else {
                        minimax_acp::park_permission_for(core, state, id, params, "Antigravity")
                    }
                }
                _ => Some(answer_agent_request_with_roots(
                    &workspace,
                    &allowed_roots,
                    id,
                    method,
                    params,
                )),
            },
            _ => None,
        };
        let mut cancel_frames = || pending_permission_cancel_frames(core);
        acp.routed_with_cancel(
            "session/prompt",
            json!({ "sessionId": session_id, "prompt": blocks }),
            PROMPT_TIMEOUT,
            killed,
            Some(&session_id),
            &mut router,
            &mut cancel_frames,
        )
        .await?
    };

    if killed.load(Ordering::SeqCst) {
        return Ok(None);
    }

    let final_usage = finalize_usage(&view, &result);
    if let Some(usage) = final_usage.clone() {
        core.dispatch_event(state, EngineEvent::Usage(usage));
    }

    if let Some(error) = stop_reason_error(&result, view.headless_permission_cancelled) {
        return Err(error);
    }

    Ok(final_usage)
}

fn stop_reason_error(result: &Value, headless_permission_cancelled: bool) -> Option<String> {
    let reason = result
        .get("stopReason")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    match reason {
        "" | "end_turn" => None,
        "refusal" => Some("CCGUI_AGY_STOP_REFUSAL".to_string()),
        "max_tokens" => Some("CCGUI_AGY_STOP_MAX_TOKENS".to_string()),
        "max_turn_requests" => Some("CCGUI_AGY_STOP_MAX_TURN_REQUESTS".to_string()),
        "cancelled" => {
            if headless_permission_cancelled {
                Some("CCGUI_AGY_HEADLESS_PERMISSION_CANCELLED".to_string())
            } else {
                Some("CCGUI_AGY_STOP_CANCELLED".to_string())
            }
        }
        other => Some(format!("CCGUI_AGY_STOP_OTHER:{other}")),
    }
}

async fn attach_session(
    acp: &mut AcpProcess,
    req: &SendRequest,
    killed: &AtomicBool,
    view: &mut AgyTurnView,
    caps: AgyCapabilities,
    granted_dirs: &[String],
) -> Result<(String, Value), String> {
    let cwd = req.workspace.to_string_lossy().into_owned();
    let mut handshake_router = |line: &AcpLine| {
        // Capture early `usage_update` frames without projecting replayed
        // history chunks from `session/load` or adopting prior-turn billing.
        if let AcpLine::Notification { method, params } = line {
            if method == "session/update" {
                let _ = record_usage_update(view, params, false);
            }
        }
        None
    };

    if let Some(id) = req
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !caps.load_session {
            return Err("CCGUI_AGY_RESUME_UNSUPPORTED".to_string());
        }
        let mut params = json!({
            "sessionId": id,
            "cwd": cwd,
            "mcpServers": [],
        });
        if caps.additional_directories && !granted_dirs.is_empty() {
            params["additionalDirectories"] = json!(granted_dirs);
        }
        let result = acp
            .routed(
                "session/load",
                params,
                SESSION_RESUME_TIMEOUT,
                killed,
                None,
                &mut handshake_router,
            )
            .await?;
        let session_id = extract_session_id(&result)
            .unwrap_or_else(|| id.to_string());
        return Ok((session_id, result));
    }

    let mut params = json!({
        "cwd": cwd,
        "mcpServers": [],
    });
    if caps.additional_directories && !granted_dirs.is_empty() {
        params["additionalDirectories"] = json!(granted_dirs);
    }
    let result = acp
        .routed(
            "session/new",
            params,
            SESSION_NEW_TIMEOUT,
            killed,
            None,
            &mut handshake_router,
        )
        .await?;
    let session_id = extract_session_id(&result)
        .ok_or_else(|| "Antigravity ACP session/new returned no sessionId".to_string())?;
    Ok((session_id, result))
}

#[allow(clippy::too_many_arguments)]
async fn configure_session(
    acp: &mut AcpProcess,
    core: &TurnCore,
    state: &mut TurnState,
    req: &SendRequest,
    session_id: &str,
    config: &mut Value,
    killed: &AtomicBool,
    view: &mut AgyTurnView,
) -> Result<(), String> {
    let (target_model, raw_thought) =
        resolve_model_and_thought(req.model.as_deref(), req.effort.as_deref(), config);

    if let Some(model) = target_model {
        let current = current_config_value(config, "model");
        if current.as_deref() != Some(model.as_str()) {
            let reply = set_config_option(acp, session_id, "model", &model, killed, view).await?;
            merge_config_reply(config, reply);
        }
    }

    if let Some(requested_thought) = raw_thought {
        if supports_thought_level(config) {
            let mapped = map_thought_level(&requested_thought, config);
            let current = current_config_value(config, "thought_level");
            if current.as_deref() != Some(mapped.as_str()) {
                let reply =
                    set_config_option(acp, session_id, "thought_level", &mapped, killed, view)
                        .await?;
                merge_config_reply(config, reply);
            }
            core.dispatch_event(state, EngineEvent::Effort(mapped));
        }
    }

    let permission = AgyEngine.resolve_permission(req.permission.as_deref());
    // `bypass` is already passed via `--dangerously-skip-permissions` at spawn.
    if permission != "bypass" {
        let desired_mode = match permission {
            "plan" => "plan",
            _ => "accept-edits",
        };
        let current_mode = current_mode_id(config);
        if current_mode.as_deref() != Some(desired_mode) {
            set_mode(acp, session_id, desired_mode, killed, view).await?;
        }
    }

    Ok(())
}

async fn set_config_option(
    acp: &mut AcpProcess,
    session_id: &str,
    key: &str,
    value: &str,
    killed: &AtomicBool,
    view: &mut AgyTurnView,
) -> Result<Value, String> {
    let mut router: Box<LineRouter<'_>> = Box::new(|line: &AcpLine| {
        if let AcpLine::Notification { method, params } = line {
            if method == "session/update" {
                let _ = record_usage_update(view, params, false);
            }
        }
        None
    });
    acp.routed(
        "session/set_config_option",
        json!({ "sessionId": session_id, "configId": key, "value": value }),
        RPC_HANDSHAKE_TIMEOUT,
        killed,
        None,
        router.as_mut(),
    )
    .await
}

async fn set_mode(
    acp: &mut AcpProcess,
    session_id: &str,
    mode: &str,
    killed: &AtomicBool,
    view: &mut AgyTurnView,
) -> Result<(), String> {
    let mut router: Box<LineRouter<'_>> = Box::new(|line: &AcpLine| {
        if let AcpLine::Notification { method, params } = line {
            if method == "session/update" {
                let _ = record_usage_update(view, params, false);
            }
        }
        None
    });
    acp.routed(
        "session/set_mode",
        json!({ "sessionId": session_id, "modeId": mode }),
        RPC_HANDSHAKE_TIMEOUT,
        killed,
        None,
        router.as_mut(),
    )
    .await
    .map(drop)
}

/// Emit a window-only `Usage` event during handshake (before generation
/// starts) so the gauge updates its denominator to 1M immediately without
/// adding tokens to `addTurnUsage` or consuming `gen_ms`.
fn flush_early_window(core: &TurnCore, state: &mut TurnState, view: &mut AgyTurnView) {
    let Some(window) = view.context_window else {
        return;
    };
    if view.emitted_window == Some(window) {
        return;
    }
    view.emitted_window = Some(window);
    core.dispatch_event(
        state,
        EngineEvent::Usage(json!({ "model_context_window": window })),
    );
}

fn merge_config_reply(config: &mut Value, reply: Value) {
    let Some(obj) = config.as_object_mut() else {
        return;
    };
    if let Some(options) = reply
        .get("configOptions")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
    {
        obj.insert("configOptions".to_string(), Value::Array(options.clone()));
    }
    if let Some(modes) = reply.get("modes").filter(|v| v.is_object()) {
        obj.insert("modes".to_string(), modes.clone());
    }
}

/// Whether the advertised `configOptions` support `thought_level`.
/// When `configOptions` is present and non-empty, only send `thought_level` if
/// that option is advertised; when absent/empty, stay permissive for older CLIs.
fn supports_thought_level(config: &Value) -> bool {
    match config.get("configOptions").and_then(Value::as_array) {
        Some(options) if !options.is_empty() => config_option(config, "thought_level").is_some(),
        _ => true,
    }
}

fn extract_session_id(value: &Value) -> Option<String> {
    value
        .get("sessionId")
        .or_else(|| value.get("session_id"))
        .or_else(|| value.pointer("/_meta/sessionId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn config_option<'a>(config: &'a Value, id: &str) -> Option<&'a Value> {
    config
        .get("configOptions")
        .and_then(Value::as_array)?
        .iter()
        .find(|option| option.get("id").and_then(Value::as_str) == Some(id))
}

fn current_config_value(config: &Value, id: &str) -> Option<String> {
    config_option(config, id)?
        .get("currentValue")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn config_option_values<'a>(config: &'a Value, id: &str) -> Vec<&'a str> {
    config_option(config, id)
        .and_then(|option| option.get("options"))
        .and_then(Value::as_array)
        .map(|options| {
            options
                .iter()
                .filter_map(|option| option.get("value").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default()
}

fn current_mode_id(config: &Value) -> Option<String> {
    config
        .pointer("/modes/currentModeId")
        .and_then(Value::as_str)
        .or_else(|| {
            config_option(config, "mode")
                .and_then(|option| option.get("currentValue"))
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Split an effort-suffixed model slug (e.g. `gemini-4-neon-high`) into
/// `(base_model, suffix_effort)`.
fn split_model_effort_suffix(model: &str) -> Option<(&str, &str)> {
    const SUFFIXES: &[&str] = &["xhigh", "medium", "high", "low", "max"];
    let lower = model.to_ascii_lowercase();
    for suffix in SUFFIXES {
        let needle = format!("-{suffix}");
        if lower.ends_with(&needle) && model.len() > needle.len() {
            let base = &model[..model.len() - needle.len()];
            return Some((base, *suffix));
        }
    }
    None
}

/// Resolve ccgui's requested `(model, effort)` into ACP `configOptions`
/// targets `(model, thought_level)`.
///
/// `agy models` returns merged slugs (`gemini-4-neon-high`), while `agy acp`'s
/// `configOptions` splits `model` (`gemini-4-neon`) and `thought_level`
/// (`high`). When the requested slug encodes an effort suffix and its base
/// matches an advertised `model` option, split them so both options apply
/// cleanly.
fn resolve_model_and_thought(
    requested_model: Option<&str>,
    requested_effort: Option<&str>,
    config: &Value,
) -> (Option<String>, Option<String>) {
    let model = requested_model.map(str::trim).filter(|s| !s.is_empty());
    let effort = requested_effort.map(str::trim).filter(|s| !s.is_empty());
    let advertised = config_option_values(config, "model");

    let Some(model) = model else {
        return (None, effort.map(str::to_owned));
    };

    if advertised.is_empty() || advertised.contains(&model) {
        return (Some(model.to_string()), effort.map(str::to_owned));
    }

    if let Some((base, suffix)) = split_model_effort_suffix(model) {
        if advertised.contains(&base) {
            return (Some(base.to_string()), Some(suffix.to_string()));
        }
    }

    // Unknown slug: pass through unchanged so the CLI reports a clear error
    // rather than silently switching models.
    let trailing_effort = if split_model_effort_suffix(model).is_some() {
        None
    } else {
        effort.map(str::to_owned)
    };
    (Some(model.to_string()), trailing_effort)
}

/// Map a requested thought level to the closest advertised `thought_level`
/// option (e.g. `max` → `xhigh` when `xhigh` is the ceiling).
fn map_thought_level(requested: &str, config: &Value) -> String {
    let options = config_option_values(config, "thought_level");
    if options.is_empty() || options.contains(&requested) {
        return requested.to_string();
    }
    let levels = [
        "off", "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
    ];
    let rank = |value: &str| levels.iter().position(|level| *level == value);
    let Some(target) = rank(requested) else {
        return requested.to_string();
    };
    options
        .iter()
        .copied()
        .filter_map(|value| rank(value).map(|r| (r.abs_diff(target), value)))
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, value)| value.to_string())
        .unwrap_or_else(|| requested.to_string())
}

/// Consume one ACP `session/update` notification if it is a `usage_update`.
/// When `in_prompt` is false (handshake / `session/load` replay), only update
/// occupancy and context window — never adopt prior-turn `_meta.antigravity.turnUsage`
/// as this turn's billed usage.
fn record_usage_update(view: &mut AgyTurnView, params: &Value, in_prompt: bool) -> Option<Value> {
    let update = params.get("update").unwrap_or(params);
    if update.get("sessionUpdate").and_then(Value::as_str) != Some("usage_update") {
        return None;
    }

    if in_prompt {
        if let Some(turn_usage) = update
            .pointer("/_meta/antigravity/turnUsage")
            .filter(|v| v.is_object())
        {
            view.meta_turn_usage = Some(turn_usage.clone());
        }
    }

    let size = update
        .get("size")
        .or_else(|| update.get("total"))
        .or_else(|| update.get("context_window"))
        .or_else(|| update.get("contextWindow"))
        .and_then(Value::as_i64)
        .filter(|&n| n > 0);
    if let Some(size) = size {
        view.context_window = Some(size);
    }

    let used = update.get("used").and_then(Value::as_u64);
    let window = size.or(view.context_window);

    if used.is_none() && window.is_none() {
        return None;
    }

    let mut occ = Map::new();
    if let Some(used) = used {
        occ.insert("input_tokens".to_string(), json!(used));
        occ.insert("total_tokens".to_string(), json!(used));
    }
    if let Some(window) = window {
        occ.insert("model_context_window".to_string(), json!(window));
    }
    let payload = Value::Object(occ);
    view.context_usage = Some(payload.clone());
    Some(payload)
}

/// Extract per-turn billed usage from `session/prompt`'s `result.usage` (or
/// fallback `_meta.antigravity.turnUsage` on the current turn's `usage_update`).
/// Normalizes cache tokens when the CLI includes `cachedReadTokens` inside
/// `inputTokens` (`inputTokens + outputTokens == totalTokens`) so downstream
/// breakdown segments never double-count cache hits.
fn parse_turn_usage(raw: &Value, context_window: Option<i64>) -> Option<Value> {
    let usage = raw.as_object()?;
    let reported_input = usage.get("inputTokens").and_then(Value::as_u64);
    let output = usage.get("outputTokens").and_then(Value::as_u64);
    let cached_read = usage.get("cachedReadTokens").and_then(Value::as_u64);
    let cached_write = usage.get("cachedWriteTokens").and_then(Value::as_u64);
    let total = usage
        .get("totalTokens")
        .and_then(Value::as_u64)
        .or_else(|| {
            let sum = reported_input.unwrap_or(0)
                + output.unwrap_or(0)
                + cached_read.unwrap_or(0)
                + cached_write.unwrap_or(0);
            (sum > 0).then_some(sum)
        })?;
    if total == 0 {
        return None;
    }
    let input = match (reported_input, cached_read) {
        (Some(inp), Some(cr))
            if cr > 0
                && inp >= cr
                && inp.saturating_add(output.unwrap_or(0)) == total =>
        {
            Some(inp - cr)
        }
        (inp, _) => inp,
    };
    let mut out = Map::new();
    out.insert("totalTokens".to_string(), json!(total));
    if let Some(n) = input {
        out.insert("inputTokens".to_string(), json!(n));
    }
    if let Some(n) = output {
        out.insert("outputTokens".to_string(), json!(n));
    }
    if let Some(n) = cached_read {
        out.insert("cacheRead".to_string(), json!(n));
    }
    if let Some(n) = cached_write {
        out.insert("cacheWrite".to_string(), json!(n));
    }
    if let Some(window) = context_window.filter(|&w| w > 0) {
        out.insert("model_context_window".to_string(), json!(window));
    }
    Some(Value::Object(out))
}

/// Merge end-of-turn billed usage (`session/prompt` result) with the real
/// context-window occupancy reported by `usage_update { used, size }`:
/// - Top-level carries ONLY this turn's billed breakdown (from `result.usage`,
///   falling back to this turn's `_meta.antigravity.turnUsage` when `result.usage`
///   is absent or empty `{}`), plus `model_context_window`.
/// - `context_usage` carries the latest `usage_update` occupancy (including
///   historical occupancy from `session/load` or an explicit `used: 0` reset)
///   so the context gauge always reflects real occupancy without stamping
///   historical occupancy as this turn's billed message usage.
fn finalize_usage(view: &AgyTurnView, prompt_result: &Value) -> Option<Value> {
    let occupancy = view.context_usage.clone().map(|mut occ| {
        if let (Some(window), Some(obj)) = (view.context_window, occ.as_object_mut()) {
            obj.entry("model_context_window".to_string())
                .or_insert_with(|| json!(window));
        }
        occ
    });

    let billed = prompt_result
        .get("usage")
        .and_then(|src| parse_turn_usage(src, view.context_window))
        .or_else(|| {
            view.meta_turn_usage
                .as_ref()
                .and_then(|src| parse_turn_usage(src, view.context_window))
        });

    match billed {
        Some(mut billed) => {
            if let (Some(occ), Some(obj)) = (occupancy, billed.as_object_mut()) {
                obj.insert("context_usage".to_string(), occ);
            }
            Some(billed)
        }
        None => {
            // No per-turn billing reported: never leak historical occupancy
            // into top-level token fields; attach it under `context_usage` only.
            let mut out = Map::new();
            if let Some(window) = view.context_window.filter(|&w| w > 0) {
                out.insert("model_context_window".to_string(), json!(window));
            }
            if let Some(occ) = occupancy {
                out.insert("context_usage".to_string(), occ);
            }
            (!out.is_empty()).then_some(Value::Object(out))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_session_new() -> Value {
        json!({
            "sessionId": "8edb18ae-9129-46bb-924a-42764ad4a573",
            "modes": {
                "currentModeId": "default",
                "availableModes": [
                    {"id": "default"},
                    {"id": "accept-edits"},
                    {"id": "auto"},
                    {"id": "plan"}
                ]
            },
            "configOptions": [
                {
                    "id": "model",
                    "currentValue": "gemini-4-neon",
                    "options": [
                        {"value": "gemini-4-neon", "name": "Gemini Neon"},
                        {"value": "gemini-pro-orchestrator-neon", "name": "Orchestrator (Neon)"},
                        {"value": "claude-sonnet-5-5", "name": "Claude Sonnet 5.5"}
                    ]
                },
                {
                    "id": "thought_level",
                    "currentValue": "high",
                    "options": [
                        {"value": "low"},
                        {"value": "medium"},
                        {"value": "high"},
                        {"value": "xhigh"}
                    ]
                },
                {
                    "id": "mode",
                    "currentValue": "default",
                    "options": [
                        {"value": "default"},
                        {"value": "accept-edits"},
                        {"value": "auto"},
                        {"value": "plan"}
                    ]
                }
            ]
        })
    }

    #[test]
    fn splits_suffixed_model_slug_into_model_and_thought_level() {
        let cfg = sample_session_new();
        assert_eq!(
            resolve_model_and_thought(Some("gemini-4-neon-xhigh"), Some("low"), &cfg),
            (Some("gemini-4-neon".into()), Some("xhigh".into()))
        );
        assert_eq!(
            resolve_model_and_thought(Some("claude-sonnet-5-5-medium"), None, &cfg),
            (Some("claude-sonnet-5-5".into()), Some("medium".into()))
        );
    }

    #[test]
    fn keeps_base_model_id_and_uses_requested_effort() {
        let cfg = sample_session_new();
        assert_eq!(
            resolve_model_and_thought(
                Some("gemini-pro-orchestrator-neon"),
                Some("high"),
                &cfg
            ),
            (
                Some("gemini-pro-orchestrator-neon".into()),
                Some("high".into())
            )
        );
        assert_eq!(
            resolve_model_and_thought(Some("gemini-4-neon"), Some("low"), &cfg),
            (Some("gemini-4-neon".into()), Some("low".into()))
        );
    }

    #[test]
    fn maps_max_thought_level_down_to_highest_advertised_xhigh() {
        let cfg = sample_session_new();
        assert_eq!(map_thought_level("max", &cfg), "xhigh");
        assert_eq!(map_thought_level("high", &cfg), "high");
        assert_eq!(map_thought_level("none", &cfg), "low");
    }

    #[test]
    fn records_zero_used_initial_usage_update_with_real_window() {
        let mut view = AgyTurnView::default();
        let params = json!({
            "sessionId": "sid-1",
            "update": {
                "sessionUpdate": "usage_update",
                "used": 0,
                "size": 1_048_576
            }
        });
        let emitted = record_usage_update(&mut view, &params, false).expect("initial usage_update");
        assert_eq!(emitted["input_tokens"], 0);
        assert_eq!(emitted["total_tokens"], 0);
        assert_eq!(emitted["model_context_window"], 1_048_576);
        assert_eq!(view.context_window, Some(1_048_576));
    }

    #[test]
    fn merge_config_reply_preserves_modes_and_options_on_empty_replies() {
        let mut cfg = sample_session_new();
        let original = cfg.clone();

        merge_config_reply(&mut cfg, json!({}));
        assert_eq!(cfg, original);

        merge_config_reply(&mut cfg, json!({ "configOptions": [] }));
        assert_eq!(cfg, original);

        merge_config_reply(
            &mut cfg,
            json!({
                "configOptions": [
                    {
                        "id": "model",
                        "currentValue": "gemini-pro-orchestrator-neon",
                        "options": [{ "value": "gemini-pro-orchestrator-neon" }]
                    }
                ]
            }),
        );
        assert_eq!(
            current_config_value(&cfg, "model").as_deref(),
            Some("gemini-pro-orchestrator-neon")
        );
        // modes survive when set_config_option returns only configOptions.
        assert_eq!(current_mode_id(&cfg).as_deref(), Some("default"));
        assert!(!supports_thought_level(&cfg));
    }

    #[test]
    fn supports_thought_level_respects_advertised_config_options() {
        assert!(supports_thought_level(&sample_session_new()));
        assert!(supports_thought_level(&json!({})));
        assert!(supports_thought_level(&json!({ "configOptions": [] })));
        assert!(!supports_thought_level(&json!({
            "configOptions": [
                { "id": "model", "currentValue": "gemini-pro-orchestrator-neon" },
                { "id": "mode", "currentValue": "default" }
            ]
        })));
    }

    #[tokio::test]
    async fn permission_ask_labels_antigravity_and_round_trips_answer() {
        use crate::engine::acp_turn::tests::test_core;

        let (core, _registry, emitter) = test_core("agy");
        let mut state = TurnState::new(Some("sid-perm".into()));
        let params = json!({
            "toolCall": { "toolCallId": "tc-1" },
            "options": [
                { "optionId": "allow_once", "name": "Allow", "kind": "allow_once" },
                { "optionId": "allow_always", "name": "Allow", "kind": "allow_always" }
            ]
        });
        assert!(minimax_acp::park_permission_for(
            &core,
            &mut state,
            &json!(7),
            &params,
            "Antigravity"
        )
        .is_none());
        core.sink.flush();

        let events: Vec<Value> = emitter
            .0
            .lock()
            .unwrap()
            .iter()
            .flat_map(|raw| serde_json::from_str::<Vec<Value>>(raw).unwrap())
            .collect();
        let ask = events
            .iter()
            .find(|e| e["kind"] == "question")
            .expect("question card emitted");
        let q = &ask["data"]["input"]["questions"][0];
        assert_eq!(q["header"], "Antigravity");
        assert_eq!(q["question"], "");
        assert_eq!(q["allowOther"], false);
        assert_eq!(q["options"][0]["value"], "allow_once");
        assert_eq!(q["options"][1]["value"], "allow_always");

        let parked = &ask["data"]["input"]["minimaxAcp"];
        assert_eq!(parked["brand"], "Antigravity");
        assert_eq!(parked["kinds"]["allow_once"], "allow_once");
        assert_eq!(parked["kinds"]["allow_always"], "allow_always");

        let selected_first =
            minimax_acp::answer_frame(parked, Some(&json!({ "": "allow_once" })))
                .expect("first Allow selected by stable id");
        assert_eq!(selected_first["id"], 7);
        assert_eq!(
            selected_first["result"],
            json!({ "outcome": { "outcome": "selected", "optionId": "allow_once" } })
        );

        let selected_second =
            minimax_acp::answer_frame(parked, Some(&json!({ "": "allow_always" })))
                .expect("second Allow selected by stable id");
        assert_eq!(
            selected_second["result"],
            json!({ "outcome": { "outcome": "selected", "optionId": "allow_always" } })
        );

        // Ambiguous display label cannot resolve uniquely -> cancel.
        let ambiguous =
            minimax_acp::answer_frame(parked, Some(&json!({ "": "Allow" }))).expect("cancelled");
        assert_eq!(
            ambiguous["result"],
            json!({ "outcome": { "outcome": "cancelled" } })
        );

        let cancelled = minimax_acp::answer_frame(parked, None).expect("cancelled response");
        assert_eq!(
            cancelled["result"],
            json!({ "outcome": { "outcome": "cancelled" } })
        );
    }

    #[test]
    fn normalized_additional_dirs_deduplicates_and_excludes_workspace() {
        let root = std::env::temp_dir().join(format!("ccgui-agy-dirs-{}", uuid::Uuid::new_v4()));
        let ws = root.join("ws");
        let extra = root.join("extra");
        let missing = root.join("missing");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&extra).unwrap();

        let extra_str = extra.to_string_lossy().into_owned();
        let result = normalized_additional_dirs(
            &ws,
            &[
                ws.to_string_lossy().into_owned(),
                extra_str.clone(),
                format!("  {extra_str}  "),
                missing.to_string_lossy().into_owned(),
                String::new(),
            ],
        );
        assert_eq!(result, vec![extra_str]);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ignores_non_positive_window_size() {
        let mut view = AgyTurnView::default();
        let params = json!({
            "update": {
                "sessionUpdate": "usage_update",
                "used": 100,
                "size": 0
            }
        });
        let emitted = record_usage_update(&mut view, &params, true).expect("used still kept");
        assert_eq!(emitted["input_tokens"], 100);
        assert!(emitted.get("model_context_window").is_none());
        assert_eq!(view.context_window, None);
    }

    #[test]
    fn finalize_usage_keeps_billed_breakdown_and_separates_context_occupancy() {
        let mut view = AgyTurnView::default();
        let _ = record_usage_update(
            &mut view,
            &json!({
                "update": {
                    "sessionUpdate": "usage_update",
                    "used": 18370,
                    "size": 1_048_576,
                    "_meta": {
                        "antigravity": {
                            "turnUsage": {
                                "inputTokens": 18205,
                                "outputTokens": 165,
                                "cachedReadTokens": 100,
                                "cachedWriteTokens": 20,
                                "thoughtTokens": 158,
                                "totalTokens": 18370
                            }
                        }
                    }
                }
            }),
            true,
        );
        // Simulate multi-step prompt result whose billed sum exceeds single-step occupancy.
        let prompt_result = json!({
            "stopReason": "end_turn",
            "usage": {
                "inputTokens": 40000,
                "outputTokens": 500,
                "cachedReadTokens": 1000,
                "cachedWriteTokens": 200,
                "totalTokens": 41700
            }
        });
        let merged = finalize_usage(&view, &prompt_result).expect("merged usage");
        assert_eq!(merged["inputTokens"], 40000);
        assert_eq!(merged["outputTokens"], 500);
        assert_eq!(merged["cacheRead"], 1000);
        assert_eq!(merged["cacheWrite"], 200);
        assert_eq!(merged["totalTokens"], 41700);
        assert_eq!(merged["model_context_window"], 1_048_576);
        assert_eq!(merged["context_usage"]["input_tokens"], 18370);
        assert_eq!(merged["context_usage"]["total_tokens"], 18370);
        assert_eq!(merged["context_usage"]["model_context_window"], 1_048_576);
    }

    #[test]
    fn finalize_usage_uses_turn_meta_fallback_when_result_usage_is_empty_object() {
        let mut view = AgyTurnView::default();
        let _ = record_usage_update(
            &mut view,
            &json!({
                "update": {
                    "sessionUpdate": "usage_update",
                    "used": 25045,
                    "size": 1_048_576,
                    "_meta": {
                        "antigravity": {
                            "turnUsage": {
                                "inputTokens": 500,
                                "outputTokens": 50,
                                "totalTokens": 550
                            }
                        }
                    }
                }
            }),
            true,
        );
        let merged = finalize_usage(&view, &json!({ "stopReason": "end_turn", "usage": {} }))
            .expect("fallback turnUsage must win over occupancy");
        assert_eq!(merged["totalTokens"], 550);
        assert_eq!(merged["inputTokens"], 500);
        assert_eq!(merged["outputTokens"], 50);
        assert_eq!(merged["model_context_window"], 1_048_576);
        assert_eq!(merged["context_usage"]["input_tokens"], 25045);
        assert_eq!(merged["context_usage"]["model_context_window"], 1_048_576);
    }

    #[test]
    fn finalize_usage_never_stamps_historical_occupancy_as_top_level_turn_usage() {
        let mut view = AgyTurnView::default();
        // Handshake / session/load replay must ignore prior-turn billing metadata.
        let _ = record_usage_update(
            &mut view,
            &json!({
                "update": {
                    "sessionUpdate": "usage_update",
                    "used": 5000,
                    "size": 1_048_576,
                    "_meta": {
                        "antigravity": {
                            "turnUsage": {
                                "inputTokens": 4900,
                                "outputTokens": 100,
                                "totalTokens": 5000
                            }
                        }
                    }
                }
            }),
            false,
        );
        let merged = finalize_usage(&view, &json!({"stopReason": "end_turn"}))
            .expect("occupancy-only wrapper preserved");
        assert!(merged.get("input_tokens").is_none());
        assert!(merged.get("total_tokens").is_none());
        assert!(merged.get("totalTokens").is_none());
        assert_eq!(merged["model_context_window"], 1_048_576);
        assert_eq!(merged["context_usage"]["input_tokens"], 5000);
        assert_eq!(merged["context_usage"]["model_context_window"], 1_048_576);
    }

    #[test]
    fn parse_turn_usage_deducts_cached_read_when_included_in_input_tokens() {
        let parsed = parse_turn_usage(
            &json!({
                "inputTokens": 10418,
                "outputTokens": 589,
                "cachedReadTokens": 8113,
                "totalTokens": 11007
            }),
            Some(1_048_576),
        )
        .expect("parsed usage");
        assert_eq!(parsed["inputTokens"], 2305);
        assert_eq!(parsed["outputTokens"], 589);
        assert_eq!(parsed["cacheRead"], 8113);
        assert_eq!(parsed["totalTokens"], 11007);
    }

    #[tokio::test]
    async fn acp_terminal_message_and_finish_redact_secrets() {
        use crate::engine::acp_turn::tests::test_core;
        use crate::engine::qoder_session::{acp_terminal_message, finish_acp_turn};

        let stderr = Mutex::new(
            "upstream failed: Authorization: Bearer secret-jwt-123 api_key=my_secret_key sk-live-999"
                .to_string(),
        );
        let from_stderr = acp_terminal_message("transport closed".to_string(), &stderr);
        assert!(!from_stderr.contains("secret-jwt-123"));
        assert!(!from_stderr.contains("my_secret_key"));
        assert!(!from_stderr.contains("sk-live-999"));
        assert!(from_stderr.contains("upstream failed"));

        let from_rpc = acp_terminal_message(
            "rpc:-32000:rejected token=super_secret_token".to_string(),
            &Mutex::new(String::new()),
        );
        assert!(!from_rpc.contains("super_secret_token"));
        assert!(from_rpc.contains("rejected"));

        let (core, _registry, emitter) = test_core("agy");
        let mut state = TurnState::new(None);
        let killed = AtomicBool::new(false);
        finish_acp_turn(
            &core,
            &mut state,
            &killed,
            Err("failed with sk-abc123456".to_string()),
            None,
        );
        core.sink.flush();
        let emitted = emitter.0.lock().unwrap().join(" ");
        assert!(!emitted.contains("sk-abc123456"));
        assert!(emitted.contains("***"));
    }

    #[test]
    fn fs_callbacks_allow_granted_additional_dir_and_reject_escape() {
        let root = std::env::temp_dir().join(format!("ccgui-agy-fs-{}", uuid::Uuid::new_v4()));
        let ws = root.join("ws");
        let extra = root.join("extra");
        let outside = root.join("outside");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&extra).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let extra_file = extra.join("note.txt");
        let outside_file = outside.join("secret.txt");
        std::fs::write(&extra_file, "hello extra").unwrap();
        std::fs::write(&outside_file, "no access").unwrap();

        let allowed_roots = vec![extra.clone()];
        let read_ok = answer_agent_request_with_roots(
            &ws,
            &allowed_roots,
            &json!(1),
            "fs/read_text_file",
            &json!({ "path": extra_file.to_string_lossy() }),
        );
        assert_eq!(read_ok["result"]["content"], "hello extra");

        let write_target = extra.join("nested").join("out.txt");
        let write_ok = answer_agent_request_with_roots(
            &ws,
            &allowed_roots,
            &json!(2),
            "fs/write_text_file",
            &json!({ "path": write_target.to_string_lossy(), "content": "written" }),
        );
        assert!(write_ok.get("result").is_some());
        assert_eq!(std::fs::read_to_string(&write_target).unwrap(), "written");

        let read_escape = answer_agent_request_with_roots(
            &ws,
            &allowed_roots,
            &json!(3),
            "fs/read_text_file",
            &json!({ "path": outside_file.to_string_lossy() }),
        );
        assert!(read_escape.get("error").is_some());

        let traversal = answer_agent_request_with_roots(
            &ws,
            &allowed_roots,
            &json!(4),
            "fs/read_text_file",
            &json!({ "path": "../outside/secret.txt" }),
        );
        assert!(traversal.get("error").is_some());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn capabilities_check_load_session_and_image_support() {
        let no_load = AgyCapabilities::from_initialize(&json!({
            "agentCapabilities": {
                "loadSession": false,
                "promptCapabilities": { "image": false }
            }
        }));
        assert!(!no_load.load_session);
        assert!(!no_load.image_blocks);

        let full = AgyCapabilities::from_initialize(&json!({
            "agentCapabilities": {
                "loadSession": true,
                "promptCapabilities": { "image": true },
                "sessionCapabilities": { "load": {}, "additionalDirectories": {} }
            }
        }));
        assert!(full.load_session);
        assert!(full.image_blocks);
        assert!(full.additional_directories);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn end_to_end_new_session_captures_early_usage_and_merges_turn_usage() {
        use crate::engine::acp_turn::tests::test_core;
        use crate::engine::qoder_session::{spawn_piped_acp, teardown};
        use tokio::process::Command;

        let dir = std::env::temp_dir().join(format!("ccgui-agy-acp-e2e-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let req_log = dir.join("requests.jsonl");
        let session_new_reply = sample_session_new().to_string();
        let script = format!(
            r#"while IFS= read -r line; do
  printf '%s\n' "$line" >> '{log}'
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":1}}}}\n'
      ;;
    *'"method":"session/new"'*)
      printf '{{"jsonrpc":"2.0","id":2,"result":{session_new}}}\n'
      printf '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"8edb18ae-9129-46bb-924a-42764ad4a573","update":{{"sessionUpdate":"usage_update","used":0,"size":1048576}}}}}}\n'
      ;;
    *'"method":"session/set_config_option"'*)
      printf '{{"jsonrpc":"2.0","id":3,"result":{{"configOptions":[]}}}}\n'
      ;;
    *'"method":"session/set_mode"'*)
      printf '{{"jsonrpc":"2.0","id":4,"result":{{}}}}\n'
      ;;
    *'"method":"session/prompt"'*)
      printf '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"8edb18ae-9129-46bb-924a-42764ad4a573","update":{{"sessionUpdate":"agent_thought_chunk","content":{{"type":"text","text":"thinking..."}}}}}}}}\n'
      printf '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"8edb18ae-9129-46bb-924a-42764ad4a573","update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"ok"}}}}}}}}\n'
      printf '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"8edb18ae-9129-46bb-924a-42764ad4a573","update":{{"sessionUpdate":"usage_update","used":18370,"size":1048576}}}}}}\n'
      printf '{{"jsonrpc":"2.0","id":5,"result":{{"stopReason":"end_turn","usage":{{"inputTokens":39000,"outputTokens":1000,"cachedReadTokens":500,"totalTokens":40500}}}}}}\n'
      ;;
  esac
done"#,
            log = req_log.display(),
            session_new = session_new_reply,
        );
        let mut command = Command::new("sh");
        command.args(["-c", &script]);
        let mut spawned = spawn_piped_acp(&mut command, "agy", &dir).unwrap();
        let (core, _registry, emitter) = test_core("agy");
        let mut state = TurnState::new(None);
        let killed = AtomicBool::new(false);
        let req = SendRequest {
            workspace: dir.clone(),
            prompt: "reply ok".into(),
            model: Some("gemini-4-neon-xhigh".into()),
            permission: Some("auto".into()),
            ..Default::default()
        };

        let final_usage = handshake_and_prompt(
            &mut spawned.acp,
            &core,
            &mut state,
            &req,
            &killed,
            &spawned.stderr_buf,
        )
        .await
        .expect("agy acp turn should succeed")
        .expect("final usage present");
        core.sink.flush();
        teardown(&mut spawned.child).await;

        let sent: Vec<Value> = std::fs::read_to_string(&req_log)
            .unwrap()
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).expect("valid json-rpc request"))
            .collect();
        assert!(sent.iter().any(|req| {
            req["method"] == "session/set_config_option"
                && req["params"]["sessionId"] == "8edb18ae-9129-46bb-924a-42764ad4a573"
                && req["params"]["configId"] == "thought_level"
                && req["params"]["value"] == "xhigh"
        }));
        assert!(sent.iter().any(|req| {
            req["method"] == "session/set_mode"
                && req["params"]["sessionId"] == "8edb18ae-9129-46bb-924a-42764ad4a573"
                && req["params"]["modeId"] == "accept-edits"
        }));
        // Base model already matched currentValue ("gemini-4-neon"), so no redundant model set.
        assert!(!sent.iter().any(|req| {
            req["method"] == "session/set_config_option" && req["params"]["configId"] == "model"
        }));

        assert_eq!(final_usage["totalTokens"], 40500);
        assert_eq!(final_usage["cacheRead"], 500);
        assert_eq!(final_usage["model_context_window"], 1_048_576);
        assert_eq!(final_usage["context_usage"]["input_tokens"], 18370);
        assert_eq!(final_usage["context_usage"]["model_context_window"], 1_048_576);

        let events: Vec<Value> = emitter
            .0
            .lock()
            .unwrap()
            .iter()
            .flat_map(|raw| serde_json::from_str::<Vec<Value>>(raw).unwrap())
            .collect();
        let usage_events: Vec<&Value> = events.iter().filter(|e| e["kind"] == "usage").collect();
        // Handshake emits a window-only frame (no tokens -> never added to addTurnUsage).
        assert!(usage_events.iter().any(|e| {
            e["data"]["model_context_window"] == 1_048_576
                && e["data"].get("input_tokens").is_none()
                && e["data"].get("total_tokens").is_none()
                && e["data"].get("totalTokens").is_none()
        }));
        // Exactly one token-bearing usage event is emitted per turn (no double-counting).
        let billed_events: Vec<&&Value> = usage_events
            .iter()
            .filter(|e| {
                e["data"].get("totalTokens").is_some()
                    || e["data"]
                        .get("total_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0)
                        > 0
            })
            .collect();
        assert_eq!(billed_events.len(), 1, "unexpected usage events: {usage_events:?}");
        assert_eq!(billed_events[0]["data"]["totalTokens"], 40500);
        assert!(events
            .iter()
            .any(|e| e["kind"] == "thinking" && e["data"] == "thinking..."));
        assert!(events
            .iter()
            .any(|e| e["kind"] == "delta" && e["data"] == "ok"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn early_usage_update_during_prompt_emits_window_when_no_config_changes() {
        use crate::engine::acp_turn::tests::test_core;
        use crate::engine::qoder_session::{spawn_piped_acp, teardown};
        use tokio::process::Command;

        let dir = std::env::temp_dir().join(format!("ccgui-agy-acp-early-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        // `session/new` returns first, then `0 / 1M` arrives after, and no
        // set_config_option / set_mode is needed because model/mode already match.
        let script = r#"while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}\n'
      ;;
    *'"method":"session/new"'*)
      printf '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"sid-early","modes":{"currentModeId":"accept-edits"},"configOptions":[{"id":"model","currentValue":"gemini-4-neon","options":[{"value":"gemini-4-neon"}]}]}}\n'
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sid-early","update":{"sessionUpdate":"usage_update","used":0,"size":1048576}}}\n'
      ;;
    *'"method":"session/prompt"'*)
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sid-early","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hi"}}}}\n'
      printf '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn","usage":{"inputTokens":100,"outputTokens":10,"totalTokens":110}}}\n'
      ;;
  esac
done"#;
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        let mut spawned = spawn_piped_acp(&mut command, "agy", &dir).unwrap();
        let (core, _registry, emitter) = test_core("agy");
        let mut state = TurnState::new(None);
        let killed = AtomicBool::new(false);
        let req = SendRequest {
            workspace: dir.clone(),
            prompt: "hi".into(),
            model: Some("gemini-4-neon".into()),
            permission: Some("auto".into()),
            ..Default::default()
        };

        let _ = handshake_and_prompt(
            &mut spawned.acp,
            &core,
            &mut state,
            &req,
            &killed,
            &spawned.stderr_buf,
        )
        .await
        .expect("turn succeeds");
        core.sink.flush();
        teardown(&mut spawned.child).await;

        let events: Vec<Value> = emitter
            .0
            .lock()
            .unwrap()
            .iter()
            .flat_map(|raw| serde_json::from_str::<Vec<Value>>(raw).unwrap())
            .collect();
        let early_idx = events
            .iter()
            .position(|e| {
                e["kind"] == "usage"
                    && e["data"]["model_context_window"] == 1_048_576
                    && e["data"].get("totalTokens").is_none()
            })
            .expect("early window-only frame emitted");
        let delta_idx = events
            .iter()
            .position(|e| e["kind"] == "delta")
            .expect("delta emitted");
        assert!(
            early_idx < delta_idx,
            "window update must arrive before reply finishes: {events:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn switching_to_model_without_thought_level_skips_thought_option() {
        use crate::engine::acp_turn::tests::test_core;
        use crate::engine::qoder_session::{spawn_piped_acp, teardown};
        use tokio::process::Command;

        let dir = std::env::temp_dir().join(format!(
            "ccgui-agy-acp-no-thought-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let req_log = dir.join("requests.jsonl");
        let session_new_reply = sample_session_new().to_string();
        let script = format!(
            r#"while IFS= read -r line; do
  printf '%s\n' "$line" >> '{log}'
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":1}}}}\n'
      ;;
    *'"method":"session/new"'*)
      printf '{{"jsonrpc":"2.0","id":2,"result":{session_new}}}\n'
      ;;
    *'"method":"session/set_config_option"'*)
      printf '{{"jsonrpc":"2.0","id":3,"result":{{"configOptions":[{{"id":"model","currentValue":"gemini-pro-orchestrator-neon","options":[{{"value":"gemini-pro-orchestrator-neon"}}]}}]}}}}\n'
      ;;
    *'"method":"session/set_mode"'*)
      printf '{{"jsonrpc":"2.0","id":4,"result":{{}}}}\n'
      ;;
    *'"method":"session/prompt"'*)
      printf '{{"jsonrpc":"2.0","id":5,"result":{{"stopReason":"end_turn"}}}}\n'
      ;;
  esac
done"#,
            log = req_log.display(),
            session_new = session_new_reply,
        );
        let mut command = Command::new("sh");
        command.args(["-c", &script]);
        let mut spawned = spawn_piped_acp(&mut command, "agy", &dir).unwrap();
        let (core, _registry, emitter) = test_core("agy");
        let mut state = TurnState::new(None);
        let killed = AtomicBool::new(false);
        let req = SendRequest {
            workspace: dir.clone(),
            prompt: "hi".into(),
            model: Some("gemini-pro-orchestrator-neon".into()),
            effort: Some("high".into()),
            permission: Some("auto".into()),
            ..Default::default()
        };

        let _ = handshake_and_prompt(
            &mut spawned.acp,
            &core,
            &mut state,
            &req,
            &killed,
            &spawned.stderr_buf,
        )
        .await
        .expect("model without thought_level should succeed");
        core.sink.flush();
        teardown(&mut spawned.child).await;

        let sent: Vec<Value> = std::fs::read_to_string(&req_log)
            .unwrap()
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(sent.iter().any(|req| {
            req["method"] == "session/set_config_option"
                && req["params"]["configId"] == "model"
                && req["params"]["value"] == "gemini-pro-orchestrator-neon"
        }));
        assert!(!sent.iter().any(|req| {
            req["method"] == "session/set_config_option"
                && req["params"]["configId"] == "thought_level"
        }));
        assert!(sent.iter().any(|req| {
            req["method"] == "session/set_mode" && req["params"]["modeId"] == "accept-edits"
        }));
        let events: Vec<Value> = emitter
            .0
            .lock()
            .unwrap()
            .iter()
            .flat_map(|raw| serde_json::from_str::<Vec<Value>>(raw).unwrap())
            .collect();
        assert!(!events.iter().any(|e| e["kind"] == "effort"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn session_load_ignores_replayed_chunks_and_keeps_historical_occupancy_out_of_turn_usage()
    {
        use crate::engine::acp_turn::tests::test_core;
        use crate::engine::qoder_session::{spawn_piped_acp, teardown};
        use tokio::process::Command;

        let dir = std::env::temp_dir().join(format!("ccgui-agy-acp-load-{}", uuid::Uuid::new_v4()));
        let extra = dir.join("extra");
        std::fs::create_dir_all(&extra).unwrap();
        let req_log = dir.join("requests.jsonl");
        let script = format!(
            r#"while IFS= read -r line; do
  printf '%s\n' "$line" >> '{log}'
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":1}}}}\n'
      ;;
    *'"method":"session/load"'*)
      printf '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"sid-old","update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"OLD_HISTORY"}}}}}}}}\n'
      printf '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"sid-old","update":{{"sessionUpdate":"usage_update","used":5000,"size":1048576,"_meta":{{"antigravity":{{"turnUsage":{{"inputTokens":4900,"outputTokens":100,"totalTokens":5000}}}}}}}}}}}}\n'
      printf '{{"jsonrpc":"2.0","id":2,"result":{{"sessionId":"sid-old","modes":{{"currentModeId":"accept-edits"}},"configOptions":[]}}}}\n'
      ;;
    *'"method":"session/prompt"'*)
      printf '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"sid-old","update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"NEW_REPLY"}}}}}}}}\n'
      printf '{{"jsonrpc":"2.0","id":3,"result":{{"stopReason":"end_turn"}}}}\n'
      ;;
  esac
done"#,
            log = req_log.display(),
        );
        let mut command = Command::new("sh");
        command.args(["-c", &script]);
        let mut spawned = spawn_piped_acp(&mut command, "agy", &dir).unwrap();
        let (core, _registry, emitter) = test_core("agy");
        let mut state = TurnState::new(Some("sid-old".into()));
        let killed = AtomicBool::new(false);
        let extra_str = extra.to_string_lossy().into_owned();
        let req = SendRequest {
            session_id: Some("sid-old".into()),
            workspace: dir.clone(),
            additional_dirs: vec![
                dir.to_string_lossy().into_owned(),
                extra_str.clone(),
                extra_str.clone(),
            ],
            prompt: "continue".into(),
            permission: Some("auto".into()),
            ..Default::default()
        };

        let final_usage = handshake_and_prompt(
            &mut spawned.acp,
            &core,
            &mut state,
            &req,
            &killed,
            &spawned.stderr_buf,
        )
        .await
        .expect("load + prompt should succeed")
        .expect("occupancy wrapper preserved");
        core.sink.flush();
        teardown(&mut spawned.child).await;

        // Historical occupancy must live ONLY in `context_usage`, never top-level turn billing.
        assert!(final_usage.get("input_tokens").is_none());
        assert!(final_usage.get("total_tokens").is_none());
        assert!(final_usage.get("totalTokens").is_none());
        assert_eq!(final_usage["model_context_window"], 1_048_576);
        assert_eq!(final_usage["context_usage"]["input_tokens"], 5000);
        assert_eq!(final_usage["context_usage"]["model_context_window"], 1_048_576);

        let sent: Vec<Value> = std::fs::read_to_string(&req_log)
            .unwrap()
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let load_req = sent
            .iter()
            .find(|r| r["method"] == "session/load")
            .expect("session/load sent");
        assert_eq!(load_req["params"]["additionalDirectories"], json!([extra_str]));

        let events: Vec<Value> = emitter
            .0
            .lock()
            .unwrap()
            .iter()
            .flat_map(|raw| serde_json::from_str::<Vec<Value>>(raw).unwrap())
            .collect();
        let deltas: Vec<String> = events
            .iter()
            .filter(|e| e["kind"] == "delta")
            .filter_map(|e| e["data"].as_str().map(str::to_owned))
            .collect();
        assert_eq!(deltas, vec!["NEW_REPLY"]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn headless_sink_cancels_permission_request_immediately_without_parking() {
        use crate::engine::acp_turn::tests::test_core;
        use crate::engine::qoder_session::{spawn_piped_acp, teardown};
        use crate::event_sink::{EventSink, MISSION_AGENT_EVENT_NAME};
        use tokio::process::Command;

        let dir = std::env::temp_dir().join(format!(
            "ccgui-agy-acp-headless-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let req_log = dir.join("requests.jsonl");
        let script = format!(
            r#"while IFS= read -r line; do
  printf '%s\n' "$line" >> '{log}'
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":1}}}}\n'
      ;;
    *'"method":"session/new"'*)
      printf '{{"jsonrpc":"2.0","id":2,"result":{{"sessionId":"sid-bg","modes":{{"currentModeId":"accept-edits"}},"configOptions":[]}}}}\n'
      ;;
    *'"method":"session/prompt"'*)
      printf '{{"jsonrpc":"2.0","id":99,"method":"session/request_permission","params":{{"toolCall":{{"toolCallId":"tc-bg","title":"Run rm"}},"options":[{{"optionId":"allow_once","name":"Allow","kind":"allow_once"}}]}}}}\n'
      ;;
    *'"id":99'*'"outcome":"cancelled"'*)
      printf '{{"jsonrpc":"2.0","id":3,"result":{{"stopReason":"cancelled"}}}}\n'
      ;;
  esac
done"#,
            log = req_log.display(),
        );
        let mut command = Command::new("sh");
        command.args(["-c", &script]);
        let mut spawned = spawn_piped_acp(&mut command, "agy", &dir).unwrap();
        let (mut core, registry, emitter) = test_core("agy");
        core.sink = EventSink::with_name(emitter.clone(), MISSION_AGENT_EVENT_NAME);
        let mut state = TurnState::new(None);
        let killed = AtomicBool::new(false);
        let req = SendRequest {
            workspace: dir.clone(),
            prompt: "bg job".into(),
            permission: Some("auto".into()),
            ..Default::default()
        };

        let err = handshake_and_prompt(
            &mut spawned.acp,
            &core,
            &mut state,
            &req,
            &killed,
            &spawned.stderr_buf,
        )
        .await
        .expect_err("headless cancelled permission should surface clear error");
        assert_eq!(err, "CCGUI_AGY_HEADLESS_PERMISSION_CANCELLED");
        assert!(registry
            .get(&core.run_id)
            .unwrap()
            .questions
            .lock()
            .unwrap()
            .is_empty());
        teardown(&mut spawned.child).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn non_end_turn_stop_reasons_keep_partial_reply_and_report_reason() {
        use crate::engine::acp_turn::tests::test_core;
        use crate::engine::qoder_session::{spawn_piped_acp, teardown};
        use tokio::process::Command;

        for (stop_reason, expected_code) in [
            ("refusal", "CCGUI_AGY_STOP_REFUSAL"),
            ("max_tokens", "CCGUI_AGY_STOP_MAX_TOKENS"),
            ("max_turn_requests", "CCGUI_AGY_STOP_MAX_TURN_REQUESTS"),
            ("cancelled", "CCGUI_AGY_STOP_CANCELLED"),
        ] {
            let dir = std::env::temp_dir()
                .join(format!("ccgui-agy-stop-{stop_reason}-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            let script = format!(
                r#"while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":1}}}}\n'
      ;;
    *'"method":"session/new"'*)
      printf '{{"jsonrpc":"2.0","id":2,"result":{{"sessionId":"sid-stop","modes":{{"currentModeId":"accept-edits"}},"configOptions":[]}}}}\n'
      ;;
    *'"method":"session/prompt"'*)
      printf '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"sid-stop","update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"PARTIAL"}}}}}}}}\n'
      printf '{{"jsonrpc":"2.0","id":3,"result":{{"stopReason":"{stop_reason}"}}}}\n'
      ;;
  esac
done"#
            );
            let mut command = Command::new("sh");
            command.args(["-c", &script]);
            let mut spawned = spawn_piped_acp(&mut command, "agy", &dir).unwrap();
            let (core, _registry, emitter) = test_core("agy");
            let mut state = TurnState::new(None);
            let killed = AtomicBool::new(false);
            let req = SendRequest {
                workspace: dir.clone(),
                prompt: "hi".into(),
                permission: Some("auto".into()),
                ..Default::default()
            };

            let err = handshake_and_prompt(
                &mut spawned.acp,
                &core,
                &mut state,
                &req,
                &killed,
                &spawned.stderr_buf,
            )
            .await
            .expect_err("non-end_turn stopReason must report error");
            core.sink.flush();
            teardown(&mut spawned.child).await;

            assert_eq!(err, expected_code);
            let emitted = emitter.0.lock().unwrap().join(" ");
            assert!(emitted.contains("PARTIAL"), "partial reply must be kept");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn local_stop_replies_cancelled_to_pending_permission_and_drops_turn_usage() {
        use crate::engine::acp_turn::tests::test_core;
        use crate::engine::qoder_session::{spawn_piped_acp, teardown};
        use std::sync::Arc;
        use tokio::process::Command;

        let dir = std::env::temp_dir().join(format!("ccgui-agy-cancel-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let req_log = dir.join("requests.jsonl");
        let script = format!(
            r#"while IFS= read -r line; do
  printf '%s\n' "$line" >> '{log}'
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":1}}}}\n'
      ;;
    *'"method":"session/new"'*)
      printf '{{"jsonrpc":"2.0","id":2,"result":{{"sessionId":"sid-c","modes":{{"currentModeId":"accept-edits"}},"configOptions":[]}}}}\n'
      ;;
    *'"method":"session/prompt"'*)
      printf '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"sid-c","update":{{"sessionUpdate":"usage_update","used":2500,"size":1048576}}}}}}\n'
      printf '{{"jsonrpc":"2.0","id":55,"method":"session/request_permission","params":{{"toolCall":{{"toolCallId":"tc-c","title":"Run cmd"}},"options":[{{"optionId":"allow_once","name":"Allow","kind":"allow_once"}}]}}}}\n'
      ;;
    *'"method":"session/cancel"'*)
      printf '{{"jsonrpc":"2.0","id":3,"result":{{"stopReason":"cancelled"}}}}\n'
      ;;
  esac
done"#,
            log = req_log.display(),
        );
        let mut command = Command::new("sh");
        command.args(["-c", &script]);
        let mut spawned = spawn_piped_acp(&mut command, "agy", &dir).unwrap();
        let (core, registry, _emitter) = test_core("agy");
        let mut state = TurnState::new(None);
        let killed = Arc::new(AtomicBool::new(false));
        let req = SendRequest {
            workspace: dir.clone(),
            prompt: "hi".into(),
            permission: Some("auto".into()),
            ..Default::default()
        };

        let killed_bg = Arc::clone(&killed);
        let reg_bg = Arc::clone(&registry);
        let run_id = core.run_id.clone();
        let stopper = tokio::spawn(async move {
            for _ in 0..100 {
                if !reg_bg
                    .get(&run_id)
                    .unwrap()
                    .questions
                    .lock()
                    .unwrap()
                    .is_empty()
                {
                    killed_bg.store(true, Ordering::SeqCst);
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        });

        let result = handshake_and_prompt(
            &mut spawned.acp,
            &core,
            &mut state,
            &req,
            &killed,
            &spawned.stderr_buf,
        )
        .await
        .expect("local stop settles cleanly without error");
        let _ = stopper.await;
        teardown(&mut spawned.child).await;

        assert!(result.is_none(), "interrupted turn must not emit usage");
        let sent: Vec<Value> = std::fs::read_to_string(&req_log)
            .unwrap()
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(sent.iter().any(|frame| {
            frame["id"] == 55
                && frame["result"] == json!({ "outcome": { "outcome": "cancelled" } })
        }));
        assert!(sent.iter().any(|frame| frame["method"] == "session/cancel"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn initialize_load_session_false_refuses_resume_without_sending_load() {
        use crate::engine::acp_turn::tests::test_core;
        use crate::engine::qoder_session::{spawn_piped_acp, teardown};
        use tokio::process::Command;

        let dir = std::env::temp_dir().join(format!("ccgui-agy-noload-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let req_log = dir.join("requests.jsonl");
        let script = format!(
            r#"while IFS= read -r line; do
  printf '%s\n' "$line" >> '{log}'
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":1,"agentCapabilities":{{"loadSession":false}}}}}}\n'
      ;;
  esac
done"#,
            log = req_log.display(),
        );
        let mut command = Command::new("sh");
        command.args(["-c", &script]);
        let mut spawned = spawn_piped_acp(&mut command, "agy", &dir).unwrap();
        let (core, _registry, _emitter) = test_core("agy");
        let mut state = TurnState::new(Some("sid-existing".into()));
        let killed = AtomicBool::new(false);
        let req = SendRequest {
            session_id: Some("sid-existing".into()),
            workspace: dir.clone(),
            prompt: "continue".into(),
            permission: Some("auto".into()),
            ..Default::default()
        };

        let err = handshake_and_prompt(
            &mut spawned.acp,
            &core,
            &mut state,
            &req,
            &killed,
            &spawned.stderr_buf,
        )
        .await
        .expect_err("must fail before sending session/load");
        teardown(&mut spawned.child).await;

        assert_eq!(err, "CCGUI_AGY_RESUME_UNSUPPORTED");
        let sent = std::fs::read_to_string(&req_log).unwrap();
        assert!(!sent.contains("session/load"));
        assert!(!sent.contains("session/prompt"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unsupported_acp_subcommand_reports_clear_error_before_prompt() {
        use crate::engine::acp_turn::tests::test_core;
        use crate::engine::qoder_session::{spawn_piped_acp, teardown};
        use tokio::process::Command;

        let dir = std::env::temp_dir().join(format!("ccgui-agy-oldcli-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut command = Command::new("sh");
        command.args(["-c", "echo 'Error: unknown command \"acp\" for \"agy\"' >&2; exit 2"]);
        let mut spawned = spawn_piped_acp(&mut command, "agy", &dir).unwrap();
        let (core, _registry, _emitter) = test_core("agy");
        let mut state = TurnState::new(None);
        let killed = AtomicBool::new(false);
        let req = SendRequest {
            workspace: dir.clone(),
            prompt: "hi".into(),
            permission: Some("auto".into()),
            ..Default::default()
        };

        let err = handshake_and_prompt(
            &mut spawned.acp,
            &core,
            &mut state,
            &req,
            &killed,
            &spawned.stderr_buf,
        )
        .await
        .expect_err("old CLI without acp subcommand must error cleanly");
        teardown(&mut spawned.child).await;

        assert_eq!(err, "CCGUI_AGY_ACP_UNSUPPORTED");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn acp_terminal_message_preserves_structured_ccgui_codes_over_stderr() {
        use crate::engine::qoder_session::acp_terminal_message;

        let noisy_stderr = Mutex::new("INFO starting antigravity acp server...".to_string());
        for code in [
            "CCGUI_AGY_ACP_UNSUPPORTED",
            "CCGUI_AGY_RESUME_UNSUPPORTED",
            "CCGUI_AGY_STOP_REFUSAL",
            "CCGUI_AGY_STOP_MAX_TOKENS",
            "CCGUI_AGY_STOP_MAX_TURN_REQUESTS",
            "CCGUI_AGY_STOP_CANCELLED",
            "CCGUI_AGY_HEADLESS_PERMISSION_CANCELLED",
        ] {
            assert_eq!(
                acp_terminal_message(code.to_string(), &noisy_stderr),
                code,
                "structured code must not be overwritten by stderr"
            );
        }
        let redacted = acp_terminal_message(
            "CCGUI_AGY_STOP_OTHER:secret sk-abc123".to_string(),
            &noisy_stderr,
        );
        assert!(redacted.starts_with("CCGUI_AGY_STOP_OTHER:"));
        assert!(!redacted.contains("sk-abc123"));
    }

    #[test]
    fn build_prompt_blocks_falls_back_to_text_when_image_capability_is_false() {
        let dir = std::env::temp_dir().join(format!("ccgui-agy-imgcap-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let img = dir.join("sample.png");
        std::fs::write(&img, b"\x89PNG\r\n\x1a\n").unwrap();
        let req = SendRequest {
            workspace: dir.clone(),
            prompt: "describe".into(),
            images: vec![img.to_string_lossy().into_owned()],
            ..Default::default()
        };

        let native = build_prompt_blocks(&req, AgyCapabilities { image_blocks: true, ..Default::default() })
            .expect("native image blocks");
        assert_eq!(native.len(), 2);
        assert_eq!(native[0]["type"], "text");
        assert!(native[0]["text"]
            .as_str()
            .unwrap()
            .contains(images::AGY_IMAGE_MARKER.trim()));
        assert!(!native[0]["text"].as_str().unwrap().contains("read_file"));
        assert_eq!(native[1]["type"], "image");

        let fallback = build_prompt_blocks(&req, AgyCapabilities { image_blocks: false, ..Default::default() })
            .expect("text fallback when image capability is false");
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback[0]["type"], "text");
        assert!(fallback[0]["text"].as_str().unwrap().contains("read_file"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn plugin_sink_cancels_permission_request_immediately_and_emits_warn() {
        use crate::engine::acp_turn::tests::test_core;
        use crate::engine::qoder_session::{spawn_piped_acp, teardown};
        use crate::event_sink::{EventSink, PLUGIN_AGENT_EVENT_NAME};
        use tokio::process::Command;

        let dir = std::env::temp_dir().join(format!("ccgui-agy-plugin-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = r#"while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}\n'
      ;;
    *'"method":"session/new"'*)
      printf '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"sid-plg","modes":{"currentModeId":"accept-edits"},"configOptions":[]}}\n'
      ;;
    *'"method":"session/prompt"'*)
      printf '{"jsonrpc":"2.0","id":88,"method":"session/request_permission","params":{"toolCall":{"toolCallId":"tc-plg","title":"Write file"},"options":[{"optionId":"allow_once","name":"Allow","kind":"allow_once"}]}}\n'
      ;;
    *'"id":88'*'"outcome":"cancelled"'*)
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sid-plg","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Skipped privileged write."}}}}\n'
      printf '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}\n'
      ;;
  esac
done"#;
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        let mut spawned = spawn_piped_acp(&mut command, "agy", &dir).unwrap();
        let (mut core, registry, emitter) = test_core("agy");
        core.sink = EventSink::with_name(emitter.clone(), PLUGIN_AGENT_EVENT_NAME);
        let mut state = TurnState::new(None);
        let killed = AtomicBool::new(false);
        let req = SendRequest {
            workspace: dir.clone(),
            prompt: "plugin task".into(),
            permission: Some("auto".into()),
            ..Default::default()
        };

        let _ = handshake_and_prompt(
            &mut spawned.acp,
            &core,
            &mut state,
            &req,
            &killed,
            &spawned.stderr_buf,
        )
        .await
        .expect("plugin run finishes cleanly after CLI handles cancelled permission");
        core.sink.flush();
        teardown(&mut spawned.child).await;

        assert!(registry
            .get(&core.run_id)
            .unwrap()
            .questions
            .lock()
            .unwrap()
            .is_empty());
        let emitted = emitter.0.lock().unwrap().join(" ");
        assert!(emitted.contains("CCGUI_AGY_HEADLESS_PERMISSION_CANCELLED"));
        assert!(emitted.contains("Skipped privileged write."));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn late_permission_after_local_stop_replies_cancelled_without_parking() {
        use crate::engine::acp_turn::tests::test_core;
        use crate::engine::qoder_session::{spawn_piped_acp, teardown};
        use std::sync::Arc;
        use tokio::process::Command;

        let dir = std::env::temp_dir().join(format!("ccgui-agy-lateperm-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let req_log = dir.join("requests.jsonl");
        let script = format!(
            r#"while IFS= read -r line; do
  printf '%s\n' "$line" >> '{log}'
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":1}}}}\n'
      ;;
    *'"method":"session/new"'*)
      printf '{{"jsonrpc":"2.0","id":2,"result":{{"sessionId":"sid-late","modes":{{"currentModeId":"accept-edits"}},"configOptions":[]}}}}\n'
      ;;
    *'"method":"session/prompt"'*)
      printf '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"sid-late","update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"working"}}}}}}}}\n'
      ;;
    *'"method":"session/cancel"'*)
      printf '{{"jsonrpc":"2.0","id":77,"method":"session/request_permission","params":{{"toolCall":{{"toolCallId":"tc-late","title":"Late cmd"}},"options":[{{"optionId":"allow_once","name":"Allow","kind":"allow_once"}}]}}}}\n'
      ;;
    *'"id":77'*'"outcome":"cancelled"'*)
      printf '{{"jsonrpc":"2.0","id":3,"result":{{"stopReason":"cancelled"}}}}\n'
      ;;
  esac
done"#,
            log = req_log.display(),
        );
        let mut command = Command::new("sh");
        command.args(["-c", &script]);
        let mut spawned = spawn_piped_acp(&mut command, "agy", &dir).unwrap();
        let (core, registry, emitter) = test_core("agy");
        let mut state = TurnState::new(None);
        let killed = Arc::new(AtomicBool::new(false));
        let req = SendRequest {
            workspace: dir.clone(),
            prompt: "hi".into(),
            permission: Some("auto".into()),
            ..Default::default()
        };

        let killed_bg = Arc::clone(&killed);
        let emitter_bg = Arc::clone(&emitter);
        let stopper = tokio::spawn(async move {
            for _ in 0..100 {
                if emitter_bg.0.lock().unwrap().join(" ").contains("working") {
                    killed_bg.store(true, Ordering::SeqCst);
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        });

        let result = handshake_and_prompt(
            &mut spawned.acp,
            &core,
            &mut state,
            &req,
            &killed,
            &spawned.stderr_buf,
        )
        .await
        .expect("late permission after stop settles cleanly");
        let _ = stopper.await;
        core.sink.flush();
        teardown(&mut spawned.child).await;

        assert!(result.is_none());
        assert!(registry
            .get(&core.run_id)
            .unwrap()
            .questions
            .lock()
            .unwrap()
            .is_empty());
        let sent: Vec<Value> = std::fs::read_to_string(&req_log)
            .unwrap()
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(sent.iter().any(|frame| {
            frame["id"] == 77
                && frame["result"] == json!({ "outcome": { "outcome": "cancelled" } })
        }));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
