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

use std::sync::atomic::AtomicBool;

use serde_json::{json, Map, Value};

use super::agy::AgyEngine;
use super::minimax_acp;
use super::qoder_session::{
    answer_agent_request, initialize_params, project_session_update, prompt_blocks, AcpLine,
    AcpProcess, AcpTurnView, LineRouter, PROMPT_TIMEOUT, RPC_HANDSHAKE_TIMEOUT,
    SESSION_NEW_TIMEOUT, SESSION_RESUME_TIMEOUT,
};
use super::{Engine, EngineEvent, SendRequest, TurnCore, TurnState};

#[derive(Default)]
struct AgyTurnView {
    acp_view: AcpTurnView,
    context_window: Option<i64>,
    context_usage: Option<Value>,
    meta_turn_usage: Option<Value>,
    usage_dirty: bool,
}

/// Grant only existing directories so a stale workspace grant cannot fail
/// `session/new`.
async fn existing_additional_dirs(dirs: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for dir in dirs {
        let trimmed = dir.trim();
        if trimmed.is_empty() {
            continue;
        }
        match tokio::fs::metadata(trimmed).await {
            Ok(metadata) if metadata.is_dir() => out.push(trimmed.to_string()),
            _ => eprintln!("[agy] skipping a granted root that is not a directory"),
        }
    }
    out
}

pub(super) async fn handshake_and_prompt(
    acp: &mut AcpProcess,
    core: &TurnCore,
    state: &mut TurnState,
    req: &SendRequest,
    killed: &AtomicBool,
) -> Result<Option<Value>, String> {
    let mut view = AgyTurnView::default();

    // Initialize before opening or resuming a session.
    acp.routed(
        "initialize",
        initialize_params(),
        RPC_HANDSHAKE_TIMEOUT,
        killed,
        None,
        &mut |_| None,
    )
    .await?;

    let (session_id, mut config) = attach_session(acp, req, killed, &mut view).await?;
    core.dispatch_event(state, EngineEvent::SessionId(session_id.clone()));
    flush_pending_usage(core, state, &mut view);

    configure_session(acp, core, state, req, &session_id, &mut config, killed, &mut view).await?;
    flush_pending_usage(core, state, &mut view);

    let blocks = prompt_blocks(&req.prompt, &req.images, &req.workspace)?;
    let workspace = req.workspace.clone();
    let result = {
        let mut router = |line: &AcpLine| match line {
            AcpLine::Notification { method, params } if method == "session/update" => {
                if let Some(usage) = record_usage_update(&mut view, params) {
                    view.usage_dirty = false;
                    core.dispatch_event(state, EngineEvent::Usage(usage));
                    return None;
                }
                project_session_update(core, state, &mut view.acp_view, params);
                None
            }
            AcpLine::AgentRequest { id, method, params } => match method.as_str() {
                "session/request_permission" => {
                    minimax_acp::park_permission(core, state, id, params)
                }
                _ => Some(answer_agent_request(&workspace, id, method, params)),
            },
            _ => None,
        };
        acp.routed(
            "session/prompt",
            json!({ "sessionId": session_id, "prompt": blocks }),
            PROMPT_TIMEOUT,
            killed,
            Some(&session_id),
            &mut router,
        )
        .await?
    };

    let final_usage = finalize_usage(&view, &result);
    if let Some(usage) = final_usage.clone() {
        core.dispatch_event(state, EngineEvent::Usage(usage));
    }
    Ok(final_usage)
}

async fn attach_session(
    acp: &mut AcpProcess,
    req: &SendRequest,
    killed: &AtomicBool,
    view: &mut AgyTurnView,
) -> Result<(String, Value), String> {
    let cwd = req.workspace.to_string_lossy().into_owned();
    let mut handshake_router = |line: &AcpLine| {
        // Capture early `usage_update` frames without projecting replayed
        // history chunks from `session/load` into the current turn.
        if let AcpLine::Notification { method, params } = line {
            if method == "session/update" {
                let _ = record_usage_update(view, params);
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
        let result = acp
            .routed(
                "session/load",
                json!({
                    "sessionId": id,
                    "cwd": cwd,
                    "mcpServers": [],
                }),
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
    let dirs = existing_additional_dirs(&req.additional_dirs).await;
    if !dirs.is_empty() {
        params["additionalDirectories"] = json!(dirs);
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
        let mapped = map_thought_level(&requested_thought, config);
        let current = current_config_value(config, "thought_level");
        if current.as_deref() != Some(mapped.as_str()) {
            let reply =
                set_config_option(acp, session_id, "thought_level", &mapped, killed, view).await?;
            merge_config_reply(config, reply);
        }
        core.dispatch_event(state, EngineEvent::Effort(mapped));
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
                let _ = record_usage_update(view, params);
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
                let _ = record_usage_update(view, params);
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

fn flush_pending_usage(core: &TurnCore, state: &mut TurnState, view: &mut AgyTurnView) {
    if !view.usage_dirty {
        return;
    }
    view.usage_dirty = false;
    if let Some(usage) = view.context_usage.clone() {
        core.dispatch_event(state, EngineEvent::Usage(usage));
    }
}

fn merge_config_reply(config: &mut Value, reply: Value) {
    if let Some(options) = reply.get("configOptions").filter(|v| v.is_array()).cloned() {
        if let Some(obj) = config.as_object_mut() {
            obj.insert("configOptions".to_string(), options);
            return;
        }
    }
    if reply.is_object() {
        *config = reply;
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
/// Returns the occupancy usage payload to emit when valid fields are present.
fn record_usage_update(view: &mut AgyTurnView, params: &Value) -> Option<Value> {
    let update = params.get("update").unwrap_or(params);
    if update.get("sessionUpdate").and_then(Value::as_str) != Some("usage_update") {
        return None;
    }

    if let Some(turn_usage) = update
        .pointer("/_meta/antigravity/turnUsage")
        .filter(|v| v.is_object())
    {
        view.meta_turn_usage = Some(turn_usage.clone());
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
    view.usage_dirty = true;
    Some(payload)
}

/// Extract per-turn billed usage from `session/prompt`'s `result.usage` (or
/// fallback `_meta.antigravity.turnUsage` on the last `usage_update`).
fn parse_turn_usage(raw: &Value, context_window: Option<i64>) -> Option<Value> {
    let usage = raw.as_object()?;
    let input = usage.get("inputTokens").and_then(Value::as_u64);
    let output = usage.get("outputTokens").and_then(Value::as_u64);
    let cached_read = usage.get("cachedReadTokens").and_then(Value::as_u64);
    let cached_write = usage.get("cachedWriteTokens").and_then(Value::as_u64);
    let total = usage
        .get("totalTokens")
        .and_then(Value::as_u64)
        .or_else(|| {
            let sum = input.unwrap_or(0)
                + output.unwrap_or(0)
                + cached_read.unwrap_or(0)
                + cached_write.unwrap_or(0);
            (sum > 0).then_some(sum)
        })?;
    if total == 0 {
        return None;
    }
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
/// - Top-level carries the turn's full breakdown (input/output/cache) for the
///   message readout and usage ledger, plus `model_context_window`.
/// - `context_usage` carries the latest `usage_update` occupancy so multi-step
///   tool turns do not inflate the context gauge with summed billing tokens.
/// - When no billed usage is present (or zero), fall back to `context_usage`.
fn finalize_usage(view: &AgyTurnView, prompt_result: &Value) -> Option<Value> {
    let occupancy = view.context_usage.clone().map(|mut occ| {
        if let (Some(window), Some(obj)) = (view.context_window, occ.as_object_mut()) {
            obj.entry("model_context_window".to_string())
                .or_insert_with(|| json!(window));
        }
        occ
    });

    let billed_source = prompt_result
        .get("usage")
        .filter(|v| v.is_object())
        .or(view.meta_turn_usage.as_ref());

    match billed_source.and_then(|src| parse_turn_usage(src, view.context_window)) {
        Some(mut billed) => {
            if let (Some(occ), Some(obj)) = (occupancy, billed.as_object_mut()) {
                obj.insert("context_usage".to_string(), occ);
            }
            Some(billed)
        }
        None => occupancy,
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
        let emitted = record_usage_update(&mut view, &params).expect("initial usage_update");
        assert_eq!(emitted["input_tokens"], 0);
        assert_eq!(emitted["total_tokens"], 0);
        assert_eq!(emitted["model_context_window"], 1_048_576);
        assert_eq!(view.context_window, Some(1_048_576));
        assert!(view.usage_dirty);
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
        let emitted = record_usage_update(&mut view, &params).expect("used still kept");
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
    fn finalize_usage_falls_back_to_meta_turn_usage_and_occupancy() {
        let mut view = AgyTurnView::default();
        let _ = record_usage_update(
            &mut view,
            &json!({
                "update": {
                    "sessionUpdate": "usage_update",
                    "used": 0,
                    "size": 1_048_576
                }
            }),
        );
        let merged = finalize_usage(&view, &json!({"stopReason": "end_turn"}))
            .expect("zero-used occupancy preserved");
        assert_eq!(merged["input_tokens"], 0);
        assert_eq!(merged["model_context_window"], 1_048_576);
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

        let final_usage = handshake_and_prompt(&mut spawned.acp, &core, &mut state, &req, &killed)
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
        assert!(events
            .iter()
            .any(|e| e["kind"] == "usage" && e["data"]["input_tokens"] == 0 && e["data"]["model_context_window"] == 1_048_576));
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
    async fn session_load_ignores_replayed_chunks_but_keeps_window() {
        use crate::engine::acp_turn::tests::test_core;
        use crate::engine::qoder_session::{spawn_piped_acp, teardown};
        use tokio::process::Command;

        let dir = std::env::temp_dir().join(format!("ccgui-agy-acp-load-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = r#"while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}\n'
      ;;
    *'"method":"session/load"'*)
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sid-old","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"OLD_HISTORY"}}}}\n'
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sid-old","update":{"sessionUpdate":"usage_update","used":5000,"size":1048576}}}\n'
      printf '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"sid-old","modes":{"currentModeId":"accept-edits"},"configOptions":[]}}\n'
      ;;
    *'"method":"session/prompt"'*)
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sid-old","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"NEW_REPLY"}}}}\n'
      printf '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}\n'
      ;;
  esac
done"#;
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        let mut spawned = spawn_piped_acp(&mut command, "agy", &dir).unwrap();
        let (core, _registry, emitter) = test_core("agy");
        let mut state = TurnState::new(Some("sid-old".into()));
        let killed = AtomicBool::new(false);
        let req = SendRequest {
            session_id: Some("sid-old".into()),
            workspace: dir.clone(),
            prompt: "continue".into(),
            permission: Some("auto".into()),
            ..Default::default()
        };

        let final_usage = handshake_and_prompt(&mut spawned.acp, &core, &mut state, &req, &killed)
            .await
            .expect("load + prompt should succeed")
            .expect("window from load preserved");
        core.sink.flush();
        teardown(&mut spawned.child).await;

        assert_eq!(final_usage["input_tokens"], 5000);
        assert_eq!(final_usage["model_context_window"], 1_048_576);

        let deltas: Vec<String> = emitter
            .0
            .lock()
            .unwrap()
            .iter()
            .flat_map(|raw| serde_json::from_str::<Vec<Value>>(raw).unwrap())
            .filter(|e| e["kind"] == "delta")
            .filter_map(|e| e["data"].as_str().map(str::to_owned))
            .collect();
        assert_eq!(deltas, vec!["NEW_REPLY"]);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
