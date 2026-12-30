use super::{
    content_text, image_field, ts_string, type_str, ImageMode, LineRow, LineRows, RowImages, Value,
};

/// CodeBuddy transcripts are NOT Claude-shaped. Conversation lines are
/// `{"type":"message","role":"user|assistant","content":[{"type":"input_text"|
/// "output_text","text":...}],"sessionId":...,"cwd":...,"timestamp":<ms>}`
/// (user parts are `input_text`, assistant parts `output_text`); tool
/// activity arrives as `function_call` / `function_call_output` items (both
/// top-level and, defensively, inside message content); `file-history-snapshot`
/// and `ai-title` lines are CLI bookkeeping. Verified against real CLI
/// v2.175.0 transcripts.
pub(super) fn extract_codebuddy_line(value: &Value, images: ImageMode) -> LineRows {
    let ts = codebuddy_ts(value);
    match type_str(value) {
        "message" => codebuddy_message_rows(value, images, ts),
        "function_call" => vec![codebuddy_tool_row(value, ts)],
        "function_call_output" => codebuddy_tool_result_row(value, ts).into_iter().collect(),
        _ => Vec::new(),
    }
}

/// CodeBuddy stamps milliseconds-since-epoch (numeric); accept the stringly
/// forms too so a schema tweak degrades instead of zeroing timestamps.
fn codebuddy_ts(value: &Value) -> Option<String> {
    for key in ["timestamp", "ts"] {
        if let Some(n) = value.get(key).and_then(Value::as_i64) {
            return Some(n.to_string());
        }
    }
    ts_string(value, &["timestamp", "ts"])
}

fn codebuddy_call_id(value: &Value) -> Option<String> {
    value
        .get("call_id")
        .or_else(|| value.get("callId"))
        .or_else(|| value.get("id"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn codebuddy_tool_row(value: &Value, ts: Option<String>) -> LineRow {
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("tool")
        .to_string();
    let args = value
        .get("arguments")
        .or_else(|| value.get("input"))
        .and_then(crate::engine::parse_tool_args_value);
    LineRow {
        path: args.as_ref().and_then(crate::engine::tool_path_arg),
        todos: args.as_ref().and_then(crate::engine::parse_todo_args),
        args,
        tool_call_id: codebuddy_call_id(value),
        ..LineRow::new("tool", name, ts)
    }
}

fn codebuddy_tool_result_row(value: &Value, ts: Option<String>) -> Option<LineRow> {
    let result = value.get("output").or_else(|| value.get("result")).cloned();
    result.map(|result| LineRow {
        tool_call_id: codebuddy_call_id(value),
        result: Some(result),
        ..LineRow::new("__tool_result__", String::new(), ts)
    })
}

fn codebuddy_message_rows(value: &Value, images: ImageMode, ts: Option<String>) -> LineRows {
    let role = match value.get("role").and_then(Value::as_str) {
        Some(role @ ("user" | "assistant")) => role,
        _ => return Vec::new(),
    };
    let usage = value.get("usage").cloned();
    let model = value
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string);
    let Some(blocks) = value.get("content").and_then(Value::as_array) else {
        let text = content_text(value.get("content"));
        return if text.trim().is_empty() {
            Vec::new()
        } else {
            vec![LineRow {
                usage,
                model,
                ..LineRow::new(role, text, ts)
            }]
        };
    };
    let mut out: LineRows = Vec::new();
    let mut text = String::new();
    let mut collected = RowImages::default();
    // Flush buffered text/images before every tool row so the transcript keeps
    // its content order (the history view renders rows in emission order).
    let flush_text = |out: &mut LineRows, text: &mut String, collected: &mut RowImages| {
        if !text.trim().is_empty() {
            out.push(std::mem::take(collected).into_row(role, std::mem::take(text), ts.clone()));
        } else if !collected.is_empty() {
            out.push(std::mem::take(collected).into_row(role, String::new(), ts.clone()));
        }
    };
    for block in blocks {
        match block.get("type").and_then(Value::as_str) {
            Some("input_text") | Some("output_text") | Some("text") => {
                if let Some(t) = block.get("text").and_then(Value::as_str) {
                    text.push_str(t);
                }
            }
            Some("input_image") => {
                if let Some(url) = image_field(block, "image_url") {
                    collected.record(images, || Some(url.to_owned()));
                }
            }
            Some("function_call") => {
                flush_text(&mut out, &mut text, &mut collected);
                out.push(codebuddy_tool_row(block, ts.clone()));
            }
            Some("function_call_output") => {
                flush_text(&mut out, &mut text, &mut collected);
                out.extend(codebuddy_tool_result_row(block, ts.clone()));
            }
            _ => {}
        }
    }
    flush_text(&mut out, &mut text, &mut collected);
    // usage/model belong to the turn, not to one block: attach them to the
    // message's last content row, or to its last row when the content holds
    // only tool blocks (otherwise a tool-only turn loses its usage entirely).
    let target = out
        .iter()
        .rposition(|row| row.role == role)
        .or_else(|| (!out.is_empty()).then(|| out.len() - 1));
    if let Some(index) = target {
        let row = &mut out[index];
        row.usage = usage;
        row.model = model;
    }
    out
}
