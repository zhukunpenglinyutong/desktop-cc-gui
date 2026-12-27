use super::{embedded_image_paths, flush_text, type_str, LineRow, LineRows, Value};

/// MiniMax Code transcript lines: `{message_id, turn_id, message:{role,
/// content:[parts], timestamp(ms), usage?, model?, toolCallId?, toolName?}}`
/// (shape verified against a live install's
/// `~/.minimax/v2/sessions/<…>/messages.jsonl`). Content parts spell
/// `text` / `thinking` / `toolCall`; a `toolResult` message resolves the
/// matching call by its `toolCallId`.
pub(super) fn extract_minimax_line(value: &Value) -> LineRows {
    let Some(message) = value.get("message") else {
        return Vec::new();
    };
    let role = message.get("role").and_then(Value::as_str).unwrap_or("");
    let ts = message
        .get("timestamp")
        .and_then(Value::as_i64)
        .map(|ms| ms.to_string());
    match role {
        "user" => {
            let text = minimax_text_of_content(message.get("content"));
            // Strip the ACP image-injection marker block (same `<image
            // path>` tag format as kimi, so one tag parser serves both).
            let (display, images) = match text.find(crate::engine::images::MINIMAX_IMAGE_MARKER) {
                Some(idx) => (
                    text[..idx].trim_end().to_string(),
                    embedded_image_paths(&text[idx..]),
                ),
                None => (text, Vec::new()),
            };
            if display.trim().is_empty() && images.is_empty() {
                Vec::new()
            } else {
                vec![LineRow {
                    images,
                    ..LineRow::new("user", display, ts)
                }]
            }
        }

        "assistant" => assistant_rows(message, ts),
        "toolResult" => {
            let text = minimax_text_of_content(message.get("content"));
            let mut result = serde_json::Map::new();
            result.insert("text".to_string(), serde_json::Value::String(text));
            if message.get("isError").and_then(Value::as_bool) == Some(true) {
                result.insert("isError".to_string(), serde_json::Value::Bool(true));
            }
            vec![LineRow {
                tool_call_id: message
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                result: Some(serde_json::Value::Object(result)),
                ..LineRow::new("__tool_result__", String::new(), ts)
            }]
        }
        _ => Vec::new(),
    }
}

fn assistant_rows(message: &Value, ts: Option<String>) -> LineRows {
    let mut out = Vec::new();
    let mut text = String::new();
    for part in message
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        match part.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(t) = part.get("text").and_then(Value::as_str) {
                    text.push_str(t);
                }
            }
            Some("thinking") => {
                flush_text(&mut out, &mut text, &ts, "assistant");
                if let Some(t) = part.get("thinking").and_then(Value::as_str) {
                    out.push(LineRow::new("thinking", t.to_string(), ts.clone()));
                }
            }
            Some("toolCall") => {
                flush_text(&mut out, &mut text, &ts, "assistant");
                let name = part.get("name").and_then(Value::as_str).unwrap_or("tool");
                let arguments = part.get("arguments");
                out.push(LineRow {
                    path: arguments.and_then(crate::engine::tool_path_arg),
                    args: arguments.and_then(crate::engine::parse_tool_args_value),
                    tool_call_id: part.get("id").and_then(Value::as_str).map(str::to_string),
                    todos: arguments.and_then(crate::engine::parse_todo_args),
                    ..LineRow::new("tool", name.to_string(), ts.clone())
                });
            }
            _ => {}
        }
    }
    flush_text(&mut out, &mut text, &ts, "assistant");
    if let Some(row) = out.iter_mut().rev().find(|row| row.role == "assistant") {
        row.model = message
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_string);
    }
    if let Some(usage) = minimax_usage(message.get("usage")) {
        out.push(LineRow {
            usage: Some(usage),
            ..LineRow::new("__usage__", String::new(), ts)
        });
    }
    out
}

/// Join the `text` payloads of a minimax content block list.
fn minimax_text_of_content(content: Option<&Value>) -> String {
    content
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .filter(|part| type_str(part) == "text")
                .filter_map(|part| part.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default()
}

/// minimax usage `{input, output, totalTokens, cacheRead…}` → the snake_case
/// keys the history ledger stores.
fn minimax_usage(usage: Option<&Value>) -> Option<Value> {
    let usage = usage?.as_object()?;
    let get = |key: &str| usage.get(key).and_then(Value::as_u64);
    let input = get("input")?;
    let output = get("output")?;
    let total = usage.get("totalTokens").and_then(Value::as_u64)?;
    Some(serde_json::json!({
        "input_tokens": input,
        "output_tokens": output,
        "total_tokens": total,
        "cache_read": get("cacheRead"),
    }))
}
