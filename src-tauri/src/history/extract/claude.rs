use super::{
    content_text, image_field, ts_string, type_str, wrapped_tag_only, ImageMode, LineExtractor,
    LineRow, LineRows, RowImages, Value, COMPACT_SUMMARY_ROLE,
};

pub(super) fn extractor(images: ImageMode) -> LineExtractor<'static> {
    // Local slash commands span several user lines. `Fn` extractors can't
    // capture `&mut`, so the window lives in a Cell across calls.
    let local_command = std::cell::Cell::new(false);
    Box::new(move |value| {
        // The compaction summary is a `user` line the CLI labels with its
        // own marker; the model only writes the body (issue #1603). Tag it
        // before the local-command window runs: a summary that follows a
        // local command must not be swallowed as CLI chrome, and it is
        // host bookkeeping rather than a user prompt.
        if is_claude_compact_summary(value) {
            return claude_compact_summary_rows(value, images);
        }
        let mut open = local_command.get();
        let drop_line = claude_drop_local_command(value, &mut open);
        local_command.set(open);
        if drop_line {
            return Vec::new();
        }
        extract_claude_line(value, images)
    })
}

/// True for the compaction summary the CLI writes into the transcript after
/// `compact_boundary`. The marker is the CLI's own (`isCompactSummary: true`,
/// next to `isVisibleInTranscriptOnly: true`) — model output never carries it —
/// so it identifies the row by structure, not by its text.
fn is_claude_compact_summary(value: &Value) -> bool {
    type_str(value) == "user"
        && value.get("isCompactSummary").and_then(Value::as_bool) == Some(true)
}

/// Extract a line, then retag its user row. The summary body sits in the
/// ordinary user content, so the blocks still walk the shared claude path.
fn claude_compact_summary_rows(value: &Value, images: ImageMode) -> LineRows {
    let mut rows = extract_claude_line(value, images);
    for row in &mut rows {
        if row.role == "user" {
            row.role = COMPACT_SUMMARY_ROLE.to_string();
        }
    }
    rows
}

/// Plain text of a Claude user turn, ignoring tool results and images.
fn claude_plain_user_text(value: &Value) -> Option<String> {
    if type_str(value) != "user" {
        return None;
    }
    let content = value.get("message")?.get("content");
    match content {
        Some(Value::Array(blocks)) => {
            let mut text = String::new();
            for block in blocks {
                if block.get("type").and_then(Value::as_str) != Some("text") {
                    continue;
                }
                if let Some(t) = block.get("text").and_then(Value::as_str) {
                    text.push_str(t);
                }
            }
            Some(text)
        }
        other => Some(content_text(other)),
    }
}

/// Claude Code logs local slash commands (`/model`, `/login`, `/clear`) as
/// CLI chrome: a `<local-command-caveat>` line, the command envelope, and
/// sometimes `<local-command-stdout>`. None of that belongs in the
/// conversation. The caveat opens a window that swallows the envelope until
/// the next real user turn. Skill commands have no caveat, so `/name args`
/// still shows as what was typed.
fn claude_drop_local_command(value: &Value, open: &mut bool) -> bool {
    let Some(text) = claude_plain_user_text(value) else {
        return false;
    };
    let trimmed = text.trim();
    if trimmed.starts_with("<local-command-caveat>") {
        *open = true;
        return true;
    }
    if wrapped_tag_only(trimmed, "local-command-stdout") {
        return true;
    }
    if *open {
        // Tool-result turns carry no plain text. Leave them for the extractor
        // and keep the window open until the next real prompt.
        if trimmed.is_empty() {
            return false;
        }
        if crate::history::slash_command_envelope_only(trimmed) {
            return true;
        }
        // isMeta expansions inside the window are not the user's next prompt.
        if value.get("isMeta").and_then(Value::as_bool) == Some(true) {
            return true;
        }
        *open = false;
    }
    false
}

/// Flush buffered claude text as a row carrying the line's usage/model/effort.
fn claude_flush_text(
    out: &mut LineRows,
    text: &mut String,
    role: &str,
    ts: &Option<String>,
    usage: &Option<Value>,
    model: &Option<String>,
    effort: &Option<String>,
) {
    if !text.trim().is_empty() {
        out.push(LineRow {
            usage: usage.clone(),
            model: model.clone(),
            effort: effort.clone(),
            ..LineRow::new(role, std::mem::take(text), ts.clone())
        });
    }
}

/// One claude content block; text accumulates, thinking/tool_use flush it.
fn claude_block_rows(
    block: &Value,
    images: ImageMode,
    out: &mut LineRows,
    text: &mut String,
    collected_images: &mut RowImages,
    role: &str,
    ts: &Option<String>,
    usage: &Option<Value>,
    model: &Option<String>,
    effort: &Option<String>,
) {
    match block.get("type").and_then(Value::as_str) {
        Some("thinking") => {
            claude_flush_text(out, text, role, ts, usage, model, effort);
            if let Some(t) = block.get("thinking").and_then(Value::as_str) {
                out.push(LineRow::new("thinking", t.to_string(), ts.clone()));
            }
        }
        Some("tool_use") => {
            claude_flush_text(out, text, role, ts, usage, model, effort);
            let name = block
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_string();
            let input = block.get("input");
            out.push(LineRow {
                path: input.and_then(crate::engine::tool_path_arg),
                args: input.and_then(crate::engine::parse_tool_args_value),
                todos: input.and_then(crate::engine::parse_todo_args),
                // The CLI stamps every call with the id its result comes
                // back on. Without it `fold_rows` can only guess at the
                // pairing (latest unanswered row), and parallel calls of
                // one tool — four `TaskCreate` in a row, say — hand their
                // results to whichever row happened to be last.
                tool_call_id: block.get("id").and_then(Value::as_str).map(str::to_string),
                ..LineRow::new("tool", name, ts.clone())
            });
        }
        Some("tool_result") => {
            let res = block.get("content").cloned();
            out.push(LineRow {
                tool_call_id: block
                    .get("tool_use_id")
                    .or_else(|| block.get("toolUseId"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                result: res,
                ..LineRow::new("__tool_result__", String::new(), ts.clone())
            });
        }
        Some("image") => {
            if let Some(source) = block.get("source") {
                if let Some(data) = image_field(source, "data") {
                    collected_images.record(images, || {
                        let mime = source
                            .get("media_type")
                            .and_then(Value::as_str)
                            .unwrap_or("image/png");
                        Some(format!("data:{mime};base64,{data}"))
                    });
                }
            }
        }
        _ => {
            if let Some(t) = block.get("text").and_then(Value::as_str) {
                text.push_str(t);
            }
        }
    }
}

pub(super) fn extract_claude_line(value: &Value, images: ImageMode) -> LineRows {
    let line_type = type_str(value);
    if line_type == "system" {
        if value.get("subtype").and_then(Value::as_str) == Some("compact_boundary") {
            let post_tokens = value
                .get("compactMetadata")
                .and_then(|m| m.get("postTokens").or_else(|| m.get("post_tokens")))
                .and_then(Value::as_i64);
            if let Some(tokens) = post_tokens {
                let ts = ts_string(value, &["timestamp"]);
                let usage = serde_json::json!({
                    "input_tokens": tokens,
                    "total_tokens": tokens,
                });
                return vec![LineRow {
                    usage: Some(usage),
                    ..LineRow::new("__usage__", String::new(), ts)
                }];
            }
        }
        return Vec::new();
    }
    if line_type != "user" && line_type != "assistant" {
        return Vec::new();
    }
    // Slash-command expansions and other CLI-internal turns are logged with
    // `isMeta`; Claude Code itself never renders them in the transcript.
    if value.get("isMeta").and_then(Value::as_bool) == Some(true) {
        return Vec::new();
    }
    let Some(message) = value.get("message") else {
        return Vec::new();
    };
    let role = message
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or(line_type)
        .to_string();
    let ts = ts_string(value, &["timestamp"]);
    let usage = message.get("usage").cloned();
    let model = message
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string);
    let effort = value
        .get("effort")
        .or_else(|| message.get("effort"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let content = message.get("content");
    let mut out = Vec::new();
    match content {
        Some(Value::Array(blocks)) => {
            // Walk content blocks in order so thinking and tool calls land
            // where they actually happened relative to the text.
            let mut text = String::new();
            let mut collected = RowImages::default();
            for block in blocks {
                claude_block_rows(
                    block,
                    images,
                    &mut out,
                    &mut text,
                    &mut collected,
                    &role,
                    &ts,
                    &usage,
                    &model,
                    &effort,
                );
            }
            if !text.trim().is_empty() {
                out.push(LineRow {
                    usage,
                    model,
                    effort,
                    ..collected.into_row(&role, text, ts)
                });
            } else if !collected.is_empty() {
                out.push(collected.into_row(&role, String::new(), ts));
            }
        }
        _ => {
            let text = content_text(content);
            if !text.trim().is_empty() {
                out.push(LineRow {
                    usage,
                    model,
                    effort,
                    ..LineRow::new(&role, text, ts)
                });
            }
        }
    }
    out
}
