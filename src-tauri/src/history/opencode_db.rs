use rusqlite::Connection;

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
