use super::{
    flush_text, fold_rows, image_field, normalize_extracted_row, HashSet, ImageMode, LineRow,
    LineRows, ParsedSession, Path, RowImages, ScanAcc, ScanSummary, Value,
};
use std::path::PathBuf;

/// OpenCode stores one session as a JSON tree under `<data>/storage/`:
/// `session/<projectId>/<sessionId>.json` (metadata: id, directory, title,
/// time), `message/<sessionId>/<messageId>.json` (role, time, model), and
/// `part/<messageId>/<partId>.json` (text / reasoning / tool / step-finish).
/// Shapes verified against ~/.local/share/opencode/storage (opencode 1.1.16)
/// and the reference delete path (commands_opencode_catalog.rs removes
/// `storage/<parent>/<id>[.json]`). The db row points at the session
/// metadata file; everything else hangs off it.
fn opencode_storage_root(session_meta: &Path) -> Option<PathBuf> {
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
const MAX_OPENCODE_PARTS_PER_MESSAGE: usize = 512;
/// Scan-mode cap on one part file — tool outputs run to MB and the scanner
/// only keeps title/preview/count.
const SCAN_OPENCODE_PART_BYTES: u64 = 256 * 1024;

/// Read one small JSON file; `byte_cap` bounds the read (truncated JSON
/// fails to parse and is skipped).
fn read_json_file(path: &Path, byte_cap: Option<u64>) -> Option<Value> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    let mut buf = String::new();
    match byte_cap {
        Some(cap) => {
            file.take(cap).read_to_string(&mut buf).ok()?;
        }
        None => {
            file.read_to_string(&mut buf).ok()?;
        }
    }
    serde_json::from_str(&buf).ok()
}

/// Sorted `.json` entries of `dir`, capped.
fn opencode_list_json(dir: &Path, cap: usize) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                paths.push(path);
            }
        }
    }
    // msg_/prt_ ids are timestamp-prefixed, so name order is chronological.
    paths.sort();
    paths.truncate(cap);
    paths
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

/// Walk one OpenCode session into extracted rows. `part_byte_cap` bounds
/// per-part reads (scan mode); None reads fully (reader mode). The session is
/// addressed either by a legacy storage-tree metadata path or by the virtual
/// SQLite address emitted by `discover_opencode`.
fn opencode_rows(
    session_path: &Path,
    images: ImageMode,
    part_byte_cap: Option<u64>,
    accepted_internal_frames: &HashSet<String>,
) -> LineRows {
    let messages = match crate::history::split_opencode_db_path(session_path) {
        Some((db, session_id)) => opencode_db_messages(&db, &session_id, part_byte_cap),
        None => opencode_tree_messages(session_path, part_byte_cap),
    };
    let mut out = Vec::new();
    for (message, parts) in messages {
        out.extend(opencode_message_rows(
            &message,
            &parts,
            images,
            accepted_internal_frames,
        ));
    }
    out
}

/// One session's `(message, parts)` pairs from the legacy JSON storage tree:
/// `message/<sessionId>/<messageId>.json` plus `part/<messageId>/<partId>.json`.
fn opencode_tree_messages(
    session_meta: &Path,
    part_byte_cap: Option<u64>,
) -> Vec<(Value, Vec<Value>)> {
    let Some(storage) = opencode_storage_root(session_meta) else {
        return Vec::new();
    };
    let Some(session_id) = session_meta.file_stem().and_then(|s| s.to_str()) else {
        return Vec::new();
    };
    let message_dir = storage.join("message").join(session_id);
    // Sort by time.created (name order only works while ids stay
    // timestamp-prefixed); stable fallback is the filename.
    let mut messages: Vec<(i64, PathBuf, Value)> =
        opencode_list_json(&message_dir, MAX_OPENCODE_MESSAGES)
            .into_iter()
            .filter_map(|path| {
                let value = read_json_file(&path, None)?;
                let created = value
                    .get("time")
                    .and_then(|t| t.get("created"))
                    .and_then(Value::as_i64)
                    .unwrap_or(i64::MAX);
                Some((created, path, value))
            })
            .collect();
    messages.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    messages
        .into_iter()
        .map(|(_, _, message)| {
            let message_id = message.get("id").and_then(Value::as_str).unwrap_or("");
            let part_dir = storage.join("part").join(message_id);
            let parts = opencode_list_json(&part_dir, MAX_OPENCODE_PARTS_PER_MESSAGE)
                .into_iter()
                .filter_map(|path| read_json_file(&path, part_byte_cap))
                .collect();
            (message, parts)
        })
        .collect()
}

/// One session's `(message, parts)` pairs from the OpenCode ≥1.18 SQLite
/// database. `message.data` / `part.data` hold the same JSON shapes the tree
/// files did; ids and ordering live in columns. `part_byte_cap` skips
/// oversized parts in scan mode — the tree reader truncates such a file and
/// fails to parse it, so both paths drop the part.
fn opencode_db_messages(
    db: &Path,
    session_id: &str,
    part_byte_cap: Option<u64>,
) -> Vec<(Value, Vec<Value>)> {
    let Ok(conn) =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
    else {
        return Vec::new();
    };
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, data FROM message WHERE session_id=?1 ORDER BY time_created, id LIMIT ?2",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map(
        rusqlite::params![session_id, MAX_OPENCODE_MESSAGES as i64],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
    ) else {
        return Vec::new();
    };
    let mut raw: Vec<(String, Value)> = Vec::new();
    for row in rows.flatten() {
        let (message_id, data) = row;
        if let Ok(value) = serde_json::from_str::<Value>(&data) {
            raw.push((message_id, value));
        }
    }
    let Ok(mut part_stmt) = conn
        .prepare("SELECT data FROM part WHERE message_id=?1 ORDER BY time_created, id LIMIT ?2")
    else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(raw.len());
    for (message_id, message) in raw {
        let parts = part_stmt
            .query_map(
                rusqlite::params![message_id, MAX_OPENCODE_PARTS_PER_MESSAGE as i64],
                |r| r.get::<_, String>(0),
            )
            .map(|rows| {
                rows.flatten()
                    .filter(|data| part_byte_cap.is_none_or(|cap| data.len() as u64 <= cap))
                    .filter_map(|data| serde_json::from_str::<Value>(&data).ok())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        out.push((message, parts));
    }
    out
}

fn tool_row(part: &Value, part_ts: Option<String>) -> LineRow {
    let name = part
        .get("tool")
        .and_then(Value::as_str)
        .unwrap_or("tool")
        .to_string();
    let state = part.get("state");
    let input = state.and_then(|s| s.get("input"));
    let output = state
        .and_then(|s| s.get("output"))
        .and_then(Value::as_str)
        .unwrap_or("");
    LineRow {
        path: input.and_then(crate::engine::tool_path_arg),
        args: input.and_then(crate::engine::parse_tool_args_value),
        todos: input.and_then(crate::engine::parse_todo_args),
        tool_call_id: part
            .get("callID")
            .and_then(Value::as_str)
            .map(str::to_string),
        result: if output.trim().is_empty() {
            None
        } else {
            Some(Value::String(output.to_string()))
        },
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
    accepted_internal_frames: &HashSet<String>,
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
        .into_iter()
        .filter_map(|row| normalize_extracted_row(row, accepted_internal_frames))
        .collect()
}

pub(super) fn parse_opencode_session(
    path: &Path,
    accepted_internal_frames: &HashSet<String>,
) -> ParsedSession {
    fold_rows(opencode_rows(
        path,
        ImageMode::Collect,
        None,
        accepted_internal_frames,
    ))
}

pub(super) fn scan_opencode_summary(
    path: &Path,
    accepted_internal_frames: &HashSet<String>,
) -> ScanSummary {
    let mut acc = ScanAcc::default();
    for row in opencode_rows(
        path,
        ImageMode::SkipDataUrls,
        Some(SCAN_OPENCODE_PART_BYTES),
        accepted_internal_frames,
    ) {
        acc.accept(row);
    }
    acc.finish()
}
