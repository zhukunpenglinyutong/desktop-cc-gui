use rusqlite::Connection;

pub(super) fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(include_str!("schema.sql"))?;
    // NB: no `cache_version` meta row — it was written but never read; cache
    // freshness is carried by the scanner's stat signature (see CACHE_VERSION).
    retire_usage_ledger(conn)?;
    add_columns(conn, "web_devices", &[("name", "TEXT")])?;
    add_columns(
        conn,
        "workspaces",
        &[
            ("sort_order", "INTEGER"),
            #[cfg(any(windows, test))]
            ("agy_revoked_at", "INTEGER"),
            ("pinned", "INTEGER NOT NULL DEFAULT 0"),
            ("group_id", "TEXT"),
            // Plugin-provided metadata, e.g. a remote WSL workspace.
            ("meta", "TEXT"),
            // A worktree's parent_id points to its parent workspace.
            ("kind", "TEXT"),
            ("parent_id", "TEXT"),
        ],
    )?;
    add_columns(
        conn,
        "sessions",
        &[("accepted_frames_signature", "TEXT NOT NULL DEFAULT ''")],
    )?;
    // A newly added native-title column requires fresh scanner observations.
    if add_columns(
        conn,
        "sessions",
        &[
            ("native_title", "TEXT"),
            ("native_title_signature", "TEXT NOT NULL DEFAULT ''"),
        ],
    )? {
        conn.execute("DELETE FROM meta WHERE key='stat_signature'", [])?;
    }
    // Remote sessions have no sessions row to join when purging a workspace.
    add_columns(
        conn,
        "accepted_internal_frames",
        &[("workspace_path", "TEXT NOT NULL DEFAULT ''")],
    )?;
    invalidate_codex_tool_rows(conn)
}

/// All identifiers and definitions are fixed by this migration. Return whether
/// any column was added, including when resuming a partial upgrade.
fn add_columns(conn: &Connection, table: &str, columns: &[(&str, &str)]) -> rusqlite::Result<bool> {
    let existing = conn
        .prepare(&format!("PRAGMA table_info({table})"))?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut added = false;
    for &(name, definition) in columns {
        if !existing.iter().any(|column| column == name) {
            conn.execute(
                &format!("ALTER TABLE {table} ADD COLUMN {name} {definition}"),
                [],
            )?;
            added = true;
        }
    }
    Ok(added)
}

fn invalidate_codex_tool_rows(conn: &Connection) -> rusqlite::Result<()> {
    // Codex tool rows now contribute to sidebar counts and full-text search.
    // Invalidate the two derived records together; the scanner reads the
    // native file again and retains user-managed session metadata.
    let tx = conn.unchecked_transaction()?;
    if tx.execute(
        "INSERT OR IGNORE INTO meta(key,value) VALUES('codex_history_tool_rows_v1','1')",
        [],
    )? != 0
    {
        tx.execute(
            "UPDATE sessions SET file_mtime_ms=-1 WHERE engine='codex'",
            [],
        )?;
        tx.execute("DELETE FROM fts_state WHERE engine='codex'", [])?;
        tx.execute("DELETE FROM meta WHERE key='stat_signature'", [])?;
    }
    tx.commit()?;
    Ok(())
}

/// The old in-app usage ledger (settings 用量) is retired: usage statistics are
/// now computed read-only from each CLI's own session logs (`usage_stats`,
/// separate usage-stats.db). Nothing writes or reads the table any more, but
/// it is renamed rather than dropped: it holds turns of engines the new
/// scanner does not cover yet and history whose CLI logs were cleaned up, so
/// the data stays recoverable. A later release can drop the legacy table.
pub(super) fn retire_usage_ledger(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    let table_exists = |name: &str| -> rusqlite::Result<bool> {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            [name],
            |row| row.get(0),
        )
    };
    if table_exists("usage_ledger")? && !table_exists("usage_ledger_legacy")? {
        conn.execute_batch(
            "ALTER TABLE usage_ledger RENAME TO usage_ledger_legacy;
             DROP INDEX IF EXISTS idx_usage_ledger_ts;",
        )?;
    }
    Ok(())
}
