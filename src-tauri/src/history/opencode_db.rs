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
        let (key, value) = row.map_err(|e| e.to_string())?;
        if let Some((db, id)) =
            super::split_opencode_db_path(Path::new(&key[DELETED_PREFIX.len()..]))
        {
            let copy = serde_json::from_str(&value).map_err(|e| e.to_string())?;
            copies.entry(db).or_default().insert(id, copy);
        }
    }
    Ok(copies)
}
