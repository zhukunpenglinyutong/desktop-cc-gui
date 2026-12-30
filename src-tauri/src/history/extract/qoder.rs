use super::{extract_claude_line, ts_string, type_str, ImageMode, LineRow, LineRows, Value};

/// Qoder jsonl records are Claude-shaped (`type`, `message.content`, `uuid`,
/// `timestamp`) with three extras (reference engine/qoder_history.rs):
/// `isSidechain` marks subagent transcripts, `toolUseResult` envelopes carry
/// tool output, and the typed prompt is mirrored under `humanInput.text`.
pub(super) fn qoder_is_sidechain(value: &Value) -> bool {
    match value.get("isSidechain") {
        Some(Value::Bool(true)) => true,
        Some(Value::String(s)) => s.eq_ignore_ascii_case("true"),
        _ => false,
    }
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
        return value["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|block| type_str(block) == "tool_result")
            .map(|block| super::claude::tool_result(block, ts.clone()))
            .collect();
    }
    // Claude already takes each ID from its own block. Re-zipping only
    // nonempty IDs would shift later receipts onto earlier anonymous calls.
    let rows = extract_claude_line(value, images);
    if !rows.is_empty() || line_type != "user" {
        return rows;
    }
    // The typed prompt also lives under humanInput.text; use it when the
    // claude-shaped message.content carried nothing.
    match value
        .get("humanInput")
        .and_then(|input| input.get("text"))
        .and_then(Value::as_str)
    {
        Some(text) if !text.trim().is_empty() => vec![LineRow::new("user", text.to_string(), ts)],
        _ => Vec::new(),
    }
}
