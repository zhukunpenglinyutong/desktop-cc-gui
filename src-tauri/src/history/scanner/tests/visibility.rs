use super::*;

/// Spawned Codex subagent rollouts share the parent's first user line.
/// They must not become extra sidebar rows, and a previously indexed
/// child must be pruned on the next scan.
#[test]
fn scan_skips_and_prunes_codex_subagent_rollouts() -> Result<(), String> {
    let home = scratch_dir("scan-codex-subagent");
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
    let rollout_dir = home
        .join(".codex")
        .join("sessions")
        .join("2026")
        .join("09")
        .join("10");
    std::fs::create_dir_all(&rollout_dir).map_err(|e| e.to_string())?;
    let cwd = workspace.display().to_string();
    let user = serde_json::json!({
        "type": "response_item",
        "payload": {
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": "改一下"}]
        }
    });
    std::fs::write(
            rollout_dir.join("rollout-2026-09-10T00-00-00-parent.jsonl"),
            format!(
                "{}\n{}\n",
                serde_json::json!({"type":"session_meta","payload":{"id":"parent","cwd":cwd,"source":"vscode"}}),
                user
            ),
        )
        .map_err(|e| e.to_string())?;
    let child_path = rollout_dir.join("rollout-2026-09-10T00-00-01-child.jsonl");
    std::fs::write(
            &child_path,
            format!(
                "{}\n{}\n",
                serde_json::json!({
                    "type": "session_meta",
                    "payload": {
                        "id": "child",
                        "cwd": cwd,
                        "source": {"subagent": {"thread_spawn": {"parent_thread_id": "parent", "depth": 1}}}
                    }
                }),
                user
            ),
        )
        .map_err(|e| e.to_string())?;

    let _guard = HomeGuard::set(&home);
    let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
    {
        let conn = db.0.lock();
        conn.execute(
            "INSERT INTO workspaces(id, path, name) VALUES('w1', ?1, 'ws')",
            [workspace.to_string_lossy().to_string()],
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
                "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title) VALUES('codex', 'child', ?1, ?2, 1, 1, '改一下')",
                rusqlite::params![workspace.to_string_lossy().to_string(), child_path.to_string_lossy().to_string()],
            )
            .map_err(|e| e.to_string())?;
    }
    let report = scan_with(&db, || {})?;
    assert_eq!(report.reparsed, 1);
    let ids: Vec<String> = {
        let conn = db.0.lock();
        let mut stmt = conn
            .prepare("SELECT session_id FROM sessions WHERE engine='codex' ORDER BY session_id")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
    };
    assert_eq!(ids, vec!["parent".to_string()]);
    drop(db);
    std::fs::remove_dir_all(&home).ok();
    Ok(())
}

/// DSH writes one compressed log per spawned child. Those files must not
/// become extra sidebar rows, and a previously indexed child must be
/// pruned on the next scan.
#[test]
fn scan_skips_and_prunes_dsh_subagent_sessions() -> Result<(), String> {
    let home = scratch_dir("scan-dsh-subagent");
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
    let cwd = workspace.display().to_string();
    let escaped = cwd.replace('\\', "\\\\");
    let project = home.join(".dsh").join("sessions").join("--ws--");
    let parent_dir = project.join("parent");
    let child_dir = project.join("child");
    write_zstd_jsonl(
        &parent_dir.join("session.v3.jsonl.zstd"),
        &[
            &format!(
                r#"{{"type":"session","version":3,"id":"parent","cwd":"{escaped}","createdAt":1,"isSeeded":false,"delegationDepth":0}}"#
            ),
            r#"{"type":"user/message","time":1,"data":{"content":[{"type":"text","text":"review"}]}}"#,
        ],
    );
    let child_path = child_dir.join("session.v3.jsonl.zstd");
    write_zstd_jsonl(
        &child_path,
        &[
            &format!(
                r#"{{"type":"session","version":3,"id":"child","cwd":"{escaped}","createdAt":1,"isSeeded":false,"origin":"subagent","parentSession":"parent","delegationDepth":1}}"#
            ),
            r#"{"type":"user/message","time":1,"data":{"content":[{"type":"text","text":"你是一名只读代码评审员"}]}}"#,
        ],
    );
    let _guard = HomeGuard::set(&home);
    let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
    {
        let conn = db.0.lock();
        conn.execute(
            "INSERT INTO workspaces(id, path, name) VALUES('w1', ?1, 'ws')",
            [workspace.to_string_lossy().to_string()],
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
                "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title) VALUES('dsh', 'child', ?1, ?2, 1, 1, '你是一名只读代码评审员')",
                rusqlite::params![workspace.to_string_lossy().to_string(), child_path.to_string_lossy().to_string()],
            )
            .map_err(|e| e.to_string())?;
    }
    let report = scan_with(&db, || {})?;
    assert_eq!(report.reparsed, 1);
    let ids: Vec<String> = {
        let conn = db.0.lock();
        let mut stmt = conn
            .prepare("SELECT session_id FROM sessions WHERE engine='dsh' ORDER BY session_id")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
    };
    assert_eq!(ids, vec!["parent".to_string()]);
    drop(db);
    std::fs::remove_dir_all(&home).ok();
    Ok(())
}

/// An earlier scan (before the db arm filtered subagents / empty sessions)
/// indexed rows that discovery no longer returns. The prune must drop them
/// from the sidebar while leaving the still-visible session alone.
#[test]
fn scan_prunes_hidden_opencode_sessions() -> Result<(), String> {
    let home = scratch_dir("scan-opencode-hidden");
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
    let ws = workspace.to_string_lossy().to_string();
    let data_root = home.join(".local/share/opencode");
    std::fs::create_dir_all(&data_root).map_err(|e| e.to_string())?;
    let opencode_db = data_root.join("opencode.db");
    {
        let conn = rusqlite::Connection::open(&opencode_db).map_err(|e| e.to_string())?;
        conn.execute_batch(
            "CREATE TABLE session(id TEXT PRIMARY KEY, directory TEXT NOT NULL,
                    parent_id TEXT, time_archived INTEGER, time_updated INTEGER NOT NULL);
                 CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT NOT NULL);",
        )
        .map_err(|e| e.to_string())?;
        let session = |id: &str, parent: Option<&str>, updated: i64| {
            conn.execute(
                "INSERT INTO session VALUES(?1,?2,?3,NULL,?4)",
                rusqlite::params![id, ws, parent, updated],
            )
            .map_err(|e| e.to_string())
        };
        session("ses_visible", None, 3)?;
        session("ses_subagent", Some("ses_visible"), 2)?;
        session("ses_empty", None, 1)?;
        conn.execute("INSERT INTO message VALUES('m_visible','ses_visible')", [])
            .map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO message VALUES('m_subagent','ses_subagent')",
            [],
        )
        .map_err(|e| e.to_string())?;
    }
    let _guard = HomeGuard::set(&home);
    let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
    {
        let conn = db.0.lock();
        conn.execute(
            "INSERT INTO workspaces(id, path, name) VALUES('w1', ?1, 'ws')",
            [&ws],
        )
        .map_err(|e| e.to_string())?;
        let index = |id: &str| {
            conn.execute(
                    "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title) VALUES('opencode', ?1, ?2, ?3, 1, 1, '')",
                    rusqlite::params![
                        id,
                        ws,
                        crate::history::opencode_db_session_path(&opencode_db, id)
                            .to_string_lossy()
                            .to_string()
                    ],
                )
                .map_err(|e| e.to_string())
        };
        index("ses_visible")?;
        index("ses_subagent")?;
        index("ses_empty")?;
    }
    scan_with(&db, || {})?;
    let ids: Vec<String> = {
        let conn = db.0.lock();
        let mut stmt = conn
            .prepare("SELECT session_id FROM sessions WHERE engine='opencode' ORDER BY session_id")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
    };
    assert_eq!(ids, vec!["ses_visible".to_string()]);
    drop(db);
    std::fs::remove_dir_all(&home).ok();
    Ok(())
}

/// Rows indexed from the JSON tree before OpenCode 1.2+ migrated it into
/// opencode.db follow the database copy: a visible one is re-pointed to
/// its database row, one the database hides (archived) leaves the sidebar
/// instead of lingering on the frozen file, and a tree newer than the
/// database (a 1.1 binary still in use) keeps its tree row.
#[test]
fn scan_resolves_tree_rows_superseded_by_the_database() -> Result<(), String> {
    let home = scratch_dir("scan-opencode-migrated");
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
    let ws = workspace.to_string_lossy().to_string();
    // Build every component with `join`, exactly as `opencode_data_roots`
    // does: the row stores discovery's path text verbatim, so a literal
    // `.local/share/opencode` would differ on Windows (`\` vs `/`) even
    // though it names the same directory.
    let data_root = home.join(".local").join("share").join("opencode");
    let project = data_root.join("storage").join("session").join("b8119e41");
    std::fs::create_dir_all(&project).map_err(|e| e.to_string())?;
    for (id, updated) in [("ses_live", 2), ("ses_archived", 1), ("ses_downgraded", 50)] {
        std::fs::write(
                project.join(format!("{id}.json")),
                serde_json::json!({"id": id, "projectID": "b8119e41", "directory": ws, "time": {"updated": updated}})
                    .to_string(),
            )
            .map_err(|e| e.to_string())?;
    }
    let opencode_db = data_root.join("opencode.db");
    {
        let conn = rusqlite::Connection::open(&opencode_db).map_err(|e| e.to_string())?;
        conn.execute_batch(
            "CREATE TABLE session(id TEXT PRIMARY KEY, directory TEXT NOT NULL,
                    parent_id TEXT, time_archived INTEGER, time_updated INTEGER NOT NULL);
                 CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT NOT NULL);",
        )
        .map_err(|e| e.to_string())?;
        for (id, archived, updated) in [
            ("ses_live", None, 2),
            ("ses_archived", Some(9), 5),
            ("ses_downgraded", None, 10),
        ] {
            conn.execute(
                "INSERT INTO session VALUES(?1,?2,NULL,?3,?4)",
                rusqlite::params![id, ws, archived, updated],
            )
            .map_err(|e| e.to_string())?;
            conn.execute("INSERT INTO message VALUES(?1,?1)", [id])
                .map_err(|e| e.to_string())?;
        }
    }
    let _guard = HomeGuard::set(&home);
    let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
    {
        let conn = db.0.lock();
        conn.execute(
            "INSERT INTO workspaces(id, path, name) VALUES('w1', ?1, 'ws')",
            [&ws],
        )
        .map_err(|e| e.to_string())?;
        for id in ["ses_live", "ses_archived", "ses_downgraded"] {
            conn.execute(
                    "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title) VALUES('opencode', ?1, ?2, ?3, 1, 1, '')",
                    rusqlite::params![id, ws, project.join(format!("{id}.json")).to_string_lossy().to_string()],
                )
                .map_err(|e| e.to_string())?;
        }
    }
    scan_with(&db, || {})?;
    let rows: Vec<(String, String)> = {
        let conn = db.0.lock();
        let mut stmt = conn
                .prepare("SELECT session_id, file_path FROM sessions WHERE engine='opencode' ORDER BY session_id")
                .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
    };
    let live = crate::history::opencode_db_session_path(&opencode_db, "ses_live");
    assert_eq!(
        rows,
        vec![
            (
                "ses_downgraded".to_string(),
                project
                    .join("ses_downgraded.json")
                    .to_string_lossy()
                    .to_string()
            ),
            ("ses_live".to_string(), live.to_string_lossy().to_string()),
        ]
    );
    drop(db);
    std::fs::remove_dir_all(&home).ok();
    Ok(())
}
