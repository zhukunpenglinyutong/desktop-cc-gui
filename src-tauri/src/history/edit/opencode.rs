use rusqlite::{types::ValueRef, Connection, OpenFlags, TransactionBehavior};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

mod tree;
mod v2;
use tree::{tree_snapshot, write_tree};

const MAX_BYTES: usize = 64 * 1024 * 1024;

/// A session-scoped native view. Removing existing message/part entries deletes
/// those native records; identities and ownership are not editable or insertable.
pub(super) fn read(path: &Path, session_id: &str) -> Result<(String, String), String> {
    check_session_id(session_id)?;
    let value = match crate::history::split_opencode_db_path(path) {
        Some((db, address_id)) => {
            check_address(&db, &address_id, session_id)?;
            let mut conn = open_db(&db, false)?;
            let tx = conn.transaction().map_err(db_error)?;
            let view = if crate::history::is_opencode_v2_address(path) {
                v2::view(&tx, session_id)?
            } else {
                db_view(&tx, session_id)?
            };
            tx.commit().map_err(db_error)?;
            view
        }
        None => tree_snapshot(path, session_id)?.view,
    };
    versioned_document(&value)
}

pub(super) fn write(
    path: &Path,
    session_id: &str,
    content: &str,
    expected_version: &str,
) -> Result<(String, String), String> {
    check_session_id(session_id)?;
    if content.len() > MAX_BYTES {
        return Err("OpenCode editable document exceeds 64 MiB".into());
    }
    let mut view: Value = serde_json::from_str(content)
        .map_err(|e| format!("Invalid OpenCode editable JSON: {e}"))?;
    canonicalize_view(&mut view);
    match crate::history::split_opencode_db_path(path) {
        Some((db, address_id)) => {
            check_address(&db, &address_id, session_id)?;
            if crate::history::is_opencode_v2_address(path) {
                v2::write(&db, session_id, &view, expected_version)
            } else {
                write_db(&db, session_id, &view, expected_version)
            }
        }
        None => write_tree(path, session_id, &view, expected_version),
    }
}

fn check_session_id(id: &str) -> Result<(), String> {
    if !id.starts_with("ses_") || !safe_id(id) {
        return Err("Invalid OpenCode session identity".into());
    }
    Ok(())
}

fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn check_address(db: &Path, address_id: &str, session_id: &str) -> Result<(), String> {
    if address_id != session_id || db.file_name().and_then(|n| n.to_str()) != Some("opencode.db") {
        return Err("OpenCode database address does not match this session".into());
    }
    Ok(())
}

struct Budget(usize);
impl Budget {
    fn consume(&mut self, bytes: usize) -> Result<(), String> {
        self.0 = self
            .0
            .checked_add(bytes)
            .filter(|n| *n <= MAX_BYTES)
            .ok_or_else(|| "OpenCode native session exceeds 64 MiB".to_string())?;
        Ok(())
    }
}

struct BoundedJson(Vec<u8>);
impl Write for BoundedJson {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > MAX_BYTES - self.0.len() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "OpenCode editable document exceeds 64 MiB",
            ));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn encode(value: &Value, pretty: bool) -> Result<Vec<u8>, String> {
    let mut output = BoundedJson(Vec::new());
    let result = if pretty {
        serde_json::to_writer_pretty(&mut output, value)
    } else {
        serde_json::to_writer(&mut output, value)
    };
    result.map_err(|e| format!("Cannot serialize complete OpenCode document: {e}"))?;
    Ok(output.0)
}

fn document_text(value: &Value) -> Result<String, String> {
    String::from_utf8(encode(value, true)?).map_err(|e| format!("OpenCode view is not UTF-8: {e}"))
}

fn versioned_document(value: &Value) -> Result<(String, String), String> {
    let text = document_text(value)?;
    let version = super::document_version(text.as_bytes());
    Ok((text, version))
}

fn canonicalize_view(view: &mut Value) {
    let v2 = view["format"] == v2::FORMAT;
    let sqlite = view["format"] == "opencode-sqlite";
    let compare = |a: &Value, b: &Value| {
        let created = |v: &Value| {
            if v2 {
                v["seq"].as_i64().or_else(|| v["ordinal"].as_i64())
            } else if sqlite {
                v["time_created"].as_i64()
            } else {
                Some(v["time"]["created"].as_i64().unwrap_or(i64::MAX))
            }
        };
        created(a)
            .cmp(&created(b))
            .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
    };
    if let Some(messages) = view.get_mut("messages").and_then(Value::as_array_mut) {
        messages.sort_by(|a, b| compare(&a["message"], &b["message"]));
        for message in messages {
            if let Some(parts) = message.get_mut("parts").and_then(Value::as_array_mut) {
                if sqlite || v2 {
                    parts.sort_by(&compare);
                } else {
                    parts.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
                }
            }
        }
    }
    view.sort_all_objects();
}

fn db_backup_source(path: &Path, session_id: &str) -> PathBuf {
    path.with_file_name(format!("opencode.db.{session_id}.json"))
}

/// Session-level backups of one OpenCode address: the SQLite aggregate beside
/// opencode.db, or the tree's hidden metadata and aggregate backups (message
/// and part backups live in the per-session directories).
pub(super) fn backup_files(path: &Path) -> Vec<PathBuf> {
    match crate::history::split_opencode_db_path(path) {
        Some((db, session_id)) if crate::history::is_opencode_v2_address(path) => {
            super::backup_path(
                &v2::backup_source(&db, &session_id),
                super::BackupName::Beside,
            )
            .into_iter()
            .collect()
        }
        Some((db, session_id)) => super::backup_path(
            &db_backup_source(&db, &session_id),
            super::BackupName::Beside,
        )
        .into_iter()
        .collect(),
        None => [
            path.to_path_buf(),
            path.with_extension("ccgui-session.json"),
        ]
        .iter()
        .filter_map(|source| super::backup_path(source, super::BackupName::Hidden).ok())
        .collect(),
    }
}

#[cfg(test)]
fn tree_backup_path(source: &Path) -> PathBuf {
    super::backup_path(source, super::BackupName::Hidden).unwrap()
}

#[cfg(test)]
fn db_backup_path(source: &Path) -> PathBuf {
    super::backup_path(source, super::BackupName::Beside).unwrap()
}

fn object<'a>(value: &'a Value, label: &str) -> Result<&'a Map<String, Value>, String> {
    value
        .as_object()
        .ok_or_else(|| format!("OpenCode {label} must be an object"))
}

fn array<'a>(value: &'a Value, label: &str) -> Result<&'a Vec<Value>, String> {
    value
        .as_array()
        .ok_or_else(|| format!("OpenCode {label} must be an array"))
}

fn identity<'a>(value: &'a Value, field: &str) -> Result<&'a str, String> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|s| safe_id(s))
        .ok_or_else(|| format!("Invalid OpenCode {field} identity"))
}

fn same_fields(original: &Value, edited: &Value, fields: &[&str]) -> Result<(), String> {
    object(edited, "native record")?;
    for field in fields {
        if original.get(*field) != edited.get(*field) {
            return Err(format!(
                "OpenCode {field} identity/ownership cannot be changed"
            ));
        }
    }
    Ok(())
}

fn check_view(view: &Value, format: &str, session_id: &str) -> Result<(), String> {
    let fields = object(view, "document")?;
    if fields.len() != 4
        || view.get("format").and_then(Value::as_str) != Some(format)
        || view.get("sessionId").and_then(Value::as_str) != Some(session_id)
        || !fields.contains_key("session")
        || !fields.contains_key("messages")
    {
        return Err("OpenCode document format or session identity changed".into());
    }
    array(&view["messages"], "messages")?;
    Ok(())
}

fn index_records<'a>(
    records: &'a [Value],
    nested: bool,
) -> Result<BTreeMap<&'a str, &'a Value>, String> {
    let mut out = BTreeMap::new();
    for entry in records {
        let record = if nested {
            let fields = object(entry, "message entry")?;
            if fields.len() != 2 || !fields.contains_key("message") || !fields.contains_key("parts")
            {
                return Err("OpenCode message entry must contain message and parts".into());
            }
            array(&entry["parts"], "parts")?;
            &entry["message"]
        } else {
            entry
        };
        let id = identity(record, "id")?;
        if out.insert(id, entry).is_some() {
            return Err(format!("Duplicate OpenCode native record {id}"));
        }
    }
    Ok(out)
}

fn db_error(error: rusqlite::Error) -> String {
    format!("OpenCode database: {error}")
}

fn open_db(path: &Path, writable: bool) -> Result<Connection, String> {
    if !std::fs::metadata(path)
        .map_err(|e| format!("OpenCode database is unavailable: {e}"))?
        .is_file()
    {
        return Err("OpenCode database is not a regular file".into());
    }
    let flags = if writable {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let conn = Connection::open_with_flags(path, flags).map_err(db_error)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(db_error)?;
    if writable {
        conn.execute_batch("PRAGMA foreign_keys=ON;")
            .map_err(db_error)?;
    }
    Ok(conn)
}

fn db_rows(
    conn: &Connection,
    query: &str,
    owner: &str,
    decode_data: bool,
    budget: &mut Budget,
) -> Result<Vec<Value>, String> {
    let mut stmt = conn.prepare(query).map_err(db_error)?;
    let columns: Vec<String> = stmt.column_names().into_iter().map(str::to_owned).collect();
    let mut rows = stmt.query([owner]).map_err(db_error)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(db_error)? {
        let mut value = Map::new();
        for (index, column) in columns.iter().enumerate() {
            budget.consume(column.len() + 1)?;
            let field = match row.get_ref(index).map_err(db_error)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(n) => {
                    budget.consume(8)?;
                    json!(n)
                }
                ValueRef::Real(n) => {
                    budget.consume(8)?;
                    Value::Number(
                        serde_json::Number::from_f64(n).ok_or(
                            "OpenCode non-finite SQLite value cannot be edited losslessly",
                        )?,
                    )
                }
                ValueRef::Text(bytes) => {
                    budget.consume(bytes.len())?;
                    let text = std::str::from_utf8(bytes)
                        .map_err(|e| format!("OpenCode SQLite text is not UTF-8: {e}"))?;
                    if decode_data && column == "data" {
                        let data: Value = serde_json::from_str(text)
                            .map_err(|e| format!("OpenCode native data JSON is corrupt: {e}"))?;
                        object(&data, "data")?;
                        data
                    } else {
                        Value::String(text.to_owned())
                    }
                }
                ValueRef::Blob(bytes) => {
                    budget.consume(bytes.len())?;
                    json!({"$sqliteBlob":bytes})
                }
            };
            value.insert(column.clone(), field);
        }
        if decode_data && !value.get("data").is_some_and(Value::is_object) {
            return Err("OpenCode message/part data must be native JSON text".into());
        }
        out.push(Value::Object(value));
    }
    Ok(out)
}

fn check_db_data(row: &Value, session_id: &str, message_id: Option<&str>) -> Result<(), String> {
    let id = identity(row, "id")?;
    if row
        .get("session_id")
        .is_some_and(|value| value.as_str() != Some(session_id))
        || message_id.is_some_and(|id| row.get("message_id").and_then(Value::as_str) != Some(id))
    {
        return Err("OpenCode SQLite row has cross-session ownership".into());
    }
    let data = &row["data"];
    object(data, "data")?;
    for (field, expected) in [
        ("id", Some(id)),
        ("sessionID", Some(session_id)),
        ("messageID", message_id),
    ] {
        if data
            .get(field)
            .is_some_and(|value| value.as_str() != expected)
        {
            return Err(format!(
                "OpenCode data {field} does not match native row ownership"
            ));
        }
    }
    Ok(())
}

fn db_view(conn: &Connection, session_id: &str) -> Result<Value, String> {
    if crate::history::opencode_db::has_v2_session(conn, session_id).map_err(db_error)? {
        return Err(super::SESSION_EDIT_CONFLICT.into());
    }
    let mut budget = Budget(0);
    let mut sessions = db_rows(
        conn,
        "SELECT * FROM session WHERE id=?1",
        session_id,
        false,
        &mut budget,
    )?;
    if sessions.len() != 1 {
        return Err("OpenCode native session row is missing or not unique".into());
    }
    let session = sessions.pop().unwrap();
    if identity(&session, "id")? != session_id {
        return Err("OpenCode session row identity mismatch".into());
    }
    let native_messages = db_rows(
        conn,
        "SELECT * FROM message WHERE session_id=?1 ORDER BY time_created, id",
        session_id,
        true,
        &mut budget,
    )?;
    let mut messages = Vec::new();
    let mut message_ids = HashSet::new();
    let mut part_ids = HashSet::new();
    for message in native_messages {
        check_db_data(&message, session_id, None)?;
        let id = identity(&message, "id")?;
        if !message_ids.insert(id.to_owned()) {
            return Err("OpenCode message identities are not unique".into());
        }
        let parts = db_rows(
            conn,
            "SELECT * FROM part WHERE message_id=?1 ORDER BY time_created, id",
            id,
            true,
            &mut budget,
        )?;
        for part in &parts {
            check_db_data(part, session_id, Some(id))?;
            if !part_ids.insert(identity(part, "id")?.to_owned()) {
                return Err("OpenCode part identities are not unique".into());
            }
        }
        messages.push(json!({"message":message,"parts":parts}));
    }
    let mut view = json!({"format":"opencode-sqlite","sessionId":session_id,"session":session,"messages":messages});
    canonicalize_view(&mut view);
    Ok(view)
}

fn check_db_edit(original: &Value, edited: &Value, editable: &[&str]) -> Result<(), String> {
    let original_fields = object(original, "native row")?;
    let edited_fields = object(edited, "native row")?;
    if original_fields.len() != edited_fields.len()
        || original_fields
            .keys()
            .any(|key| !edited_fields.contains_key(key))
    {
        return Err("OpenCode native SQLite columns cannot be added or removed".into());
    }
    for (column, value) in original_fields {
        if !editable.contains(&column.as_str()) && edited_fields.get(column) != Some(value) {
            return Err(format!(
                "OpenCode native SQLite {column} is read-only; edit native data/title instead"
            ));
        }
    }
    if editable.contains(&"data") {
        same_fields(
            &original["data"],
            &edited["data"],
            &["id", "sessionID", "messageID"],
        )?;
    }
    Ok(())
}

fn update_data(
    conn: &Connection,
    table: &str,
    original: &Value,
    edited: &Value,
) -> Result<(), String> {
    if original["data"] == edited["data"] {
        return Ok(());
    }
    let data = encode(&edited["data"], false)?;
    let text = std::str::from_utf8(&data).map_err(|e| e.to_string())?;
    let changed = conn
        .execute(
            &format!("UPDATE {table} SET data=?1 WHERE id=?2"),
            rusqlite::params![text, identity(original, "id")?],
        )
        .map_err(db_error)?;
    if changed != 1 {
        return Err("OpenCode native row disappeared while saving".into());
    }
    Ok(())
}

fn write_db(
    path: &Path,
    session_id: &str,
    edited: &Value,
    expected_version: &str,
) -> Result<(String, String), String> {
    let mut conn = open_db(path, true)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    let original = db_view(&tx, session_id)?;
    let (previous, version) = versioned_document(&original)?;
    super::check_version(expected_version, &version)?;
    check_view(edited, "opencode-sqlite", session_id)?;
    check_db_edit(&original["session"], &edited["session"], &["title"])?;
    let original_messages = index_records(array(&original["messages"], "messages")?, true)?;
    let edited_messages = index_records(array(&edited["messages"], "messages")?, true)?;
    for (id, entry) in &edited_messages {
        let native = original_messages
            .get(id)
            .ok_or("Cannot insert or rename OpenCode SQLite messages")?;
        check_db_edit(&native["message"], &entry["message"], &["data"])?;
        check_db_data(&entry["message"], session_id, None)?;
        let original_parts = index_records(array(&native["parts"], "parts")?, false)?;
        for (part_id, part) in index_records(array(&entry["parts"], "parts")?, false)? {
            let native_part = original_parts
                .get(part_id)
                .ok_or("Cannot insert, rename or reparent OpenCode SQLite parts")?;
            check_db_edit(native_part, part, &["data"])?;
            check_db_data(part, session_id, Some(id))?;
        }
    }
    let title = match edited["session"].get("title") {
        Some(Value::String(title)) => Some(title.as_str()),
        Some(Value::Null) | None => None,
        _ => return Err("OpenCode session title must be text or null".into()),
    };
    if original != *edited {
        super::preserve_private_backup(
            &db_backup_source(path, session_id),
            previous.as_bytes(),
            super::BackupName::Beside,
        )?;
    }
    if original["session"].get("title") != edited["session"].get("title") {
        tx.execute(
            "UPDATE session SET title=?1 WHERE id=?2",
            rusqlite::params![title, session_id],
        )
        .map_err(db_error)?;
    }
    for (id, native) in original_messages {
        match edited_messages.get(id) {
            None => {
                tx.execute("DELETE FROM part WHERE message_id=?1", [id])
                    .map_err(db_error)?;
                tx.execute(
                    "DELETE FROM message WHERE id=?1 AND session_id=?2",
                    rusqlite::params![id, session_id],
                )
                .map_err(db_error)?;
            }
            Some(entry) => {
                update_data(&tx, "message", &native["message"], &entry["message"])?;
                let edited_parts = index_records(array(&entry["parts"], "parts")?, false)?;
                for (part_id, native_part) in
                    index_records(array(&native["parts"], "parts")?, false)?
                {
                    if let Some(part) = edited_parts.get(part_id) {
                        update_data(&tx, "part", native_part, part)?;
                    } else {
                        tx.execute(
                            "DELETE FROM part WHERE id=?1 AND message_id=?2",
                            rusqlite::params![part_id, id],
                        )
                        .map_err(db_error)?;
                    }
                }
            }
        }
    }
    drop(original);
    // Include native triggers/columns in the snapshot while rollback remains
    // possible; serialization failures must never follow a successful commit.
    let canonical = versioned_document(&db_view(&tx, session_id)?)?;
    tx.commit().map_err(db_error)?;
    Ok(canonical)
}

#[cfg(test)]
mod tests;
