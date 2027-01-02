use rusqlite::{Connection, OptionalExtension};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub(super) fn has_table(conn: &Connection, table: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [table],
        |row| row.get(0),
    )
}

pub(super) fn has_v2_session(conn: &Connection, session_id: &str) -> rusqlite::Result<bool> {
    if !has_table(conn, "session_v2")? {
        return Ok(false);
    }
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM session_v2 WHERE id=?1)",
        [session_id],
        |row| row.get(0),
    )
}

// 删除 2.x 时只标记同一数据目录下的旧快照。1.x 续聊更新时间后仍可发现。
const DELETED_PREFIX: &str = "opencode-v2-deleted:";

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct LegacyCopies {
    pub sqlite: Option<i64>,
    pub tree_until: Option<i64>,
}

pub(super) type DeletedCopies = HashMap<PathBuf, HashMap<String, LegacyCopies>>;

impl LegacyCopies {
    pub fn snapshot(conn: &Connection, db: &Path, id: &str) -> rusqlite::Result<Self> {
        let sqlite = if conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('session') WHERE name='time_updated')",
            [],
            |row| row.get::<_, bool>(0),
        )? {
            conn.query_row(
                "SELECT coalesce(time_updated,0) FROM session WHERE id=?1",
                [id],
                |r| r.get(0),
            )
            .optional()?
        } else {
            None
        };
        // 旧 JSON 树只有在其更新时间不晚于 2.x 时才会被该会话覆盖。
        let tree_until = if db.with_file_name("storage").join("session").is_dir() {
            conn.query_row(
                "SELECT time_updated FROM session_v2 WHERE id=?1",
                [id],
                |r| r.get(0),
            )?
        } else {
            None
        };
        Ok(Self { sqlite, tree_until })
    }

    pub fn remember(&self, app: &crate::db::Db, db: &Path, id: &str) -> Result<(), String> {
        if self.sqlite.is_none() && self.tree_until.is_none() {
            return Ok(());
        }
        let address = super::opencode_db_session_path(db, id);
        let key = format!("{DELETED_PREFIX}{}", address.display());
        let value = serde_json::to_string(self).map_err(|e| e.to_string())?;
        app.0
            .lock()
            .execute(
                "INSERT OR REPLACE INTO meta(key,value) VALUES(?1,?2)",
                [key, value],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

pub(super) fn deleted_copies(app: &crate::db::Db) -> Result<DeletedCopies, String> {
    let conn = app.read();
    let mut stmt = conn
        .prepare("SELECT key,value FROM meta WHERE key GLOB ?1")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([format!("{DELETED_PREFIX}*")], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|e| e.to_string())?;
    let mut copies = DeletedCopies::new();
    for row in rows {
        let (key, value) = match row {
            Ok(pair) => pair,
            Err(
                rusqlite::Error::InvalidColumnType(..)
                | rusqlite::Error::FromSqlConversionFailure(..),
            ) => continue,
            Err(e) => return Err(e.to_string()),
        };
        if let Some((db, id)) =
            super::split_opencode_db_path(Path::new(&key[DELETED_PREFIX.len()..]))
        {
            let Ok(copy) = serde_json::from_str(&value) else {
                eprintln!("[history] ignoring malformed OpenCode deletion marker");
                continue;
            };
            copies.entry(db).or_default().insert(id, copy);
        }
    }
    Ok(copies)
}

pub(super) fn column(conn: &Connection, table: &str, name: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name=?2)",
        [table, name],
        |r| r.get(0),
    )
}

pub(super) fn require_idle(conn: &Connection, id: &str) -> Result<(), String> {
    let mut busy = Vec::new();
    for field in ["time_suspended", "time_compacting", "time_busy"] {
        if column(conn, "session_v2", field).map_err(|e| e.to_string())? {
            busy.push(
                if field == "time_busy"
                    && column(conn, "session_v2", "time_idle").map_err(|e| e.to_string())?
                {
                    "time_busy IS NOT NULL AND (time_idle IS NULL OR time_busy>time_idle)"
                        .to_string()
                } else {
                    format!("{field} IS NOT NULL")
                },
            );
        }
    }
    if has_table(conn, "session_inbox").map_err(|e| e.to_string())?
        && column(conn, "session_inbox", "payload").map_err(|e| e.to_string())?
    {
        busy.push("EXISTS(SELECT 1 FROM session_inbox WHERE session_id=?1)".into());
    }
    if has_table(conn, "job").map_err(|e| e.to_string())? {
        let owner = if column(conn, "job", "child_session_id").map_err(|e| e.to_string())? {
            "session_id=?1 OR child_session_id=?1"
        } else {
            "session_id=?1"
        };
        busy.push(format!("EXISTS(SELECT 1 FROM job WHERE ({owner}) AND status NOT IN ('completed','failed','cancelled'))"));
    }
    if !busy.is_empty()
        && conn
            .query_row(
                &format!("SELECT {} FROM session_v2 WHERE id=?1", busy.join(" OR ")),
                [id],
                |r| r.get::<_, bool>(0),
            )
            .map_err(|e| e.to_string())?
    {
        return Err("CCGUI_SESSION_NATIVE_BUSY: OpenCode session has pending work".into());
    }
    Ok(())
}

// 只回收本次解除引用且不再被其他消息使用的附件。
pub(super) fn release_media(
    conn: &Connection,
    id: &str,
    message: Option<&str>,
) -> rusqlite::Result<()> {
    for table in ["blob", "codemode_repl_blob"] {
        if message.is_some() && table != "blob" {
            continue;
        }
        let refs = format!("{table}_ref");
        if !has_table(conn, &refs)? {
            continue;
        }
        let mut hashes = std::collections::HashSet::new();
        let mut sql = format!("DELETE FROM {refs} WHERE session_id=?1");
        let mut args = vec![id];
        if let Some(message) = message {
            sql.push_str(" AND message_id=?2");
            args.push(message);
        }
        sql.push_str(" RETURNING hash");
        let mut stmt = conn.prepare(&sql)?;
        for row in stmt.query_map(rusqlite::params_from_iter(args), |r| r.get::<_, String>(0))? {
            hashes.insert(row?);
        }
        let mut delete = conn.prepare(&format!(
            "DELETE FROM {table} WHERE hash=?1 AND NOT EXISTS(SELECT 1 FROM {refs} WHERE hash=?1)"
        ))?;
        for hash in hashes {
            delete.execute([hash])?;
        }
    }
    Ok(())
}

pub(super) fn session_signatures(
    db: &Path,
    ids: &[&str],
) -> rusqlite::Result<HashMap<String, (i64, i64)>> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let conn = Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let tx = conn.unchecked_transaction()?;
    let mut signatures = HashMap::new();
    let ids = serde_json::to_string(ids)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let mut stmt = tx.prepare(
        "SELECT id,coalesce(time_updated,0) FROM session_v2 WHERE id IN (SELECT value FROM json_each(?1))",
    )?;
    for row in stmt.query_map([&ids], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
    })? {
        let (id, updated) = row?;
        signatures.insert(id, (DefaultHasher::new(), updated));
    }
    for (table, fields) in [
        ("session_message", "id,type,seq,time_created,data"),
        ("session_part", "message_id,ordinal,data"),
        ("blob_ref", "message_id,hash"),
    ] {
        if !has_table(&tx, table)? {
            continue;
        }
        let mut stmt = tx.prepare(&format!("SELECT session_id,{fields} FROM {table} WHERE session_id IN (SELECT value FROM json_each(?1))"))?;
        let count = stmt.column_count();
        let mut rows = stmt.query([&ids])?;
        while let Some(row) = rows.next()? {
            let rusqlite::types::ValueRef::Text(id) = row.get_ref(0)? else {
                continue;
            };
            let Ok(id) = std::str::from_utf8(id) else {
                continue;
            };
            let Some((hash, _)) = signatures.get_mut(id) else {
                continue;
            };
            table.hash(hash);
            for i in 1..count {
                match row.get_ref(i)? {
                    rusqlite::types::ValueRef::Integer(n) => n.hash(hash),
                    rusqlite::types::ValueRef::Text(s) => s.hash(hash),
                    _ => ().hash(hash),
                }
            }
        }
    }
    // 虚拟地址没有独立文件，使用前端 number 可无损传递的 53 位内容签名。
    Ok(signatures
        .into_iter()
        .map(|(id, (h, time))| (id, ((h.finish() >> 11) as i64, time)))
        .collect())
}
