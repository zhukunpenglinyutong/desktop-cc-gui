use super::*;
use crate::history::fixtures::HomeGuard;

/// The sidebar list must not queue behind an in-flight index transaction:
/// the WAL reader has its own snapshot and mutex.
#[test]
fn session_list_reads_through_writer_lock() {
    let home = scratch_dir("list-reader");
    let db = Arc::new(crate::db::Db::open_at(&home.join("app.db")).unwrap());
    db.0.lock()
        .execute(
            "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title)
             VALUES('omp', 'sid-1', '/ws', '/tmp/sid-1.jsonl', 1, 1, 'readable while indexing')",
            [],
        )
        .unwrap();

    let writer = db.0.lock();
    let (tx, rx) = std::sync::mpsc::channel();
    let worker_db = Arc::clone(&db);
    let worker = std::thread::spawn(move || {
        tx.send(list_sessions_from(&worker_db)).unwrap();
    });
    // A read that took the writer mutex would time out here. Drop the
    // writer before asserting so the old implementation still terminates.
    let result = rx.recv_timeout(std::time::Duration::from_secs(2));
    drop(writer);
    worker.join().unwrap();

    let sessions = result
        .expect("list_sessions blocked on the writer")
        .unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].session_id, "sid-1");
}

/// A load that read the source before a save and finishes after the save
/// evicted the cache is served, but never published under a stat key the
/// save did not move (the next ordinary load would return pre-save text).
#[test]
fn parse_overlapping_a_save_is_served_but_not_cached() {
    let scratch = Scratch::new();
    let file = scratch.0.join("raced.jsonl");
    write_session(&file, &scratch.0, "before the save");
    let (size, mtime_ms) = crate::history::stat_signature(&file).unwrap();
    let key = (file.clone(), size, mtime_ms, String::new());
    let parsed = parse_session_file("omp", &file, &HashSet::new()).unwrap();
    let fold = subagent_fold(&parsed.messages);
    let stale = Arc::new(CachedSession {
        parsed,
        fold,
        footprint: 1,
    });
    let generation = PARSED_CACHE_GENERATION.load(std::sync::atomic::Ordering::SeqCst);
    forget_parsed_session(&file); // the save lands while that parse runs
    let served = publish_parse(key.clone(), &file, Arc::clone(&stale), false, generation);
    assert!(Arc::ptr_eq(&served, &stale));
    assert!(!PARSED_CACHE.lock().contains_key(&key));
}

#[test]
fn force_reload_same_stat_preserves_frames_and_unrelated_cache() {
    let _gate = PARSED_CACHE_TEST_GATE.write();
    let scratch = Scratch::new();
    let file = scratch.0.join("edited.jsonl");
    let other = scratch.0.join("other.jsonl");
    let recorded = "<CCGUI_INTERNAL_abcdefgh>{\"pluginId\":\"bridge\"}</CCGUI_INTERNAL_abcdefgh>";
    let unrecorded = "<CCGUI_INTERNAL_zzzzzzzz>{\"pluginId\":\"other\"}</CCGUI_INTERNAL_zzzzzzzz>";
    write_session(
        &file,
        &scratch.0,
        &format!("before {recorded} tail {unrecorded}"),
    );
    write_session(&other, &scratch.0, "unrelated");
    let db = scratch.db();
    register_history_source(&db, "omp", "edited", &file);
    db.record_accepted_internal_frame_hash(
        "omp",
        "edited",
        &crate::history::internal_frame_hash(recorded),
        "/ws",
    )
    .unwrap();
    let unrelated = cached_session("omp", &other, &HashSet::new(), "", false).unwrap();
    let first = load_session_page_blocking(&db, "omp", "edited", Some(1), None, false).unwrap();
    assert_eq!(assistant_text(&first), format!("before  tail {unrecorded}"));
    let original_stat = crate::history::stat_signature(&file);
    let modified = std::fs::metadata(&file).unwrap().modified().unwrap();
    write_session(
        &file,
        &scratch.0,
        &format!("after! {recorded} tail {unrecorded}"),
    );
    restore_modified(&file, modified);
    assert_eq!(crate::history::stat_signature(&file), original_stat);
    let stale = load_session_page_blocking(&db, "omp", "edited", Some(1), None, false).unwrap();
    assert_eq!(assistant_text(&stale), assistant_text(&first));

    let refreshed = load_session_page_blocking(&db, "omp", "edited", Some(1), None, true).unwrap();
    assert_eq!(
        assistant_text(&refreshed),
        format!("after!  tail {unrecorded}")
    );
    assert_eq!(refreshed.next_before, first.next_before);
    assert_eq!(refreshed.messages.len(), 1);
    let older =
        load_session_page_blocking(&db, "omp", "edited", Some(1), refreshed.next_before, false)
            .unwrap();
    assert_eq!(older.messages[0].text, "hello");
    assert!(older.next_before.is_none());
    assert_eq!(
        assistant_text(
            &load_session_page_blocking(&db, "omp", "edited", Some(1), None, false,).unwrap()
        ),
        format!("after!  tail {unrecorded}")
    );
    assert!(Arc::ptr_eq(
        &unrelated,
        &cached_session("omp", &other, &HashSet::new(), "", false,).unwrap()
    ));
    let cache = PARSED_CACHE.lock();
    assert_eq!(cache.keys().filter(|key| key.0 == file).count(), 1);
    assert_eq!(
        *PARSED_CACHE_BYTES.lock(),
        cache.values().map(|value| value.footprint).sum::<usize>()
    );
}

#[test]
fn force_reload_remote_same_stat_keeps_recorded_frames_hidden() {
    let _gate = PARSED_CACHE_TEST_GATE.write();
    let scratch = Scratch::new();
    let cache = scratch.0.join("remote.jsonl");
    let recorded = "<CCGUI_INTERNAL_abcdefgh>{\"pluginId\":\"bridge\"}</CCGUI_INTERNAL_abcdefgh>";
    write_session(&cache, &scratch.0, &format!("before {recorded}"));
    let db = scratch.db();
    db.record_accepted_internal_frame_hash(
        "omp",
        "remote",
        &crate::history::internal_frame_hash(recorded),
        "/ws",
    )
    .unwrap();
    let first =
        remote_session_page_blocking(&db, "omp", "remote", &cache, None, None, false).unwrap();
    assert_eq!(assistant_text(&first), "before");
    let original_stat = crate::history::stat_signature(&cache);
    let modified = std::fs::metadata(&cache).unwrap().modified().unwrap();
    write_session(&cache, &scratch.0, &format!("after! {recorded}"));
    restore_modified(&cache, modified);
    assert_eq!(crate::history::stat_signature(&cache), original_stat);
    assert_eq!(
        assistant_text(
            &remote_session_page_blocking(&db, "omp", "remote", &cache, None, None, false,)
                .unwrap()
        ),
        "before"
    );
    assert_eq!(
        assistant_text(
            &remote_session_page_blocking(&db, "omp", "remote", &cache, None, None, true,).unwrap()
        ),
        "after!"
    );
}

#[test]
fn force_reload_opencode_part_change_replaces_metadata_stat_cache() {
    let _gate = PARSED_CACHE_TEST_GATE.write();
    let scratch = Scratch::new();
    let storage = scratch.0.join("storage");
    let file = storage.join("session/project/ses_edit.json");
    let message = storage.join("message/ses_edit/msg_a.json");
    let part = storage.join("part/msg_a/prt_a.json");
    for path in [&file, &message, &part] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    }
    std::fs::write(&file, json!({"id":"ses_edit"}).to_string()).unwrap();
    std::fs::write(
        &message,
        json!({"id":"msg_a","role":"assistant","time":{"created":1}}).to_string(),
    )
    .unwrap();
    std::fs::write(&part, json!({"type":"text","text":"before"}).to_string()).unwrap();
    let db = scratch.db();
    register_history_source(&db, "opencode", "ses_edit", &file);
    let original_stat = crate::history::stat_signature(&file);
    assert_eq!(
        assistant_text(
            &load_session_page_blocking(&db, "opencode", "ses_edit", None, None, false,).unwrap()
        ),
        "before"
    );
    std::fs::write(&part, json!({"type":"text","text":"after!"}).to_string()).unwrap();
    assert_eq!(crate::history::stat_signature(&file), original_stat);
    assert_eq!(
        assistant_text(
            &load_session_page_blocking(&db, "opencode", "ses_edit", None, None, false,).unwrap()
        ),
        "before"
    );
    let exported = load_all_session_messages_blocking(
        &db,
        "opencode",
        "ses_edit",
        "/ws",
        &file.to_string_lossy(),
    )
    .unwrap();
    assert_eq!(exported[0].text, "after!");
    assert_eq!(
        assistant_text(
            &load_session_page_blocking(&db, "opencode", "ses_edit", None, None, true,).unwrap()
        ),
        "after!"
    );
}

#[test]
fn force_reload_opencode_wal_preserves_other_session_cache() {
    let _gate = PARSED_CACHE_TEST_GATE.write();
    let scratch = Scratch::new();
    let file = scratch.0.join("opencode.db");
    let conn = rusqlite::Connection::open(&file).unwrap();
    conn.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
         CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
             time_created INTEGER NOT NULL, data TEXT NOT NULL);
         CREATE TABLE part(id TEXT PRIMARY KEY, message_id TEXT NOT NULL,
             time_created INTEGER NOT NULL, data TEXT NOT NULL);
         INSERT INTO message VALUES('msg_a','ses_edit',1,'{\"role\":\"assistant\"}');
         INSERT INTO message VALUES('msg_b','ses_keep',2,'{\"role\":\"assistant\"}');
         INSERT INTO part VALUES('prt_a','msg_a',1,'{\"type\":\"text\",\"text\":\"before\"}');
         INSERT INTO part VALUES('prt_b','msg_b',2,'{\"type\":\"text\",\"text\":\"unrelated\"}');
         PRAGMA wal_checkpoint(TRUNCATE);",
    )
    .unwrap();
    let edited = crate::history::opencode_db_session_path(&file, "ses_edit");
    let other = crate::history::opencode_db_session_path(&file, "ses_keep");
    let db = scratch.db();
    register_history_source(&db, "opencode", "ses_edit", &edited);
    let unrelated = cached_session("opencode", &other, &HashSet::new(), "", false).unwrap();
    assert_eq!(
        assistant_text(
            &load_session_page_blocking(&db, "opencode", "ses_edit", None, None, false,).unwrap()
        ),
        "before"
    );
    let original_stat = crate::history::stat_signature(&edited);
    conn.execute(
        "UPDATE part SET data=?1 WHERE id='prt_a'",
        [json!({"type":"text","text":"after!"}).to_string()],
    )
    .unwrap();
    assert_eq!(crate::history::stat_signature(&edited), original_stat);
    assert_eq!(
        assistant_text(
            &load_session_page_blocking(&db, "opencode", "ses_edit", None, None, false,).unwrap()
        ),
        "before"
    );
    let exported = load_all_session_messages_blocking(
        &db,
        "opencode",
        "ses_edit",
        "/ws",
        &edited.to_string_lossy(),
    )
    .unwrap();
    assert_eq!(exported[0].text, "after!");
    assert_eq!(
        assistant_text(
            &load_session_page_blocking(&db, "opencode", "ses_edit", None, None, true,).unwrap()
        ),
        "after!"
    );
    assert!(Arc::ptr_eq(
        &unrelated,
        &cached_session("opencode", &other, &HashSet::new(), "", false,).unwrap()
    ));
    drop(conn);
}

#[test]
fn force_reload_agy_prompt_change_replaces_conversation_stat_cache() {
    let scratch = Scratch::new();
    // 先 HOME 锁再缓存闸门，与持 HOME 锁调用保存的测试同序，避免互锁。
    let _home = HomeGuard::set_var("ANTIGRAVITY_HOME", &scratch.0);
    let _gate = PARSED_CACHE_TEST_GATE.write();
    let file = scratch.0.join("conv_edit.db");
    let conn = rusqlite::Connection::open(&file).unwrap();
    conn.execute_batch(
        "CREATE TABLE steps(idx INTEGER,step_type INTEGER,step_payload BLOB);
        INSERT INTO steps VALUES(0,14,X'');",
    )
    .unwrap();
    drop(conn);
    let prompt = scratch.0.join("history.jsonl");
    let write_prompt = |text: &str| {
        std::fs::write(
            &prompt,
            json!({
                "conversationId":"conv_edit", "timestamp":1,
                "display":format!("{text}\n\n[CCGUI internal system-tail]\nprivate protocol"),
            })
            .to_string(),
        )
        .unwrap()
    };
    write_prompt("before");
    let db = scratch.db();
    register_history_source(&db, "agy", "conv_edit", &file);
    let original_stat = crate::history::stat_signature(&file);
    let first = load_session_page_blocking(&db, "agy", "conv_edit", None, None, false).unwrap();
    assert_eq!(first.messages[0].text, "before");
    write_prompt("after!");
    assert_eq!(crate::history::stat_signature(&file), original_stat);
    assert_eq!(
        load_session_page_blocking(&db, "agy", "conv_edit", None, None, false)
            .unwrap()
            .messages[0]
            .text,
        "before"
    );
    let exported =
        load_all_session_messages_blocking(&db, "agy", "conv_edit", "/ws", &file.to_string_lossy())
            .unwrap();
    assert_eq!(exported[0].text, "after!");
    let refreshed = load_session_page_blocking(&db, "agy", "conv_edit", None, None, true).unwrap();
    assert_eq!(refreshed.messages[0].text, "after!");
    assert_eq!(refreshed.messages[0].role, "user");
}

/// Tool-result-heavy sessions are the steady state (an hourly task's omp
/// transcript measured 28MB of `result.details` against 18MB of chat
/// text): the cache budget must see those payloads, or the 128MB cap
/// admits multiples of itself. Regression: `parsed_footprint` only
/// summed text + images + ts, so args AND result are each sized here.
#[test]
fn parsed_footprint_counts_retained_tool_payloads() {
    let big_args = "A".repeat(20_000);
    let big_result = "R".repeat(20_000);
    let row = |args: Option<serde_json::Value>, result: Option<serde_json::Value>| Message {
        seq: 1,
        role: "tool".into(),
        text: "ok".into(),
        args,
        result,
        usage: Some(json!({ "input_tokens": 10 })),
        ..Message::default()
    };
    let full = ParsedSession {
        messages: vec![row(
            Some(json!({ "command": big_args })),
            Some(json!({ "details": { "log": big_result } })),
        )],
    };
    // 40k of args+result dwarfs the 2-char text; a threshold above either
    // payload alone fails if args OR result accounting is dropped.
    assert!(
        parsed_footprint(&full) >= 38_000,
        "args and result payloads must both count toward the cache budget",
    );
    // The same row shape without the payloads is orders of magnitude
    // smaller: the footprint tracks retained bytes, not the row count.
    let bare = ParsedSession {
        messages: vec![row(None, None)],
    };
    let mut identified = row(None, None);
    identified.tool_call_id = Some("c".repeat(256));
    assert_eq!(
        message_footprint(&identified),
        parsed_footprint(&bare) + 256
    );
    assert!(
        parsed_footprint(&full) > parsed_footprint(&bare) + 39_000,
        "the payloads, not the row, drive the footprint",
    );
}

#[test]
fn opencode_v2_wal_refreshes_inline_history_and_never_reads_a_stale_v1_copy() {
    let _gate = PARSED_CACHE_TEST_GATE.write();
    let scratch = Scratch::new();
    let file = scratch.path("opencode.db");
    let conn = rusqlite::Connection::open(&file).unwrap();
    conn.execute_batch(
        r#"PRAGMA journal_mode=WAL;
           PRAGMA wal_autocheckpoint=0;
           CREATE TABLE session_v2(id TEXT PRIMARY KEY);
           INSERT INTO session_v2 VALUES('ses_wal');
           CREATE TABLE session_message(id TEXT, session_id TEXT, type TEXT, seq INTEGER, time_created INTEGER, data TEXT);
           INSERT INTO session_message VALUES('msg_a','ses_wal','assistant',1,10,'{"content":[{"type":"text","text":"before"}]}');
           CREATE TABLE message(id TEXT, session_id TEXT, time_created INTEGER, data TEXT);
           CREATE TABLE part(id TEXT, message_id TEXT, time_created INTEGER, data TEXT);
           INSERT INTO message VALUES('old','ses_wal',1,'{"role":"assistant"}');
           INSERT INTO part VALUES('part','old',1,'{"type":"text","text":"legacy"}');
           PRAGMA wal_checkpoint(TRUNCATE);"#,
    ).unwrap();
    let path = crate::history::opencode_v2_db_session_path(&file, "ses_wal");
    let db = scratch.db();
    register_history_source(&db, "opencode", "ses_wal", &path);
    let page =
        || load_session_page_blocking(&db, "opencode", "ses_wal", None, None, false).unwrap();
    assert_eq!(assistant_text(&page()), "before");
    conn.execute(
        "UPDATE session_message SET data=replace(data,'before','after!')",
        [],
    )
    .unwrap();
    assert_eq!(assistant_text(&page()), "after!");
    conn.execute("DELETE FROM session_v2", []).unwrap();
    assert!(page().messages.is_empty());
    assert!(crate::history::extract::export_opencode_session(&path, &Default::default()).is_err());
}

#[test]
fn opencode_v2_latest_page_includes_message_4097() {
    let scratch = Scratch::new();
    let file = scratch.path("opencode.db");
    let conn = rusqlite::Connection::open(&file).unwrap();
    conn.execute_batch(r#"CREATE TABLE session_v2(id TEXT PRIMARY KEY,directory TEXT);
        INSERT INTO session_v2 VALUES('ses_long','/ws');
        CREATE TABLE session_message(id TEXT,session_id TEXT,type TEXT,seq INTEGER,time_created INTEGER,data TEXT);
        WITH RECURSIVE nums(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM nums WHERE n<4097)
        INSERT INTO session_message SELECT 'msg_'||n,'ses_long','user',n,n,json_object('text','item '||n) FROM nums;"#).unwrap();
    let path = crate::history::opencode_v2_db_session_path(&file, "ses_long");
    let app = scratch.db();
    register_history_source(&app, "opencode", "ses_long", &path);
    let page =
        load_session_page_blocking(&app, "opencode", "ses_long", Some(10), None, false).unwrap();
    assert_eq!(page.messages.len(), 10);
    assert_eq!(page.messages.first().unwrap().text, "item 4088");
    assert_eq!(page.messages.last().unwrap().text, "item 4097");
    assert_eq!(
        load_all_session_messages_blocking(
            &app,
            "opencode",
            "ses_long",
            "/ws",
            path.to_str().unwrap()
        )
        .unwrap_err(),
        "export_opencode_limit"
    );
}
