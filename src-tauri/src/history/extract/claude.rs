use super::{
    content_text, image_field, ts_string, type_str, wrapped_tag_only, ImageMode, LineExtractor,
    LineRow, LineRows, RowImages, Value, COMPACT_SUMMARY_ROLE,
};

pub(super) fn extractor(images: ImageMode) -> LineExtractor<'static> {
    // Local slash commands span several user lines. `Fn` extractors can't
    // capture `&mut`, so the window lives in a Cell across calls.
    let local_command = std::cell::Cell::new(false);
        let tasks = crate::engine::claude::ClaudeEngine::new();
    Box::new(move |value| {
        // The compaction summary is a `user` line the CLI labels with its
        // own marker; the model only writes the body (issue #1603). Tag it
        // before the local-command window runs: a summary that follows a
        // local command must not be swallowed as CLI chrome, and it is
        // host bookkeeping rather than a user prompt.
        if is_claude_compact_summary(value) {
            return claude_compact_summary_rows(value, images);
            }
            if type_str(value) == "system" {
                return claude_system_rows(&tasks, value, images);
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

/// Claude and Qoder return tool output on user records, keyed by the
/// original call id. Parallel calls sharing one tool name must not collide.
pub(super) fn tool_result(block: &Value, ts: Option<String>) -> LineRow {
    LineRow {
        tool_call_id: block
            .get("tool_use_id")
            .or_else(|| block.get("toolUseId"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        result: block.get("content").cloned(),
        ..LineRow::new("__tool_result__", String::new(), ts)
    }
}


fn claude_system_rows(engine: &crate::engine::claude::ClaudeEngine, value: &Value, images: ImageMode) -> LineRows {
    use crate::engine::{Engine, EngineEvent};
    let mut events = Vec::new();
    engine.parse_line(&value.to_string(), &mut events);
    // A bare notification cannot change live control rights. History still
    // needs that receipt: the graph can link it if the id was never reused.
    if events.is_empty() && value["subtype"] == "task_notification"
        && value["run_id"].is_null() && value["tool_use_id"].is_null()
    {
        if let (Some(id), Some(status)) = (value["task_id"].as_str(), value["status"].as_str()) {
            if !id.trim().is_empty() && !status.is_empty() {
                events.push(EngineEvent::ClaudeTask {
                    id: id.into(), status: status.into(), details: Default::default(),
                });
            }
        }
    }
    let rows: LineRows = events.into_iter().filter_map(|event| {
        if let EngineEvent::ClaudeTask { id, status, mut details } = event {
            // The live engine may fill a missing run from its current owner.
            // In a transcript a late notification can refer to an older run.
            // Keep it unqualified so replay can reject ambiguous task ids.
            if value.get("subtype").and_then(Value::as_str) == Some("task_notification")
                && value.get("run_id").and_then(Value::as_str).is_none()
            {
                details.remove("run_id");
            }
            details.insert("id".into(), Value::String(id));
            details.insert("status".into(), Value::String(status));
            Some(LineRow {
                result: Some(serde_json::json!({ "claudeTask": details })),
                ..LineRow::new("__agent_status__", String::new(), ts_string(value, &["timestamp"]))
            })
        } else { None }
    }).collect();
    if !rows.is_empty() { return rows; }
    extract_claude_line(value, images)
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
    let role = message["role"].as_str().unwrap_or(line_type);
    let ts = ts_string(value, &["timestamp"]);
    let content = message.get("content");
    let mut out = Vec::new();
    let mut text = String::new();
    let mut collected = RowImages::default();

    // Each text row inherits the turn's metadata. Images stay on its last
    // segment, even when a thinking/tool block interrupts the text.
    let text_row = |text, images: RowImages| LineRow {
        usage: message.get("usage").cloned(),
        model: message["model"].as_str().map(str::to_owned),
        effort: value
            .get("effort")
            .or_else(|| message.get("effort"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        ..images.into_row(role, text, ts.clone())
    };
    if let Some(Value::Array(blocks)) = content {
        for block in blocks {
            let kind = type_str(block);
            if matches!(kind, "thinking" | "tool_use") && !text.trim().is_empty() {
                out.push(text_row(std::mem::take(&mut text), RowImages::default()));
            }
            match kind {
                "thinking" => {
                    if let Some(t) = block["thinking"].as_str() {
                        out.push(LineRow::new("thinking", t.to_owned(), ts.clone()));
                    }
                }
                "tool_use" => out.push(LineRow::tool(
                    block["name"].as_str().unwrap_or("tool").to_owned(),
                    block.get("input"),
                    block["id"].as_str(),
                    ts.clone(),
                )),
                "tool_result" => {
                    let mut row = tool_result(block, ts.clone());
                    row.role = "__claude_tool_result__".into();
                    if block.get("is_error").and_then(Value::as_bool) == Some(true) {
                        row.result = Some(serde_json::json!({
                            "isError": true,
                            "aggregatedOutput": content_text(block.get("content")),
                        }));
                    }
                    out.push(row);
                }
                "image" => {
                    let source = &block["source"];
                    if let Some(data) = image_field(source, "data") {
                        collected.record(images, || {
                            let mime = source["media_type"].as_str().unwrap_or("image/png");
                            Some(format!("data:{mime};base64,{data}"))
                        });
                    }
                }
                _ => text.push_str(block["text"].as_str().unwrap_or_default()),
            }
        }
    } else {
        text = content_text(content);
    }
    if !text.trim().is_empty() {
        out.push(text_row(text, collected));
    } else if !collected.is_empty() {
        out.push(collected.into_row(role, String::new(), ts));
    }
    out
}
