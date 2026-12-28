//! Live per-run activity facts for the run-status "what is happening now"
//! panel.
//!
//! The streamed events already tell the UI *what* the model produced; they do
//! not tell it *when the CLI last said anything*, whether a response stream is
//! open with nothing visible yet (a thinking block with omitted display), or
//! why a retry happened. This module records those facts as a side effect of
//! the reader's own dispatch, and the frontend pulls a snapshot through
//! `run_activity` — once a second, and only while the panel is open — so the
//! hot streaming path gains a map lookup per event and no extra IPC traffic.
//!
//! Entries are keyed by run id, created on first observation and dropped
//! when the run's reader context goes away ([`end`]). A hard cap evicts the
//! least recently touched entry, so a leaked run can never grow the map.

use super::events::EngineEvent;
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

const MAX_RUNS: usize = 128;
const MAX_RETRIES: usize = 20;
const MAX_TOOLS: usize = 32;
const MAX_DETAIL_CHARS: usize = 160;
const MAX_MESSAGE_CHARS: usize = 400;

static RUNS: LazyLock<Mutex<HashMap<String, RunActivity>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// A tool call the engine announced and has not reported a result for yet.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolActivity {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    pub since_ms: i64,
    /// Short human hint from the arguments (command, description, path).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// One provider retry the CLI announced during this run.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RetryActivity {
    pub at_ms: i64,
    pub attempt: u64,
    pub max: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// network | rate_limit | overloaded | server | auth | client | unknown
    pub category: &'static str,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunActivity {
    pub run_id: String,
    pub engine: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    pub started_at_ms: i64,
    /// Last raw line the CLI wrote to stdout, parsed or not (process engines
    /// only; host-transport engines leave it unset).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_output_at_ms: Option<i64>,
    /// Last engine event the host understood, and its coarse kind.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_event_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_event: Option<&'static str>,
    /// A model response stream is open (engine-reported start marker).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_since_ms: Option<i64>,
    /// First content of the open response arrived (delta/thinking/block).
    pub response_has_output: bool,
    /// Content block of the open response: thinking | text | tool_input | other.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block_since_ms: Option<i64>,
    pub tools: Vec<ToolActivity>,
    pub retries: Vec<RetryActivity>,
    /// Inside a provider-retry backoff right now.
    pub retrying: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compacting_since_ms: Option<i64>,
    /// A question card is waiting for the user's answer.
    pub awaiting_user: bool,
    /// Background tasks the CLI reported as still running.
    pub background_tasks: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_warn: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_warn_at_ms: Option<i64>,
    /// Snapshot time on the host clock, so elapsed values need no second
    /// clock on the consumer side.
    pub now_ms: i64,
    #[serde(skip)]
    touched_ms: i64,
    #[serde(skip)]
    pending_tool_permissions: std::collections::HashSet<String>,
}

impl RunActivity {
    fn new(run_id: &str, engine: &str, now: i64) -> Self {
        Self {
            run_id: run_id.to_string(),
            engine: engine.to_string(),
            pid: None,
            started_at_ms: now,
            last_output_at_ms: None,
            last_event_at_ms: None,
            last_event: None,
            response_since_ms: None,
            response_has_output: false,
            block: None,
            block_since_ms: None,
            tools: Vec::new(),
            retries: Vec::new(),
            retrying: false,
            compacting_since_ms: None,
            awaiting_user: false,
            background_tasks: 0,
            last_warn: None,
            last_warn_at_ms: None,
            now_ms: now,
            touched_ms: now,
            pending_tool_permissions: std::collections::HashSet::new(),
        }
    }

    fn event(&mut self, kind: &'static str, now: i64) {
        self.last_event = Some(kind);
        self.last_event_at_ms = Some(now);
    }

    /// The open model response (and its content block) is over.
    fn close_response(&mut self) {
        self.response_since_ms = None;
        self.block = None;
        self.block_since_ms = None;
    }

    fn content(&mut self, kind: &'static str, now: i64) {
        self.event(kind, now);
        self.response_has_output = true;
        // A content event means the re-issued request succeeded.
        self.retrying = false;
    }

    /// Apply one engine event. Kept free of the global lock so it is unit
    /// testable on a plain value.
    fn apply(&mut self, event: &EngineEvent, now: i64) {
        self.touched_ms = now;
        match event {
            EngineEvent::Delta(_) | EngineEvent::CodexDelta { .. } => {
                self.content("text", now);
            }
            EngineEvent::CodexMessage { .. } => self.content("message", now),
            EngineEvent::CodexItemMetadata { .. } => {}
            EngineEvent::Thinking(_) => {
                self.content("thinking", now);
            }
            EngineEvent::Generation { active: true } => {
                self.response_since_ms = Some(now);
                self.response_has_output = false;
                self.block = None;
                self.block_since_ms = None;
                self.event("response_start", now);
            }
            EngineEvent::Generation { active: false } => {
                self.close_response();
                self.event("response_end", now);
            }
            EngineEvent::Block { kind: Some(kind) } => {
                self.block = Some(kind);
                self.block_since_ms = Some(now);
                self.content("block", now);
            }
            EngineEvent::Block { kind: None } => {
                self.block = None;
                self.block_since_ms = None;
                self.event("block_end", now);
            }
            EngineEvent::Message {
                role,
                text,
                args,
                result,
                patch,
                tool_call_id,
                ..
            } => {
                if role == "tool" {
                    self.tool_activity(
                        tool_call_id.as_deref(),
                        text,
                        args.as_ref(),
                        result.is_some(),
                        *patch,
                        now,
                    );
                } else {
                    self.content("message", now);
                }
            }
            // A usage report ends the response, as it closes reader.rs's
            // genMs window: pi / omp mark only the start (message_start) and
            // report usage at message_end, so without this the response
            // would stay "open" through every tool the run then executes.
            EngineEvent::Usage(_) => {
                self.close_response();
                self.event("usage", now);
            }
            EngineEvent::ToolSettled { name, tool_call_id } => {
                self.finish_tool(tool_call_id.as_deref(), name);
                self.content("tool_result", now);
            }
            _ => self.apply_status(event, now),
        }
    }

    fn apply_status(&mut self, event: &EngineEvent, now: i64) {
        match event {
            EngineEvent::Retry {
                attempt,
                max,
                message,
            } => {
                self.retry(*attempt, *max, message, now);
            }
            EngineEvent::Warn(message) => {
                self.event("warn", now);
                self.last_warn = Some(truncate(message, MAX_MESSAGE_CHARS));
                self.last_warn_at_ms = Some(now);
            }
            EngineEvent::Compaction { active, .. } => {
                self.event("compaction", now);
                self.compacting_since_ms = if *active { Some(now) } else { None };
            }
            EngineEvent::Question { .. } => {
                self.event("question", now);
                self.awaiting_user = true;
            }
            EngineEvent::QuestionSettled { request_id } => {
                self.event("question_settled", now);
                if !self.pending_tool_permissions.remove(request_id) {
                    self.awaiting_user = false;
                }
            }
            EngineEvent::BackgroundTasks { pending } => {
                self.background_tasks = *pending;
            }
            EngineEvent::Done { .. } => {
                self.event("done", now);
                self.close_response();
                self.retrying = false;
                self.compacting_since_ms = None;
                self.awaiting_user = false;
                self.pending_tool_permissions.clear();
                self.tools.clear();
            }
            EngineEvent::Error(_) => {
                self.event("error", now);
                self.retrying = false;
            }
            // Session bookkeeping, model reports, plan/permission frames:
            // the CLI spoke, but none of it changes what the run is doing.
            _ => self.event("other", now),
        }
    }

    fn tool_activity(
        &mut self,
        id: Option<&str>,
        text: &str,
        args: Option<&Value>,
        finished: bool,
        patch: bool,
        now: i64,
    ) {
        if finished {
            self.finish_tool(id, text);
            self.content("tool_result", now);
        } else if patch {
            self.patch_tool(id, text, args);
            self.content("tool_call", now);
        } else {
            self.start_tool(id, text, args, now);
            self.content("tool_call", now);
        }
    }

    fn retry(&mut self, attempt: u64, max: u64, message: &str, now: i64) {
        self.event("retry", now);
        if attempt == 0 {
            self.retrying = false;
            return;
        }
        self.retrying = true;
        // The response that failed is over; the next one opens anew.
        self.close_response();
        let (status, category) = classify_retry(message);
        self.retries.push(RetryActivity {
            at_ms: now,
            attempt,
            max,
            status,
            category,
            message: truncate(message, MAX_MESSAGE_CHARS),
        });
        if self.retries.len() > MAX_RETRIES {
            let excess = self.retries.len() - MAX_RETRIES;
            self.retries.drain(..excess);
        }
    }

    fn start_tool(&mut self, id: Option<&str>, name: &str, args: Option<&Value>, now: i64) {
        if let Some(id) = id {
            if let Some(tool) = self.tools.iter_mut().find(|t| t.id.as_deref() == Some(id)) {
                if let Some(detail) = args.and_then(tool_detail) {
                    tool.detail = Some(detail);
                }
                return;
            }
        }
        self.tools.push(ToolActivity {
            id: id.map(str::to_string),
            name: name.to_string(),
            since_ms: now,
            detail: args.and_then(tool_detail),
        });
        if self.tools.len() > MAX_TOOLS {
            self.tools.remove(0);
        }
    }

    fn patch_tool(&mut self, id: Option<&str>, name: &str, args: Option<&Value>) {
        let Some(detail) = args.and_then(tool_detail) else {
            return;
        };
        if let Some(tool) = self.find_tool(id, name) {
            self.tools[tool].detail = Some(detail);
        }
    }

    fn finish_tool(&mut self, id: Option<&str>, name: &str) {
        if let Some(tool) = self.find_tool(id, name) {
            self.tools.remove(tool);
        }
    }

    /// The call this event settles: by the engine's id when it reports one,
    /// else the oldest open call of the same name (the frontend's own
    /// pairing rule for id-less engines).
    fn find_tool(&self, id: Option<&str>, name: &str) -> Option<usize> {
        if let Some(id) = id {
            if let Some(index) = self.tools.iter().position(|t| t.id.as_deref() == Some(id)) {
                return Some(index);
            }
        }
        self.tools.iter().position(|t| t.name == name)
    }
}

fn truncate(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

/// One-line hint from a tool's arguments: what the user would want to know
/// about a long-running call (which command, which subagent task, which file).
fn tool_detail(args: &Value) -> Option<String> {
    let obj = args.as_object()?;
    for key in [
        "description",
        "command",
        "cmd",
        "prompt",
        "file_path",
        "path",
        "filePath",
        "pattern",
        "query",
        "url",
    ] {
        if let Some(text) = obj.get(key).and_then(Value::as_str) {
            if let Some(line) = text.lines().map(str::trim).find(|l| !l.is_empty()) {
                return Some(truncate(line, MAX_DETAIL_CHARS));
            }
        }
        if let Some(parts) = obj.get(key).and_then(Value::as_array) {
            let joined = parts
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" ");
            if !joined.trim().is_empty() {
                return Some(truncate(&joined, MAX_DETAIL_CHARS));
            }
        }
    }
    None
}

/// Classify a provider retry from the CLI's own wording into the question
/// the user actually asks: is it my network, or is the service struggling?
/// Every engine words its retry differently (claude `API error (HTTP 529:
/// overloaded_error)`, codex `Reconnecting... 1/5 (stream disconnected …)`,
/// omp / opencode provider messages), so this reads the text rather than a
/// per-engine field. An HTTP status always wins over keywords: a status means
/// the request reached the service.
pub(crate) fn classify_retry(message: &str) -> (Option<u16>, &'static str) {
    static STATUS: LazyLock<Option<regex::Regex>> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)\b(?:http|status(?:\s*code)?)[\s:=(]*([1-5]\d\d)\b").ok()
    });
    let status = STATUS
        .as_ref()
        .and_then(|re| re.captures(message))
        .and_then(|caps| caps.get(1))
        .and_then(|m| m.as_str().parse::<u16>().ok());
    if let Some(code) = status {
        let category = match code {
            429 => "rate_limit",
            529 => "overloaded",
            401 | 403 => "auth",
            500..=599 => {
                if contains_any(&message.to_lowercase(), &["overloaded"]) {
                    "overloaded"
                } else {
                    "server"
                }
            }
            _ => "client",
        };
        return (Some(code), category);
    }
    let lower = message.to_lowercase();
    let category = if contains_any(&lower, &["overloaded"]) {
        "overloaded"
    } else if contains_any(
        &lower,
        &["rate limit", "rate_limit", "too many requests", "quota"],
    ) {
        "rate_limit"
    } else if contains_any(
        &lower,
        &[
            "unauthorized",
            "authentication",
            "invalid api key",
            "invalid x-api-key",
            "forbidden",
        ],
    ) {
        "auth"
    } else if contains_any(
        &lower,
        &[
            "internal server error",
            "server_error",
            "api_error",
            "server error",
            "bad gateway",
            "service unavailable",
            "gateway timeout",
        ],
    ) {
        "server"
    } else if contains_any(
        &lower,
        &[
            "econnreset",
            "econnrefused",
            "etimedout",
            "enotfound",
            "eai_again",
            "enetunreach",
            "socket",
            "network",
            "connection",
            "disconnected",
            "timed out",
            "timeout",
            "fetch failed",
            "tls",
            "certificate",
            "dns",
            "stream",
            "reconnecting",
        ],
    ) {
        "network"
    } else {
        "unknown"
    };
    (None, category)
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

fn with_entry(run_id: &str, engine: &str, now: i64, f: impl FnOnce(&mut RunActivity)) {
    let Ok(mut runs) = RUNS.lock() else {
        return;
    };
    if let Some(entry) = runs.get_mut(run_id) {
        f(entry);
        return;
    }
    if runs.len() >= MAX_RUNS {
        if let Some(oldest) = runs
            .iter()
            .min_by_key(|(_, entry)| entry.touched_ms)
            .map(|(key, _)| key.clone())
        {
            runs.remove(&oldest);
        }
    }
    let mut entry = RunActivity::new(run_id, engine, now);
    f(&mut entry);
    runs.insert(run_id.to_string(), entry);
}

/// A process run started: record its pid (shown in the panel so the user can
/// find the CLI in their own process tools).
pub(crate) fn begin(run_id: &str, engine: &str, pid: u32) {
    let now = now_ms();
    with_entry(run_id, engine, now, |entry| {
        entry.pid = Some(pid);
        entry.touched_ms = now;
    });
}

/// The CLI wrote a stdout line (parsed or not).
pub(crate) fn output(run_id: &str, engine: &str) {
    let now = now_ms();
    with_entry(run_id, engine, now, |entry| {
        entry.last_output_at_ms = Some(now);
        entry.touched_ms = now;
    });
}

/// The reader dispatched an engine event for this run.
pub(crate) fn observe(run_id: &str, engine: &str, event: &EngineEvent) {
    let now = now_ms();
    with_entry(run_id, engine, now, |entry| entry.apply(event, now));
}

pub(crate) fn tool_permission_requested(run_id: &str, engine: &str, request_id: &str) {
    let now = now_ms();
    with_entry(run_id, engine, now, |entry| {
        entry.event("question", now);
        entry
            .pending_tool_permissions
            .insert(request_id.to_string());
    });
}

/// The run's reader context is gone: nothing will update this entry again.
pub(crate) fn end(run_id: &str) {
    if let Ok(mut runs) = RUNS.lock() {
        runs.remove(run_id);
    }
}

/// Snapshots of the runs among `run_ids` the host still tracks.
pub(crate) fn snapshot(run_ids: &[String]) -> Vec<RunActivity> {
    let now = now_ms();
    let Ok(runs) = RUNS.lock() else {
        return Vec::new();
    };
    run_ids
        .iter()
        .filter_map(|id| runs.get(id))
        .map(|entry| {
            let mut copy = entry.clone();
            copy.now_ms = now;
            copy.awaiting_user |= !copy.pending_tool_permissions.is_empty();
            copy
        })
        .collect()
}

#[cfg(test)]
mod tests;
