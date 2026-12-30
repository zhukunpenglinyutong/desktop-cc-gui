use super::{type_str, wrapped_tag_only, LineRow, Turn, NOTIFICATION};
use crate::history::tagged_body;
use serde_json::{json, Value};
use std::cell::Cell;

pub(super) fn imported_row(
    payload: &Value,
    ts: Option<&str>,
    turn: &Cell<Turn>,
) -> Option<LineRow> {
    let previous = turn.replace(Turn::Imported);
    if type_str(payload) != "message" {
        return None;
    }
    // Mixed text/images and quoted or incomplete envelopes stay verbatim.
    let [part] = payload["content"].as_array()?.as_slice() else {
        return None;
    };
    let text = part["text"].as_str()?.trim();
    match (payload["role"].as_str()?, type_str(part)) {
        ("user", "input_text") => {
            let result = notification(text)?;
            Some(LineRow {
                result: Some(result),
                ..LineRow::new("tool", NOTIFICATION.into(), ts.map(str::to_owned))
            })
        }
        ("assistant", "output_text") => {
            let (header, rest) = text.split_once('\n')?;
            let header = header.trim_end();
            if let Some(name) = header.strip_prefix("[external_agent_tool_call: ") {
                let name = name.strip_suffix(']')?.trim();
                if name.is_empty() || name.contains(['[', ']']) {
                    return None;
                }
                let body = body_before(rest, "[/external_agent_tool_call]")?;
                // Imports have no call IDs. Only an adjacent, unambiguous pair
                // can use fold_rows' latest-unresolved fallback.
                turn.set(if previous == Turn::Imported {
                    Turn::PendingCall
                } else {
                    Turn::Ambiguous
                });
                let args = tool_args(body);
                return Some(LineRow {
                    path: args.as_ref().and_then(crate::engine::tool_path_arg),
                    args,
                    ..LineRow::new("tool", name.into(), ts.map(str::to_owned))
                });
            }
            let failed = match header {
                "[external_agent_tool_result]" => false,
                "[external_agent_tool_result: error]" => true,
                _ => return None,
            };
            let body = body_before(rest, "[/external_agent_tool_result]")?;
            let result = if failed {
                json!({"is_error": true, "stderr": body})
            } else {
                Value::String(body.into())
            };
            let row = if previous == Turn::PendingCall {
                LineRow::new("__tool_result__", String::new(), None)
            } else {
                // Keep orphaned output inspectable without assigning it to
                // an earlier call (possibly in another turn).
                LineRow::new("tool", "tool_result".into(), ts.map(str::to_owned))
            };
            Some(LineRow {
                result: Some(result),
                ..row
            })
        }
        _ => None,
    }
}

/// Remove only the framing newline. Indentation and trailing blank lines
/// inside command output belong to the tool.
fn body_before<'a>(rest: &'a str, close: &str) -> Option<&'a str> {
    let body = rest.strip_suffix(close)?;
    if body.is_empty() {
        return Some("");
    }
    if body.contains(close) {
        return None;
    }
    body.strip_suffix("\r\n")
        .or_else(|| body.strip_suffix('\n'))
}

fn tool_args(body: &str) -> Option<Value> {
    if let Some(command) = body.strip_prefix("command: ") {
        return Some(json!({"command": command}));
    }
    if let Some((description, command)) = body
        .strip_prefix("description: ")
        .and_then(|s| s.split_once("\ncommand: "))
    {
        return Some(
            json!({"description": description.trim_end_matches('\r'), "command": command}),
        );
    }
    if let Some(path) = body
        .strip_prefix("file_path: ")
        .filter(|s| !s.contains('\n'))
    {
        return Some(json!({"file_path": path}));
    }
    // Other tools may have free-form multiline fields. Keep them intact.
    (!body.is_empty()).then(|| Value::String(body.into()))
}

fn notification(text: &str) -> Option<Value> {
    if !text.starts_with("<task-notification>") || !wrapped_tag_only(text, "task-notification") {
        return None;
    }
    let field = |name| tagged_body(text, name).filter(|s| !s.is_empty());
    let mut result = json!({
        "task_id": field("task-id")?,
        "status": field("status")?,
        "summary": field("summary")?,
    });
    for key in ["tool-use-id", "output-file", "result"] {
        if let Some(value) = field(key) {
            result[key.replace('-', "_")] = Value::String(value.into());
        }
    }
    Some(result)
}
