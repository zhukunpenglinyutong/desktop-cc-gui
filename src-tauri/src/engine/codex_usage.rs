//! Live token usage for `codex exec` runs.
//!
//! The exec JSON stream (thread.started / turn.* / item.*) carries no usage
//! while a turn runs: the only usage in it arrives with `turn.completed`, so
//! a codex turn that chats for an hour used to show up only once it ended.
//! The CLI does report usage as it goes — into its own session log under
//! `$CODEX_HOME/sessions/<y>/<m>/<d>/rollout-<ts>-<thread_id>.jsonl` — so the
//! stdout reader tails that file and injects `usage` events into the run.
//!
//! The log also carries `token_count` snapshots, which repeat the same
//! numbers until the next response and therefore only feed the context
//! window; `token_usage_record` is the once-per-response report this tail
//! emits, so a turn's usage is the sum of its records.
//!
//! The tail starts at the file's end: `codex exec resume` appends to the
//! rollout the thread wrote the first time, so byte 0 is the thread's whole
//! history — reading from there ledgers every past response again on every
//! launch.

use serde_json::Value;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

mod lookup;
mod ownership;
mod state;

pub(crate) use lookup::{rollout_path, rollout_path_for_rewrite, visit_rollouts, REPLAY_DIR};
pub(crate) use ownership::rollout_header;
pub(crate) use state::state_databases;

/// Rollout identity encoded in Codex's filename. The initial rollout reuses
/// the thread id; reverts and forks append a distinct rollout id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RolloutVersion {
    Initial,
    Rollout(String),
}

fn rollout_file_ids(name: &str) -> Option<(String, String)> {
    let core = name.strip_prefix("rollout-")?.strip_suffix(".jsonl")?;
    if core.len() < 21 || core.as_bytes().get(19) != Some(&b'-') {
        return None;
    }
    let ids = &core[20..];
    let (thread_id, rollout_id) = ids.split_once('_').unwrap_or((ids, ids));
    uuid::Uuid::parse_str(thread_id).ok()?;
    uuid::Uuid::parse_str(rollout_id).ok()?;
    Some((thread_id.to_string(), rollout_id.to_string()))
}

pub(crate) fn rollout_version_from_filename(name: &str, thread_id: &str) -> Option<RolloutVersion> {
    let (file_thread, rollout_id) = rollout_file_ids(name)?;
    if file_thread != thread_id {
        return None;
    }
    Some(if rollout_id == thread_id {
        RolloutVersion::Initial
    } else {
        RolloutVersion::Rollout(rollout_id)
    })
}

pub(crate) fn rollout_id_from_path(path: &Path, thread_id: &str) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    match rollout_version_from_filename(name, thread_id)? {
        RolloutVersion::Initial => Some(thread_id.to_string()),
        RolloutVersion::Rollout(id) => Some(id),
    }
}

#[derive(serde::Deserialize)]
pub(crate) struct HistoryBase {
    pub thread_id: String,
    pub end_byte_offset: u64,
}

#[derive(serde::Deserialize)]
pub(crate) struct RolloutHeader {
    pub id: String,
    pub history_base: Option<HistoryBase>,
}

/// Historical readers accept compressed rollouts. The live tail and in-place
/// rewrites still require a seekable, uncompressed JSONL file.
pub(crate) fn rollout_stem(name: &str) -> Option<&str> {
    let name = name.strip_prefix("rollout-")?;
    name.strip_suffix(".jsonl")
        .or_else(|| name.strip_suffix(".jsonl.zst"))
        .filter(|stem| !stem.is_empty())
}

pub(crate) fn compressed_rollout(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(".jsonl.zst"))
}

/// During in-place compression both files can be visible. Only suppress the
/// compressed sibling of a discovered plain log in the exact same directory.
pub(crate) fn prefer_plain_rollouts<T>(files: &mut Vec<T>, path: impl Fn(&T) -> &Path) {
    if !files.iter().any(|f| compressed_rollout(path(f))) {
        return;
    }
    let plain: std::collections::HashSet<_> = files
        .iter()
        .map(&path)
        .filter(|p| !compressed_rollout(p))
        .map(Path::to_owned)
        .collect();
    files.retain(|f| !compressed_rollout(path(f)) || !plain.contains(&path(f).with_extension("")));
}

/// Empty snapshots can accompany a window update. They are not evidence
/// that an already measured response used zero tokens.
pub(crate) fn has_response_counters(usage: &Value) -> bool {
    ["input_tokens", "cached_input_tokens", "cache_write_input_tokens", "output_tokens", "total_tokens"]
        .iter()
        .any(|key| usage[*key].is_u64())
}

/// One run's rollout tail: the byte offset already read plus the newest
/// context window seen (records do not carry one themselves).
#[derive(Debug)]
pub struct UsageTail {
    file: File,
    offset: u64,
    context_window: Option<i64>,
    /// A record without usage can be completed by its adjacent token_count,
    /// including when the two lines arrive in separate polls.
    pending_response: Option<(String, Option<String>)>,
}

impl UsageTail {
    /// Open the rollout backing `thread_id`, reporting only what the CLI
    /// appends from here on. None until the CLI has created the file, so
    /// callers retry while the run streams.
    pub fn open(thread_id: &str) -> Option<Self> {
        let home = crate::engine::codex_home();
        Self::open_in(&home, thread_id)
    }

    fn open_in(home: &Path, thread_id: &str) -> Option<Self> {
        let mut file = File::open(rollout_path(home, thread_id)?).ok()?;
        // Anything already in the file belongs to earlier turns — a resumed
        // thread's rollout carries the entire thread. Start where the CLI
        // will write next; a half-written trailing line fails to parse and is
        // skipped, so starting mid-line costs nothing.
        let offset = file.seek(SeekFrom::End(0)).ok()?;
        Some(Self {
            file,
            offset,
            context_window: None,
            pending_response: None,
        })
    }

    /// Usage reports appended since the previous call, oldest first. A partial
    /// trailing line stays unread until the CLI finishes writing it.
    pub fn poll(&mut self) -> Vec<Value> {
        let mut out: Vec<Value> = Vec::new();
        if self.file.seek(SeekFrom::Start(self.offset)).is_err() {
            return out;
        }
        let mut text = String::new();
        if self.file.read_to_string(&mut text).is_err() {
            return out;
        }
        let Some(last_newline) = text.rfind('\n') else {
            return out;
        };
        self.offset += last_newline as u64 + 1;
        for line in text[..last_newline].lines() {
            let previous_window = self.context_window;
            if let Some(usage) = self.line_usage(line) {
                // One read may contain both the boundary and its counters.
                // Consume only one generation span for that response.
                if let Some(last) = out.last_mut().filter(|last| {
                    !has_response_counters(last)
                        && last["usage_step_id"].is_string()
                        && last["usage_step_id"] == usage["usage_step_id"]
                }) {
                    *last = usage;
                    continue;
                }
                out.push(usage);
            } else if self.context_window != previous_window {
                // token_count commonly follows its response record. Carry the
                // newly reported window (including 1M) with that same response.
                if let (Some(window), Some(last)) = (self.context_window, out.last_mut()) {
                    if let Some(object) = last.as_object_mut() {
                        object.insert("model_context_window".into(), Value::from(window));
                    }
                }
            }
        }
        out
    }

    /// Usage one rollout line reported, if any.
    fn line_usage(&mut self, line: &str) -> Option<Value> {
        let pending = self.pending_response.take();
        let value: Value = serde_json::from_str(line).ok()?;
        match value.get("type").and_then(Value::as_str)? {
            // One per model response: the response's own tokens, so a turn's
            // usage is the sum of its records.
            "token_usage_record" => {
                let payload = value.get("payload")?;
                let measured = has_response_counters(&payload["usage"]);
                let mut usage = if measured {
                    self.with_window(&payload["usage"])
                } else {
                    serde_json::json!({})
                };
                if let Some(id) = payload["response_id"].as_str().filter(|id| !id.is_empty()) {
                    usage["usage_step_id"] = Value::from(id);
                    if !measured {
                        self.pending_response = Some((
                            id.to_owned(), payload["turn_id"].as_str().map(str::to_owned),
                        ));
                    }
                }
                Some(usage)
            }
            // A repeated count only updates the window. Use counters exactly
            // once when the preceding identified record supplied none.
            "event_msg" => {
                let payload = value.get("payload")?;
                if payload.get("type").and_then(Value::as_str) != Some("token_count") {
                    return None;
                }
                self.context_window = payload
                    .get("info")
                    .and_then(|info| info.get("model_context_window"))
                    .and_then(Value::as_i64)
                    .filter(|window| *window > 0)
                    .or(self.context_window);
                let (id, turn) = pending?;
                let last = &payload["info"]["last_token_usage"];
                if turn.as_deref().zip(payload["turn_id"].as_str()).is_some_and(|(a, b)| a != b)
                    || !has_response_counters(last)
                {
                    return None;
                }
                let mut usage = self.with_window(last);
                usage["usage_step_id"] = Value::from(id);
                Some(usage)
            }
            _ => None,
        }
    }

    /// Stamp the newest reported window onto a report: records carry none,
    /// and the context meter needs the denominator.
    pub(super) fn with_window(&self, usage: &Value) -> Value {
        let mut usage = usage.clone();
        if let (Some(window), Some(object)) = (self.context_window, usage.as_object_mut()) {
            object
                .entry("model_context_window")
                .or_insert(Value::from(window));
        }
        usage
    }
}

#[cfg(test)]
mod tests;
