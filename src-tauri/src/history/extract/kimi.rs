use super::{content_text, images::marked_prompt, type_str, LineRow, LineRows, Value};

pub(super) fn extract_kimi_line(value: &Value) -> LineRows {
    let line_type = type_str(value);
    let ts = value
        .get("time")
        .and_then(Value::as_i64)
        .map(|ms| ms.to_string());
    match line_type {
        "turn.prompt" => marked_prompt(
            content_text(value.get("input")),
            crate::engine::images::KIMI_IMAGE_MARKER,
            ts,
        ),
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
                Some("think") => part["think"].as_str()
                    .filter(|text| !text.trim().is_empty())
                    .map(|text| LineRow::new("thinking", text.to_owned(), ts))
                    .into_iter().collect(),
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
                    vec![LineRow::tool(name, args, part["id"].as_str(), ts)]
                }
                Some("tool_result") => super::identified_tool_result(part, ts),
                _ => Vec::new(),
            }
        }
        _ => Vec::new(),
    }
}
