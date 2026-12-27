use super::super::index::pending_count;
use super::*;

/// Issue #1618 review: an index built before pi compaction rows were
/// parsed cannot contain their summary text, and the file stat never
/// moves — so without a version bump the session would stay "indexed"
/// forever and the summary would be unsearchable.
#[test]
fn a_stale_index_version_reindexes_without_the_file_changing() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
    let lines = [
        serde_json::json!({
            "type": "message", "timestamp": "2026-12-11T02:09:09.900Z",
            "message": {"role": "user", "content": [{"type": "text", "text": "第一轮提问"}]}
        }),
        serde_json::json!({
            "type": "compaction", "id": "c1", "parentId": "u1",
            "timestamp": "2026-12-11T02:09:31.484Z",
            "summary": "## 目标\n压缩独有标记在这里",
            "firstKeptEntryId": "c0", "tokensBefore": 6310, "fromHook": false
        }),
        serde_json::json!({
            "type": "message", "timestamp": "2026-12-11T02:09:32.000Z",
            "message": {"role": "assistant", "content": [{"type": "text", "text": "第一轮回答"}]}
        }),
    ];
    let path = write_session_file(
        &scratch,
        "pi.jsonl",
        &lines
            .iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>(),
    );
    let (size, mtime_ms) = crate::history::stat_signature(&path).unwrap();
    db.0.lock()
            .execute(
                "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, message_count)
                 VALUES('pi', 'p1', '/ws', ?1, ?2, ?3, 3)",
                rusqlite::params![path.to_string_lossy().as_ref(), size, mtime_ms],
            )
            .unwrap();
    // What the previous release stored: the compaction entry was dropped,
    // so only the two messages exist — stamped at the stat the file still
    // has. `1` is the INDEX_VERSION that release shipped.
    db.0.lock()
        .execute(
            "INSERT INTO session_messages(engine, session_id, seq, role, text) VALUES
                    ('pi', 'p1', 1, 'user', '第一轮提问'),
                    ('pi', 'p1', 2, 'assistant', '第一轮回答')",
            [],
        )
        .unwrap();
    db.0.lock()
            .execute(
                "INSERT INTO fts_state(engine, session_id, file_size, file_mtime_ms, version, indexed_at)
                 VALUES('pi', 'p1', ?1, ?2, '1', 0)",
                rusqlite::params![size, mtime_ms],
            )
            .unwrap();

    assert!(search(&db, "压缩独有标记", None, None)
        .unwrap()
        .hits
        .is_empty());
    assert_eq!(
        pending_count(&db).unwrap(),
        1,
        "stale version re-pends the session"
    );
    assert_eq!(index_pending(&db).unwrap(), 1);
    let page = search(&db, "压缩独有标记", None, None).unwrap();
    assert_eq!(page.hits.len(), 1, "the compaction summary is searchable");
    assert!(marked_text(&page.hits[0]).contains("压缩独有标记"));
    // The pass settles: the same stat re-indexes exactly once.
    assert_eq!(pending_count(&db).unwrap(), 0);
    assert_eq!(index_pending(&db).unwrap(), 0);
}

/// Issue #1618 review: an older scan could store `message_count = 0` for a
/// pi transcript it read as "no messages" (an image-only turn plus a
/// compaction summary). `index_one` trusted that count, published an empty
/// index and stamped it current, so the summary stayed unsearchable until
/// the file itself changed. The rebuild the version stamp asked for must
/// actually read the file.
#[test]
fn a_zero_message_count_pi_session_still_parses_on_upgrade() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
    let lines = [
        serde_json::json!({
            "type": "message", "timestamp": "2026-12-12T03:00:00.000Z",
            "message": {"role": "user", "content": [
                {"type": "image", "data": "aGk=", "mimeType": "image/png"}
            ]}
        }),
        serde_json::json!({
            "type": "compaction", "id": "c1", "parentId": "u1",
            "timestamp": "2026-12-12T03:00:05.000Z",
            "summary": "## 目标\n只有图片和摘要的会话",
            "firstKeptEntryId": "c0", "tokensBefore": 6310, "fromHook": false
        }),
    ];
    let path = write_session_file(
        &scratch,
        "pi-images.jsonl",
        &lines
            .iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>(),
    );
    let (size, mtime_ms) = crate::history::stat_signature(&path).unwrap();
    db.0.lock()
            .execute(
                "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, message_count)
                 VALUES('pi', 'p0', '/ws', ?1, ?2, ?3, 0)",
                rusqlite::params![path.to_string_lossy().as_ref(), size, mtime_ms],
            )
            .unwrap();
    db.0.lock()
            .execute(
                "INSERT INTO fts_state(engine, session_id, file_size, file_mtime_ms, version, indexed_at)
                 VALUES('pi', 'p0', ?1, ?2, '1', 0)",
                rusqlite::params![size, mtime_ms],
            )
            .unwrap();

    assert_eq!(pending_count(&db).unwrap(), 1);
    assert_eq!(index_pending(&db).unwrap(), 1);
    let page = search(&db, "只有图片和摘要", None, None).unwrap();
    assert_eq!(page.hits.len(), 1, "a zero count must not skip the rebuild");
    assert_eq!(pending_count(&db).unwrap(), 0);
}

#[test]
fn compaction_upgrade_rechecks_claude_summaries_only_with_accepted_frames() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
    let frame = r#"<CCGUI_INTERNAL_abc>{"note":"quotedframe保密"}</CCGUI_INTERNAL_abc>"#;
    let line = serde_json::json!({
        "type":"user", "isCompactSummary":true,
        "message":{"role":"user", "content":format!("context {frame}")},
    });
    for id in ["recorded", "unrecorded"] {
        let path = write_session_file(&scratch, &format!("{id}.jsonl"), &[line.to_string()]);
        register_file_session(&db, id, &path);
    }
    assert_eq!(index_pending(&db).unwrap(), 2);
    db.0.lock()
        .execute(
            "INSERT INTO accepted_internal_frames(engine, session_id, frame_hash, workspace_path)
             VALUES('claude','recorded',?1,'/ws')",
            [crate::history::internal_frame_hash(frame)],
        )
        .unwrap();
    db.0.lock()
        .execute("UPDATE fts_state SET version='1'", [])
        .unwrap();
    assert_eq!(pending_count(&db).unwrap(), 1);
    for term in ["quotedframe", "保密"] {
        let page = search(&db, term, None, None).unwrap();
        assert_eq!(
            page.hits.len(),
            1,
            "stale summaries must not leak via {term}"
        );
        assert_eq!(page.hits[0].session_id, "unrecorded");
    }
    assert_eq!(index_pending(&db).unwrap(), 1);
    let page = search(&db, "quotedframe", None, None).unwrap();
    assert_eq!(page.hits.len(), 1);
    assert_eq!(page.hits[0].session_id, "unrecorded");
    assert_eq!(page.pending, 0);
}

#[test]
fn compact_summary_reindex_drops_only_accepted_internal_frames() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
    let accepted = r#"<CCGUI_INTERNAL_a>{"note":"hiddenphrase保密"}</CCGUI_INTERNAL_a>"#;
    let ordinary = r#"<CCGUI_INTERNAL_b>{"note":"visiblephrase"}</CCGUI_INTERNAL_b>"#;
    let line = serde_json::json!({
        "type": "compaction", "fromHook": true,
        "summary": format!("ordinary summary {accepted} {ordinary}")
    });
    let user = serde_json::json!({
        "type":"message", "message":{"role":"user", "content":"other safe message"}
    });
    let path = write_session_file(
        &scratch,
        "pi-hook.jsonl",
        &[line.to_string(), user.to_string()],
    );
    let (size, mtime) = crate::history::stat_signature(&path).unwrap();
    db.0.lock().execute(
            "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, message_count)
             VALUES('pi', 'hook', '/ws', ?1, ?2, ?3, 2)",
            rusqlite::params![path.to_string_lossy(), size, mtime],
        ).unwrap();
    // Simulate the earlier parser indexing the whole summary before a
    // validator accepted the first frame. Old text must also be removed.
    assert_eq!(index_pending(&db).unwrap(), 1);
    assert_eq!(
        search(&db, "hiddenphrase", None, None).unwrap().hits.len(),
        1
    );
    db.record_accepted_internal_frame_hash(
        "pi",
        "hook",
        &crate::history::internal_frame_hash(accepted),
        "/ws",
    )
    .unwrap();
    let check_stale = || {
        for term in ["hiddenphrase", "保密"] {
            assert!(search(&db, term, None, None).unwrap().hits.is_empty());
        }
        assert_eq!(search(&db, "safe", None, None).unwrap().hits.len(), 1);
    };
    check_stale();
    // Failure keeps last-known-good text in the database. Until a new
    // successful index, neither matching nor snippets may expose it.
    let offline = path.with_extension("offline");
    std::fs::rename(&path, &offline).unwrap();
    assert_eq!(index_pending(&db).unwrap(), 0);
    assert_eq!(pending_count(&db).unwrap(), 0);
    check_stale();
    std::fs::rename(offline, &path).unwrap();
    db.0.lock()
        .execute("UPDATE sessions SET file_mtime_ms=file_mtime_ms+1", [])
        .unwrap();
    assert_eq!(index_pending(&db).unwrap(), 1);
    assert!(search(&db, "hiddenphrase", None, None)
        .unwrap()
        .hits
        .is_empty());
    for term in ["ordinary", "visiblephrase"] {
        let page = search(&db, term, None, None).unwrap();
        assert_eq!(page.hits.len(), 1);
        assert_eq!(page.hits[0].role, "__compact_summary__");
    }
}

/// #1631 review: a frame registered as hidden must not come back through the
/// compaction summary that only exists to draw the grey line. Codex writes the
/// same body into the summary turn and into `compacted.payload.message`, and
/// both have to lose it on the way to the index.
#[test]
fn codex_compacted_summary_drops_only_accepted_internal_frames() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
    let accepted = r#"<CCGUI_INTERNAL_a>{"note":"hiddenphrase保密"}</CCGUI_INTERNAL_a>"#;
    let ordinary = r#"<CCGUI_INTERNAL_b>{"note":"visiblephrase"}</CCGUI_INTERNAL_b>"#;
    let body = format!("summary {accepted} {ordinary}");
    let lines = vec![
            serde_json::json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"b"}}).to_string(),
            serde_json::json!({"type":"response_item","payload":{
                "type":"message","id":"m2","role":"assistant",
                "content":[{"type":"output_text","text":body}],
                "internal_chat_message_metadata_passthrough":{"turn_id":"b"}}}).to_string(),
            serde_json::json!({"type":"token_usage_record","payload":{"turn_id":"b","response_id":"r2"}}).to_string(),
            serde_json::json!({"type":"event_msg","payload":{"type":"token_count",
                "info":{"last_token_usage":{"total_tokens":4200}}}}).to_string(),
            serde_json::json!({"type":"compacted","payload":{
                "compaction_response_id":"r2",
                "message":format!("CLI prefix\n{body}"),
                "latest_token_usage_record":{"turn_id":"b","response_id":"r2"}}}).to_string(),
            serde_json::json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"b"}}).to_string(),
        ];
    let path = write_session_file(&scratch, "codex-compacted.jsonl", &lines);
    let (size, mtime) = crate::history::stat_signature(&path).unwrap();
    db.0.lock().execute(
            "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, message_count)
             VALUES('codex', 'compacted', '/ws', ?1, ?2, ?3, 1)",
            rusqlite::params![path.to_string_lossy(), size, mtime],
        ).unwrap();
    // Nothing recorded yet: the summary is ordinary text and is searchable.
    assert_eq!(index_pending(&db).unwrap(), 1);
    assert_eq!(
        search(&db, "hiddenphrase", None, None).unwrap().hits.len(),
        1
    );
    db.record_accepted_internal_frame_hash(
        "codex",
        "compacted",
        &crate::history::internal_frame_hash(accepted),
        "/ws",
    )
    .unwrap();
    // Registration alone invalidates the index. Even before it is rebuilt,
    // the old content must not be searchable through either search path.
    for term in ["hiddenphrase", "保密"] {
        assert!(
            search(&db, term, None, None).unwrap().hits.is_empty(),
            "{term}"
        );
    }
    assert_eq!(index_pending(&db).unwrap(), 1);
    for term in ["hiddenphrase", "保密"] {
        assert!(
            search(&db, term, None, None).unwrap().hits.is_empty(),
            "{term}"
        );
    }
    // The unregistered frame and the summary that carries it stay
    // searchable, so the filter drops the recorded frame only.
    for term in ["summary", "visiblephrase"] {
        let page = search(&db, term, None, None).unwrap();
        assert_eq!(page.hits.len(), 1, "{term}");
        assert_eq!(page.hits[0].role, "__compact_summary__", "{term}");
    }
}
