use super::*;

#[test]
fn delete_unscanned_failed_sessions_on_first_attempt() -> Result<(), String> {
    let home = scratch_dir(&format!("delete-unscanned-{}", uuid::Uuid::new_v4()));
    let _home_guard = HomeGuard::set(&home);
    // HomeGuard owns HOME_LOCK; restore engine overrides even on a panic.
    struct EngineHomes(Vec<(&'static str, Option<std::ffi::OsString>)>);
    impl Drop for EngineHomes {
        fn drop(&mut self) {
            for (key, value) in &self.0 {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }
    let _engine_homes = EngineHomes(
        ["CODEX_HOME", "CLAUDE_CONFIG_DIR"]
            .into_iter()
            .map(|key| (key, std::env::var_os(key)))
            .collect(),
    );
    std::env::set_var("CODEX_HOME", home.join(".codex"));
    std::env::set_var("CLAUDE_CONFIG_DIR", home.join(".claude"));
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
    let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
    db.0.lock()
        .execute(
            "INSERT INTO workspaces(id,path,name) VALUES('w1',?1,'ws')",
            [workspace.to_string_lossy().as_ref()],
        )
        .map_err(|e| e.to_string())?;
    let session_id = "failed-first-turn";
    let claude_path = home
        .join(".claude")
        .join("projects")
        .join(crate::history::claude_encode_project_path(
            &workspace.to_string_lossy(),
        ))
        .join(format!("{session_id}.jsonl"));
    let codex_path = home
        .join(".codex")
        .join("sessions")
        .join("2026")
        .join("09")
        .join("18")
        .join(format!("rollout-2026-09-18T00-00-00-{session_id}.jsonl"));
    let fixtures = [
        (
            "claude",
            claude_path,
            vec![serde_json::json!({
                "type": "user", "sessionId": session_id,
                "message": {"role": "user", "content": "hello"}
            })],
        ),
        (
            "codex",
            codex_path,
            vec![
                serde_json::json!({"type": "session_meta", "payload": {
                    "id": session_id, "cwd": workspace.to_string_lossy()
                }}),
                serde_json::json!({"type": "response_item", "payload": {
                    "type": "message", "role": "user",
                    "content": [{"type": "input_text", "text": "hello"}]
                }}),
            ],
        ),
    ];
    for (engine, path, lines) in &fixtures {
        // Each engine starts with a real file and no sessions-table row.
        std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
        let text = lines
            .iter()
            .map(serde_json::Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        std::fs::write(path, text).map_err(|e| e.to_string())?;
        db.remember_session_model(engine, session_id, "model", 1)?;
        db.remember_session_effort(engine, session_id, "high", 1)?;
        db.record_accepted_internal_frame_hash(
            engine,
            session_id,
            &"a".repeat(64),
            &workspace.to_string_lossy(),
        )?;
        let count: i64 =
            db.0.lock()
                .query_row(
                    "SELECT COUNT(*) FROM sessions WHERE engine=?1 AND session_id=?2",
                    rusqlite::params![engine, session_id],
                    |r| r.get(0),
                )
                .map_err(|e| e.to_string())?;
        assert_eq!(count, 0);

        crate::history::reader::delete_session_blocking(&db, engine, session_id)?;
        assert!(
            !path.exists(),
            "{engine}: first delete must remove the transcript"
        );
        scan_with(&db, || {})?;
        for table in [
            "accepted_internal_frames",
            "sessions",
            "session_models",
            "session_efforts",
        ] {
            let count: i64 =
                db.0.lock()
                    .query_row(
                        &format!("SELECT COUNT(*) FROM {table} WHERE engine=?1 AND session_id=?2"),
                        rusqlite::params![engine, session_id],
                        |r| r.get(0),
                    )
                    .map_err(|e| e.to_string())?;
            assert_eq!(
                count, 0,
                "{engine}: {table} must stay deleted after scanning"
            );
        }
        // An already deleted session and one that never wrote a transcript
        // both complete without asking the user to delete a second time.
        crate::history::reader::delete_session_blocking(&db, engine, session_id)?;
        db.remember_session_model(engine, "never-persisted", "model", 1)?;
        crate::history::reader::delete_session_blocking(&db, engine, "never-persisted")?;
        let count: i64 = db.0.lock().query_row(
                "SELECT COUNT(*) FROM session_models WHERE engine=?1 AND session_id='never-persisted'",
                [engine], |r| r.get(0),
            ).map_err(|e| e.to_string())?;
        assert_eq!(count, 0);
    }
    db.0.lock()
        .execute("DROP TABLE meta", [])
        .map_err(|e| e.to_string())?;
    let error =
        crate::history::reader::delete_session_blocking(&db, "codex", "scan-failed").unwrap_err();
    assert!(
        error.contains("scan before deleting codex/scan-failed"),
        "{error}"
    );
    assert!(error.contains("no such table"), "{error}");
    drop(db);
    std::fs::remove_dir_all(&home).map_err(|e| e.to_string())?;
    Ok(())
}
