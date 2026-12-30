use super::TurnView;
use crate::engine::{EngineEvent, TurnCore, TurnState};
use serde_json::{json, Value};
use std::collections::HashMap;

// ==================== session/update mapping ====================

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum QoderSessionUpdate {
    AgentMessageChunk {
        text: String,
    },
    AgentThoughtChunk {
        text: String,
    },
    ToolStarted {
        tool_id: String,
        tool_name: String,
        input: Option<Value>,
    },
    ToolInput {
        tool_id: String,
        input: Value,
    },
    ToolCompleted {
        tool_id: String,
        tool_name: Option<String>,
        snapshot: bool,
        input: Option<Value>,
        output: Option<Value>,
        error: Option<String>,
        failed: bool,
    },
    Ignore,
}

pub(crate) fn extract_content_text(content: Option<&Value>) -> String {
    fn text(value: &Value) -> Option<&str> {
        value
            .as_str()
            .or_else(|| value["text"].as_str())
            .or_else(|| value["thinking"].as_str())
    }

    // Only array elements may wrap another content block. Write borrowed
    // fragments directly into the result instead of allocating one per part.
    fn append(content: &Value, out: &mut String) {
        if let Some(s) = text(content) {
            out.push_str(s);
        } else if let Some(parts) = content.as_array() {
            for part in parts {
                if let Some(s) = text(part) {
                    out.push_str(s);
                } else if let Some(nested) = part.get("content") {
                    append(nested, out);
                }
            }
        }
    }

    let mut out = String::new();
    if let Some(value) = content {
        append(value, &mut out);
    }
    out
}

fn extract_tool_call_id(update: &Value) -> Option<String> {
    update
        .get("toolCallId")
        .or_else(|| update.get("toolCallID"))
        .or_else(|| update.get("tool_call_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

pub(super) fn extract_tool_name(update: &Value) -> Option<String> {
    // Prefer a vendor-provided concrete tool id over `title`: OMP's ACP
    // `tool_call` carries `name` (e.g. "bash") and a human `title` (often the
    // command or file it touches). Using the title as the row name leaked the
    // tool's actual content into the collapsed process chip.
    let meta_name = update
        .get("_meta")
        .and_then(Value::as_object)
        .and_then(|meta| {
            meta.values()
                .find_map(|vendor| vendor.get("toolName").and_then(Value::as_str))
        });
    meta_name
        .or_else(|| update.get("name").and_then(Value::as_str))
        .or_else(|| update.get("title").and_then(Value::as_str))
        .or_else(|| update.get("kind").and_then(Value::as_str))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn extract_tool_content_text(update: &Value) -> String {
    let from_blocks = extract_content_text(update.get("content"));
    if !from_blocks.trim().is_empty() {
        return from_blocks;
    }
    let from_raw = extract_content_text(update.get("rawOutput"));
    if !from_raw.trim().is_empty() {
        return from_raw;
    }
    extract_content_text(update.get("output"))
}

/// qodercli prefixes model-level failures it could not map to an RPC error
/// ("[Error] Network attempt failed") into the text stream; the driver
/// holds such chunks back and joins them into the terminal error message
/// instead of rendering them as assistant text.
pub(crate) fn is_error_prefixed_text(text: &str) -> bool {
    text.trim_start().starts_with("[Error]")
}

pub(crate) fn map_session_update(update: &Value) -> QoderSessionUpdate {
    let kind = update
        .get("sessionUpdate")
        .and_then(Value::as_str)
        .unwrap_or("");
    match kind {
        "agent_message_chunk" | "agent_thought_chunk" => {
            let text = extract_content_text(update.get("content"));
            if text.is_empty() {
                QoderSessionUpdate::Ignore
            } else if kind == "agent_message_chunk" {
                QoderSessionUpdate::AgentMessageChunk { text }
            } else {
                QoderSessionUpdate::AgentThoughtChunk { text }
            }
        }
        "tool_call" | "tool_call_update" => {
            let snapshot = kind == "tool_call";
            let status = update["status"].as_str().unwrap_or("pending");
            let Some(tool_id) = extract_tool_call_id(update) else {
                return QoderSessionUpdate::Ignore;
            };
            // Only a full call provides a default name. A receipt without a
            // name must resolve against the original call in dispatch_update.
            let tool_name = extract_tool_name(update);
            let input = update.get("rawInput").or_else(|| update.get("input"));
            if snapshot && matches!(status, "pending" | "in_progress") {
                return QoderSessionUpdate::ToolStarted {
                    tool_id,
                    tool_name: tool_name.unwrap_or_else(|| "tool".to_string()),
                    input: input.cloned(),
                };
            }
            if !snapshot && matches!(status, "pending" | "in_progress") {
                if let Some(input) = input.filter(|v| !v.is_null()) {
                    return QoderSessionUpdate::ToolInput {
                        tool_id,
                        input: input.clone(),
                    };
                }
            }
            // Replay may compress a start and its receipt into one snapshot.
            if !matches!(status, "completed" | "failed") {
                return QoderSessionUpdate::Ignore;
            }
            let failed = status == "failed";
            let output = update
                .get("rawOutput")
                .or_else(|| update.get("output"))
                .or_else(|| update.get("content"))
                .cloned();
            let error = failed
                .then(|| extract_tool_content_text(update).trim().to_string())
                .filter(|value| !value.is_empty());
            QoderSessionUpdate::ToolCompleted {
                tool_id,
                tool_name: tool_name.or_else(|| snapshot.then(|| "tool".to_owned())),
                snapshot,
                input: input.cloned(),
                output,
                error,
                failed,
            }
        }
        // plan / available_commands_update / config_option_update /
        // user_message_chunk: UI noise here.
        _ => QoderSessionUpdate::Ignore,
    }
}

pub(crate) fn session_update_from_notification(params: &Value) -> QoderSessionUpdate {
    let update = params.get("update").unwrap_or(params);
    map_session_update(update)
}

/// `tool_call` / `tool_call_update` 落定的结果值。明确失败时顶层必须带
/// `isError: true`（强制覆盖对象内已有的 `isError: false`，非对象与 `null`
/// 也包裹为对象并保留原始输出），避免前端把失败调用参数里的路径误报成
/// `file-changed`；成功调用原样透传输出。omp / grok / minimax / qoder 共用。
pub(crate) fn tool_completed_result(
    output: Option<Value>,
    error: Option<String>,
    failed: bool,
) -> Value {
    let failed = failed || error.is_some();
    if !failed {
        return output.unwrap_or(Value::Null);
    }
    match output {
        Some(Value::Object(mut fields)) => {
            fields.insert("isError".to_string(), Value::Bool(true));
            if let Some(text) = error {
                // ACP can put the diagnostic in a separate content block.
                if extract_content_text(fields.get("content")).trim() != text {
                    fields.entry("text").or_insert(Value::String(text));
                }
            }
            Value::Object(fields)
        }
        None => match error {
            Some(text) => json!({ "text": text, "isError": true }),
            None => json!({ "isError": true }),
        },
        Some(other) => {
            let mut fields = serde_json::Map::new();
            fields.insert("isError".to_string(), Value::Bool(true));
            if let Some(text) = error {
                let same_as_output = other
                    .as_str()
                    .is_some_and(|raw| raw.trim() == text.as_str());
                if !same_as_output {
                    fields.insert("text".to_string(), Value::String(text));
                }
            }
            fields.insert("output".to_string(), other);
            Value::Object(fields)
        }
    }
}

/// One session/update notification projected to engine events.
pub(super) fn handle_session_update(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    params: &Value,
) {
    match session_update_from_notification(params) {
        QoderSessionUpdate::AgentMessageChunk { text } if is_error_prefixed_text(&text) => {
            view.pending_error_chunks.push(text);
        }
        update => dispatch_update(core, state, &mut view.tool_names, update),
    }
}

/// Grok, Kimi and MiniMax consume the same text, thinking and tool updates.
#[derive(Default)]
pub(crate) struct AcpTurnView {
    pub(crate) last_usage: Option<Value>,
    tool_names: HashMap<String, String>,
}

pub(crate) fn project_session_update(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut AcpTurnView,
    params: &Value,
) {
    dispatch_update(
        core,
        state,
        &mut view.tool_names,
        session_update_from_notification(params),
    );
}

/// Kimi and MiniMax send current occupancy and window as a pair.
pub(crate) fn usage_update(params: &Value) -> Option<Value> {
    let update = &params["update"];
    if update["sessionUpdate"] != "usage_update" {
        return None;
    }
    Some(
        json!({"input_tokens": update["used"].as_u64()?, "model_context_window": update["size"].as_u64()?}),
    )
}

/// Keep tool names by id across updates. Some completions omit the name.
pub(crate) fn dispatch_update(
    core: &TurnCore,
    state: &mut TurnState,
    tool_names: &mut HashMap<String, String>,
    update: QoderSessionUpdate,
) {
    match update {
        QoderSessionUpdate::AgentMessageChunk { text } => {
            core.dispatch_event(state, EngineEvent::Delta(text));
        }
        QoderSessionUpdate::AgentThoughtChunk { text } => {
            core.dispatch_event(state, EngineEvent::Thinking(text));
        }
        QoderSessionUpdate::ToolStarted {
            tool_id,
            tool_name,
            input,
        } => {
            if let Some(event) = crate::engine::events::tool_snapshot(
                tool_names,
                &tool_id,
                &tool_name,
                input.as_ref(),
            ) {
                core.dispatch_event(state, event);
            }
        }
        QoderSessionUpdate::ToolInput { tool_id, input } => {
            if let Some(name) = tool_names.get(&tool_id) {
                core.dispatch_event(
                    state,
                    crate::engine::tool_call_patch_with_id(name, Some(&input), Some(&tool_id)),
                );
            }
        }
        QoderSessionUpdate::ToolCompleted {
            tool_id,
            tool_name,
            snapshot,
            input,
            output,
            error,
            failed,
        } => {
            // A full terminal snapshot may be the only event for this call.
            // A bare update cannot open a row or patch a previous turn's id.
            if !snapshot && !tool_names.contains_key(&tool_id) {
                return;
            }
            if let Some(event) = crate::engine::events::tool_snapshot(
                tool_names,
                &tool_id,
                tool_name.as_deref().unwrap_or("tool"),
                input.as_ref(),
            ) {
                core.dispatch_event(state, event);
            }
            let name = &tool_names[&tool_id];
            let result = tool_completed_result(output, error, failed);
            core.dispatch_event(
                state,
                crate::engine::tool_result_patch_with_id(name, Some(&result), Some(&tool_id)),
            );
        }
        QoderSessionUpdate::Ignore => {}
    }
}
