use super::*;
use crate::history::{edit, opencode_db::has_table};
use rusqlite::params;

pub(super) const FORMAT: &str = "opencode-sqlite-v2";

pub(super) fn backup_source(db: &Path, id: &str) -> PathBuf {
    db.with_file_name(format!("opencode.db.v2.{id}.json"))
}

pub(super) fn view(conn: &Connection, id: &str) -> Result<Value, String> {
    let mut budget = Budget(0);
    let mut sessions = db_rows(
        conn,
        "SELECT * FROM session_v2 WHERE id=?1",
        id,
        false,
        &mut budget,
    )?;
    if sessions.len() != 1 || identity(&sessions[0], "id")? != id {
        return Err(edit::SESSION_EDIT_CONFLICT.into());
    }
    let messages = db_rows(
        conn,
        "SELECT * FROM session_message WHERE session_id=?1 ORDER BY seq,id",
        id,
        true,
        &mut budget,
    )?;
    let mut entries = Vec::with_capacity(messages.len());
    let split = has_table(conn, "session_part").map_err(db_error)?;
    for message in messages {
        check_db_data(&message, id, None)?;
        let message_id = identity(&message, "id")?;
        let parts = if split {
            db_rows(
                conn,
                "SELECT * FROM session_part WHERE message_id=?1 ORDER BY ordinal",
                message_id,
                true,
                &mut budget,
            )?
        } else {
            Vec::new()
        };
        for part in &parts {
            if part["session_id"] != id || part["message_id"] != message_id {
                return Err("OpenCode part ownership mismatch".into());
            }
        }
        index_parts(&parts)?;
        entries.push(json!({"message":message,"parts":parts}));
    }
    index_records(&entries, true)?;
    let mut view =
        json!({"format":FORMAT,"sessionId":id,"session":sessions.pop(),"messages":entries});
    canonicalize_view(&mut view);
    Ok(view)
}

// 2.x 分段的主键是 (message_id, ordinal)，data.id 是工具调用 ID。
fn index_parts(parts: &[Value]) -> Result<BTreeMap<i64, &Value>, String> {
    let mut indexed = BTreeMap::new();
    for part in parts {
        let ordinal = part["ordinal"]
            .as_i64()
            .ok_or("Invalid OpenCode part ordinal")?;
        if indexed.insert(ordinal, part).is_some() {
            return Err("Duplicate OpenCode part ordinal".into());
        }
    }
    Ok(indexed)
}

fn validate_message(original: &Value, edited: &Value, id: &str) -> Result<(), String> {
    let message = &edited["message"];
    check_db_edit(&original["message"], message, &["data"])?;
    check_db_data(message, id, None)?;
    let parts = index_parts(array(&original["parts"], "parts")?)?;
    let old = &original["message"]["data"];
    let data = &message["data"];
    if old != data {
        match message["type"].as_str() {
            Some("user") => validate_text(old, data)?,
            Some("assistant") => {
                check_db_edit(old, data, &["content"])?;
                let before = array(&old["content"], "content")?;
                let after = array(&data["content"], "content")?;
                if before.len() != after.len() {
                    return Err("Cannot resize inline OpenCode content".into());
                }
                for (native, item) in before.iter().zip(after) {
                    validate_content(native, item)?;
                }
            }
            _ => return Err("Read-only OpenCode message".into()),
        }
    }
    for (ordinal, part) in index_parts(array(&edited["parts"], "parts")?)? {
        let native = parts
            .get(&ordinal)
            .ok_or("Cannot insert or move OpenCode parts")?;
        check_db_edit(native, part, &["data"])?;
        same_fields(&native["data"], &part["data"], &["type"])?;
        if native["data"] != part["data"] {
            validate_content(&native["data"], &part["data"])?;
        }
    }
    Ok(())
}

fn validate_text(original: &Value, item: &Value) -> Result<(), String> {
    check_db_edit(original, item, &["text"])?;
    if !item["text"].is_string() {
        return Err("Invalid OpenCode text".into());
    }
    Ok(())
}

fn validate_content(original: &Value, item: &Value) -> Result<(), String> {
    if original == item {
        return Ok(());
    }
    if !matches!(original["type"].as_str(), Some("text" | "reasoning")) {
        return Err("Read-only OpenCode part".into());
    }
    validate_text(original, item)
}

pub(super) fn write(
    path: &Path,
    id: &str,
    edited: &Value,
    expected: &str,
) -> Result<(String, String), String> {
    let mut conn = open_db(path, true)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    let original = view(&tx, id)?;
    let (previous, version) = versioned_document(&original)?;
    edit::check_version(expected, &version)?;
    check_view(edited, FORMAT, id)?;
    check_db_edit(&original["session"], &edited["session"], &["title"])?;
    let before = index_records(array(&original["messages"], "messages")?, true)?;
    let after = index_records(array(&edited["messages"], "messages")?, true)?;
    for (key, entry) in &after {
        let native = before
            .get(key)
            .ok_or("Cannot insert or rename OpenCode messages")?;
        validate_message(native, entry, id)?;
    }
    if original == *edited {
        return Ok((previous, version));
    }
    let title = &edited["session"]["title"];
    crate::history::opencode_db::require_idle(&tx, id)?;
    if !title.is_null() && !title.is_string() {
        return Err("Invalid OpenCode title".into());
    }
    edit::preserve_private_backup(
        &backup_source(path, id),
        previous.as_bytes(),
        edit::BackupName::Beside,
    )?;
    if original["session"]["title"] != *title {
        tx.execute(
            "UPDATE session_v2 SET title=?1 WHERE id=?2",
            params![title.as_str(), id],
        )
        .map_err(db_error)?;
    }
    for (key, native) in before {
        let Some(entry) = after.get(key) else {
            crate::history::opencode_db::release_media(&tx, id, Some(key)).map_err(db_error)?;
            if !array(&native["parts"], "parts")?.is_empty() {
                tx.execute(
                    "DELETE FROM session_part WHERE message_id=?1 AND session_id=?2",
                    params![key, id],
                )
                .map_err(db_error)?;
            }
            tx.execute(
                "DELETE FROM session_message WHERE id=?1 AND session_id=?2",
                params![key, id],
            )
            .map_err(db_error)?;
            continue;
        };
        if native["message"]["data"] != entry["message"]["data"] {
            tx.execute(
                "UPDATE session_message SET data=?1 WHERE id=?2 AND session_id=?3",
                params![entry["message"]["data"].to_string(), key, id],
            )
            .map_err(db_error)?;
        }
        let remaining = index_parts(array(&entry["parts"], "parts")?)?;
        for (ordinal, old) in index_parts(array(&native["parts"], "parts")?)? {
            match remaining.get(&ordinal) {
                None => {
                    tx.execute("DELETE FROM session_part WHERE message_id=?1 AND session_id=?2 AND ordinal=?3",
                        params![key,id,ordinal]).map_err(db_error)?;
                }
                Some(part) if part["data"] != old["data"] => {
                    tx.execute("UPDATE session_part SET data=?1 WHERE message_id=?2 AND session_id=?3 AND ordinal=?4",
                        params![part["data"].to_string(),key,id,ordinal]).map_err(db_error)?;
                }
                _ => {}
            }
        }
    }
    let saved = view(&tx, id)?;
    if saved != *edited {
        return Err(edit::SESSION_EDIT_CONFLICT.into());
    }
    let canonical = versioned_document(&saved)?;
    tx.commit().map_err(db_error)?;
    Ok(canonical)
}
