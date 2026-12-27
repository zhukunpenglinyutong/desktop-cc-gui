use super::{flush_text, images::marked_prompt, text_of_parts, LineRow, LineRows, Value};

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
    let ts = message["timestamp"].as_i64().map(|ms| ms.to_string());
    let text = || {
        message["content"]
            .as_array()
            .map(|parts| text_of_parts(parts, true, ""))
            .unwrap_or_default()
    };
    match message["role"].as_str().unwrap_or_default() {
        "user" => marked_prompt(text(), crate::engine::images::MINIMAX_IMAGE_MARKER, ts),
        "assistant" => assistant_rows(message, ts),
        "toolResult" => {
            let mut result = serde_json::json!({"text":text()});
            if message["isError"].as_bool() == Some(true) {
                result["isError"] = Value::Bool(true);
            }
            vec![LineRow {
                tool_call_id: message["toolCallId"].as_str().map(str::to_owned),
                result: Some(result),
                ..LineRow::new("__tool_result__", String::new(), ts)
            }]
        }
        _ => Vec::new(),
    }
}

fn assistant_rows(message: &Value, ts: Option<String>) -> LineRows {
    let (mut out, mut text) = super::pi::assistant_parts(message, &ts, |name, _| name.to_owned());
    flush_text(&mut out, &mut text, &ts, "assistant");
    if let Some(row) = out.iter_mut().rev().find(|row| row.role == "assistant") {
        row.model = message["model"].as_str().map(str::to_owned);
    }
    if let Some(usage) = minimax_usage(message.get("usage")) {
        out.push(LineRow {
            usage: Some(usage),
            ..LineRow::new("__usage__", String::new(), ts)
        });
    }
    out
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
