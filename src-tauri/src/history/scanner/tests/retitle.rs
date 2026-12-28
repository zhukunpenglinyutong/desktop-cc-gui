use super::*;

#[test]
fn failed_scan_transaction_suppresses_completion_and_retries_same_files() -> Result<(), String> {
    let home = scratch_dir("scan-meta-rollback");
    let codex = home.join(".codex");
    let (_home, _codex, workspace, db) = codex_gc_fixture(&home, &codex)?;
    write_codex_rollout(&codex, &workspace, "existing")?;
    scan_with(&db, || {})?;
    let signature = || {
        db.0.lock()
            .query_row(
                "SELECT value FROM meta WHERE key='stat_signature'",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap()
    };
    let previous = signature();
    write_codex_rollout(&codex, &workspace, "pending")?;
    db.0.lock()
        .execute_batch(
            "CREATE TEMP TRIGGER fail_signature BEFORE INSERT ON meta
             WHEN NEW.key='stat_signature'
             BEGIN SELECT RAISE(ABORT, 'signature write failed'); END;",
        )
        .unwrap();

    let events = std::cell::RefCell::new(Vec::new());
    let scan = || {
        let guard = SCAN_LOCK.lock();
        scan_inner(
            &db,
            || events.borrow_mut().push("changed"),
            |p| {
                if p.finished {
                    assert_eq!(p.done, p.total);
                    events.borrow_mut().push("finished");
                } else if p.done == 0 {
                    events.borrow_mut().push("started");
                }
            },
            &guard,
        )
    };
    assert!(scan().err().unwrap().contains("signature write failed"));
    assert_eq!(events.take(), ["started"]);
    assert_eq!(signature(), previous);
    assert_eq!(session_count(&db, "codex", "existing"), 1);
    assert_eq!(session_count(&db, "codex", "pending"), 0);

    db.0.lock()
        .execute_batch("DROP TRIGGER fail_signature")
        .unwrap();
    assert_eq!(scan()?.reparsed, 1);
    assert_eq!(events.take(), ["started", "changed", "finished"]);
    assert_ne!(signature(), previous);
    assert_eq!(session_count(&db, "codex", "pending"), 1);
    assert_eq!(scan()?.reparsed, 0);
    assert!(events.take().is_empty());
    drop(db);
    std::fs::remove_dir_all(&home).unwrap();
    Ok(())
}

#[test]
fn retitle_migration_retries_after_partial_parse_failure() -> Result<(), String> {
    let home = scratch_dir("scan-retitle-retry");
    let workspace = home.join("ws");
    let sessions_dir = home.join(".omp").join("agent").join("sessions").join("-ws");
    std::fs::create_dir_all(&sessions_dir).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;

    let session_contents = |id: &str, title: &str| {
        format!(
                "{}\n{}\n",
                format!(
                    "{{\"type\":\"session\",\"version\":3,\"id\":\"{id}\",\"timestamp\":\"2026-09-05T07:13:57.946Z\",\"cwd\":\"{}\"}}",
                    workspace.display().to_string().replace('\\', "\\\\")
                ),
                format!(
                    "{{\"type\":\"message\",\"timestamp\":\"2026-09-05T07:14:06.682Z\",\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"text\",\"text\":\"{title}\"}}]}}}}"
                )
            )
    };
    let valid_path = sessions_dir.join("valid.jsonl");
    let retry_path = sessions_dir.join("retry.jsonl");
    std::fs::write(&valid_path, session_contents("valid", "valid title"))
        .map_err(|e| e.to_string())?;
    std::fs::write(&retry_path, session_contents("retry", "repaired title"))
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
    }
    assert_eq!(scan_with(&db, || {})?.reparsed, 2);
    let original_signature: String = {
        let conn = db.0.lock();
        conn.query_row(
            "SELECT value FROM meta WHERE key='stat_signature'",
            [],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?
    };

    {
        let conn = db.0.lock();
        conn.execute(
                "UPDATE sessions SET title='<recommended_plugins>stale' WHERE session_id IN ('valid', 'retry')",
                [],
            )
            .map_err(|e| e.to_string())?;
        conn.execute("UPDATE meta SET value='7' WHERE key='title_version'", [])
            .map_err(|e| e.to_string())?;
    }
    std::fs::write(&retry_path, "not a session\n").map_err(|e| e.to_string())?;
    let workspace_paths = vec![workspace.to_string_lossy().to_string()];
    let (_, malformed_signature) = stat_all(
        &workspace_paths,
        &gather_candidates(&workspace_paths, &db)?,
        "",
    );
    assert_ne!(malformed_signature, original_signature);

    let partial = scan_with(&db, || {})?;
    assert_eq!(partial.reparsed, 1);
    {
        let conn = db.0.lock();
        let (version, signature, valid_title, retry_title): (String, String, String, String) = conn
            .query_row(
                "SELECT
                        (SELECT value FROM meta WHERE key='title_version'),
                        (SELECT value FROM meta WHERE key='stat_signature'),
                        (SELECT title FROM sessions WHERE session_id='valid'),
                        (SELECT title FROM sessions WHERE session_id='retry')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .map_err(|e| e.to_string())?;
        assert_eq!(version, "7");
        assert_eq!(signature, original_signature);
        assert_eq!(valid_title, "valid title");
        assert_eq!(retry_title, "<recommended_plugins>stale");
    }

    std::fs::write(&retry_path, session_contents("retry", "repaired title"))
        .map_err(|e| e.to_string())?;
    scan_with(&db, || {})?;
    {
        let conn = db.0.lock();
        let (version, signature, retry_title): (String, String, String) = conn
            .query_row(
                "SELECT
                        (SELECT value FROM meta WHERE key='title_version'),
                        (SELECT value FROM meta WHERE key='stat_signature'),
                        (SELECT title FROM sessions WHERE session_id='retry')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(|e| e.to_string())?;
        let (_, repaired_signature) = stat_all(
            &workspace_paths,
            &gather_candidates(&workspace_paths, &db)?,
            "",
        );
        assert_eq!(version, TITLE_VERSION);
        assert_eq!(signature, repaired_signature);
        assert_eq!(retry_title, "repaired title");
    }

    drop(db);
    std::fs::remove_dir_all(&home).ok();
    Ok(())
}

#[test]
fn scan_distinguishes_empty_and_image_only_sessions_after_upgrade() -> Result<(), String> {
    let home = scratch_dir("scan-empty-threads");
    let workspace = home.join("ws");
    let dir = home.join(".codex/sessions");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    let _guard = HomeGuard::set(&home);
    let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
    db.0.lock()
        .execute(
            "INSERT INTO workspaces(id, path, name) VALUES('w1', ?1, 'ws')",
            [workspace.to_string_lossy().as_ref()],
        )
        .unwrap();
    let write = |id: &str, part: Option<serde_json::Value>| {
        let header = serde_json::json!({"type":"session_meta","payload":{"id":id,"cwd":workspace}});
        let mut body = format!("{header}\n");
        if let Some(part) = part {
            let turn = serde_json::json!({"type":"response_item","payload":{
                "type":"message","role":"user","content":[part]
            }});
            body.push_str(&format!("{turn}\n"));
        }
        std::fs::write(
            dir.join(format!("rollout-2026-09-06T21-52-11-{id}.jsonl")),
            body,
        )
        .unwrap();
    };
    write("empty", None);
    write(
        "picture",
        Some(serde_json::json!({"type":"input_image","image_url":"data:image/png;base64,aGk="})),
    );
    write(
        "text",
        Some(serde_json::json!({"type":"input_text","text":"hello"})),
    );
    assert_eq!(scan_with(&db, || {})?.reparsed, 3);
    let counts = || {
        let conn = db.0.lock();
        let mut query = conn
            .prepare("SELECT message_count FROM sessions ORDER BY session_id")
            .unwrap();
        query
            .query_map([], |r| r.get::<_, i64>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    };
    assert_eq!(counts(), [0, 1, 1]);
    db.0.lock()
        .execute_batch(
            "UPDATE sessions SET message_count=0 WHERE session_id='picture';
             UPDATE meta SET value='12' WHERE key='title_version';",
        )
        .unwrap();
    assert_eq!(scan_with(&db, || {})?.reparsed, 2);
    assert_eq!(counts(), [0, 1, 1]);
    assert_eq!(scan_with(&db, || {})?.reparsed, 0);
    write(
        "empty",
        Some(serde_json::json!({"type":"input_text","text":"hello"})),
    );
    assert_eq!(scan_with(&db, || {})?.reparsed, 1);
    assert_eq!(counts(), [1, 1, 1]);
    drop(db);
    std::fs::remove_dir_all(&home).ok();
    Ok(())
}
