use super::{content_text, embedded_image_paths, type_str, LineRow, LineRows, Value};

pub(super) fn extract_kimi_line(value: &Value) -> LineRows {
    let line_type = type_str(value);
    let ts = value
        .get("time")
        .and_then(Value::as_i64)
        .map(|ms| ms.to_string());
    match line_type {
        "turn.prompt" => {
            let text = content_text(value.get("input"));
            // Strip our image-injection marker block.
            let (display, images) = match text.find(crate::engine::images::KIMI_IMAGE_MARKER) {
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
        "context.append_loop_event" => {
            let Some(event) = value.get("event") else {
                return Vec::new();
            };
            if event.get("type").and_then(Value::as_str) != Some("content.part") {
                return Vec::new();
            }
            let Some(part) = event.get("part") else {
                return Vec::new();
            };
            match part.get("type").and_then(Value::as_str) {
                Some("text") => {
                    let text = part
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if text.trim().is_empty() {
                        Vec::new()
                    } else {
                        vec![LineRow::new("assistant", text, ts)]
                    }
                }
                Some("tool_call") => {
                    let name = part
                        .get("name")
                        .or_else(|| part.get("tool_name"))
                        .and_then(Value::as_str)
                        .unwrap_or("tool")
                        .to_string();
                    let args = part
                        .get("arguments")
                        .or_else(|| part.get("input"))
                        .or_else(|| part.get("args"));
                    vec![LineRow {
                        path: args.and_then(crate::engine::tool_path_arg),
                        args: args.and_then(crate::engine::parse_tool_args_value),
                        todos: args.and_then(crate::engine::parse_todo_args),
                        ..LineRow::new("tool", name, ts)
                    }]
                }
                _ => Vec::new(),
            }
        }
        _ => Vec::new(),
    }
}
