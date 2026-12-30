use super::{
    content_text, image_field, ts_string, type_str, wrapped_tag_only, ImageMode, LineExtractor,
    LineRow, LineRows, RowImages, Value, COMPACT_SUMMARY_ROLE,
};
use std::collections::{HashMap, HashSet};

pub(super) fn extractor(images: ImageMode) -> LineExtractor<'static> {
    // Local slash commands span several user lines. `Fn` extractors can't
    // capture `&mut`, so the window lives in a Cell across calls.
    let local_command = std::cell::Cell::new(false);
    let engine = crate::engine::claude::ClaudeEngine::new();
    let tasks = std::cell::RefCell::new(TranscriptTasks::default());
    Box::new(move |value| {
        // The compaction summary is a `user` line the CLI labels with its
        // own marker; the model only writes the body (issue #1603). Tag it
        // before the local-command window runs: a summary that follows a
        // local command must not be swallowed as CLI chrome, and it is
        // host bookkeeping rather than a user prompt.
        if is_claude_compact_summary(value) {
            return claude_compact_summary_rows(value, images);
        }
        let mut tasks = tasks.borrow_mut();
        if type_str(value) == "system" {
            return claude_system_rows(&engine, &mut tasks, value, images);
        }
        if let Some(rows) = tasks.native_receipt(value) {
            return rows;
        }
        let mut open = local_command.get();
        let drop_line = claude_drop_local_command(value, &mut open);
        local_command.set(open);
        if drop_line {
            return Vec::new();
        }
        let rows = extract_claude_line(value, images);
        tasks.observe(value, &rows);
        rows
    })
}

// This index belongs to one transcript. It only supplies display evidence,
// never a live task owner. None marks a reused/contradictory identity.
#[derive(Default)]
struct TranscriptTasks {
    calls: HashMap<String, Option<Launch>>,
    by_task: HashMap<String, Option<String>>,
}

#[derive(Default)]
struct Launch {
    session: Option<String>,
    task: Option<String>,
    run: Option<String>,
    background: bool,
    outcomes: HashSet<String>,
}

fn session_id(value: &Value) -> Option<&str> {
    value["sessionId"]
        .as_str()
        .or_else(|| value["session_id"].as_str())
}

impl Launch {
    fn matches_session(&self, value: &Value) -> bool {
        !matches!((session_id(value), self.session.as_deref()), (Some(a), Some(b)) if a != b)
    }
}

impl TranscriptTasks {
    fn observe(&mut self, value: &Value, rows: &[LineRow]) {
        let role = type_str(value);
        if value["message"]["role"].as_str().is_some_and(|r| r != role) {
            return;
        }
        for row in rows {
            let Some(call) = row
                .tool_call_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            if role == "assistant" && row.role == "tool" {
                let supported =
                    matches!(row.text.as_str(), "Bash" | "PowerShell" | "Agent" | "Task");
                self.calls
                    .entry(call.to_owned())
                    .and_modify(|slot| *slot = None)
                    .or_insert_with(|| {
                        supported.then(|| Launch {
                            session: session_id(value).map(str::to_owned),
                            background: row
                                .args
                                .as_ref()
                                .is_some_and(|args| args["run_in_background"] == true),
                            ..Launch::default()
                        })
                    });
            }
            if role != "user" || row.role != "__claude_tool_result__" {
                continue;
            }
            let Some(result) = &row.result else { continue };
            if result["isError"] == true {
                continue;
            }
            // A line-level toolUseResult cannot identify one of several parallel results.
            let structured = (rows.len() == 1)
                .then(|| value["toolUseResult"]["backgroundTaskId"].as_str())
                .flatten();
            let text_id = result
                .as_str()
                .and_then(|s| s.strip_prefix("Command running in background with ID: "))
                .map(|s| {
                    s.split_once(". Output is being written to: ")
                        .map_or(s, |(id, _)| id)
                })
                .map(|s| s.trim().trim_end_matches('.'))
                .filter(|s| !s.is_empty() && !s.contains(char::is_whitespace));
            let Some(task) = structured.or(text_id) else {
                continue;
            };
            if text_id.is_some_and(|id| id != task) || task.trim().is_empty() {
                continue;
            }
            if structured.is_some()
                || self
                    .calls
                    .get(call)
                    .and_then(Option::as_ref)
                    .is_some_and(|c| c.background)
            {
                self.bind(value, call, task, None);
            }
        }
    }

    fn bind(&mut self, value: &Value, call: &str, task: &str, run: Option<&str>) {
        let Some(slot) = self.calls.get_mut(call) else {
            return;
        };
        let Some(launch) = slot else { return };
        if !launch.matches_session(value) {
            return;
        }
        if launch.session.is_none() {
            launch.session = session_id(value).map(str::to_owned);
        }
        if launch.task.as_deref().is_some_and(|id| id != task)
            || matches!((run, launch.run.as_deref()), (Some(a), Some(b)) if a != b)
        {
            *slot = None;
            return;
        }
        launch.task.get_or_insert_with(|| task.to_owned());
        if let Some(run) = run {
            launch.run.get_or_insert_with(|| run.to_owned());
        }
        self.by_task
            .entry(task.to_owned())
            .and_modify(|old| {
                if old.as_deref() != Some(call) {
                    *old = None;
                }
            })
            .or_insert_with(|| Some(call.to_owned()));
    }

    // A stop carries only the task id. A qualified notification can still
    // identify its original call after another invocation reused the id.
    fn resolve<'a>(
        &'a mut self,
        value: &Value,
        task: &str,
        call: Option<&'a str>,
    ) -> Option<(&'a str, &'a mut Launch)> {
        let call = match call {
            Some(id) => id,
            None => self.by_task.get(task)?.as_deref()?,
        };
        let launch = self.calls.get_mut(call)?.as_mut()?;
        if launch.task.as_deref() != Some(task) || !launch.matches_session(value) {
            return None;
        }
        Some((call, launch))
    }

    // None falls through to ordinary user extraction. A verified duplicate
    // returns an empty row list so it cannot become a prompt or fork anchor.
    fn native_receipt(&mut self, value: &Value) -> Option<LineRows> {
        let (id, call, status, summary) = match type_str(value) {
            "queue-operation" => (value["stoppedTaskId"].as_str()?, None, "stopped", None),
            "user" if value["origin"]["kind"] == "task-notification" => {
                let message = &value["message"];
                if message["role"] != "user" {
                    return None;
                }
                let text = match &message["content"] {
                    Value::String(s) => s.as_str(),
                    Value::Array(blocks) if blocks.len() == 1 && type_str(&blocks[0]) == "text" => {
                        blocks[0]["text"].as_str()?
                    }
                    _ => return None,
                };
                // Some CLI versions append the exact output-file instruction.
                let (text, tail) = text.trim().split_once("</task-notification>")?;
                let text = text.strip_prefix("<task-notification>")?;
                if text.contains("<task-notification>") {
                    return None;
                }
                if !tail.trim().is_empty()
                    && tail
                        .trim()
                        .strip_prefix("Read the output file to retrieve the result: ")?
                        != crate::history::tagged_body(text, "output-file")?
                {
                    return None;
                }
                let field = |tag: &str| {
                    let body = crate::history::tagged_body(text, tag)?;
                    (!body.is_empty()
                        && !body.contains(['<', '>'])
                        && text.matches(&format!("<{tag}>")).count() == 1
                        && text.matches(&format!("</{tag}>")).count() == 1)
                        .then_some(body)
                };
                let id = field("task-id")?;
                let call = field("tool-use-id")?;
                let status = field("status")?;
                let origin = &value["origin"];
                if !matches!(status, "completed" | "failed" | "stopped")
                    || ["taskId", "task_id"]
                        .iter()
                        .any(|k| origin.get(*k).is_some_and(|v| v != id))
                    || ["toolUseId", "tool_use_id"]
                        .iter()
                        .any(|k| origin.get(*k).is_some_and(|v| v != call))
                {
                    return None;
                }
                (
                    id,
                    Some(call),
                    status,
                    crate::history::tagged_body(text, "summary"),
                )
            }
            _ => return None,
        };
        let (call, launch) = self.resolve(value, id, call)?;
        if !launch.outcomes.insert(status.to_owned()) {
            return Some(Vec::new());
        }
        let mut details = serde_json::Map::new();
        details.insert("tool_use_id".into(), call.into());
        details.insert("is_backgrounded".into(), true.into());
        if let Some(run) = &launch.run {
            details.insert("run_id".into(), run.clone().into());
        }
        if let Some(summary) = summary {
            details.insert("summary".into(), summary.into());
        }
        Some(vec![task_status(value, id, status, details)])
    }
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


fn task_status(
    value: &Value,
    id: &str,
    status: &str,
    mut details: serde_json::Map<String, Value>,
) -> LineRow {
    details.insert("id".into(), id.into());
    details.insert("status".into(), status.into());
    LineRow {
        tool_call_id: details
            .get("tool_use_id")
            .and_then(Value::as_str)
            .map(str::to_owned),
        result: Some(serde_json::json!({ "claudeTask": details })),
        ..LineRow::new(
            "__agent_status__",
            String::new(),
            ts_string(value, &["timestamp"]),
        )
    }
}

fn claude_system_rows(
    engine: &crate::engine::claude::ClaudeEngine,
    tasks: &mut TranscriptTasks,
    value: &Value,
    images: ImageMode,
) -> LineRows {
    use crate::engine::{Engine, EngineEvent};
    let mut events = Vec::new();
    engine.parse_line(&value.to_string(), &mut events);
    // A bare notification cannot change live control rights. History still
    // needs that receipt: the graph can link it if the id was never reused.
    if !events
        .iter()
        .any(|e| matches!(e, EngineEvent::ClaudeTask { .. }))
        && value["subtype"] == "task_notification"
        && value["run_id"].is_null()
        && value["tool_use_id"].is_null()
    {
        if let (Some(id), Some(status)) = (value["task_id"].as_str(), value["status"].as_str()) {
            if !id.trim().is_empty() && !status.is_empty() {
                events.push(EngineEvent::ClaudeTask {
                    id: id.into(),
                    status: status.into(),
                    details: Default::default(),
                });
            }
        }
    }
    let rows: LineRows = events
        .into_iter()
        .filter_map(|event| {
            if let EngineEvent::ClaudeTask {
                id,
                status,
                mut details,
            } = event
            {
                // The live engine may fill a missing run from its current owner.
                // In a transcript a late notification can refer to an older run.
                // Keep it unqualified so replay can reject ambiguous task ids.
                if value.get("subtype").and_then(Value::as_str) == Some("task_notification")
                    && value.get("run_id").and_then(Value::as_str).is_none()
                {
                    details.remove("run_id");
                    if value["tool_use_id"].is_null() {
                        details.remove("tool_use_id");
                    }
                }
                let call = details.get("tool_use_id").and_then(Value::as_str);
                let run = details.get("run_id").and_then(Value::as_str);
                if let Some(call) = call {
                    tasks.bind(value, call, &id, run);
                }
                if matches!(status.as_str(), "completed" | "failed" | "stopped") {
                    if let Some((call, launch)) = tasks.resolve(value, &id, call) {
                        if run.is_none() || run == launch.run.as_deref() {
                            if !launch.outcomes.insert(status.clone()) {
                                return None;
                            }
                            details.insert("tool_use_id".into(), call.to_owned().into());
                        }
                    }
                }
                Some(task_status(value, &id, &status, details))
            } else {
                None
            }
        })
        .collect();
    if !rows.is_empty() {
        return rows;
    }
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
