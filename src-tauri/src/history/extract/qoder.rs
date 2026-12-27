use super::{extract_claude_line, ts_string, type_str, ImageMode, LineRow, LineRows, Value};

/// Qoder jsonl records are Claude-shaped (`type`, `message.content`, `uuid`,
/// `timestamp`) with three extras (reference engine/qoder_history.rs):
/// `isSidechain` marks subagent transcripts, `toolUseResult` envelopes carry
/// tool output, and the typed prompt is mirrored under `humanInput.text`.
fn qoder_is_sidechain(value: &Value) -> bool {
    match value.get("isSidechain") {
        Some(Value::Bool(true)) => true,
        Some(Value::String(s)) => s.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

/// A `toolUseResult` user record: forward its tool_result blocks, keeping the
/// call id so results pair with their call instead of arrival order.
fn qoder_tool_result_rows(value: &Value, ts: &Option<String>) -> LineRows {
    let mut out = Vec::new();
    let Some(blocks) = value
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
    else {
        return out;
    };
    for block in blocks {
        if block.get("type").and_then(Value::as_str) != Some("tool_result") {
            continue;
        }
        out.push(LineRow {
            tool_call_id: block
                .get("tool_use_id")
                .or_else(|| block.get("toolUseId"))
                .and_then(Value::as_str)
                .map(str::to_string),
            result: block.get("content").cloned(),
            ..LineRow::new("__tool_result__", String::new(), ts.clone())
        });
    }
    out
}

pub(super) fn extract_qoder_line(value: &Value, images: ImageMode) -> LineRows {
    if qoder_is_sidechain(value) {
        return Vec::new();
    }
    let line_type = type_str(value);
    if line_type != "user" && line_type != "assistant" {
        return Vec::new();
    }
    let ts = ts_string(value, &["timestamp"]);
    if line_type == "user" && value.get("toolUseResult").is_some() {
        return qoder_tool_result_rows(value, &ts);
    }
    let mut rows = extract_claude_line(value, images);
    if line_type == "assistant" {
        // Stamp tool rows with their tool_use block ids (emitted in block
        // order by the claude walk) so qoder's id-keyed toolUseResult
        // envelopes pair by id, not arrival order.
        let mut call_ids = value
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
            .filter_map(|b| b.get("id").and_then(Value::as_str));
        for row in rows.iter_mut() {
            if row.role == "tool" {
                row.tool_call_id = call_ids.next().map(str::to_string);
            }
        }
    }
    if !rows.is_empty() || line_type != "user" {
        return rows;
    }
    // The typed prompt also lives under humanInput.text; use it when the
    // claude-shaped message.content carried nothing.
    match value
        .get("humanInput")
        .and_then(|input| input.get("text"))
        .and_then(Value::as_str)
        .map(str::trim)
    {
        Some(text) if !text.is_empty() => vec![LineRow::new("user", text.to_string(), ts)],
        _ => Vec::new(),
    }
}
