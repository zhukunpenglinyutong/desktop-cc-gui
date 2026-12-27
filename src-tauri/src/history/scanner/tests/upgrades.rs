use super::*;

#[test]
fn codex_tool_upgrade_retries_unreadable_header_without_a_stat_change() -> Result<(), String> {
    let home = scratch_dir("codex-tool-retry");
    let codex = home.join(".codex");
    let (_guard, _env, workspace, db) = codex_gc_fixture(&home, &codex)?;
    let path = write_codex_rollout(&codex, &workspace, "audit-session")?;
    let bytes = format!(
        "{}{}",
        std::fs::read_to_string(&path).unwrap(),
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/codex-tool-history/sample.jsonl"
        ))
    );
    std::fs::write(&path, &bytes).unwrap();
    let modified = path.metadata().unwrap().modified().unwrap();
    assert_eq!(scan_with(&db, || {})?.reparsed, 1);
    assert_eq!(crate::history::search::index_pending(&db)?, 1);
    db.0.lock()
        .execute_batch(
            "UPDATE sessions SET message_count=2;
             DELETE FROM meta WHERE key='codex_history_tool_rows_v1';",
        )
        .unwrap();
    drop(db);
    let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
    let replace = |data: &[u8]| {
        std::fs::write(&path, data).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
    };
    replace(&vec![0; bytes.len()]);
    assert_eq!(scan_with(&db, || {})?.reparsed, 0);
    assert_eq!(crate::history::search::index_pending(&db)?, 0);
    let last_good = crate::history::search::search(&db, "auditfinalword", None, None)?;
    assert_eq!(last_good.hits.len(), 1);
    assert_eq!(last_good.pending, 0);
    drop(db);
    let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
    replace(bytes.as_bytes());
    assert_eq!(scan_with(&db, || {})?.reparsed, 1);
    assert_eq!(crate::history::search::index_pending(&db)?, 1);
    assert_eq!(
        crate::history::reader::session_meta_by_id(&db, "codex", "audit-session")?
            .unwrap()
            .message_count,
        3
    );
    assert_eq!(scan_with(&db, || {})?.reparsed, 0);
    drop(db);
    std::fs::remove_dir_all(home).unwrap();
    Ok(())
}

#[test]
fn codex_tool_history_upgrade_rebuilds_one_existing_index_once() {
    check_codex_tool_upgrade(None);
    check_codex_tool_upgrade(Some("4"));
}

fn check_codex_tool_upgrade(previous_version: Option<&str>) {
    use crate::db::Db;
    use crate::history::{reader, search};
    use std::io::Write;

    let home = scratch_dir("codex-tools-upgrade");
    let _guard = HomeGuard::set(&home);
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let rollout = write_codex_rollout(&home.join(".codex"), &workspace, "audit-session").unwrap();
    std::fs::OpenOptions::new()
        .append(true)
        .open(&rollout)
        .unwrap()
        .write_all(include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/codex-tool-history/sample.jsonl"
        )))
        .unwrap();
    let signature = stat_signature(&rollout).unwrap();
    let other_file = home.join("peer.jsonl");
    std::fs::write(&other_file, b"unchanged").unwrap();

    // The old program indexed the same four Codex records as two rows.
    let database = home.join("app.db");
    let old = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/codex-tool-history/pre-tool-index.db.zst"
    ));
    std::fs::write(&database, zstd::stream::decode_all(&old[..]).unwrap()).unwrap();
    {
        let conn = rusqlite::Connection::open(&database).unwrap();
        let workspace_path = workspace.to_string_lossy().into_owned();
        conn.execute(
            "INSERT INTO workspaces(id, path, name) VALUES('w', ?1, 'ws')",
            [&workspace_path],
        )
        .unwrap();
        conn.execute(
            "UPDATE sessions SET workspace_path=?1, file_path=?2, file_size=?3, file_mtime_ms=?4,
                    pinned=1, custom_title='保留自定义标题' WHERE engine='codex'",
            rusqlite::params![
                workspace_path,
                rollout.to_string_lossy(),
                signature.0,
                signature.1
            ],
        )
        .unwrap();
        conn.execute(
            "UPDATE fts_state SET file_size=?1, file_mtime_ms=?2 WHERE engine='codex'",
            rusqlite::params![signature.0, signature.1],
        )
        .unwrap();
        conn.execute(
                "INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms,message_count)
                 VALUES('claude','peer',?1,?2,9,101,1)",
                rusqlite::params![workspace_path, other_file.to_string_lossy()],
            ).unwrap();
        conn.execute(
            "INSERT INTO fts_state VALUES ('claude','peer',9,101,?1,12345)",
            [search::INDEX_VERSION],
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO session_messages(engine,session_id,seq,role,text)
                 VALUES('claude','peer',1,'assistant','peersearchterm');
                 INSERT INTO session_models(engine,session_id,model,updated_at)
                 VALUES('codex','audit-session','saved-model',1);",
        )
        .unwrap();
        if let Some(version) = previous_version {
            conn.execute("UPDATE fts_state SET version=?1", [version])
                .unwrap();
        }
        let workspaces = vec![workspace_path];
        // gather_candidates only uses the handle for the CodeBuddy cache.
        // A scratch DB keeps the pre-upgrade fixture byte-identical.
        let scratch = Db::open_at(&home.join("scratch.db")).unwrap();
        let candidates = gather_candidates(&workspaces, &scratch).unwrap();
        let (_, scan_signature) = stat_all(&workspaces, &candidates, "");
        conn.execute(
            "INSERT INTO meta(key,value) VALUES('title_version',?1),('stat_signature',?2)",
            rusqlite::params![TITLE_VERSION, scan_signature],
        )
        .unwrap();
        let old_counts: (i64, i64, i64) = conn.query_row(
                "SELECT (SELECT message_count FROM sessions WHERE engine='codex'),
                        (SELECT count(*) FROM messages_fts WHERE messages_fts MATCH 'auditpainttool'),
                        (SELECT count(*) FROM messages_fts WHERE messages_fts MATCH 'auditfinalword')",
                [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            ).unwrap();
        assert_eq!(old_counts, (2, 0, 1));
    }

    for expected_updates in [1, 0] {
        let db = Db::open_at(&database).unwrap();
        let before = search::search(&db, "auditpainttool", None, None).unwrap();
        assert_eq!(before.pending, expected_updates as i64);
        assert_eq!(scan_with(&db, || {}).unwrap().reparsed, expected_updates);
        assert_eq!(search::index_pending(&db).unwrap(), expected_updates);
        assert_eq!(stat_signature(&rollout), Some(signature));
        let catalog = reader::session_meta_by_id(&db, "codex", "audit-session")
            .unwrap()
            .unwrap();
        assert_eq!(catalog.message_count, 3);
        assert_eq!(catalog.model.as_deref(), Some("saved-model"));
        assert_eq!(catalog.custom_title.as_deref(), Some("保留自定义标题"));
        assert!(catalog.pinned);
        let page =
            reader::load_session_page_blocking(&db, "codex", "audit-session", None, None, true)
                .unwrap();
        assert_eq!(page.messages.len(), 3);
        assert_eq!(page.messages[1].text, "auditpainttool");
        assert_eq!(page.messages[1].result, Some(serde_json::json!("success")));
        for (query, session, role) in [
            ("auditpainttool", "audit-session", "tool"),
            ("auditfinalword", "audit-session", "assistant"),
            ("peersearchterm", "peer", "assistant"),
        ] {
            let result = search::search(&db, query, None, None).unwrap();
            assert_eq!(
                (result.hits.len(), result.total_messages, result.pending),
                (1, 4, 0)
            );
            assert_eq!(result.hits[0].session_id, session);
            assert_eq!(result.hits[0].role, role);
        }
        let peer_stamp: i64 = db
            .read()
            .query_row(
                "SELECT indexed_at FROM fts_state WHERE engine='claude' AND session_id='peer'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(peer_stamp, 12345);
    }
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn codex_zst_incomplete_replacement_keeps_pin_and_retries_same_stat() -> Result<(), String> {
    let home = scratch_dir("codex-zst-retry");
    let codex = home.join(".codex");
    let (_guard, _env, workspace, db) = codex_gc_fixture(&home, &codex)?;
    let path = write_codex_rollout(&codex, &workspace, "compressed")?;
    let bytes = zstd::encode_all(std::fs::File::open(&path).unwrap(), 0).unwrap();
    assert_eq!(scan_with(&db, || {})?.reparsed, 1);
    db.0.lock()
        .execute("UPDATE sessions SET pinned=1, custom_title='keep'", [])
        .unwrap();
    let compressed = path.with_extension("jsonl.zst");
    std::fs::write(&compressed, vec![0; bytes.len()]).unwrap();
    let modified = compressed.metadata().unwrap().modified().unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(scan_with(&db, || {})?.reparsed, 0);
    let meta = || {
        crate::history::reader::session_meta_by_id(&db, "codex", "compressed")
            .unwrap()
            .unwrap()
    };
    assert!(meta().pinned);
    assert_eq!(meta().custom_title.as_deref(), Some("keep"));
    std::fs::write(&compressed, &bytes).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&compressed)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    assert_eq!(scan_with(&db, || {})?.reparsed, 1);
    assert_eq!(Path::new(&meta().file_path), compressed);
    assert_eq!(meta().custom_title.as_deref(), Some("keep"));
    assert!(meta().pinned);
    assert_eq!(scan_with(&db, || {})?.reparsed, 0);
    drop(db);
    std::fs::remove_dir_all(home).ok();
    Ok(())
}

#[test]
fn codex_injected_titles_are_rebuilt_once_without_losing_local_metadata() -> Result<(), String> {
    let home = scratch_dir("codex-title-upgrade");
    let codex = home.join(".codex");
    let (_guard, _env, workspace, db) = codex_gc_fixture(&home, &codex)?;
    for (id, text) in [
            ("dirty", "\u{feff}# AGENTS.md instructions for /tmp\n<INSTRUCTIONS>A<INSTRUCTIONS>B</INSTRUCTIONS></INSTRUCTIONS><environment_context>cwd</environment_context>真正问题😀"),
            ("clean", "existing title"),
        ] {
            let path = write_codex_rollout(&codex, &workspace, id)?;
            let user = serde_json::json!({"type":"response_item","payload":{"type":"message",
                "role":"user","content":[{"type":"input_text","text":text}]}});
            std::fs::write(&path, format!("{}{user}\n", std::fs::read_to_string(&path).unwrap())).unwrap();
        }
    assert_eq!(scan_with(&db, || {})?.reparsed, 2);
    assert_eq!(crate::history::search::index_pending(&db)?, 2);
    db.0.lock().execute_batch(
            "UPDATE meta SET value='14' WHERE key='title_version';
             UPDATE sessions SET title='</INSTRUCTIONS><environment_context>', pinned=1, custom_title='local'
             WHERE session_id='dirty';
             UPDATE session_messages SET text='</INSTRUCTIONS><environment_context>' WHERE session_id='dirty';"
        ).unwrap();
    assert_eq!(scan_with(&db, || {})?.reparsed, 1);
    let meta = crate::history::reader::session_meta_by_id(&db, "codex", "dirty")?.unwrap();
    assert_eq!(meta.title, "真正问题😀");
    assert!(meta.pinned);
    assert_eq!(meta.custom_title.as_deref(), Some("local"));
    assert_eq!(crate::history::search::index_pending(&db)?, 1);
    let body: String =
        db.0.lock()
            .query_row(
                "SELECT text FROM session_messages WHERE session_id='dirty'",
                [],
                |r| r.get(0),
            )
            .unwrap();
    assert_eq!(body, "真正问题😀");
    assert_eq!(scan_with(&db, || {})?.reparsed, 0);
    assert_eq!(crate::history::search::index_pending(&db)?, 0);
    drop(db);
    std::fs::remove_dir_all(home).ok();
    Ok(())
}

#[test]
fn codex_state_rename_beats_old_index_without_touching_rollout() -> Result<(), String> {
    let home = scratch_dir("codex-name-wal");
    let codex = home.join(".codex");
    let (_guard, _env, workspace, db) = codex_gc_fixture(&home, &codex)?;
    let file = write_codex_rollout(&codex, &workspace, "test")?;
    std::fs::write(
        codex.join("session_index.jsonl"),
        "{\"id\":\"test\",\"thread_name\":\"legacy\"}\n",
    )
    .unwrap();
    for version in [9, 10] {
        let state =
            rusqlite::Connection::open(codex.join(format!("state_{version}.sqlite"))).unwrap();
        state
            .execute_batch("CREATE TABLE threads (id TEXT PRIMARY KEY, name TEXT, title TEXT)")
            .unwrap();
        state
            .execute(
                "INSERT INTO threads VALUES ('test', ?1, 'auto')",
                [format!("name-{version}")],
            )
            .unwrap();
    }
    let path = codex.join("state_10.sqlite");
    let state = rusqlite::Connection::open(&path).unwrap();
    state
        .execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
        .unwrap();
    assert_eq!(scan_with(&db, || {})?.reparsed, 1);
    let current = || {
        crate::history::reader::session_meta_by_id(&db, "codex", "test")
            .unwrap()
            .unwrap()
    };
    let old = current();
    assert_eq!(old.title, "name-10");
    let stamp = stat_signature(&path);
    state
        .execute_batch("UPDATE threads SET name='外部更新😀'")
        .unwrap();
    assert_eq!(stat_signature(&path), stamp, "only WAL changed");
    let changed = std::cell::Cell::new(0);
    let on_changed = || changed.set(changed.get() + 1);
    assert_eq!(scan_with(&db, on_changed)?.reparsed, 0);
    assert_eq!(current().title, "外部更新😀");
    assert_eq!(current().updated_at, old.updated_at);
    assert_eq!(scan_with(&db, on_changed)?.reparsed, 0);
    assert_eq!(changed.get(), 1);
    std::fs::write(
        &file,
        format!("{}\n", std::fs::read_to_string(&file).unwrap()),
    )
    .unwrap();
    assert_eq!(scan_with(&db, || {})?.reparsed, 1);
    assert_eq!(current().title, "外部更新😀");
    drop(state);
    drop(db);
    std::fs::remove_dir_all(home).ok();
    Ok(())
}

#[test]
fn codex_v130_compaction_upgrade_rebuilds_only_codex_once() -> Result<(), String> {
    let home = scratch_dir("codex-v130-compaction");
    let codex = home.join(".codex");
    let (_guard, _env, workspace, db) = codex_gc_fixture(&home, &codex)?;
    let path = write_codex_rollout(&codex, &workspace, "compact")?;
    let header = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, header + r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"B"}}
{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"/compact"}]}}
{"type":"response_item","payload":{"type":"message","id":"msg","role":"assistant","content":[{"type":"output_text","text":"keptanswer"}],"internal_chat_message_metadata_passthrough":{"turn_id":"B"}}}
{"type":"token_usage_record","payload":{"turn_id":"B","response_id":"r2"}}
{"type":"compacted","payload":{"turn_id":"other","message":"contextprefix\nkeptanswer","compaction_response_id":"r2","latest_token_usage_record":{"turn_id":"B","response_id":"r2"}}}
{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"nextquestion"}]}}
"#).unwrap();
    let pi = home.join(".pi/agent/sessions/ws");
    std::fs::create_dir_all(&pi).unwrap();
    let pi_header = serde_json::json!({"type":"session","id":"pi","cwd":workspace});
    let pi_summary = serde_json::json!({"type":"compaction","summary":"unaffectedsummary"});
    std::fs::write(pi.join("pi.jsonl"), format!("{pi_header}\n{pi_summary}\n")).unwrap();
    assert_eq!(scan_with(&db, || {})?.reparsed, 2);
    assert_eq!(crate::history::search::index_pending(&db)?, 2);
    // Seed v1.3.0 state without touching either native file or stat stamp.
    db.0.lock().execute_batch(
            "UPDATE meta SET value='1' WHERE key='compaction_version';
             UPDATE sessions SET message_count=3, preview='', custom_title='custom' WHERE engine='codex';
             DELETE FROM session_messages WHERE engine='codex' AND seq=3;
             UPDATE session_messages SET role='__compact_summary__' WHERE engine='codex' AND seq=2;
             UPDATE session_messages SET seq=3 WHERE engine='codex' AND seq=4;
             UPDATE fts_state SET version='3';"
        ).unwrap();
    assert_eq!(scan_with(&db, || {})?.reparsed, 1);
    assert_eq!(crate::history::search::index_pending(&db)?, 1);
    let meta = crate::history::reader::session_meta_by_id(&db, "codex", "compact")?.unwrap();
    assert_eq!(
        (meta.message_count, meta.preview.as_str()),
        (4, "keptanswer")
    );
    assert_eq!(meta.custom_title.as_deref(), Some("custom"));
    // Search returns one best row per session. Check each role separately.
    for (query, role) in [
        ("keptanswer", "assistant"),
        ("contextprefix", "__compact_summary__"),
    ] {
        let page = crate::history::search::search(&db, query, None, None)?;
        assert_eq!(page.hits.len(), 1);
        assert_eq!(page.hits[0].role, role);
    }
    let seq: i64 =
        db.0.lock()
            .query_row(
                "SELECT seq FROM session_messages WHERE engine='codex' AND text='nextquestion'",
                [],
                |row| row.get(0),
            )
            .unwrap();
    assert_eq!(seq, 4);
    assert_eq!(scan_with(&db, || {})?.reparsed, 0);
    assert_eq!(crate::history::search::index_pending(&db)?, 0);
    drop(db);
    std::fs::remove_dir_all(home).unwrap();
    Ok(())
}

#[test]
fn compaction_upgrade_refreshes_sidebar_and_search_only_for_affected_engines() -> Result<(), String>
{
    let home = scratch_dir("compaction-upgrade");
    let codex = home.join(".codex");
    let (_guard, _env, workspace, db) = codex_gc_fixture(&home, &codex)?;
    for engine in ["pi", "omp"] {
        let root = home.join(format!(".{engine}/agent/sessions/ws"));
        std::fs::create_dir_all(&root).unwrap();
        let header = serde_json::json!({"type":"session","id":engine,"cwd":workspace});
        let compact = serde_json::json!({
            "type":"compaction", "summary":"onlysummary", "timestamp":"2026-12-10T00:00:00Z"
        });
        std::fs::write(root.join("old.jsonl"), format!("{header}\n{compact}\n")).unwrap();
    }
    let path = write_codex_rollout(&codex, &workspace, "codex")?;
    let header = std::fs::read_to_string(&path).unwrap();
    std::fs::write(path, header + r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"ask"}]}}
{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"real answer"}]}}
{"type":"event_msg","payload":{"type":"task_started","turn_id":"B"}}
{"type":"response_item","payload":{"type":"message","id":"msg2","role":"assistant","content":[{"type":"output_text","text":"historysummary"}],"internal_chat_message_metadata_passthrough":{"turn_id":"B"}}}
{"type":"token_usage_record","payload":{"turn_id":"B","response_id":"r2"}}
{"type":"compacted","payload":{"message":"preamble\nhistorysummary","replacement_history":[],"compaction_response_id":"r2","latest_token_usage_record":{"turn_id":"B","response_id":"r2"}}}
{"type":"event_msg","payload":{"type":"item_completed","turn_id":"B","item":{"type":"ContextCompaction","id":"c1"}}}
{"type":"event_msg","payload":{"type":"task_complete","turn_id":"B","last_agent_message":null}}
"#).unwrap();
    let dir = home
        .join(".claude/projects")
        .join(crate::history::claude_encode_project_path(
            &workspace.to_string_lossy(),
        ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("claude.jsonl"),
        r#"{"type":"user","message":{"content":"unchanged"}}"#,
    )
    .unwrap();
    assert_eq!(scan_with(&db, || {})?.reparsed, 4);
    assert_eq!(crate::history::search::index_pending(&db)?, 4);
    // The files and stat signature stay put. Pi/OMP originally had no
    // visible rows and Codex used the compaction body as a reply.
    db.0.lock()
        .execute_batch(
            "DELETE FROM meta WHERE key='compaction_version';
             UPDATE sessions SET message_count=0, updated_at=0 WHERE engine IN ('pi','omp');
             DELETE FROM session_messages WHERE engine IN ('pi','omp');
             UPDATE sessions SET preview='historysummary', custom_title='keep' WHERE engine='codex';
             UPDATE session_messages SET role='assistant' WHERE engine='codex' AND seq=3;
             UPDATE fts_state SET version=CASE WHEN engine='codex' THEN '2' ELSE '1' END;",
        )
        .unwrap();
    assert_eq!(scan_with(&db, || {})?.reparsed, 3);
    assert_eq!(crate::history::search::index_pending(&db)?, 3);
    for engine in ["pi", "omp"] {
        let meta = crate::history::reader::session_meta_by_id(&db, engine, engine)?.unwrap();
        assert_eq!(meta.message_count, 1);
        assert_eq!(
            meta.updated_at,
            crate::history::parse_ts_ms_str("2026-12-10T00:00:00Z")
        );
    }
    let meta = crate::history::reader::session_meta_by_id(&db, "codex", "codex")?.unwrap();
    assert_eq!(meta.preview, "real answer");
    assert_eq!(meta.custom_title.as_deref(), Some("keep"));
    for (term, n) in [("onlysummary", 2), ("historysummary", 1)] {
        let page = crate::history::search::search(&db, term, None, None)?;
        assert_eq!(page.hits.len(), n);
        assert!(page
            .hits
            .iter()
            .all(|hit| hit.role == "__compact_summary__"));
    }
    assert_eq!(scan_with(&db, || {})?.reparsed, 0);
    assert_eq!(crate::history::search::index_pending(&db)?, 0);
    drop(db);
    std::fs::remove_dir_all(home).unwrap();
    Ok(())
}

#[test]
fn codex_import_upgrade_refreshes_stale_summary_and_search_once() -> Result<(), String> {
    let home = scratch_dir("codex-import-upgrade");
    let codex = home.join(".codex");
    let (_guard, _env, workspace, db) = codex_gc_fixture(&home, &codex)?;
    let file = write_codex_rollout(&codex, &workspace, "imported")?;
    let native = write_codex_rollout(&codex, &workspace, "native")?;
    let prompt = r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"build"}]}}"#;
    let mut text = std::fs::read_to_string(&file).unwrap();
    text.push_str("{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\",\"turn_id\":\"external-import-turn-1\"}}\n");
    text.push_str(prompt);
    text.push_str(r#"
{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"[external_agent_tool_call: Bash]\ncommand: make\n[/external_agent_tool_call]"}]}}
{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"[external_agent_tool_result]\nlog\n[/external_agent_tool_result]"}]}}
"#);
    std::fs::write(&file, text).unwrap();
    std::fs::write(
        &native,
        format!(
            "{}{prompt}\n{prompt}\n",
            std::fs::read_to_string(&native).unwrap()
        ),
    )
    .unwrap();
    assert_eq!(scan_with(&db, || {})?.reparsed, 2);
    assert_eq!(crate::history::search::index_pending(&db)?, 2);
    // v13 had an up-to-date stat stamp but indexed both envelopes as prose.
    db.0.lock()
        .execute_batch(
            "UPDATE meta SET value='13' WHERE key='title_version';
             UPDATE sessions SET message_count=3, preview='[external_agent_tool_result] log',
                 custom_title='keep' WHERE session_id='imported';
             UPDATE session_messages SET role='assistant', text='[external_agent_tool_call: Bash]'
                 WHERE session_id='imported' AND seq=2;
             INSERT INTO session_messages(engine, session_id, seq, role, text)
                 VALUES('codex','imported',3,'assistant','[external_agent_tool_result] log');",
        )
        .unwrap();
    assert_eq!(scan_with(&db, || {})?.reparsed, 1);
    assert_eq!(crate::history::search::index_pending(&db)?, 1);
    let (count, preview, custom, indexed): (i64, String, String, bool) = db.0.lock().query_row(
            "SELECT message_count, preview, custom_title,
                (SELECT count(*)=2 AND sum(role='tool' AND text='Bash')=1 FROM session_messages WHERE session_id='imported')
             FROM sessions WHERE session_id='imported'", [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        ).unwrap();
    assert_eq!(
        (count, preview, custom, indexed),
        (2, "".into(), "keep".into(), true)
    );
    assert_eq!(scan_with(&db, || {})?.reparsed, 0);
    assert_eq!(crate::history::search::index_pending(&db)?, 0);
    drop(db);
    std::fs::remove_dir_all(home).ok();
    Ok(())
}
