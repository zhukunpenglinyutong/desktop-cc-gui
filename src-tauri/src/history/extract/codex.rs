use super::{
    content_text, image_field, text_of_parts, ts_string, type_str, user_row_is_visible, CodexTool,
    ImageMode, LineRow, LineRows, RowImages, Value,
};

/// Codex prompt input includes cached tokens, and reasoning is included
/// in output. Use the same buckets for records and token_count echoes.
pub(super) fn response_usage(raw: &Value) -> Option<Value> {
    let mut usage = serde_json::Map::new();
    for field in [
        "input_tokens",
        "output_tokens",
        "total_tokens",
        "cached_input_tokens",
        "cache_write_input_tokens",
    ] {
        if let Some(n) = super::usage_counter(&raw[field]) {
            usage.insert(field.into(), Value::from(n));
        }
    }
    let mut usage = Value::Object(usage);
    // Rollout records and token_count echoes can use different spellings.
    // Fold one counter per response before summing separate responses.
    if let Some(n) = super::usage_counter(&raw["reasoning_output_tokens"])
        .or_else(|| super::usage_counter(&raw["reasoning_tokens"]))
    {
        usage["reasoning_output_tokens"] = n.into();
    }
    if !crate::engine::codex_usage::has_response_counters(&usage) {
        return None;
    }
    if usage["total_tokens"].is_null() {
        if let (Some(input), Some(output)) = (
            usage["input_tokens"].as_u64(),
            usage["output_tokens"].as_u64(),
        ) {
            if input + output <= super::MAX_SAFE_COUNTER {
                usage["total_tokens"] = Value::from(input + output);
            }
        }
    }
    if let Some(window) = super::valid_context_window(raw) {
        usage["model_context_window"] = window;
    }
    Some(usage)
}

/// Cumulative totals are replay evidence only; never fill the context bar.
fn usage_from_codex_token_info(info: Option<&Value>) -> Option<Value> {
    let info = info?;
    let mut usage = response_usage(info.get("last_token_usage")?)?;
    if let Some(window) = super::valid_context_window(info) {
        usage["model_context_window"] = window;
    }
    Some(usage)
}

/// Codex rollout lines: {timestamp, type, payload}.
pub(super) fn extract_codex_line(value: &Value, images: ImageMode) -> LineRows {
    let line_type = type_str(value);
    let ts = ts_string(value, &["timestamp"]);

    let Some(payload) = value.get("payload") else {
        return Vec::new();
    };
    match line_type {
        "response_item" => response_rows(payload, ts, images),
        "event_msg" => {
            if payload.get("type").and_then(Value::as_str) == Some("token_count") {
                if let Some(usage) = usage_from_codex_token_info(payload.get("info")) {
                    return vec![LineRow {
                        usage: Some(usage),
                        ..LineRow::new("__usage__", String::new(), ts)
                    }];
                }
            }
            Vec::new()
        }
        _ => Vec::new(),
    }
}

fn response_rows(payload: &Value, ts: Option<String>, images: ImageMode) -> LineRows {
    let kind = type_str(payload);
    // Reasoning items persist the visible summary; encrypted
    // content is skipped.
    if kind == "reasoning" {
        let text = match payload.get("summary") {
            Some(Value::Array(parts)) => text_of_parts(parts, false, "\n"),
            _ => String::new(),
        };
        return if text.trim().is_empty() {
            Vec::new()
        } else {
            vec![LineRow::new("thinking", text, ts)]
        };
    }

    if matches!(kind, "function_call" | "custom_tool_call") {
        return vec![tool_call(payload, kind, ts, images)];
    }
    if matches!(kind, "function_call_output" | "custom_tool_call_output") {
        if images == ImageMode::SkipDataUrls || payload["output"].is_null() {
            return Vec::new();
        }
        let Some(id) = crate::engine::tool_call_identity(payload["call_id"].as_str()) else {
            return Vec::new();
        };
        return vec![LineRow {
            tool_call_id: Some(id),
            codex_tool: Some(if kind == "function_call_output" {
                CodexTool::Function
            } else {
                CodexTool::Custom
            }),
            result: Some(payload["output"].clone()),
            ..LineRow::new("__tool_result__", String::new(), ts)
        }];
    }
    if kind != "message" {
        return Vec::new();
    }

    message_rows(payload, ts, images)
}

fn tool_call(payload: &Value, kind: &str, ts: Option<String>, images: ImageMode) -> LineRow {
    let name = payload["name"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("tool");
    let mut row = LineRow::new("tool", name.to_owned(), ts);
    if images == ImageMode::Collect {
        row.tool_call_id = crate::engine::tool_call_identity(payload["call_id"].as_str());
        if kind == "function_call" {
            row.codex_tool = Some(CodexTool::Function);
            row.args = crate::engine::parse_tool_args_value(&payload["arguments"]);
        } else {
            row.codex_tool = Some(CodexTool::Custom);
            row.args = payload
                .get("input")
                .filter(|input| !input.is_null())
                .cloned();
        }
        row.path = row.args.as_ref().and_then(crate::engine::tool_path_arg);
    }

    row
}

fn message_rows(payload: &Value, ts: Option<String>, images: ImageMode) -> LineRows {
    let role = payload
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if role != "user" && role != "assistant" {
        return Vec::new();
    }
    // content blocks: input_text / output_text
    let content = payload.get("content");
    let text = match content {
        Some(Value::Array(parts)) => text_of_parts(parts, false, ""),
        other => content_text(other),
    };
    let mut collected = RowImages::default();
    if let Some(Value::Array(parts)) = content {
        for part in parts.iter().filter(|p| type_str(p) == "input_image") {
            if let Some(url) = image_field(part, "image_url") {
                collected.record(images, || Some(url.to_owned()));
            }
        }
    }
    if !user_row_is_visible(&text, !collected.is_empty()) {
        Vec::new()
    } else {
        vec![collected.into_row(&role, text, ts)]
    }
}
