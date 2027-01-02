use super::{
    content_text, flush_text, image_field, images::pi_image_part, text_of_parts, ts_string,
    type_str, ImageMode, LineRow, LineRows, RowImages, Value, COMPACT_SUMMARY_ROLE,
};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::BufRead;

/// Collect the latest effective `context_edit` per target entry id along the
/// active branch of a Pi transcript (falling back to append order when tree
/// links are absent). Files containing no `"context_edit"` token skip JSON
/// parsing completely.
pub(super) fn collect_pi_context_edits(
    mut reader: impl BufRead,
) -> std::io::Result<HashMap<String, Option<Value>>> {
    let mut raw_lines: Vec<Vec<u8>> = Vec::new();
    let mut saw_edit_token = false;
    let mut buf = Vec::new();
    loop {
        buf.clear();
        if reader.read_until(b'\n', &mut buf)? == 0 {
            break;
        }
        if !saw_edit_token
            && buf
                .windows(b"\"context_edit\"".len())
                .any(|w| w == b"\"context_edit\"")
        {
            saw_edit_token = true;
        }
        raw_lines.push(buf.clone());
    }
    if !saw_edit_token {
        return Ok(HashMap::new());
    }

    struct EntryNode {
        id: Option<String>,
        parent_id: Option<String>,
        edit: Option<(String, Option<Value>)>,
    }

    let mut nodes: Vec<EntryNode> = Vec::new();
    let mut by_id: HashMap<String, usize> = HashMap::new();
    let mut leaf_pos: Option<usize> = None;

    for raw in raw_lines {
        let Ok(text) = std::str::from_utf8(&raw) else {
            continue;
        };
        let trimmed = text.trim_start_matches('\u{feff}').trim();
        if trimmed.is_empty() || !trimmed.contains("\"type\"") {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let kind = value.get("type").and_then(Value::as_str);
        if kind == Some("session") {
            continue;
        }
        let id = value
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let parent_id = value
            .get("parentId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let edit = if kind == Some("context_edit") {
            value
                .get("targetId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(|target| {
                    let replacement = match value.get("replacement") {
                        Some(Value::Null) | None => None,
                        Some(other) => Some(other.clone()),
                    };
                    (target.to_string(), replacement)
                })
        } else {
            None
        };
        let pos = nodes.len();
        if let Some(entry_id) = &id {
            by_id.insert(entry_id.clone(), pos);
            leaf_pos = Some(pos);
        }
        nodes.push(EntryNode {
            id,
            parent_id,
            edit,
        });
    }

    let mut edits = HashMap::new();
    if let Some(start) = leaf_pos {
        let mut active_path = Vec::new();
        let mut visited = HashSet::new();
        let mut cur = Some(start);
        while let Some(pos) = cur {
            let node = &nodes[pos];
            let Some(id) = node.id.as_deref() else {
                break;
            };
            if !visited.insert(id) {
                break;
            }
            active_path.push(pos);
            cur = node
                .parent_id
                .as_deref()
                .and_then(|parent| by_id.get(parent).copied());
        }
        active_path.reverse();
        for pos in active_path {
            if let Some((target, replacement)) = nodes[pos].edit.clone() {
                edits.insert(target, replacement);
            }
        }
        return Ok(edits);
    }

    for node in nodes {
        if let Some((target, replacement)) = node.edit {
            edits.insert(target, replacement);
        }
    }
    Ok(edits)
}

/// Apply Pi's `context_edit` projection to one entry, mirroring Pi's
/// `projectContextEntry` (normalizing string replacements for assistant and
/// toolResult roles into a single text content block).
fn project_pi_entry<'a>(
    value: &'a Value,
    edits: &HashMap<String, Option<Value>>,
) -> (Cow<'a, Value>, bool, bool) {
    let Some(entry_id) = value
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return (Cow::Borrowed(value), false, false);
    };
    let Some(edit) = edits.get(entry_id) else {
        return (Cow::Borrowed(value), false, false);
    };
    let Some(replacement) = edit else {
        // `replacement: null` omits the entry from model context; keep the raw
        // text in the timeline with `context_omitted = true` so the user can
        // see what is no longer sent to the model.
        return (Cow::Borrowed(value), false, true);
    };
    let Some(new_content) = replacement.get("content") else {
        return (Cow::Borrowed(value), false, false);
    };
    if value.get("type").and_then(Value::as_str) == Some("message") {
        let role = value
            .get("message")
            .and_then(|m| m.get("role"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if matches!(role, "user" | "assistant" | "toolResult" | "custom") {
            let mut cloned = value.clone();
            let normalized = if matches!(role, "assistant" | "toolResult") && new_content.is_string()
            {
                serde_json::json!([{ "type": "text", "text": new_content }])
            } else {
                new_content.clone()
            };
            if let Some(message) = cloned.get_mut("message").and_then(Value::as_object_mut) {
                message.insert("content".to_string(), normalized);
                return (Cow::Owned(cloned), true, false);
            }
        }
    } else if value.get("type").and_then(Value::as_str) == Some("custom_message") {
        let mut cloned = value.clone();
        if let Some(obj) = cloned.as_object_mut() {
            obj.insert("content".to_string(), new_content.clone());
            return (Cow::Owned(cloned), true, false);
        }
    }
    (Cow::Borrowed(value), false, false)
}

/// Pi-aware entry extractor: applies `context_edit` projections and preserves
/// `entry.id` on extracted rows for exact fork anchoring.
pub(super) fn extract_pi_family_line_with_edits(
    engine: &str,
    value: &Value,
    images: ImageMode,
    edits: &HashMap<String, Option<Value>>,
) -> LineRows {
    let entry_id = if engine == "pi" {
        value
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    } else {
        None
    };
    let (projected, context_edited, context_omitted) = if engine == "pi" && !edits.is_empty() {
        project_pi_entry(value, edits)
    } else {
        (Cow::Borrowed(value), false, false)
    };
    let mut rows = extract_pi_family_line(engine, projected.as_ref(), images);
    if engine == "pi" {
        for row in &mut rows {
            row.entry_id = entry_id.clone();
            row.context_edited = context_edited;
            row.context_omitted = context_omitted;
        }
    }
    rows
}

/// Match the same state vocabulary as the frontend's `agentState`, while
/// accepting the duration/exit annotations and merge prefix in task summaries.
pub(super) fn pi_async_status(status: &str) -> Option<&'static str> {
    let summary = status.split(['(', '>']).next()?.trim();
    let mut words = summary.split_whitespace();
    let first = words.next()?;
    let state = if first.eq_ignore_ascii_case("merge") {
        words.next()?
    } else {
        first
    };
    if words.next().is_some() {
        return None;
    }
    [
        "active",
        "in_progress",
        "pending",
        "queued",
        "running",
        "aborted",
        "canceled",
        "cancelled",
        "complete",
        "completed",
        "done",
        "error",
        "errored",
        "failed",
        "finished",
        "idle",
        "killed",
        "parked",
        "stopped",
        "succeeded",
        "success",
        "timed_out",
        "timeout",
    ]
    .into_iter()
    .find(|known| state.eq_ignore_ascii_case(known))
}

struct PiAsyncTaskResult<'a> {
    range: std::ops::Range<usize>,
    id: Option<&'a str>,
    status: Option<&'static str>,
}

/// Only outer result envelopes carry status. A closed envelope discards any
/// nested examples; output/preview blocks are quoted even if truncated. Bare
/// opening-tag fragments have no closing envelope proving nesting, so retain
/// the legacy adjacent-fragment format rather than treating it as a tree.
fn pi_async_task_results(text: &str) -> Vec<PiAsyncTaskResult<'_>> {
    static TAG: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"<(/?)(task-result|output|preview)\b((?:[^>"']|"[^"]*"|'[^']*')*)>"#)
            .unwrap()
    });
    static ATTRIBUTE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        // Consume entire attribute values, including attributes we ignore, so
        // quoted text such as `agent="example id=Other"` cannot supply an id.
        regex::Regex::new(r#"(?:^|\s)([^\s=]+)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+))"#).unwrap()
    });
    let mut results: Vec<PiAsyncTaskResult<'_>> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    let mut quoted_depth = 0usize;
    for tag in TAG.captures_iter(text) {
        let closing = &tag[1] == "/";
        if &tag[2] != "task-result" {
            if closing {
                quoted_depth = quoted_depth.saturating_sub(1);
            } else if !tag[3].trim_end().ends_with('/') {
                quoted_depth += 1;
            }
            continue;
        }
        // A sample need not be balanced markup. Even its closing result tags
        // are opaque until the surrounding output/preview block ends.
        if quoted_depth != 0 {
            continue;
        }
        if closing {
            if let Some(index) = open.pop() {
                results[index].range.end = tag.get(0).unwrap().end();
                results.truncate(index + 1);
            }
            continue;
        }
        let index = results.len();
        let mut result = PiAsyncTaskResult {
            range: tag.get(0).unwrap().range(),
            id: None,
            status: None,
        };
        for attribute in ATTRIBUTE.captures_iter(tag.get(3).unwrap().as_str()) {
            let value = attribute
                .get(2)
                .or_else(|| attribute.get(3))
                .or_else(|| attribute.get(4))
                .unwrap()
                .as_str()
                .trim();
            match &attribute[1] {
                "id" => result.id = (!value.is_empty()).then_some(value),
                "status" => result.status = pi_async_status(value),
                _ => {}
            }
        }
        results.push(result);
        if !tag[3].trim_end().ends_with('/') {
            open.push(index);
        }
    }
    results
}

fn merge_scoped_job(jobs: &mut [Value], job_id: Option<&str>, id: &str, status: Option<&str>) {
    // `jobId` is the background handle and may carry a collision
    // suffix; `agentId` is the real agent identity. Both match a tag,
    // and the explicit agent identity wins over the handle when no
    // header disambiguates them.
    let job = jobs.iter_mut().find(|job| {
        let identity = job
            .get("id")
            .and_then(Value::as_str)
            .or_else(|| job.get("agentId").and_then(Value::as_str));
        let handle = job.get("jobId").and_then(Value::as_str);
        match job_id {
            Some(owner) => handle == Some(owner) || identity == Some(owner),
            None => identity == Some(id) || handle == Some(id),
        }
    });
    let Some(job) = job.and_then(Value::as_object_mut) else {
        return;
    };
    if job
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|kind| kind != "task")
    {
        return;
    }
    // An explicit structured agent id is authoritative, just like a
    // structured status; only a jobId-only row needs identity repair.
    if job
        .get("id")
        .is_some_and(|explicit| explicit.as_str() != Some(id))
    {
        return;
    }
    if let Some(agent) = job
        .get("agentId")
        .and_then(Value::as_str)
        .map(str::to_string)
    {
        job.insert("id".into(), Value::String(agent));
    } else {
        job.entry("id")
            .or_insert_with(|| Value::String(id.to_string()));
    }
    if let Some(status) = status {
        job.entry("status")
            .or_insert_with(|| Value::String(status.to_string()));
    }
}

/// Async completions are status snapshots, not user/assistant chat bodies.
/// Job headers associate each result with its background handle: job-manager
/// may suffix that handle on collision without changing the actual agent id.
fn pi_async_result_rows(value: &Value) -> LineRows {
    static JOB_HEADER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?m)^(?:Background job (\S+) has completed[^\r\n]*|── Job (\S+)(?: \([^\r\n]*\))? ──)[ \t]*\r?$").unwrap()
    });
    let mut jobs = value
        .get("details")
        .and_then(|details| details.get("jobs"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let scoped = !jobs.is_empty();
    let text = content_text(value.get("content"));
    let mut headers = JOB_HEADER.captures_iter(&text).peekable();
    let mut job_id = None;
    let mut previous_end = 0;
    for result in pi_async_task_results(&text) {
        while headers
            .peek()
            .is_some_and(|header| header.get(0).unwrap().start() < result.range.start)
        {
            let header = headers.next().unwrap();
            // A result body can quote an entire job delivery, including its
            // header. It must not change the owner of the next outer result.
            if header.get(0).unwrap().start() >= previous_end {
                job_id = header
                    .get(1)
                    .or_else(|| header.get(2))
                    .map(|id| id.as_str());
            }
        }
        previous_end = result.range.end;
        let Some(id) = result.id else { continue };
        if scoped {
            merge_scoped_job(&mut jobs, job_id, id, result.status);
        } else if let Some(status) = result.status {
            let mut job = serde_json::json!({"id": id, "type": "task", "status": status});
            if let Some(job_id) = job_id {
                job["jobId"] = Value::String(job_id.to_string());
            }
            jobs.push(job);
        }
    }
    for job in &mut jobs {
        let Some(job) = job.as_object_mut() else {
            continue;
        };
        if !job.contains_key("id") {
            // No tag settled this row: the real agent identity is still the
            // one the panel's dispatch knows, not the suffixed job handle.
            if let Some(id) = job
                .get("agentId")
                .or_else(|| job.get("jobId"))
                .and_then(Value::as_str)
                .map(str::to_string)
            {
                job.insert("id".into(), Value::String(id));
            }
        }
    }
    if jobs.is_empty() {
        return Vec::new();
    }
    vec![LineRow {
        result: Some(serde_json::json!({"details": {"jobs": jobs}})),
        ..LineRow::new(
            "__agent_status__",
            String::new(),
            ts_string(value, &["timestamp"]),
        )
    }]
}

/// pi/omp session lines: {type:"message", timestamp, message:{role, content, usage?}}
pub(super) fn extract_pi_family_line(engine: &str, value: &Value, images: ImageMode) -> LineRows {
    if value.get("type").and_then(Value::as_str) == Some("custom_message")
        && value.get("customType").and_then(Value::as_str) == Some("async-result")
    {
        return pi_async_result_rows(value);
    }
    // pi records a compaction as its own entry type (`type:"compaction"` with a
    // structured `summary`), not as a message, so the message gate below used
    // to drop it and the transcript lost the point where context was compacted
    // (issue #1618). Retag it exactly like Claude's reloaded summary (#1603) so
    // the timeline draws the same grey line; the body rides along unrendered.
    // A `fromHook` compaction can carry an empty body — the marker still stands,
    // because the compaction itself happened.
    if value.get("type").and_then(Value::as_str) == Some("compaction") {
        let summary = value.get("summary").and_then(Value::as_str).unwrap_or("");
        return vec![LineRow::new(
            COMPACT_SUMMARY_ROLE,
            summary.to_string(),
            ts_string(value, &["timestamp"]),
        )];
    }
    if value.get("type").and_then(Value::as_str) != Some("message") {
        return Vec::new();
    }
    let ts = ts_string(value, &["timestamp"]);
    let Some(message) = value.get("message") else {
        return Vec::new();
    };
    let role = message.get("role").and_then(Value::as_str).unwrap_or("");

    match role {
        "user" => user_rows(engine, message, images, ts),
        "assistant" => assistant_rows(value, message, ts),
        "toolResult" => tool_result_rows(message, ts),
        _ => Vec::new(),
    }
}

fn user_rows(engine: &str, message: &Value, images: ImageMode, ts: Option<String>) -> LineRows {
    let usage = message.get("usage").cloned();
    let content = message.get("content");
    let text = match content {
        Some(Value::Array(parts)) => text_of_parts(parts, true, ""),
        other => content_text(other),
    };
    let mut collected = RowImages::default();
    if let Some(Value::Array(parts)) = content {
        for part in parts.iter().filter(|p| type_str(p) == "image") {
            if let Some(data) = image_field(part, "data") {
                collected.record(images, || pi_image_part(part, engine, data));
            }
        }
    }
    if text.trim().is_empty() && collected.is_empty() {
        Vec::new()
    } else {
        vec![LineRow {
            usage,
            ..collected.into_row("user", text, ts)
        }]
    }
}

// Assistant content interleaves text and toolCall parts; walk it in
// order so the timeline shows tool calls where they actually happened.
fn assistant_rows(value: &Value, message: &Value, ts: Option<String>) -> LineRows {
    let (mut rows, text) = assistant_parts(message, &ts, crate::engine::pi_family::tool_label);
    // Pi only attaches metadata to a trailing text segment, unlike MiniMax.
    let text = if message["content"].is_array() {
        text
    } else {
        content_text(message.get("content"))
    };
    if !text.trim().is_empty() {
        rows.push(LineRow {
            usage: message.get("usage").cloned(),
            model: message["model"].as_str().map(str::to_owned),
            effort: value
                .get("effort")
                .or_else(|| message.get("effort"))
                .or_else(|| message.get("thinking_effort"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            ..LineRow::new("assistant", text, ts)
        });
    }
    rows
}

/// Pi, OMP and MiniMax use the same interleaved content format. Leave
/// trailing text unflushed so the adapter can apply its own usage rules.
pub(super) fn assistant_parts(
    message: &Value,
    ts: &Option<String>,
    label: fn(&str, Option<&str>) -> String,
) -> (LineRows, String) {
    let mut rows = Vec::new();
    let mut text = String::new();
    if let Some(parts) = message["content"].as_array() {
        for part in parts {
            match type_str(part) {
                "text" => text.push_str(part["text"].as_str().unwrap_or_default()),
                "thinking" => {
                    flush_text(&mut rows, &mut text, ts, "assistant");
                    if let Some(t) = part["thinking"].as_str() {
                        rows.push(LineRow::new("thinking", t.to_owned(), ts.clone()));
                    }
                }
                "toolCall" => {
                    flush_text(&mut rows, &mut text, ts, "assistant");
                    let name = part["name"].as_str().unwrap_or("tool");
                    rows.push(LineRow::tool(
                        label(name, part["intent"].as_str()),
                        part.get("arguments"),
                        part["id"].as_str(),
                        ts.clone(),
                    ));
                }
                _ => {}
            }
        }
    }
    (rows, text)
}

fn tool_result_rows(message: &Value, ts: Option<String>) -> LineRows {
    let text = match message.get("content") {
        Some(Value::Array(parts)) => text_of_parts(parts, false, "\n"),
        other => content_text(other),
    };
    let details = message.get("details").filter(|v| !v.is_null());
    let failed = message.get("isError").and_then(Value::as_bool) == Some(true);
    let result = if failed || details.is_some() {
        let mut result = serde_json::json!({"text": text});
        if let Some(details) = details {
            result["details"] = details.clone();
        }
        if failed {
            result["isError"] = Value::Bool(true);
        }
        Some(result)
    } else {
        Some(Value::String(text))
    };
    vec![LineRow {
        tool_call_id: message
            .get("toolCallId")
            .and_then(Value::as_str)
            .map(str::to_string),
        result,
        ..LineRow::new("__tool_result__", String::new(), ts)
    }]
}
