use rusqlite::Connection;

pub(super) fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(include_str!("schema.sql"))?;
    // NB: no `cache_version` meta row — it was written but never read; cache
    // freshness is carried by the scanner's stat signature (see CACHE_VERSION).
    retire_usage_ledger(conn)?;
    migrate_device_and_workspace_columns(conn)?;
    migrate_history_columns(conn)?;
    migrate_workspace_metadata(conn)?;
    invalidate_codex_tool_rows(conn)
}

fn migrate_device_and_workspace_columns(conn: &Connection) -> rusqlite::Result<()> {
    // Additive migration: a name the user gave a paired device, shown instead
    // of the user-agent summary.
    let has_device_name = conn
        .prepare("PRAGMA table_info(web_devices)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .flatten()
        .any(|name| name == "name");
    if !has_device_name {
        conn.execute("ALTER TABLE web_devices ADD COLUMN name TEXT", [])?;
    }

    // Additive migration: user-defined workspace order (drag reorder).
    let has_sort_order = conn
        .prepare("PRAGMA table_info(workspaces)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .flatten()
        .any(|name| name == "sort_order");
    if !has_sort_order {
        conn.execute("ALTER TABLE workspaces ADD COLUMN sort_order INTEGER", [])?;
    }
    #[cfg(any(windows, test))]
    if !conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('workspaces') WHERE name='agy_revoked_at')",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        conn.execute(
            "ALTER TABLE workspaces ADD COLUMN agy_revoked_at INTEGER",
            [],
        )?;
    }
    let has_pinned = conn
        .prepare("PRAGMA table_info(workspaces)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .flatten()
        .any(|name| name == "pinned");
    if !has_pinned {
        conn.execute(
            "ALTER TABLE workspaces ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }

    // Additive migration: sidebar group assignment (工作区分组), matching the
    // legacy app's per-workspace `settings.groupId` in workspaces.json.
    let has_group_id = conn
        .prepare("PRAGMA table_info(workspaces)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .flatten()
        .any(|name| name == "group_id");
    if !has_group_id {
        conn.execute("ALTER TABLE workspaces ADD COLUMN group_id TEXT", [])?;
    }
    Ok(())
}

fn migrate_history_columns(conn: &Connection) -> rusqlite::Result<()> {
    // Additive migration: history hides only internal frames accepted by a
    // live validator. The signature participates in scanner reuse decisions.
    let has_accepted_frames_signature = conn
        .prepare("PRAGMA table_info(sessions)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .flatten()
        .any(|name| name == "accepted_frames_signature");
    if !has_accepted_frames_signature {
        conn.execute(
            "ALTER TABLE sessions ADD COLUMN accepted_frames_signature TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }

    // 原生标题的上次观测值与 sidecar 签名单独保存，不混入消息帧身份。
    let mut added_native_title_columns = false;
    for (name, definition) in [
        ("native_title", "TEXT"),
        ("native_title_signature", "TEXT NOT NULL DEFAULT ''"),
    ] {
        let exists = conn
            .prepare("PRAGMA table_info(sessions)")?
            .query_map([], |row| row.get::<_, String>(1))?
            .flatten()
            .any(|column| column == name);
        if !exists {
            conn.execute(
                &format!("ALTER TABLE sessions ADD COLUMN {name} {definition}"),
                [],
            )?;
            added_native_title_columns = true;
        }
    }
    if added_native_title_columns {
        // 新列尚无观测值，不能沿用此前的全局扫描缓存。
        conn.execute("DELETE FROM meta WHERE key='stat_signature'", [])?;
    }
    Ok(())
}

fn migrate_workspace_metadata(conn: &Connection) -> rusqlite::Result<()> {
    // Additive migration: opaque per-workspace metadata from host-capability
    // callers (plugin `workspaces.add`, e.g. { wsl: { hostId, distro } } for
    // remote distro paths that do not exist on this machine).
    let has_meta = conn
        .prepare("PRAGMA table_info(workspaces)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .flatten()
        .any(|name| name == "meta");
    if !has_meta {
        conn.execute("ALTER TABLE workspaces ADD COLUMN meta TEXT", [])?;
    }

    // Additive migration: recorded frame identities carry the workspace they
    // were accepted in. Remote sessions never get a `sessions` row, so without
    // this the workspace purge cannot reach their rows and the table grows
    // until the global cap rejects every later recording.
    let has_frame_workspace = conn
        .prepare("PRAGMA table_info(accepted_internal_frames)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .flatten()
        .any(|name| name == "workspace_path");
    if !has_frame_workspace {
        conn.execute(
            "ALTER TABLE accepted_internal_frames ADD COLUMN workspace_path TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }

    // Additive migration: git worktree children hang under their parent
    // workspace row in the sidebar (kind="worktree"). Matches the legacy
    // app's per-workspace `kind` in workspaces.json.
    let has_kind = conn
        .prepare("PRAGMA table_info(workspaces)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .flatten()
        .any(|name| name == "kind");
    if !has_kind {
        conn.execute("ALTER TABLE workspaces ADD COLUMN kind TEXT", [])?;
    }

    // Additive migration: worktree child's parent workspace row
    // (parent_id → workspaces.id; only set when kind="worktree").
    let has_parent_id = conn
        .prepare("PRAGMA table_info(workspaces)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .flatten()
        .any(|name| name == "parent_id");
    if !has_parent_id {
        conn.execute("ALTER TABLE workspaces ADD COLUMN parent_id TEXT", [])?;
    }
    Ok(())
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
