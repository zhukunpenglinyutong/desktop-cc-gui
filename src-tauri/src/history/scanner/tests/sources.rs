use super::*;

/// End-to-end: an omp file with a prepended title line is attributed to
/// a registered workspace and parsed into the sessions table.
#[test]
fn scan_attributes_omp_session_with_title_head() -> Result<(), String> {
    let home = scratch_dir("scan-home");
    let workspace = home.join("ws");
    let sessions_dir = home.join(".omp").join("agent").join("sessions").join("-ws");
    std::fs::create_dir_all(&sessions_dir).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
    std::fs::write(
            sessions_dir.join("s.jsonl"),
            format!(
                "{}\n{}\n{}\n{}\n",
                "{\"type\":\"title\",\"v\":1,\"title\":\"t\"}",
                format!(
                    "{{\"type\":\"session\",\"version\":3,\"id\":\"sid-1\",\"timestamp\":\"2026-09-05T07:13:57.946Z\",\"cwd\":\"{}\"}}",
                    workspace.display().to_string().replace('\\', "\\\\")
                ),
                "{\"type\":\"message\",\"timestamp\":\"2026-09-05T07:14:06.682Z\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"hello\"}]}}",
                "{\"type\":\"message\",\"timestamp\":\"2026-09-05T07:14:07.682Z\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"answer\\n<CCGUI_INTERNAL_abcdefgh>{\\\"pluginId\\\":\\\"bridge\\\"}</CCGUI_INTERNAL_abcdefgh>\"}]}}",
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
    }
    let report = scan_with(&db, || {})?;
    assert_eq!(report.reparsed, 1);
    let (title, preview): (String, String) = {
        let conn = db.0.lock();
        conn.query_row(
            "SELECT title, preview FROM sessions WHERE engine='omp' AND session_id='sid-1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|e| e.to_string())?
    };
    // This rollout's frame was never recorded by a live capture validator,
    // so history keeps it visible: an unrecorded look-alike is model output,
    // not a host-hidden frame.
    let frame = "<CCGUI_INTERNAL_abcdefgh>{\"pluginId\":\"bridge\"}</CCGUI_INTERNAL_abcdefgh>";
    assert_eq!(title, "hello");
    assert_eq!(preview, format!("answer\n{frame}"));

    // Simulate an older cache with an unchanged rollout whose summary still
    // carries the host-only request tail and hides a frame no validator ever
    // accepted. The summary migration must bypass both stat caches and
    // preserve custom titles.
    {
        let conn = db.0.lock();
        conn.execute(
            "UPDATE sessions SET title=?1, preview=?2, custom_title='My title'",
            rusqlite::params!["hello\n\n[CCGUI internal request-tail]\nsecret", "answer",],
        )
        .map_err(|e| e.to_string())?;
        conn.execute("UPDATE meta SET value='7' WHERE key='title_version'", [])
            .map_err(|e| e.to_string())?;
    }
    let report = scan_with(&db, || {})?;
    assert_eq!(report.reparsed, 1);
    {
        let conn = db.0.lock();
        let (title, preview, custom): (String, String, String) = conn
            .query_row(
                "SELECT title, preview, custom_title FROM sessions WHERE session_id='sid-1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(|e| e.to_string())?;
        assert_eq!(title, "hello");
        assert_eq!(preview, format!("answer\n{frame}"));
        assert_eq!(custom, "My title");
        let version: String = conn
            .query_row(
                "SELECT value FROM meta WHERE key='title_version'",
                [],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        assert_eq!(version, TITLE_VERSION);
    }
    assert_eq!(scan_with(&db, || {})?.reparsed, 0);

    // Recording the frame's identity is itself a summary input: the next
    // scan re-derives this session even though the file never changed, and
    // only then is the frame hidden.
    assert!(db
        .record_accepted_internal_frame_hash(
            "omp",
            "sid-1",
            &crate::history::internal_frame_hash(frame),
            "",
        )
        .map_err(|e| e.to_string())?);
    assert_eq!(scan_with(&db, || {})?.reparsed, 1);
    {
        let conn = db.0.lock();
        let preview: String = conn
            .query_row(
                "SELECT preview FROM sessions WHERE session_id='sid-1'",
                [],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        assert_eq!(preview, "answer");
    }
    assert_eq!(scan_with(&db, || {})?.reparsed, 0);
    drop(db);
    std::fs::remove_dir_all(&home).ok();
    Ok(())
}

#[test]
fn scan_codebuddy_reads_only_new_or_changed_identity_heads() -> Result<(), String> {
    let home = scratch_dir(&format!("scan-codebuddy-cache-{}", uuid::Uuid::new_v4()));
    let workspace_a = home.join("ws-a");
    let workspace_b = home.join("ws-b");
    let config_dir = home.join("codebuddy-config");
    let project_dir = config_dir.join("projects").join("private-project-name");
    std::fs::create_dir_all(&workspace_a).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&workspace_b).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&project_dir).map_err(|e| e.to_string())?;
    let first = project_dir.join("first.jsonl");
    let second = project_dir.join("second.jsonl");
    let write_transcript = |path: &Path, id: &str, cwd: &Path, title: &str| {
        let line = serde_json::json!({
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": title}],
            "sessionId": id,
            "cwd": cwd.to_string_lossy(),
        });
        std::fs::write(path, format!("{line}\n")).map_err(|e| e.to_string())
    };
    write_transcript(&first, "first", &workspace_a, "first title")?;

    let mut guard = HomeGuard::set(&home);
    guard.override_path("CODEBUDDY_CONFIG_DIR", &config_dir);

    let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
    {
        let conn = db.0.lock();
        for (id, workspace) in [("wa", &workspace_a), ("wb", &workspace_b)] {
            conn.execute(
                "INSERT INTO workspaces(id, path, name) VALUES(?1, ?2, ?2)",
                rusqlite::params![id, workspace.to_string_lossy()],
            )
            .map_err(|e| e.to_string())?;
        }
    }
    let workspace_for = |id: &str| {
        db.0.lock()
            .query_row(
                "SELECT workspace_path FROM sessions WHERE engine='codebuddy' AND session_id=?1",
                [id],
                |row| row.get::<_, String>(0),
            )
            .map_err(|e| e.to_string())
    };

    crate::history::discovery::reset_codebuddy_head_read_count();
    assert_eq!(scan_with(&db, || {})?.reparsed, 1);
    assert_eq!(crate::history::discovery::codebuddy_head_read_count(), 1);
    assert_eq!(
        workspace_for("first")?,
        workspace_a.to_string_lossy().as_ref()
    );

    // The tier-1 no-op path still enumerates CodeBuddy before its gate, but
    // the unchanged transcript's content must not be opened again.
    crate::history::discovery::reset_codebuddy_head_read_count();
    assert_eq!(scan_with(&db, || {})?.reparsed, 0);
    assert_eq!(crate::history::discovery::codebuddy_head_read_count(), 0);

    // A newly appearing file changes the tier-1 signature. Identify only
    // that file; the existing head remains cached.
    write_transcript(&second, "second", &workspace_b, "second title")?;
    crate::history::discovery::reset_codebuddy_head_read_count();
    assert_eq!(scan_with(&db, || {})?.reparsed, 1);
    assert_eq!(crate::history::discovery::codebuddy_head_read_count(), 1);
    assert_eq!(
        workspace_for("second")?,
        workspace_b.to_string_lossy().as_ref()
    );

    // Changing size and recorded cwd invalidates just this head and updates
    // the complete history row through the normal scan pipeline.
    write_transcript(&second, "second", &workspace_a, "updated second title")?;
    crate::history::discovery::reset_codebuddy_head_read_count();
    assert_eq!(scan_with(&db, || {})?.reparsed, 1);
    assert_eq!(crate::history::discovery::codebuddy_head_read_count(), 1);
    assert_eq!(
        workspace_for("second")?,
        workspace_a.to_string_lossy().as_ref()
    );
    let title: String =
        db.0.lock()
            .query_row(
                "SELECT title FROM sessions WHERE engine='codebuddy' AND session_id='second'",
                [],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
    assert_eq!(title, "updated second title");

    drop(db);
    std::fs::remove_dir_all(&home).ok();
    Ok(())
}

/// Grok injects `<user_info>` as the first user turn and omits per-line
/// timestamps. Scan must still title from `<user_query>` and sort by mtime.
#[test]
fn scan_grok_titles_from_user_query_and_uses_mtime() -> Result<(), String> {
    let home = scratch_dir("scan-grok-home");
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
    let encoded: String = workspace
        .to_string_lossy()
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    let session_dir = home
        .join(".grok")
        .join("sessions")
        .join(&encoded)
        .join("sid-grok");
    std::fs::create_dir_all(&session_dir).map_err(|e| e.to_string())?;
    std::fs::write(
            session_dir.join("chat_history.jsonl"),
            concat!(
                "{\"type\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"<user_info>\\nOS Version: macos\\n</user_info>\"}]}\n",
                "{\"type\":\"user\",\"synthetic_reason\":\"system_reminder\",\"content\":[{\"type\":\"text\",\"text\":\"<system-reminder>x</system-reminder>\"}]}\n",
                "{\"type\":\"user\",\"prompt_index\":0,\"content\":[{\"type\":\"text\",\"text\":\"<user_query>这个鼠标移动上去</user_query>\"}]}\n",
                "{\"type\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"ok\"}]}\n",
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
    }
    let report = scan_with(&db, || {})?;
    assert_eq!(report.reparsed, 1);
    let (title, updated_at): (String, Option<i64>) = {
        let conn = db.0.lock();
        conn.query_row(
            "SELECT title, updated_at FROM sessions WHERE engine='grok' AND session_id='sid-grok'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|e| e.to_string())?
    };
    assert_eq!(title, "这个鼠标移动上去");
    assert!(
        updated_at.is_some() && updated_at.unwrap() > 0,
        "expected mtime fallback, got {updated_at:?}"
    );
    drop(db);
    std::fs::remove_dir_all(&home).ok();
    Ok(())
}

    #[test]
    fn opens_and_indexes_a_new_codex_rollout_before_the_periodic_scan() -> Result<(), String> {
        let home = scratch_dir(&format!("fresh-codex-{}", uuid::Uuid::new_v4()));
        let guard = HomeGuard::set(&home);
        let workspace = home.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
        register_workspace(&db, "workspace", &workspace);

        // Discover in the same active home as the CLI, without reading a
        // user's configured home in this test.
        let saved = std::env::var_os("CODEX_HOME");
        std::env::set_var("CODEX_HOME", home.join(".codex"));
        let rollout = home.join(".codex").join("sessions").join(format!("rollout-2026-12-07T00-00-00-{id}.jsonl"));
        std::fs::create_dir_all(rollout.parent().unwrap()).unwrap();
        let meta = serde_json::json!({"type":"session_meta","payload":{"id":id,"cwd":workspace}});
        let message = serde_json::json!({"type":"response_item","payload":{
            "type":"message","role":"user","content":[{"type":"input_text","text":"first real turn"}],
        }});
        std::fs::write(&rollout, format!("{meta}\n{message}\n")).unwrap();

        assert!(crate::history::reader::session_meta_by_id(&db, "codex", &id)?.is_none());
        let page = crate::history::reader::load_session_page_blocking(&db, "codex", &id, None, None, false);
        match saved {
            Some(path) => std::env::set_var("CODEX_HOME", path),
            None => std::env::remove_var("CODEX_HOME"),
        }
        assert_eq!(page?.messages[0].text, "first real turn");
        assert_eq!(crate::history::reader::session_file_path(&db, "codex", &id)?, rollout);
        assert!(crate::history::reader::session_meta_by_id(&db, "claude", &id)?.is_none());
        drop(db);
        drop(guard);
        std::fs::remove_dir_all(&home).ok();
        Ok(())
    }

/// Codex embeds its full base_instructions system prompt in the
/// session_meta line, pushing line 1 past the old 16 KiB head-peek cap;
/// the truncated line failed to parse and the rollout was never
/// attributed. A >16 KiB session_meta must still scan.
#[test]
fn scan_identifies_codex_rollout_with_huge_session_meta() -> Result<(), String> {
    let home = scratch_dir("scan-codex-home");
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
    let rollout_dir = home
        .join(".codex")
        .join("sessions")
        .join("2026")
        .join("09")
        .join("06");
    std::fs::create_dir_all(&rollout_dir).map_err(|e| e.to_string())?;
    let big_instructions = "x".repeat(40 * 1024);
    let cwd_json = workspace.display().to_string().replace('\\', "\\\\");
    std::fs::write(
            rollout_dir.join("rollout-2026-09-06T21-52-11-sid-codex.jsonl"),
            format!(
                "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"sid-codex\",\"cwd\":\"{cwd_json}\",\"base_instructions\":{{\"text\":\"{big_instructions}\"}}}}}}\n{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"你好啊\"}}]}}}}\n",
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
    }
    let report = scan_with(&db, || {})?;
    assert_eq!(report.reparsed, 1);
    let title: String = {
        let conn = db.0.lock();
        conn.query_row(
            "SELECT title FROM sessions WHERE engine='codex' AND session_id='sid-codex'",
            [],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?
    };
    assert_eq!(title, "你好啊");
    drop(db);
    std::fs::remove_dir_all(&home).ok();
    Ok(())
}
