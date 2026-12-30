use super::{
    flush_text, fold_rows, image_field, normalize_extracted_row, HashSet, ImageMode, LineRow,
    LineRows, ParsedSession, Path, RowImages, ScanAcc, ScanSummary, Value,
};
use std::io::Read;
use std::path::PathBuf;

/// OpenCode stores one session as a JSON tree under `<data>/storage/`:
/// `session/<projectId>/<sessionId>.json` (metadata: id, directory, title,
/// time), `message/<sessionId>/<messageId>.json` (role, time, model), and
/// `part/<messageId>/<partId>.json` (text / reasoning / tool / step-finish).
/// Shapes verified against ~/.local/share/opencode/storage (opencode 1.1.16)
/// and the reference delete path (commands_opencode_catalog.rs removes
/// `storage/<parent>/<id>[.json]`). The db row points at the session
/// metadata file; everything else hangs off it.
pub(super) fn opencode_storage_root(session_meta: &Path) -> Option<PathBuf> {
    let project_dir = session_meta.parent()?;
    let session_dir = project_dir.parent()?;
    if session_dir.file_name()?.to_str()? != "session" {
        return None;
    }
    Some(session_dir.parent()?.to_path_buf())
}

// Tree-walk budgets: a real session is tens of messages; the caps keep a
// corrupt/huge tree from turning one sidebar refresh into a disk crawl.
const MAX_OPENCODE_MESSAGES: usize = 4096;
pub(super) const MAX_OPENCODE_PARTS_PER_MESSAGE: usize = 512;
/// Scan-mode cap on one part file — tool outputs run to MB and the scanner
/// only keeps title/preview/count.
pub(super) const SCAN_OPENCODE_PART_BYTES: u64 = 256 * 1024;
/// Scan-mode read budget for one serialized part. Oversized parts are skipped
/// instead of failing the whole session; export passes no cap so strict
/// completeness checks still parse and validate every part.
const SCAN_OPENCODE_PART_READ_BYTES: u64 = 2 * 1024 * 1024;

/// A missing child directory is OpenCode's representation of zero records.
/// All other I/O, malformed JSON and budget exhaustion are incomplete reads.
fn read_json_bytes_opt(path: &Path, byte_cap: Option<u64>) -> Result<Option<Vec<u8>>, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("Read {}: {e}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(byte_cap.unwrap_or(u64::MAX).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| format!("Read {}: {e}", path.display()))?;
    if byte_cap.is_some_and(|cap| bytes.len() as u64 > cap) {
        return Ok(None);
    }
    Ok(Some(bytes))
}

pub(super) fn read_json_file(path: &Path, byte_cap: Option<u64>) -> Result<Value, String> {
    let bytes = read_json_bytes_opt(path, byte_cap)?.ok_or_else(|| {
        format!(
            "Incomplete OpenCode read: {} exceeds part budget",
            path.display()
        )
    })?;
    serde_json::from_slice(&bytes).map_err(|e| format!("Parse {}: {e}", path.display()))
}

/// Scan mode skips an oversized part body while keeping one row so the
/// sidebar still shows the message. Export parses the full part (no cap) and
/// remains strict about malformed or incomplete data.
fn opencode_skipped_part() -> Value {
    serde_json::json!({"type": "tool"})
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OpenCodeReadMode {
    /// Scan and browsing keep readable history up to the per-session/message
    /// budget caps (matching v1.3.1), while still rejecting corrupt JSON/SQLite.
    Tolerant,
    /// Markdown export fails closed when a session exceeds budget caps so an
    /// incomplete transcript can never overwrite an existing export.
    StrictExport,
}

impl OpenCodeReadMode {
    // Only the sidebar may skip an oversized body without parsing it.
    // A full read must report a broken large part even alongside valid text.
    fn tolerates_part_error(self, size: usize) -> bool {
        self == Self::Tolerant && size as u64 <= SCAN_OPENCODE_PART_READ_BYTES
    }
}

#[cfg(test)]
pub(super) fn opencode_list_json(dir: &Path, cap: usize) -> Result<Vec<PathBuf>, String> {
    opencode_list_json_mode(dir, cap, OpenCodeReadMode::StrictExport)
}

enum TreeDirEntries {
    Entries(Vec<PathBuf>),
    Unreadable,
}

fn opencode_list_json_mode(
    dir: &Path,
    cap: usize,
    mode: OpenCodeReadMode,
) -> Result<Vec<PathBuf>, String> {
    match opencode_list_tree_json(dir, cap, mode)? {
        TreeDirEntries::Entries(paths) => Ok(paths),
        TreeDirEntries::Unreadable => Ok(Vec::new()),
    }
}

fn opencode_list_tree_json(
    dir: &Path,
    cap: usize,
    mode: OpenCodeReadMode,
) -> Result<TreeDirEntries, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(TreeDirEntries::Entries(Vec::new()))
        }
        Err(_) if mode == OpenCodeReadMode::Tolerant => return Ok(TreeDirEntries::Unreadable),
        Err(e) => return Err(format!("Read OpenCode directory {}: {e}", dir.display())),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) if mode == OpenCodeReadMode::Tolerant => continue,
            Err(e) => return Err(format!("Read OpenCode entry {}: {e}", dir.display())),
        };
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("json") {
            paths.push(path);
        }
    }
    paths.sort();
    if paths.len() > cap {
        if mode == OpenCodeReadMode::StrictExport {
            return Err(format!(
                "Incomplete OpenCode read: {} exceeds record budget",
                dir.display()
            ));
        }
        paths.truncate(cap);
    }
    Ok(TreeDirEntries::Entries(paths))
}

/// Epoch-millis field as the string form `LineRow.ts` carries.
fn opencode_ts(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| value.get(k).and_then(Value::as_i64))
        .map(|ms| ms.to_string())
}

/// `step-finish` tokens → the claude-shaped usage object the context bar reads.
fn opencode_usage(part: &Value) -> Option<Value> {
    let tokens = part.get("tokens")?;
    let input = tokens.get("input").and_then(Value::as_i64).unwrap_or(0);
    let output = tokens.get("output").and_then(Value::as_i64).unwrap_or(0);
    let reasoning = tokens.get("reasoning").and_then(Value::as_i64).unwrap_or(0);
    let cache_read = tokens
        .get("cache")
        .and_then(|c| c.get("read"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let cache_write = tokens
        .get("cache")
        .and_then(|c| c.get("write"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    Some(serde_json::json!({
        "input_tokens": input,
        "output_tokens": output,
        "cache_read_input_tokens": cache_read,
        "cache_creation_input_tokens": cache_write,
        "total_tokens": input + output + reasoning,
    }))
}

/// OpenCode v1.1.16 session/prompt.ts persists the assistant before its
/// parts. processor.ts finalizes an interrupted run with time.completed
/// and message-v2.ts maps AbortError to MessageAbortedError.
fn cancelled_tail(message: &Value) -> Option<LineRow> {
    if message["role"] != "assistant"
        || message["error"]["name"] != "MessageAbortedError"
        || !message["finish"].is_null()
    {
        return None;
    }
    let completed = message["time"]["completed"].as_i64()?;
    if completed < 0
        || message["time"]["created"]
            .as_i64()
            .is_some_and(|start| start > completed)
    {
        return None;
    }
    let reason = message["error"]["data"]["message"]
        .as_str()
        .filter(|reason| !reason.trim().is_empty())
        .unwrap_or("MessageAbortedError");
    Some(LineRow::new(
        "error",
        reason.to_owned(),
        Some(completed.to_string()),
    ))
}

struct OpenCodeMessages {
    entries: Vec<(Value, Vec<Value>)>,
    // A bounded prefix's last message is not the session's live tail.
    truncated: bool,
}

/// Walk one OpenCode session into extracted rows. `part_byte_cap` bounds
/// per-part reads (scan mode; oversized parts are skipped without failing);
/// None reads fully and strictly (reader/export mode). The session is
/// addressed either by a legacy storage-tree metadata path or by the virtual
/// SQLite address emitted by `discover_opencode`.
fn opencode_rows(
    session_path: &Path,
    images: ImageMode,
    part_byte_cap: Option<u64>,
    mode: OpenCodeReadMode,
    accepted_internal_frames: &HashSet<String>,
) -> Result<LineRows, String> {
    let messages = match crate::history::split_opencode_db_path(session_path) {
        Some((db, session_id)) => opencode_db_messages(&db, &session_id, part_byte_cap, mode)?,
        None => opencode_tree_messages(session_path, part_byte_cap, mode)?,
    };
    let mut out = Vec::new();
    let count = messages.entries.len();
    for (index, (message, parts)) in messages.entries.into_iter().enumerate() {
        if !matches!(
            message.get("role").and_then(Value::as_str),
            Some("user" | "assistant")
        ) {
            return Err(format!(
                "Incomplete OpenCode read {}: invalid message role",
                session_path.display()
            ));
        }
        if parts.is_empty() && !messages.truncated && index + 1 == count {
            if let Some(status) = cancelled_tail(&message) {
                out.push(status);
                continue;
            }
        }
        // OpenCode publishes an assistant message before its first part. Only
        // that live tail may be absent from a browse/scan until the next read.
        if parts.is_empty()
            && mode == OpenCodeReadMode::Tolerant
            && !messages.truncated
            && index + 1 == count
            && message["role"] == "assistant"
            && message["time"]["completed"].is_null()
            && message["finish"].is_null()
            && message["error"].is_null()
        {
            continue;
        }
        if parts.is_empty()
            || parts
                .iter()
                .any(|part| !part.get("type").is_some_and(Value::is_string))
        {
            return Err(format!(
                "Incomplete OpenCode read {}: missing or invalid message parts",
                session_path.display()
            ));
        }
        if parts.iter().any(|part| {
            part.get("type").and_then(Value::as_str) == Some("text")
                && !part.get("text").is_some_and(Value::is_string)
        }) {
            return Err(format!(
                "Incomplete OpenCode read {}: text part requires a string text payload",
                session_path.display()
            ));
        }
        out.extend(
            opencode_message_rows(&message, &parts, images)
                .into_iter()
                .filter_map(|row| normalize_extracted_row(row, accepted_internal_frames)),
        );
    }
    Ok(out)
}

fn opencode_tree_messages(
    session_meta: &Path,
    part_byte_cap: Option<u64>,
    mode: OpenCodeReadMode,
) -> Result<OpenCodeMessages, String> {
    let storage = opencode_storage_root(session_meta).ok_or("Invalid OpenCode storage layout")?;
    let session_id = session_meta
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|id| crate::history::edit::safe_opencode_id(id))
        .ok_or("Invalid OpenCode session id")?;
    // Resolve the indexed root only. No session, message or part beneath it
    // may redirect a read through a junction, symlink or embedded path.
    let root = storage
        .canonicalize()
        .map_err(|e| format!("Read OpenCode storage: {e}"))?;
    let meta = root.join(
        session_meta
            .strip_prefix(&storage)
            .map_err(|e| e.to_string())?,
    );
    crate::history::edit::checked_opencode_path(&root, &meta, true)?;
    let session = read_json_file(&meta, None)?;
    if session.get("id").is_some_and(|id| id != session_id) {
        return Err("OpenCode session does not match its filename".into());
    }
    let list = |dir: PathBuf, limit| -> Result<TreeDirEntries, String> {
        if !crate::history::edit::checked_opencode_path(&root, &dir, false)? {
            return Ok(TreeDirEntries::Entries(Vec::new()));
        }
        let entries = opencode_list_tree_json(&dir, limit, mode)?;
        if let TreeDirEntries::Entries(ref paths) = entries {
            for path in paths {
                let info = std::fs::symlink_metadata(path)
                    .map_err(|e| format!("Inspect OpenCode record: {e}"))?;
                if !info.is_file() || crate::paths::is_link_or_reparse_point(&info) {
                    return Err("OpenCode record is not a regular file".into());
                }
            }
        }
        Ok(entries)
    };
    let mut messages = Vec::new();
    let limit = MAX_OPENCODE_MESSAGES + usize::from(mode == OpenCodeReadMode::Tolerant);
    let paths = match list(root.join("message").join(session_id), limit)? {
        TreeDirEntries::Entries(paths) => paths,
        TreeDirEntries::Unreadable => {
            return Ok(OpenCodeMessages {
                entries: Vec::new(),
                truncated: false,
            })
        }
    };
    let truncated = paths.len() > MAX_OPENCODE_MESSAGES;
    for path in paths.into_iter().take(MAX_OPENCODE_MESSAGES) {
        let value = read_json_file(&path, None)?;
        let created = value
            .get("time")
            .and_then(|t| t.get("created"))
            .and_then(Value::as_i64)
            .unwrap_or(i64::MAX);
        messages.push((created, path, value));
    }
    messages.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut out = Vec::new();
    for (_, path, message) in messages {
        let id = message
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| crate::history::edit::safe_opencode_id(id))
            .ok_or("Invalid OpenCode message id")?;
        if path.file_stem().and_then(|s| s.to_str()) != Some(id)
            || message
                .get("sessionID")
                .is_some_and(|owner| owner != session_id)
        {
            return Err("OpenCode message does not match its filename or session".into());
        }
        let mut parts = Vec::new();
        let mut invalid_part = None;
        let part_paths = match list(root.join("part").join(id), MAX_OPENCODE_PARTS_PER_MESSAGE)? {
            TreeDirEntries::Entries(paths) => paths,
            TreeDirEntries::Unreadable => continue,
        };
        for path in part_paths {
            let part = match read_json_bytes_opt(&path, part_byte_cap)? {
                None => opencode_skipped_part(),
                Some(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                    Ok(part) => part,
                    Err(error) if mode.tolerates_part_error(bytes.len()) => {
                        invalid_part = Some(format!("Parse {}: {error}", path.display()));
                        continue;
                    }
                    Err(error) => return Err(format!("Parse {}: {error}", path.display())),
                },
            };
            if part
                .get("sessionID")
                .is_some_and(|owner| owner != session_id)
                || part.get("messageID").is_some_and(|owner| owner != id)
                || part.get("id").is_some_and(|part_id| {
                    part_id.as_str() != path.file_stem().and_then(|s| s.to_str())
                })
            {
                return Err("OpenCode part does not match its filename or owner".into());
            }
            parts.push(part);
        }
        if let Some(error) = invalid_part {
            if !parts
                .iter()
                .any(|part| part["type"] == "text" && part["text"].is_string())
            {
                return Err(error);
            }
        }
        out.push((message, parts));
    }
    Ok(OpenCodeMessages {
        entries: out,
        truncated,
    })
}

fn opencode_db_messages(
    db: &Path,
    session_id: &str,
    part_byte_cap: Option<u64>,
    mode: OpenCodeReadMode,
) -> Result<OpenCodeMessages, String> {
    let read = || -> Result<_, String> {
        let mut conn =
            rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .map_err(|e| e.to_string())?;
        // One snapshot across message/part queries, including a concurrent WAL writer.
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let exists = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM session WHERE id=?1)",
                [session_id],
                |r| r.get::<_, bool>(0),
            )
            .map_err(|e| e.to_string())?;
        if !exists {
            return Err("OpenCode session no longer exists".into());
        }
        let msg_limit = MAX_OPENCODE_MESSAGES + 1;
        let mut stmt = tx.prepare("SELECT id, data FROM message WHERE session_id=?1 ORDER BY time_created, id LIMIT ?2").map_err(|e| e.to_string())?;
        let mut rows = stmt
            .query(rusqlite::params![session_id, msg_limit as i64])
            .map_err(|e| e.to_string())?;
        let mut raw = Vec::new();
        let mut truncated = false;
        while let Some(row) = rows.next().map_err(|e| e.to_string())? {
            if raw.len() == MAX_OPENCODE_MESSAGES {
                if mode == OpenCodeReadMode::StrictExport {
                    return Err("Incomplete OpenCode read: message budget exceeded".into());
                }
                truncated = true;
                break;
            }
            let id = row.get::<_, String>(0).map_err(|e| e.to_string())?;
            let data = match row.get::<_, String>(1) {
                Ok(data) => data,
                Err(_) if mode == OpenCodeReadMode::Tolerant => continue,
                Err(error) => return Err(error.to_string()),
            };
            let message = match serde_json::from_str::<Value>(&data) {
                Ok(value) => value,
                Err(_) if mode == OpenCodeReadMode::Tolerant => continue,
                Err(error) => return Err(format!("message JSON: {error}")),
            };
            if message
                .get("id")
                .is_some_and(|value| value.as_str() != Some(id.as_str()))
                || message
                    .get("sessionID")
                    .is_some_and(|value| value.as_str() != Some(session_id))
            {
                return Err(format!(
                    "message {id} does not match its database row or session"
                ));
            }
            raw.push((id, message));
        }
        drop(rows);
        let part_limit = if mode == OpenCodeReadMode::StrictExport {
            MAX_OPENCODE_PARTS_PER_MESSAGE + 1
        } else {
            MAX_OPENCODE_PARTS_PER_MESSAGE
        };
        // Older databases only link a part to its message. When a session
        // column exists, check it even if the part JSON omits ownership or
        // exceeds the scan budget. Filtering it out would hide corruption.
        let has_session = tx
            .prepare("SELECT * FROM part LIMIT 0")
            .map_err(|e| e.to_string())?
            .column_names()
            .iter()
            .any(|name| name.eq_ignore_ascii_case("session_id"));
        let part_sql = if has_session {
            "SELECT id, data, session_id FROM part WHERE message_id=?1 ORDER BY time_created, id LIMIT ?2"
        } else {
            "SELECT id, data FROM part WHERE message_id=?1 ORDER BY time_created, id LIMIT ?2"
        };
        let mut parts_stmt = tx.prepare(part_sql).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for (id, message) in raw {
            let mut rows = parts_stmt
                .query(rusqlite::params![id, part_limit as i64])
                .map_err(|e| e.to_string())?;
            let mut parts = Vec::new();
            let mut invalid_part = None;
            while let Some(row) = rows.next().map_err(|e| e.to_string())? {
                let part_id = row.get::<_, String>(0).map_err(|e| e.to_string())?;
                if has_session && row.get::<_, String>(2).map_err(|e| e.to_string())? != session_id
                {
                    return Err(format!("part {part_id} does not match its message session"));
                }
                let data = match row.get::<_, String>(1) {
                    Ok(data) => data,
                    Err(error) if mode == OpenCodeReadMode::Tolerant => {
                        invalid_part = Some(format!("part JSON: {error}"));
                        continue;
                    }
                    Err(error) => return Err(error.to_string()),
                };
                if part_byte_cap.is_some_and(|cap| data.len() as u64 > cap) {
                    parts.push(opencode_skipped_part());
                } else {
                    let part = match serde_json::from_str::<Value>(&data) {
                        Ok(value) => value,
                        Err(error) if mode.tolerates_part_error(data.len()) => {
                            invalid_part = Some(format!("part JSON: {error}"));
                            continue;
                        }
                        Err(error) => return Err(format!("part JSON: {error}")),
                    };
                    if part
                        .get("id")
                        .is_some_and(|value| value.as_str() != Some(part_id.as_str()))
                        || part
                            .get("sessionID")
                            .is_some_and(|value| value.as_str() != Some(session_id))
                        || part
                            .get("messageID")
                            .is_some_and(|value| value.as_str() != Some(id.as_str()))
                    {
                        return Err(format!(
                            "part {part_id} does not match its message or session"
                        ));
                    }
                    if part["type"] == "text" && part["text"].is_string() {
                        invalid_part = None;
                    }
                    parts.push(part);
                }
                if mode == OpenCodeReadMode::StrictExport
                    && parts.len() > MAX_OPENCODE_PARTS_PER_MESSAGE
                {
                    return Err("Incomplete OpenCode read: part budget exceeded".into());
                }
            }
            if let Some(error) = invalid_part {
                return Err(error);
            }
            out.push((message, parts));
        }
        Ok(OpenCodeMessages {
            entries: out,
            truncated,
        })
    };
    read().map_err(|e| format!("Read OpenCode {} session {session_id}: {e}", db.display()))
}

/// Project one OpenCode `(message, parts)` pair onto extracted rows. Shared by
/// the tree reader and the SQLite reader.
fn tool_row(part: &Value, part_ts: Option<String>) -> LineRow {
    let name = part
        .get("tool")
        .and_then(Value::as_str)
        .unwrap_or("tool")
        .to_string();
    let state = part.get("state");
    let input = state.and_then(|s| s.get("input"));
    // Keep the same error receipt as the live OpenCode session. A failed
    // call has state.error instead of state.output.
    let result = state.and_then(|s| {
        if s["status"] == "error" {
            Some(serde_json::json!({
                "text": s["error"].as_str().unwrap_or("tool error"), "isError": true
            }))
        } else {
            s.get("output")
                .filter(|v| !v.is_null() && !v.as_str().is_some_and(|text| text.trim().is_empty()))
                .cloned()
        }
    });
    LineRow {
        path: input.and_then(crate::engine::tool_path_arg),
        args: input.and_then(crate::engine::parse_tool_args_value),
        todos: input.and_then(crate::engine::parse_todo_args),
        tool_call_id: part
            .get("callID")
            .and_then(Value::as_str)
            .map(str::to_string),
        result,
        ..LineRow::new("tool", name, part_ts)
    }
}

fn attach_usage(rows: &mut LineRows, role: &str, usage: Value) {
    // Attach to this message's own last content row (the flushed text
    // when present); fall back to the shared __usage__ fold.
    match rows
        .iter_mut()
        .rev()
        .find(|row| row.role == role || row.role == "thinking")
    {
        Some(row) => row.usage = Some(usage),
        None => rows.push(LineRow {
            usage: Some(usage),
            ..LineRow::new("__usage__", String::new(), None)
        }),
    }
}

fn image_url(part: &Value) -> Option<&str> {
    let mime = part.get("mime")?.as_str()?;
    if mime.starts_with("image/") {
        image_field(part, "url")
    } else {
        None
    }
}

/// Project one OpenCode `(message, parts)` pair onto extracted rows. Shared by
/// the tree reader and the SQLite reader.
pub(super) fn opencode_message_rows(
    message: &Value,
    parts: &[Value],
    images: ImageMode,
) -> LineRows {
    let role = message.get("role").and_then(Value::as_str).unwrap_or("");
    if role != "user" && role != "assistant" {
        return Vec::new();
    }
    let time = message.get("time");
    let created_ms = time.and_then(|t| t.get("created")).and_then(Value::as_i64);
    let created = created_ms.map(|ms| ms.to_string());
    let duration_ms = time
        .and_then(|t| t.get("completed"))
        .and_then(Value::as_i64)
        .zip(created_ms)
        .and_then(|(completed, created)| completed.checked_sub(created))
        .filter(|duration| *duration >= 0);
    // Tree files nest `model.modelID`; the db stores a flat `modelID`.
    let model = message
        .get("model")
        .and_then(|m| m.get("modelID"))
        .or_else(|| message.get("modelID"))
        .and_then(Value::as_str)
        .map(str::to_string);
    // Parts carry the content. Text accumulates per message so several
    // text parts land as one row; reasoning/tool parts flush it first,
    // keeping calls where they happened.
    let mut text = String::new();
    let mut collected_images = RowImages::default();
    let mut message_rows: Vec<LineRow> = Vec::new();
    // step-finish usage lands after the message's own text row exists;
    // buffered here and attached below (a mid-loop __usage__ row would
    // fold onto the *previous* message's assistant row).
    let mut pending_usage: Option<Value> = None;
    for part in parts {
        let part_ts = part
            .get("time")
            .and_then(|t| opencode_ts(t, &["start"]))
            .or_else(|| created.clone());
        match part.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(t) = part.get("text").and_then(Value::as_str) {
                    text.push_str(t);
                }
            }
            Some("reasoning") => {
                flush_text(&mut message_rows, &mut text, &part_ts, role);
                if let Some(t) = part.get("text").and_then(Value::as_str) {
                    if !t.trim().is_empty() {
                        message_rows.push(LineRow::new("thinking", t.to_string(), part_ts));
                    }
                }
            }
            Some("tool") => {
                flush_text(&mut message_rows, &mut text, &part_ts, role);
                message_rows.push(tool_row(part, part_ts));
            }
            Some("step-finish") => {
                if let Some(usage) = opencode_usage(part) {
                    pending_usage = Some(usage);
                }
            }
            // [INFERENCE] shape from upstream opencode: image attachments
            // arrive as `{type:"file", mime, url}` with a data URL.
            Some("file") => {
                if let Some(url) = image_url(part) {
                    collected_images.record(images, || Some(url.to_owned()));
                }
            }
            _ => {}
        }
    }
    if !text.trim().is_empty() || !collected_images.is_empty() {
        message_rows.push(LineRow {
            model,
            duration_ms,
            ..collected_images.into_row(role, text, created)
        });
    }
    if let Some(usage) = pending_usage {
        attach_usage(&mut message_rows, role, usage);
    }
    message_rows
}

pub(super) fn parse_opencode_session_strict(
    path: &Path,
    accepted_internal_frames: &HashSet<String>,
) -> Result<ParsedSession, String> {
    Ok(fold_rows(opencode_rows(
        path,
        ImageMode::CountOnly,
        None,
        OpenCodeReadMode::StrictExport,
        accepted_internal_frames,
    )?))
}

pub(super) fn parse_opencode_session(
    path: &Path,
    accepted_internal_frames: &HashSet<String>,
) -> Result<ParsedSession, String> {
    Ok(fold_rows(opencode_rows(
        path,
        ImageMode::Collect,
        None,
        OpenCodeReadMode::Tolerant,
        accepted_internal_frames,
    )?))
}

pub(super) fn scan_opencode_summary(
    path: &Path,
    accepted_internal_frames: &HashSet<String>,
) -> Result<ScanSummary, String> {
    let mut acc = ScanAcc::default();
    let mut rows = opencode_rows(
        path,
        ImageMode::SkipDataUrls,
        Some(SCAN_OPENCODE_PART_READ_BYTES),
        OpenCodeReadMode::Tolerant,
        accepted_internal_frames,
    )?;
    for row in &mut rows {
        if row.role == "tool"
            && row
                .result
                .as_ref()
                .is_some_and(|result| result.to_string().len() > SCAN_OPENCODE_PART_BYTES as usize)
        {
            row.result = None;
        }
    }
    for row in rows {
        acc.accept(row);
    }
    Ok(acc.finish())
}

pub(in crate::history) use dialog::export_opencode_session;
mod dialog {
    use super::*;
    /// Read one small JSON file; `byte_cap` bounds the read.
    fn read_json_file_result(path: &Path, byte_cap: Option<u64>) -> Result<Value, String> {
        use std::io::Read;
        let mut file =
            std::fs::File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
        let mut buf = String::new();
        match byte_cap {
            Some(cap) => {
                file.take(cap)
                    .read_to_string(&mut buf)
                    .map_err(|e| format!("read {}: {e}", path.display()))?;
            }
            None => {
                file.read_to_string(&mut buf)
                    .map_err(|e| format!("read {}: {e}", path.display()))?;
            }
        }
        serde_json::from_str(&buf).map_err(|e| format!("parse {}: {e}", path.display()))
    }

    #[derive(Clone, Copy)]
    struct OpenCodeReadMode {
        images: ImageMode,
        part_byte_cap: Option<u64>,
        strict: bool,
    }

    impl OpenCodeReadMode {
        const EXPORT: Self = Self {
            images: ImageMode::Collect,
            part_byte_cap: None,
            strict: true,
        };

        fn message_limit(self) -> usize {
            MAX_OPENCODE_MESSAGES + usize::from(self.strict)
        }

        fn part_limit(self) -> usize {
            MAX_OPENCODE_PARTS_PER_MESSAGE + usize::from(self.strict)
        }
    }

    /// Sorted `.json` entries of `dir`, capped. Missing directories yield empty;
    /// other I/O errors fail when `strict` is set and degrade to empty otherwise.
    fn opencode_list_json(dir: &Path, cap: usize, strict: bool) -> Result<Vec<PathBuf>, String> {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) if strict => return Err(format!("read dir {}: {err}", dir.display())),
            Err(_) => return Ok(Vec::new()),
        };
        let mut paths: Vec<PathBuf> = Vec::new();
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(err) if strict => return Err(format!("read dir {}: {err}", dir.display())),
                Err(_) => continue,
            };
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                paths.push(path);
            }
        }
        // msg_/prt_ ids are timestamp-prefixed, so name order is chronological.
        paths.sort();
        paths.truncate(cap);
        Ok(paths)
    }

    /// Epoch-millis field as the string form `LineRow.ts` carries.

    /// Walk one OpenCode session into extracted rows. `mode` selects image
    /// handling, scan-mode byte capping, and whether corrupt/overflowing records
    /// fail strictly (export) or are skipped gracefully (chat reader & sidebar scan).
    fn opencode_rows(
        session_path: &Path,
        mode: OpenCodeReadMode,
        accepted_internal_frames: &HashSet<String>,
    ) -> Result<LineRows, String> {
        let messages = match crate::history::split_opencode_db_path(session_path) {
            Some((db, session_id)) => opencode_db_messages(&db, &session_id, mode)?,
            None => opencode_tree_messages(session_path, mode)?,
        };
        let mut out = Vec::new();
        let count = messages.len();
        for (index, (message, parts)) in messages.into_iter().enumerate() {
            if parts.is_empty() {
                if index + 1 == count {
                    if let Some(status) = cancelled_tail(&message) {
                        out.push(status);
                        continue;
                    }
                }
                return Err("export_incomplete".into());
            }
            if mode.strict
                && (!matches!(message["role"].as_str(), Some("user" | "assistant"))
                    || parts.iter().any(|part| {
                        part["type"].as_str().is_none_or(str::is_empty)
                            || (part["type"] == "text" && !part["text"].is_string())
                    }))
            {
                return Err("export_incomplete".into());
            }
            let rows: LineRows = opencode_message_rows(&message, &parts, mode.images)
                .into_iter()
                // The dialog retains references for externalize_messages.
                // Quick export selects CountOnly in its own reader.
                .filter_map(|row| normalize_extracted_row(row, accepted_internal_frames))
                .collect();
            if mode.strict
                && message["role"] == "user"
                && !rows.iter().any(|row| row.role == "user")
            {
                return Err("export_incomplete".into());
            }
            out.extend(rows);
        }
        Ok(out)
    }

    // Older stores omit redundant IDs. Any explicit ID must agree with its container.
    fn check_owner(value: &Value, key: &str, expected: &str) -> Result<(), String> {
        if !value.is_object()
            || value
                .get(key)
                .is_some_and(|id| id.as_str() != Some(expected))
        {
            return Err("export_source_mismatch".into());
        }
        Ok(())
    }

    fn check_part(part: &Value, session: &str, message: &str, id: &str) -> Result<(), String> {
        check_owner(part, "sessionID", session)?;
        check_owner(part, "messageID", message)?;
        check_owner(part, "id", id)
    }

    /// One session's `(message, parts)` pairs from the legacy JSON storage tree:
    /// `message/<sessionId>/<messageId>.json` plus `part/<messageId>/<partId>.json`.
    fn opencode_tree_messages(
        session_meta: &Path,
        mode: OpenCodeReadMode,
    ) -> Result<Vec<(Value, Vec<Value>)>, String> {
        let Some(storage) = opencode_storage_root(session_meta) else {
            return if mode.strict {
                Err(format!(
                    "invalid opencode storage path: {}",
                    session_meta.display()
                ))
            } else {
                Ok(Vec::new())
            };
        };
        let Some(session_id) = session_meta.file_stem().and_then(|s| s.to_str()) else {
            return if mode.strict {
                Err(format!(
                    "invalid opencode session path: {}",
                    session_meta.display()
                ))
            } else {
                Ok(Vec::new())
            };
        };
        if mode.strict {
            let meta = read_json_file_result(session_meta, None)?;
            check_owner(&meta, "id", session_id)?;
            if !meta["id"].is_string() {
                return Err("export_incomplete".into());
            }
        }
        let message_dir = storage.join("message").join(session_id);
        let paths = opencode_list_json(&message_dir, mode.message_limit(), mode.strict)?;
        if mode.strict && paths.len() > MAX_OPENCODE_MESSAGES {
            return Err("export_opencode_limit".into());
        }
        // Sort by time.created (name order only works while ids stay
        // timestamp-prefixed); stable fallback is the filename.
        let mut messages: Vec<(i64, PathBuf, Value)> = Vec::with_capacity(paths.len());
        for path in paths {
            let value = match read_json_file_result(&path, None) {
                Ok(value) => value,
                Err(err) if mode.strict => return Err(err),
                Err(_) => continue,
            };
            if mode.strict {
                check_owner(&value, "sessionID", session_id)?;
                let id = value["id"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .ok_or("export_incomplete")?;
                if path.file_stem().and_then(|s| s.to_str()) != Some(id) || matches!(id, "." | "..")
                {
                    return Err("export_source_mismatch".into());
                }
            }
            let created = value["time"]["created"].as_i64();
            // Moving a missing question to the end would attach its answer to
            // the preceding turn. Keep the timeline tolerant, but fail export.
            if mode.strict && created.is_none() {
                return Err("export_incomplete".into());
            }
            messages.push((created.unwrap_or(i64::MAX), path, value));
        }
        messages.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let mut out = Vec::with_capacity(messages.len());
        for (_, _, message) in messages {
            let message_id = message.get("id").and_then(Value::as_str).unwrap_or("");
            let part_dir = storage.join("part").join(message_id);
            let paths = opencode_list_json(&part_dir, mode.part_limit(), mode.strict)?;
            if mode.strict && paths.len() > MAX_OPENCODE_PARTS_PER_MESSAGE {
                return Err("export_opencode_limit".into());
            }
            let mut parts = Vec::with_capacity(paths.len());
            for path in paths {
                match read_json_file_result(&path, mode.part_byte_cap) {
                    Ok(value) => {
                        if mode.strict {
                            check_part(
                                &value,
                                session_id,
                                message_id,
                                path.file_stem()
                                    .and_then(|s| s.to_str())
                                    .ok_or("export_source_mismatch")?,
                            )?;
                        }
                        parts.push(value);
                    }
                    Err(err) if mode.strict => return Err(err),
                    Err(_) => continue,
                }
            }
            out.push((message, parts));
        }
        Ok(out)
    }

    /// One session's `(message, parts)` pairs from the OpenCode ≥1.18 SQLite
    /// database. `message.data` / `part.data` hold the same JSON shapes the tree
    /// files did; ids and ordering live in columns. `part_byte_cap` skips
    /// oversized parts in scan mode — the tree reader truncates such a file and
    /// fails to parse it, so both paths drop the part.
    fn opencode_db_messages(
        db: &Path,
        session_id: &str,
        mode: OpenCodeReadMode,
    ) -> Result<Vec<(Value, Vec<Value>)>, String> {
        let conn = match rusqlite::Connection::open_with_flags(
            db,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        ) {
            Ok(conn) => conn,
            Err(err) if mode.strict => return Err(err.to_string()),
            Err(_) => return Ok(Vec::new()),
        };
        let transaction = match conn.unchecked_transaction() {
            Ok(tx) => tx,
            Err(err) if mode.strict => return Err(err.to_string()),
            Err(_) => return Ok(Vec::new()),
        };
        let mut stmt = match transaction.prepare(
            "SELECT id, data FROM message WHERE session_id=?1 ORDER BY time_created, id LIMIT ?2",
        ) {
            Ok(stmt) => stmt,
            Err(err) if mode.strict => return Err(err.to_string()),
            Err(_) => return Ok(Vec::new()),
        };
        let rows = match stmt.query_map(
            rusqlite::params![session_id, mode.message_limit() as i64],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        ) {
            Ok(rows) => rows,
            Err(err) if mode.strict => return Err(err.to_string()),
            Err(_) => return Ok(Vec::new()),
        };
        // 部分 SQLite 版本在 part 表冗余保存 session_id，旧版本只有 message_id。
        let part_sql = if mode.strict
            && transaction
                .prepare("SELECT session_id FROM part LIMIT 0")
                .is_ok()
        {
            "SELECT id, data, session_id FROM part WHERE message_id=?1 ORDER BY time_created, id LIMIT ?2"
        } else {
            "SELECT id, data, NULL FROM part WHERE message_id=?1 ORDER BY time_created, id LIMIT ?2"
        };
        let mut part_stmt = match transaction.prepare(part_sql) {
            Ok(stmt) => stmt,
            Err(err) if mode.strict => return Err(err.to_string()),
            Err(_) => return Ok(Vec::new()),
        };
        let mut out = Vec::new();
        for (index, row) in rows.enumerate() {
            if mode.strict && index >= MAX_OPENCODE_MESSAGES {
                return Err("export_opencode_limit".into());
            }
            let (message_id, data) = match row {
                Ok(pair) => pair,
                Err(err) if mode.strict => return Err(err.to_string()),
                Err(_) => continue,
            };
            let message = match serde_json::from_str::<Value>(&data) {
                Ok(value) => value,
                Err(err) if mode.strict => {
                    return Err(format!("invalid opencode message {message_id}: {err}"));
                }
                Err(_) => continue,
            };
            if mode.strict {
                check_owner(&message, "id", &message_id)?;
                check_owner(&message, "sessionID", session_id)?;
            }
            let part_rows = match part_stmt.query_map(
                rusqlite::params![&message_id, mode.part_limit() as i64],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                },
            ) {
                Ok(rows) => rows,
                Err(err) if mode.strict => return Err(err.to_string()),
                Err(_) => {
                    out.push((message, Vec::new()));
                    continue;
                }
            };
            let mut parts = Vec::new();
            for (part_index, row) in part_rows.enumerate() {
                if mode.strict && part_index >= MAX_OPENCODE_PARTS_PER_MESSAGE {
                    return Err("export_opencode_limit".into());
                }
                let (part_id, data, owner) = match row {
                    Ok(data) => data,
                    Err(err) if mode.strict => return Err(err.to_string()),
                    Err(_) => continue,
                };
                if owner.as_deref().is_some_and(|owner| owner != session_id) {
                    return Err("export_source_mismatch".into());
                }
                if mode
                    .part_byte_cap
                    .is_some_and(|cap| data.len() as u64 > cap)
                {
                    continue;
                }
                match serde_json::from_str::<Value>(&data) {
                    Ok(value) => {
                        if mode.strict {
                            check_part(&value, session_id, &message_id, &part_id)?;
                        }
                        parts.push(value);
                    }
                    Err(err) if mode.strict => {
                        return Err(format!("invalid opencode part for {message_id}: {err}"));
                    }
                    Err(_) => continue,
                }
            }
            out.push((message, parts));
        }
        Ok(out)
    }

    pub(in crate::history) fn export_opencode_session(
        path: &Path,
        accepted: &HashSet<String>,
    ) -> Result<Vec<crate::history::Message>, String> {
        Ok(fold_rows(opencode_rows(path, OpenCodeReadMode::EXPORT, accepted)?).messages)
    }
}
