use super::{content_text, text_of_parts, ts_string, type_str, LineRow, LineRows, Value};

pub(super) fn extract_grok_line(value: &Value) -> LineRows {
    let line_type = type_str(value);
    let ts = ts_string(value, &["timestamp", "created_at", "createdAt"]);
    match line_type {
        "user" => {
            // Envelope stripping (`<user_info>` / `<user_query>`) lives in
            // `normalize_extracted_row` so it is shared across engines.
            if value.get("synthetic_reason").is_some() {
                return Vec::new();
            }
            let text = content_text(value.get("content"));
            if text.trim().is_empty() {
                Vec::new()
            } else {
                vec![LineRow::new("user", text, ts)]
            }
        }
        "reasoning" => {
            let text = match value.get("summary") {
                Some(Value::Array(parts)) => text_of_parts(parts, false, "\n"),
                Some(Value::String(s)) => s.clone(),
                _ => String::new(),
            };
            if text.trim().is_empty() {
                Vec::new()
            } else {
                vec![LineRow::new("thinking", text, ts)]
            }
        }
        "assistant" => {
            let mut out = Vec::new();
            let text = content_text(value.get("content"));
            if !text.trim().is_empty() {
                let usage = value.get("usage").cloned();
                out.push(LineRow {
                    usage,
                    ..LineRow::new("assistant", text, ts.clone())
                });
            }
            if let Some(calls) = value.get("tool_calls").and_then(Value::as_array) {
                for call in calls {
                    let function = call.get("function");
                    let name = function
                        .and_then(|f| f.get("name"))
                        .or_else(|| call.get("name"))
                        .and_then(Value::as_str)
                        .unwrap_or("tool")
                        .to_string();
                    let args = function
                        .and_then(|f| f.get("arguments"))
                        .or_else(|| call.get("arguments"))
                        .or_else(|| call.get("input"));
                    out.push(LineRow::tool(name, args, call["id"].as_str(), ts.clone()));
                }
            }
            out
        }
        "tool" => super::identified_tool_result(value, ts),
        _ => Vec::new(),
    }
}

/// Grok mirrors attachments as numbered entries before the user_query.
/// The typed image parts, when present, describe the same attachments.
pub(super) fn prompt_image_count(text: &str) -> usize {
    let Some((list, rest)) = text
        .trim_start()
        .strip_prefix("<image_files>")
        .and_then(|body| body.split_once("</image_files>"))
    else {
        return 0;
    };
    if !rest.trim().is_empty() && !rest.trim_start().starts_with("<user_query>") {
        return 0;
    }
    list.lines()
        .filter(|line| {
            line.trim()
                .split_once(". ")
                .is_some_and(|(n, name)| n.parse::<usize>().is_ok() && !name.trim().is_empty())
        })
        .count()
}
