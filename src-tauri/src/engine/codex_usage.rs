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
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const FIRST_LINE_READ_LIMIT: u64 = 256 * 1024;
/// Private replay versions are addressable by history_base, never by thread.
pub(crate) const REPLAY_DIR: &str = ".ccgui-replay";

/// Historical readers accept compressed rollouts. The live tail and in-place
/// rewrites below still require a seekable, uncompressed JSONL file.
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

/// Rollout file of `thread_id` under a codex home: `sessions/**` first, then
/// the archived tree (`codex exec resume` keeps the original file where it
/// was written, whatever day that was).
pub(crate) fn rollout_path(home: &Path, thread_id: &str) -> Option<PathBuf> {
    // Codex thread ids are UUIDs. Requiring the complete id, including the
    // separator before it, prevents a truncated id from matching another
    // rollout whose filename merely ends with the same characters.
    uuid::Uuid::parse_str(thread_id).ok()?;
    if let Some(path) = state_db_rollout_path(home, thread_id) {
        if rollout_belongs_to_home(&path, home) && rollout_owner_matches(&path, thread_id) {
            return Some(path);
        }
    }
    let suffix = format!("-{thread_id}.jsonl");
    for root in [home.join("sessions"), home.join("archived_sessions")] {
        let mut stack = vec![root];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    if entry.file_name() != REPLAY_DIR {
                        stack.push(path);
                    }
                } else if path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("rollout-") && name.ends_with(&suffix))
                {
                    if rollout_owner_matches(&path, thread_id) {
                        return Some(path);
                    }
                }
            }
        }
    }
    None
}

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

/// Strict lookup for callers that may rewrite a rollout. Unlike usage tailing,
/// an ambiguous or stale identity must skip the rewrite instead of guessing.
pub(crate) fn rollout_path_for_rewrite(home: &Path, thread_id: &str) -> Option<PathBuf> {
    uuid::Uuid::parse_str(thread_id).ok()?;
    if let Some(recorded) = rewrite_record(home, thread_id).ok()? {
        let version = recorded
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| rollout_version_from_filename(name, thread_id))?;
        if recorded
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|dir| dir == REPLAY_DIR)
        {
            return None;
        }
        if rollout_belongs_to_home(&recorded, home) {
            return match std::fs::symlink_metadata(&recorded) {
                Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => {
                    rollout_rewrite_owner_matches(&recorded, thread_id).then_some(recorded)
                }
                Ok(_) => None,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    find_unique_rewrite_rollout(home, thread_id, Some(&version))
                }
                Err(_) => None,
            };
        }
        // A copied home can keep a database pointer into the old absolute
        // directory. Resolve only the same rollout version inside this home.
        return find_unique_rewrite_rollout(home, thread_id, Some(&version));
    }
    find_unique_rewrite_rollout(home, thread_id, None)
}

fn find_unique_rewrite_rollout(
    home: &Path,
    thread_id: &str,
    wanted: Option<&RolloutVersion>,
) -> Option<PathBuf> {
    let mut found = None;
    visit_rollouts(home, false, |path, thread, version| {
        if thread != thread_id {
            return Ok(());
        }
        let version = if thread == version {
            RolloutVersion::Initial
        } else {
            RolloutVersion::Rollout(version)
        };
        if wanted.is_some_and(|wanted| wanted != &version) {
            return Ok(());
        }
        if found.is_some() || !rollout_rewrite_owner_matches(&path, thread_id) {
            return Err("unverified or ambiguous Codex rollout".into());
        }
        found = Some(path);
        Ok(())
    })
    .ok()?;
    found
}

/// All lookups used for writes must agree about the files in scope. A
/// partial directory listing cannot prove uniqueness or absence of readers.
pub(crate) fn visit_rollouts(
    home: &Path,
    include_prefixes: bool,
    mut visit: impl FnMut(PathBuf, String, String) -> Result<(), String>,
) -> Result<(), String> {
    for root in [home.join("sessions"), home.join("archived_sessions")] {
        match root.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Ok(m) if m.is_dir() => {}
            _ => return Err("unverified Codex history directory".into()),
        }
        let mut stack = vec![root];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).map_err(|e| format!("list Codex history: {e}"))? {
                let entry = entry.map_err(|e| e.to_string())?;
                let kind = entry.file_type().map_err(|e| e.to_string())?;
                if kind.is_symlink() {
                    return Err("symlink in Codex history".into());
                }
                if kind.is_dir() {
                    if include_prefixes || entry.file_name() != REPLAY_DIR {
                        stack.push(entry.path());
                    }
                } else if let Some((thread, version)) =
                    rollout_file_ids(&entry.file_name().to_string_lossy())
                {
                    if !kind.is_file() {
                        return Err("unverified Codex history path".into());
                    }
                    visit(entry.path(), thread, version)?;
                }
            }
        }
    }
    Ok(())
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

/// Parse exactly the first record. For long instructions, skip unknown fields
/// with serde's streaming deserializer rather than truncating the header or
/// allocating the entire line. A blank first line must never select line two.
pub(crate) fn rollout_header(path: &Path) -> Option<RolloutHeader> {
    #[derive(serde::Deserialize)]
    struct Record {
        r#type: String,
        payload: RolloutHeader,
    }
    let mut reader = BufReader::new(File::open(path).ok()?);
    let mut line = Vec::new();
    let n = (&mut reader)
        .take(FIRST_LINE_READ_LIMIT)
        .read_until(b'\n', &mut line)
        .ok()?;
    let record: Record = if n as u64 == FIRST_LINE_READ_LIMIT && !line.ends_with(b"\n") {
        let length = n + reader.skip_until(b'\n').ok()?;
        reader.rewind().ok()?;
        serde_json::from_reader(reader.take(length as u64)).ok()?
    } else {
        serde_json::from_slice(&line).ok()?
    };
    (record.r#type == "session_meta").then_some(record.payload)
}

fn rollout_rewrite_owner_matches(path: &Path, thread_id: &str) -> bool {
    rollout_header(path).is_some_and(|header| header.id == thread_id)
}

fn first_line(path: &Path) -> Option<String> {
    let Ok(file) = File::open(path) else {
        return None;
    };
    let mut reader = std::io::BufReader::new(file).take(FIRST_LINE_READ_LIMIT);
    let mut line = String::new();
    if std::io::BufRead::read_line(&mut reader, &mut line).is_err() {
        return None;
    }
    Some(line)
}

fn rollout_belongs_to_home(path: &Path, home: &Path) -> bool {
    let Ok(path) = std::fs::canonicalize(path) else {
        return false;
    };
    ["sessions", "archived_sessions"].iter().any(|tree| {
        std::fs::canonicalize(home.join(tree))
            .map(|root| path.starts_with(root))
            .unwrap_or(false)
    })
}

fn rollout_owner_matches(path: &Path, thread_id: &str) -> bool {
    let Some(line) = first_line(path) else {
        return false;
    };
    if line.trim().is_empty() {
        return true;
    }
    let Ok(value) = serde_json::from_str::<Value>(&line) else {
        return false;
    };
    if value.get("type").and_then(Value::as_str) != Some("session_meta") {
        return true;
    }
    match value.pointer("/payload/id").and_then(Value::as_str) {
        Some(owner) => owner == thread_id,
        None => true,
    }
}

/// Codex's state DB stores the selected rollout path. This is authoritative
/// after `thread/revert`, which keeps the thread id stable but switches to a
/// new immutable `..._<rollout_id>.jsonl` file.
fn state_db_rollout_path(home: &Path, thread_id: &str) -> Option<PathBuf> {
    state_db_rollout_path_records(home, thread_id)
        .into_iter()
        .find(|path| path.is_file())
}

pub(crate) fn state_databases(home: &Path) -> std::io::Result<Vec<(u64, PathBuf)>> {
    let mut databases = Vec::new();
    for entry in std::fs::read_dir(home)? {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(version) = name
            .to_str()
            .and_then(|s| s.strip_prefix("state_"))
            .and_then(|s| s.strip_suffix(".sqlite"))
            .and_then(|s| s.parse::<u64>().ok())
        {
            databases.push((version, entry.path()));
        }
    }
    databases.sort_by_key(|(version, _)| std::cmp::Reverse(*version));
    Ok(databases)
}

/// For writes only the newest database is authoritative. Absence permits
/// unique filename lookup; busy, unreadable and incompatible do not.
fn rewrite_record(home: &Path, thread_id: &str) -> Result<Option<PathBuf>, ()> {
    use rusqlite::OptionalExtension;
    let dbs = state_databases(home).map_err(|_| ())?;
    let Some((version, path)) = dbs.first() else {
        return Ok(None);
    };
    if dbs.get(1).is_some_and(|(other, _)| other == version)
        || !path.symlink_metadata().is_ok_and(|m| m.is_file())
    {
        return Err(());
    }
    let conn =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|_| ())?;
    conn.busy_timeout(std::time::Duration::ZERO)
        .map_err(|_| ())?;
    let selected: Option<String> = conn
        .query_row(
            "SELECT rollout_path FROM threads WHERE id=?1",
            [thread_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|_| ())?;
    match selected {
        Some(path) if path.trim().is_empty() => Err(()),
        Some(path) => Ok(Some(PathBuf::from(path))),
        None => Ok(None),
    }
}

fn state_db_rollout_path_records(home: &Path, thread_id: &str) -> Vec<PathBuf> {
    let databases = state_databases(home).unwrap_or_default();
    let mut records = Vec::new();
    for (_, path) in databases {
        let Ok(conn) = rusqlite::Connection::open_with_flags(
            &path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        ) else {
            continue;
        };
        let selected: Option<String> = conn
            .query_row(
                "SELECT rollout_path FROM threads WHERE id=?1 LIMIT 1",
                rusqlite::params![thread_id],
                |row| row.get(0),
            )
            .ok();
        if let Some(selected) = selected.filter(|path| !path.trim().is_empty()) {
            let selected = PathBuf::from(selected);
            records.push(selected);
        }
    }
    records
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const T1: &str = "00000000-0000-0000-0000-000000000001";
    const T2: &str = "00000000-0000-0000-0000-000000000002";
    const T3: &str = "00000000-0000-0000-0000-000000000003";
    const T4: &str = "00000000-0000-0000-0000-000000000004";
    const T_MILLION: &str = "00000000-0000-0000-0000-000000100000";

    fn scratch(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("ccgui-codex-usage-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn record_line(input: i64, output: i64, total: i64) -> String {
        format!(
            "{}\n",
            serde_json::json!({
                "timestamp": "2026-09-11T01:00:00Z",
                "type": "token_usage_record",
                "payload": {
                    "thread_id": T1,
                    "usage": {
                        "input_tokens": input,
                        "cached_input_tokens": 400,
                        "cache_write_input_tokens": 500,
                        "output_tokens": output,
                        "total_tokens": total,
                    },
                    "turn_token_usage": { "input_tokens": input, "output_tokens": output },
                },
            })
        )
    }

    fn token_count_line(input: i64, output: i64, total: i64, window: i64) -> String {
        format!(
            "{}\n",
            serde_json::json!({
                "timestamp": "2026-09-11T01:00:00Z",
                "type": "event_msg",
                "payload": {
                    "type": "token_count",
                    "info": {
                        "total_token_usage": { "input_tokens": 900, "output_tokens": 900 },
                        "last_token_usage": {
                            "input_tokens": input,
                            "output_tokens": output,
                            "total_tokens": total,
                        },
                        "model_context_window": window,
                    },
                },
            })
        )
    }

    /// A tail over a rollout file the test appends to, like the CLI does.
    fn tail_over(dir: &Path, thread_id: &str) -> (UsageTail, PathBuf) {
        let day = dir.join("sessions").join("2026").join("09").join("11");
        std::fs::create_dir_all(&day).unwrap();
        let path = day.join(format!("rollout-2026-09-11T01-00-00-{thread_id}.jsonl"));
        std::fs::File::create(&path).unwrap();
        let tail = UsageTail::open_in(dir, thread_id).expect("tail opens");
        (tail, path)
    }

    fn append(path: &Path, text: &str) {
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        file.write_all(text.as_bytes()).unwrap();
        file.flush().unwrap();
    }

    #[test]
    fn response_ids_reach_the_live_step_reducer() {
        let dir = scratch("responses");
        let (mut tail, path) = tail_over(&dir, T1);
        for (id, output) in [("a", 9), ("b", 20), ("a", 10)] {
            let mut record: Value = serde_json::from_str(&record_line(1000, output, 1000 + output)).unwrap();
            record["payload"]["response_id"] = Value::from(id);
            append(&path, &format!("{record}\n"));
        }
        let reports = tail.poll();
        assert_eq!(reports.len(), 3);
        assert_eq!(reports[0]["usage_step_id"], "a");
        assert_eq!(reports[1]["usage_step_id"], "b");
        assert_eq!(reports[2]["usage_step_id"], "a");
        drop(tail);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn each_response_record_is_reported_once() {
        let dir = scratch("records");
        let (mut tail, path) = tail_over(&dir, T1);
        assert!(tail.poll().is_empty(), "nothing yet");

        append(&path, &record_line(1000, 40, 1040));
        append(&path, &record_line(2000, 60, 2060));
        let polled = tail.poll();
        assert_eq!(polled.len(), 2, "one report per response");
        assert_eq!(polled[0]["input_tokens"], 1000);
        assert_eq!(polled[0]["cached_input_tokens"], 400);
        assert_eq!(polled[0]["cache_write_input_tokens"], 500);
        assert_eq!(polled[1]["output_tokens"], 60);
        assert!(tail.poll().is_empty(), "already read");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// `codex exec resume` appends to the rollout the thread wrote the first
    /// time, so the file already holds every past response. One real thread's
    /// 47 MB rollout carried 771 records summing to 102M tokens; reading from
    /// byte 0 ledgered all of them again on every launch.
    #[test]
    fn history_already_in_the_rollout_is_not_reported() {
        let dir = scratch("resume");
        let day = dir.join("sessions").join("2026").join("09").join("11");
        std::fs::create_dir_all(&day).unwrap();
        let path = day.join(format!("rollout-2026-09-11T01-00-00-{T4}.jsonl"));
        std::fs::write(
            &path,
            format!(
                "{}{}",
                record_line(9_000, 500, 9_500),
                record_line(8_000, 400, 8_400)
            ),
        )
        .unwrap();

        let mut tail = UsageTail::open_in(&dir, T4).expect("tail opens");
        assert!(
            tail.poll().is_empty(),
            "earlier turns are not this run's usage"
        );

        append(&path, &record_line(1_000, 40, 1_040));
        let polled = tail.poll();
        assert_eq!(polled.len(), 1, "only what was appended after open");
        assert_eq!(polled[0]["input_tokens"], 1_000);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn adjacent_counts_repair_only_their_own_unmeasured_response() {
        let dir = scratch("missing-response");
        let (mut tail, path) = tail_over(&dir, T1);
        let record = |id| format!("{}\n", serde_json::json!({
            "type":"token_usage_record","payload":{"response_id":id,"turn_id":"t"}
        }));
        append(&path, &record("a"));
        append(&path, &token_count_line(100, 10, 110, 1000));
        append(&path, &token_count_line(100, 10, 110, 1000));
        append(&path, &record("b"));
        let reports = tail.poll();
        assert_eq!(reports.len(), 2);
        assert_eq!(reports[0]["usage_step_id"], "a");
        assert_eq!(reports[0]["output_tokens"], 10);
        assert_eq!(reports[1]["usage_step_id"], "b");
        assert!(!has_response_counters(&reports[1]));
        append(&path, &token_count_line(100, 20, 120, 0));
        let reports = tail.poll();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0]["usage_step_id"], "b");
        assert_eq!(reports[0]["output_tokens"], 20);
        assert_eq!(reports[0]["model_context_window"], 1000);
        append(&path, &record("c"));
        append(&path, "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\"}}\n");
        append(&path, &token_count_line(100, 30, 130, 1000));
        let reports = tail.poll();
        assert_eq!(reports.len(), 1);
        assert!(!has_response_counters(&reports[0]));
        drop(tail);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn repeated_token_counts_do_not_become_reports() {
        let dir = scratch("counts");
        let (mut tail, path) = tail_over(&dir, T2);
        append(&path, &token_count_line(500, 10, 510, 258_400));
        append(&path, &token_count_line(500, 10, 510, 258_400));
        assert!(
            tail.poll().is_empty(),
            "token_count is a window update, not a report"
        );
        assert_eq!(tail.context_window, Some(258_400));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_record_carries_the_window_and_a_half_written_line_waits() {
        let dir = scratch("window");
        let (mut tail, path) = tail_over(&dir, T3);
        append(&path, &token_count_line(1, 1, 2, 258_400));
        let line = record_line(700, 30, 730);
        append(&path, &line[..line.len() - 6]);
        assert!(tail.poll().is_empty(), "partial line is not a report");

        append(&path, &line[line.len() - 6..]);
        let polled = tail.poll();
        assert_eq!(polled.len(), 1);
        assert_eq!(polled[0]["total_tokens"], 730);
        assert_eq!(polled[0]["model_context_window"], 258_400);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn following_token_count_attaches_one_million_window_without_double_billing() {
        let dir = scratch("million");
        let (mut tail, path) = tail_over(&dir, T_MILLION);
        append(&path, &record_line(89_000, 1_000, 90_000));
        append(&path, &token_count_line(89_000, 1_000, 90_000, 1_000_000));
        let reports = tail.poll();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0]["model_context_window"], 1_000_000);
        assert!(tail.poll().is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_rollout_is_found_by_thread_id_in_any_day() {
        let dir = scratch("lookup");
        let day = dir.join("sessions").join("2026").join("01").join("02");
        std::fs::create_dir_all(&day).unwrap();
        let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
        let wanted = day.join(format!("rollout-2026-01-02T03-04-05-{thread}.jsonl"));
        std::fs::write(&wanted, "").unwrap();
        std::fs::write(day.join("rollout-2026-01-02T03-04-05-other.jsonl"), "").unwrap();
        assert_eq!(rollout_path(&dir, thread), Some(wanted));
        assert_eq!(rollout_path(&dir, &thread[..8]), None);
        assert_eq!(rollout_path(&dir, "missing"), None);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn reverted_thread_uses_the_state_db_selected_rollout() {
        let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
        let mut homes = Vec::new();
        let mut selected = Vec::new();
        for tag in ["home-a", "home-b"] {
            let home = scratch(tag);
            let day = home.join("sessions/2026/01/02");
            std::fs::create_dir_all(&day).unwrap();
            std::fs::write(
                day.join(format!("rollout-2026-01-02T03-04-05-{thread}.jsonl")),
                "{}\n",
            )
            .unwrap();
            let reverted = day.join(format!(
                "rollout-2026-01-02T03-05-00-{thread}_01a20d5d-9999-7000-8000-000000000001.jsonl"
            ));
            std::fs::write(&reverted, "{}\n").unwrap();
            {
                let conn = rusqlite::Connection::open(home.join("state_7.sqlite")).unwrap();
                conn.execute(
                    "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL)",
                    [],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO threads (id, rollout_path) VALUES (?1, ?2)",
                    rusqlite::params![thread, reverted.to_string_lossy()],
                )
                .unwrap();
            }
            selected.push(reverted);
            homes.push(home);
        }
        for (home, expected) in homes.iter().zip(&selected) {
            assert_eq!(rollout_path(home, thread).as_ref(), Some(expected));
        }
        for home in homes {
            std::fs::remove_dir_all(home).ok();
        }
    }

    #[test]
    fn stale_cross_home_state_pointer_does_not_escape_the_selected_home() {
        let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
        let home_a = scratch("stale-a");
        let home_b = scratch("stale-b");
        let make = |home: &Path| {
            let day = home.join("sessions/2026/01/02");
            std::fs::create_dir_all(&day).unwrap();
            let path = day.join(format!("rollout-2026-01-02T03-04-05-{thread}.jsonl"));
            std::fs::write(
                &path,
                format!(
                    "{}\n",
                    serde_json::json!({"type":"session_meta","payload":{"id":thread}})
                ),
            )
            .unwrap();
            path
        };
        let path_a = make(&home_a);
        let path_b = make(&home_b);
        {
            let conn = rusqlite::Connection::open(home_b.join("state_7.sqlite")).unwrap();
            conn.execute(
                "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO threads (id, rollout_path) VALUES (?1, ?2)",
                rusqlite::params![thread, path_a.to_string_lossy()],
            )
            .unwrap();
        }
        assert_eq!(rollout_path(&home_b, thread), Some(path_b));
        std::fs::remove_dir_all(home_a).ok();
        std::fs::remove_dir_all(home_b).ok();
    }

    #[test]
    fn state_pointer_with_a_mismatched_file_header_is_rejected() {
        let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
        let other = "01a20d5d-9999-7000-8000-000000000099";
        let home = scratch("wrong-header");
        let day = home.join("sessions/2026/01/02");
        std::fs::create_dir_all(&day).unwrap();
        let path = day.join(format!("rollout-2026-01-02T03-04-05-{thread}.jsonl"));
        std::fs::write(
            &path,
            format!(
                "{}\n",
                serde_json::json!({"type":"session_meta","payload":{"id":other}})
            ),
        )
        .unwrap();
        {
            let conn = rusqlite::Connection::open(home.join("state_7.sqlite")).unwrap();
            conn.execute(
                "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO threads (id, rollout_path) VALUES (?1, ?2)",
                rusqlite::params![thread, path.to_string_lossy()],
            )
            .unwrap();
        }
        assert_eq!(rollout_path(&home, thread), None);
        std::fs::remove_dir_all(home).ok();
    }

    #[test]
    fn rewrite_lookup_requires_a_session_meta_identity_on_the_first_line() {
        let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
        let other = "01a20d5d-9999-7000-8000-000000000099";
        let real = format!(
            "{}\n",
            serde_json::json!({"type":"session_meta","payload":{"id":other}})
        );
        for (tag, prefix) in [
            ("blank", "\n".to_string()),
            ("object", "{}\n".to_string()),
            (
                "missing-id",
                "{\"type\":\"session_meta\",\"payload\":{}}\n".to_string(),
            ),
        ] {
            let home = scratch(&format!("strict-header-{tag}"));
            let day = home.join("sessions/2026/01/02");
            std::fs::create_dir_all(&day).unwrap();
            let path = day.join(format!("rollout-2026-01-02T03-04-05-{thread}.jsonl"));
            std::fs::write(&path, format!("{prefix}{real}")).unwrap();
            {
                let conn = rusqlite::Connection::open(home.join("state_7.sqlite")).unwrap();
                conn.execute(
                    "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL)",
                    [],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO threads (id, rollout_path) VALUES (?1, ?2)",
                    rusqlite::params![thread, path.to_string_lossy()],
                )
                .unwrap();
            }

            assert_eq!(rollout_path(&home, thread), Some(path.clone()));
            assert_eq!(rollout_path_for_rewrite(&home, thread), None, "{tag}");
            std::fs::remove_dir_all(home).ok();
        }
    }

    #[test]
    fn rewrite_lookup_keeps_the_revert_version_when_a_home_is_copied() {
        let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
        let rollout_id = "01a20d5d-9999-7000-8000-000000000001";
        let home_a = scratch("copy-version-a");
        let home_b = scratch("copy-version-b");
        let make = |home: &Path| {
            let day = home.join("sessions/2026/01/02");
            std::fs::create_dir_all(&day).unwrap();
            let ordinary = day.join(format!("rollout-2026-01-02T03-04-05-{thread}.jsonl"));
            let reverted = day.join(format!(
                "rollout-2026-01-02T03-05-00-{thread}_{rollout_id}.jsonl"
            ));
            let meta = format!(
                "{}\n",
                serde_json::json!({"type":"session_meta","payload":{"id":thread}})
            );
            std::fs::write(&ordinary, &meta).unwrap();
            std::fs::write(&reverted, &meta).unwrap();
            (ordinary, reverted)
        };
        let (_ordinary_a, reverted_a) = make(&home_a);
        let (ordinary_b, reverted_b) = make(&home_b);
        {
            let conn = rusqlite::Connection::open(home_b.join("state_7.sqlite")).unwrap();
            conn.execute(
                "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO threads (id, rollout_path) VALUES (?1, ?2)",
                rusqlite::params![thread, reverted_a.to_string_lossy()],
            )
            .unwrap();
        }

        assert_eq!(
            rollout_path_for_rewrite(&home_b, thread),
            Some(reverted_b.clone())
        );
        std::fs::remove_file(&reverted_b).unwrap();
        assert_eq!(
            rollout_path_for_rewrite(&home_b, thread),
            None,
            "a stale revert pointer must not fall back to the pre-revert rollout"
        );
        assert!(ordinary_b.exists());
        std::fs::remove_dir_all(home_a).ok();
        std::fs::remove_dir_all(home_b).ok();
    }
}
