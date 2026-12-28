use super::TurnView;
use crate::engine::{EngineEvent, TurnCore, TurnState};
use serde_json::{json, Value};

/// 提取并规范化上下文窗口字段
pub(super) fn attach_context_window(mut usage: Value) -> Value {
    if usage.get("model_context_window").is_some() {
        return usage;
    }

    let window = usage
        .get("context_window")
        .or_else(|| usage.get("contextWindow"))
        .or_else(|| usage.get("model_context_window"))
        .and_then(|v| match v {
            Value::Number(n) => n.as_i64(),
            Value::String(s) => s.parse().ok(),
            _ => None,
        })
        .filter(|&w| w > 0);

    if let Some(w) = window {
        if let Some(obj) = usage.as_object_mut() {
            obj.insert("model_context_window".to_string(), Value::Number(w.into()));
        }
    }

    usage
}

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
    ToolCompleted {
        tool_id: String,
        tool_name: Option<String>,
        output: Option<Value>,
        error: Option<String>,
        failed: bool,
    },
    Ignore,
}

pub(crate) fn extract_content_text(content: Option<&Value>) -> String {
    let Some(content) = content else {
        return String::new();
    };
    if let Some(text) = content.as_str() {
        return text.to_string();
    }
    if let Some(text) = content.get("text").and_then(Value::as_str) {
        return text.to_string();
    }
    if let Some(thinking) = content.get("thinking").and_then(Value::as_str) {
        return thinking.to_string();
    }
    if let Some(parts) = content.as_array() {
        return parts
            .iter()
            .filter_map(|part| {
                part.as_str()
                    .map(str::to_string)
                    .or_else(|| part.get("text").and_then(Value::as_str).map(str::to_string))
                    .or_else(|| {
                        part.get("thinking")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .or_else(|| {
                        let nested = extract_content_text(part.get("content"));
                        if nested.is_empty() {
                            None
                        } else {
                            Some(nested)
                        }
                    })
            })
            .collect::<Vec<_>>()
            .join("");
    }
    String::new()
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
        "agent_message_chunk" => {
            let text = extract_content_text(update.get("content"));
            if text.is_empty() {
                QoderSessionUpdate::Ignore
            } else {
                QoderSessionUpdate::AgentMessageChunk { text }
            }
        }
        "agent_thought_chunk" => {
            let text = extract_content_text(update.get("content"));
            if text.is_empty() {
                QoderSessionUpdate::Ignore
            } else {
                QoderSessionUpdate::AgentThoughtChunk { text }
            }
        }
        "tool_call" => {
            let status = update
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("pending");
            let Some(tool_id) = extract_tool_call_id(update) else {
                return QoderSessionUpdate::Ignore;
            };
            let tool_name = extract_tool_name(update).unwrap_or_else(|| "tool".to_string());
            let input = update
                .get("rawInput")
                .cloned()
                .or_else(|| update.get("input").cloned());
            // Replay compresses a tool into one status=completed tool_call
            // snapshot; accepting only pending would drop the block whole.
            if status == "completed" || status == "failed" {
                let failed = status == "failed";
                let output = update
                    .get("rawOutput")
                    .cloned()
                    .or_else(|| update.get("output").cloned())
                    .or_else(|| update.get("content").cloned());
                let error = failed
                    .then(|| extract_tool_content_text(update).trim().to_string())
                    .filter(|value| !value.is_empty());
                return QoderSessionUpdate::ToolCompleted {
                    tool_id,
                    tool_name: Some(tool_name),
                    output,
                    error,
                    failed,
                };
            }
            if status != "pending" && status != "in_progress" {
                return QoderSessionUpdate::Ignore;
            }
            QoderSessionUpdate::ToolStarted {
                tool_id,
                tool_name,
                input,
            }
        }
        "tool_call_update" => {
            let status = update.get("status").and_then(Value::as_str).unwrap_or("");
            if status != "completed" && status != "failed" {
                return QoderSessionUpdate::Ignore;
            }
            let Some(tool_id) = extract_tool_call_id(update) else {
                return QoderSessionUpdate::Ignore;
            };
            let failed = status == "failed";
            let output = update
                .get("rawOutput")
                .cloned()
                .or_else(|| update.get("output").cloned())
                .or_else(|| update.get("content").cloned());
            let error = failed
                .then(|| extract_tool_content_text(update).trim().to_string())
                .filter(|value| !value.is_empty());
            QoderSessionUpdate::ToolCompleted {
                tool_id,
                tool_name: extract_tool_name(update),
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
        QoderSessionUpdate::AgentMessageChunk { text } => {
            if is_error_prefixed_text(&text) {
                view.pending_error_chunks.push(text);
                return;
            }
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
            view.tool_names.insert(tool_id.clone(), tool_name.clone());
            core.dispatch_event(
                state,
                crate::engine::tool_call_message_with_id(tool_name, input.as_ref(), Some(&tool_id)),
            );
        }
        QoderSessionUpdate::ToolCompleted {
            tool_id,
            tool_name,
            output,
            error,
            failed,
        } => {
            let name = view
                .tool_names
                .remove(&tool_id)
                .or(tool_name)
                .unwrap_or_else(|| "tool".to_string());
            let result = tool_completed_result(output, error, failed);
            core.dispatch_event(
                state,
                crate::engine::tool_result_patch_with_id(name, Some(&result), Some(&tool_id)),
            );
        }
        QoderSessionUpdate::Ignore => {}
    }
}
