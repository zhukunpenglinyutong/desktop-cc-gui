use super::{
    content_text, flush_text, image_field, images::pi_image_part, text_of_parts, ts_string,
    type_str, ImageMode, LineRow, LineRows, RowImages, Value, COMPACT_SUMMARY_ROLE,
};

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

pub(super) fn extractor(engine: &str, images: ImageMode) -> super::LineExtractor<'_> {
    let scope = std::cell::Cell::new(0);
    Box::new(move |value| {
        if type_str(value) == "message" && value["message"]["role"] == "user" {
            scope.set(scope.get() + 1);
        }
        let mut rows = extract_pi_family_line(engine, value, images);
        for row in &mut rows {
            row.request_scope = scope.get();
        }
        rows
    })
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
    // Pi attaches display metadata to a trailing text segment.
    let text = if message["content"].is_array() {
        text
    } else {
        content_text(message.get("content"))
    };
    if !text.trim().is_empty() {
        rows.push(LineRow {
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
    let id = message["responseId"].as_str()
        .or_else(|| message["response_id"].as_str())
        .or_else(|| message["id"].as_str())
        .or_else(|| value["id"].as_str());
    super::append_response_usage(&mut rows, id, message);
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
