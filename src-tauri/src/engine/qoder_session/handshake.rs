//! Verify startup options against the session receipt before prompting.
use super::updates::{attach_context_window, handle_session_update};
use super::{
    initialize_params, normalized_effort, AcpProcess, TurnView, PROMPT_TIMEOUT,
    RPC_HANDSHAKE_TIMEOUT, SESSION_NEW_TIMEOUT, SESSION_RESUME_TIMEOUT, SESSION_SETTINGS_TIMEOUT,
};
use crate::engine::{EngineEvent, SendRequest, TurnCore, TurnState};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::AtomicBool;

fn extract_session_id(value: &Value) -> Option<String> {
    value
        .get("sessionId")
        .or_else(|| value.get("session_id"))
        .or_else(|| value.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn session_setting_error(setting: &str, value: &str, error: String) -> String {
    format!("Qoder {setting} `{value}` setup failed: {error}")
}

/// The model the CLI actually started/resumed the session with.
fn session_model_id(session_result: &Value) -> Option<&str> {
    session_result
        .pointer("/models/currentModelId")
        .and_then(Value::as_str)
}

/// The reasoning effort the CLI actually reports for the session.
fn session_reasoning_effort(session_result: &Value) -> Option<&str> {
    session_result
        .get("configOptions")?
        .as_array()?
        .iter()
        .find(|config| config.get("id").and_then(Value::as_str) == Some("reasoning_effort"))?
        .get("currentValue")?
        .as_str()
}

/// Startup flags are applied before the session exists, so the session result
/// is the source of truth for what the CLI actually selected. A mismatch
/// (unsupported effort, invalid model id, CLI fallback) must fail the turn
/// instead of silently running a different model/effort than the UI shows.
pub(super) fn validate_session_settings(
    session_result: &Value,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<(), String> {
    if let Some(requested_model) = model {
        let actual = session_model_id(session_result);
        if actual != Some(requested_model) {
            return Err(session_setting_error(
                "model",
                requested_model,
                format!("CLI reports `{}`", actual.unwrap_or("none")),
            ));
        }
    }
    if let Some(requested_effort) = effort.filter(|effort| *effort != "auto") {
        let actual = session_reasoning_effort(session_result);
        if actual != Some(requested_effort) {
            return Err(session_setting_error(
                "reasoning effort",
                requested_effort,
                format!(
                    "CLI reports `{}` for model `{}`",
                    actual.unwrap_or("none"),
                    session_model_id(session_result).unwrap_or("unknown")
                ),
            ));
        }
    }
    Ok(())
}

/// ACP prompt content blocks: text plus base64 image blocks (the qoder
/// image transport — supports_images is true because this exists).
fn assemble_prompt_blocks(
    text: &str,
    images: &[String],
    workspace: &Path,
) -> Result<Vec<Value>, String> {
    let mut blocks = vec![json!({ "type": "text", "text": text })];
    for raw in images {
        let (mime, base64) = crate::engine::images::load_image(raw, workspace)?;
        blocks.push(json!({
            "type": "image",
            "data": base64,
            "mimeType": mime,
        }));
    }
    Ok(blocks)
}

/// Whether session/new|resume already reports bypass: older CLIs name it
/// `bypassPermissions`, 1.1.78/1.1.79 report the internal `yolo` id.
pub(super) fn bypass_mode_active(session_result: &Value) -> bool {
    matches!(
        session_result
            .pointer("/modes/currentModeId")
            .and_then(Value::as_str),
        Some("bypassPermissions" | "yolo")
    )
}

pub(super) async fn handshake_and_prompt(
    acp: &mut AcpProcess,
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    req: &SendRequest,
    killed: &AtomicBool,
) -> Result<(), String> {
    acp.request(
        "initialize",
        initialize_params(),
        RPC_HANDSHAKE_TIMEOUT,
        killed,
        None,
        &mut |_| {},
    )
    .await?;
    let cwd = req.workspace.to_string_lossy().to_string();
    let session_result = match req.session_id.as_deref() {
        Some(session_id) => {
            acp.request(
                "session/resume",
                json!({ "cwd": cwd, "mcpServers": [], "sessionId": session_id }),
                SESSION_RESUME_TIMEOUT,
                killed,
                None,
                &mut |_| {},
            )
            .await?
        }
        None => {
            acp.request(
                "session/new",
                json!({ "cwd": cwd, "mcpServers": [] }),
                SESSION_NEW_TIMEOUT,
                killed,
                None,
                &mut |_| {},
            )
            .await?
        }
    };
    let session_id = extract_session_id(&session_result)
        .or_else(|| req.session_id.clone())
        .ok_or_else(|| "Qoder session handshake returned no sessionId".to_string())?;
    core.dispatch_event(state, EngineEvent::SessionId(session_id.clone()));

    let requested_model = req
        .model
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    validate_session_settings(
        &session_result,
        requested_model,
        normalized_effort(req.effort.as_deref()),
    )?;
    // Only switch when the startup flag did not take (folder trust or a
    // settings policy downgraded to default, or a CLI that ignores it); the
    // CLI's own error then surfaces instead of a silent non-bypass turn.
    if !bypass_mode_active(&session_result) {
        acp.request(
            "session/set_mode",
            json!({ "sessionId": session_id, "modeId": "bypassPermissions" }),
            SESSION_SETTINGS_TIMEOUT,
            killed,
            None,
            &mut |_| {},
        )
        .await?;
    }

    let prompt_blocks = assemble_prompt_blocks(&req.prompt, &req.images, &req.workspace)?;
    let result = acp
        .request(
            "session/prompt",
            json!({ "sessionId": session_id, "prompt": prompt_blocks }),
            PROMPT_TIMEOUT,
            killed,
            Some(&session_id),
            &mut |params| handle_session_update(core, state, view, params),
        )
        .await?;
    if let Some(usage) = result.get("usage").filter(|usage| !usage.is_null()) {
        view.last_usage = Some(attach_context_window(usage.clone()));
        core.dispatch_event(
            state,
            EngineEvent::Usage(attach_context_window(usage.clone())),
        );
    }
    Ok(())
}
