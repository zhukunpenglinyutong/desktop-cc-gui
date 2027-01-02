use super::*;

#[test]
fn opencode_duration_preserves_rows_with_extreme_or_reversed_clock_values() {
    use crate::history::extract::opencode::opencode_message_rows;
    use serde_json::json;

    for (created, completed, expected) in [
        (1, 2, Some(1)),
        (2, 2, Some(0)),
        (2, 1, None),
        (i64::MIN + 1, i64::MAX, None),
        (i64::MAX, i64::MIN + 1, None),
    ] {
        let rows = opencode_message_rows(
            &json!({"role": "assistant", "time": {"created": created, "completed": completed}}),
            &[json!({"type": "text", "text": "保留正文"})],
            ImageMode::SkipDataUrls,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].text, "保留正文");
        assert_eq!(rows[0].duration_ms, expected);
    }
}

/// OpenCode fixture tree: storage/session + message + part jsons, shaped
/// like opencode 1.1.16 on disk.
fn opencode_fixture() -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("ccgui-extract-{}", uuid::Uuid::new_v4()));
    let storage = dir.join("storage");
    let meta = storage.join("session").join("proj1").join("ses_x.json");
    std::fs::create_dir_all(meta.parent().unwrap()).unwrap();
    std::fs::write(
        &meta,
        serde_json::json!({
            "id": "ses_x", "projectID": "proj1", "directory": "/ws",
            "title": "t", "time": {"created": 1_700_000_000_000i64, "updated": 1_700_000_004_000i64}
        })
        .to_string(),
    )
    .unwrap();
    let write = |path: PathBuf, value: Value| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, value.to_string()).unwrap();
    };
    write(
        storage.join("message/ses_x/msg_1000.json"),
        serde_json::json!({"id": "msg_1000", "sessionID": "ses_x", "role": "user",
                "time": {"created": 1_700_000_000_000i64}}),
    );
    write(
        storage.join("part/msg_1000/prt_01.json"),
        serde_json::json!({"id": "prt_01", "sessionID": "ses_x", "messageID": "msg_1000",
                "type": "text", "text": "hello opencode"}),
    );
    write(
        storage.join("message/ses_x/msg_2000.json"),
        serde_json::json!({"id": "msg_2000", "sessionID": "ses_x", "role": "assistant",
                "time": {"created": 1_700_000_001_000i64, "completed": 1_700_000_002_000i64},
                "model": {"providerID": "anthropic", "modelID": "claude-sonnet-4-5"}}),
    );
    write(
        storage.join("part/msg_2000/prt_01.json"),
        serde_json::json!({"id": "prt_01", "sessionID": "ses_x", "messageID": "msg_2000",
                "type": "reasoning", "text": "ponder"}),
    );
    write(
        storage.join("part/msg_2000/prt_02.json"),
        serde_json::json!({"id": "prt_02", "sessionID": "ses_x", "messageID": "msg_2000",
                "type": "tool", "callID": "c1", "tool": "read",
                "state": {"status": "completed", "input": {"path": "src/main.rs"}, "output": "file body"}}),
    );
    write(
        storage.join("part/msg_2000/prt_03.json"),
        serde_json::json!({"id": "prt_03", "sessionID": "ses_x", "messageID": "msg_2000",
                "type": "text", "text": "done", "time": {"start": 1_700_000_001_900i64}}),
    );
    write(
        storage.join("part/msg_2000/prt_04.json"),
        serde_json::json!({"id": "prt_04", "sessionID": "ses_x", "messageID": "msg_2000",
                "type": "step-finish",
                "tokens": {"input": 10, "output": 5, "reasoning": 0, "cache": {"read": 1, "write": 2}}}),
    );
    (dir, meta)
}

#[test]
fn opencode_parse_reads_storage_tree() {
    let (dir, meta) = opencode_fixture();
    let parsed = parse_session_file("opencode", &meta, &HashSet::new()).unwrap();
    let roles: Vec<&str> = parsed.messages.iter().map(|m| m.role.as_str()).collect();
    assert_eq!(roles, ["user", "thinking", "tool", "assistant"]);
    assert_eq!(parsed.messages[0].text, "hello opencode");
    assert_eq!(parsed.messages[2].text, "read");
    assert_eq!(parsed.messages[2].path.as_deref(), Some("src/main.rs"));
    assert_eq!(
        parsed.messages[2].result,
        Some(serde_json::json!("file body"))
    );
    let answer = &parsed.messages[3];
    assert_eq!(answer.text, "done");
    assert_eq!(answer.model.as_deref(), Some("claude-sonnet-4-5"));
    assert_eq!(answer.duration_ms, Some(1000));
    // step-finish tokens fold onto the last assistant message.
    let usage = answer.usage.as_ref().expect("usage folded");
    assert_eq!(usage.get("input_tokens").and_then(Value::as_i64), Some(10));
    assert_eq!(
        usage.get("cache_read_input_tokens").and_then(Value::as_i64),
        Some(1)
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn opencode_scan_summary_from_storage_tree() {
    let (dir, meta) = opencode_fixture();
    let summary = scan_summary_file("opencode", &meta, &HashSet::new()).unwrap();
    assert_eq!(summary.title, "hello opencode");
    assert_eq!(summary.preview, "done");
    assert_eq!(summary.first_ts, Some(1_700_000_000_000));
    assert_eq!(summary.last_ts, Some(1_700_000_001_000));
    assert_eq!(summary.message_count, 4);
    std::fs::remove_dir_all(&dir).ok();
}

fn opencode_db_fixture() -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("ccgui-extract-db-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("opencode.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL, data TEXT NOT NULL);
             CREATE TABLE part(id TEXT PRIMARY KEY, message_id TEXT NOT NULL,
                time_created INTEGER NOT NULL, data TEXT NOT NULL);",
    )
    .unwrap();
    let insert_message = |id: &str, created: i64, data: Value| {
        conn.execute(
            "INSERT INTO message VALUES(?1,'ses_db',?2,?3)",
            rusqlite::params![id, created, data.to_string()],
        )
        .unwrap();
    };
    insert_message(
        "msg_1000",
        1_700_000_000_000,
        serde_json::json!({"role": "user", "time": {"created": 1_700_000_000_000i64}}),
    );
    insert_message(
        "msg_2000",
        1_700_000_001_000,
        serde_json::json!({"role": "assistant", "modelID": "claude-sonnet-4-5",
                "time": {"created": 1_700_000_001_000i64, "completed": 1_700_000_002_000i64}}),
    );
    let insert_part = |id: &str, message_id: &str, created: i64, data: Value| {
        conn.execute(
            "INSERT INTO part VALUES(?1,?2,?3,?4)",
            rusqlite::params![id, message_id, created, data.to_string()],
        )
        .unwrap();
    };
    insert_part(
        "prt_01",
        "msg_1000",
        1,
        serde_json::json!({"type": "text", "text": "hello opencode"}),
    );
    insert_part(
        "prt_02",
        "msg_2000",
        2,
        serde_json::json!({"type": "reasoning", "text": "ponder"}),
    );
    insert_part(
        "prt_03",
        "msg_2000",
        3,
        serde_json::json!({"type": "tool", "callID": "c1", "tool": "read",
                "state": {"status": "completed", "input": {"path": "src/main.rs"},
                "output": "file body"}}),
    );
    insert_part(
        "prt_04",
        "msg_2000",
        4,
        serde_json::json!({"type": "text", "text": "done"}),
    );
    insert_part(
        "prt_05",
        "msg_2000",
        5,
        serde_json::json!({"type": "step-finish",
                "tokens": {"input": 10, "output": 5, "reasoning": 0, "cache": {"read": 1, "write": 2}}}),
    );
    drop(conn);
    (dir, db)
}

#[test]
fn opencode_db_parse_reads_sqlite_rows() {
    let (dir, db) = opencode_db_fixture();
    let address = crate::history::opencode_db_session_path(&db, "ses_db");
    let parsed = parse_session_file("opencode", &address, &HashSet::new()).unwrap();
    let roles: Vec<&str> = parsed.messages.iter().map(|m| m.role.as_str()).collect();
    assert_eq!(roles, ["user", "thinking", "tool", "assistant"]);
    assert_eq!(parsed.messages[0].text, "hello opencode");
    assert_eq!(parsed.messages[2].text, "read");
    assert_eq!(parsed.messages[2].path.as_deref(), Some("src/main.rs"));
    assert_eq!(
        parsed.messages[2].result,
        Some(serde_json::json!("file body"))
    );
    let answer = &parsed.messages[3];
    assert_eq!(answer.text, "done");
    assert_eq!(answer.model.as_deref(), Some("claude-sonnet-4-5"));
    assert_eq!(answer.duration_ms, Some(1000));
    let usage = answer.usage.as_ref().expect("usage folded");
    assert_eq!(usage.get("input_tokens").and_then(Value::as_i64), Some(10));
    assert_eq!(
        usage.get("cache_read_input_tokens").and_then(Value::as_i64),
        Some(1)
    );

    let summary = scan_summary_file("opencode", &address, &HashSet::new()).unwrap();
    assert_eq!(summary.title, "hello opencode");
    assert_eq!(summary.preview, "done");
    assert_eq!(summary.first_ts, Some(1_700_000_000_000));
    assert_eq!(summary.last_ts, Some(1_700_000_001_000));
    assert_eq!(summary.message_count, 4);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn opencode_export_refuses_silent_message_and_part_truncation() {
    let (dir, db) = opencode_db_fixture();
    let address = crate::history::opencode_db_session_path(&db, "ses_db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    for (table, parent, count) in [("message", "ses_db", 4097), ("part", "msg_1000", 513)] {
        conn.execute_batch(&format!(
            "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<{count})
             INSERT INTO {table} SELECT 'extra'||x, '{parent}', x, '{{}}' FROM n;"
        ))
        .unwrap();
        assert_eq!(
            export_opencode_session(&address, &HashSet::new()).unwrap_err(),
            "export_opencode_limit"
        );
        conn.execute_batch(&format!("DELETE FROM {table} WHERE id LIKE 'extra%'"))
            .unwrap();
    }
    assert!(!export_opencode_session(&address, &HashSet::new())
        .unwrap()
        .is_empty());
    conn.execute_batch(
        "ALTER TABLE part ADD COLUMN session_id TEXT; UPDATE part SET session_id='other';",
    )
    .unwrap();
    assert_eq!(
        export_opencode_session(&address, &HashSet::new()).unwrap_err(),
        "export_source_mismatch"
    );
    drop(conn);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn opencode_corrupt_rows_stay_tolerant_for_reading_and_fail_strictly_on_export() {
    let (dir, db) = opencode_db_fixture();
    let address = crate::history::opencode_db_session_path(&db, "ses_db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    // Inject a BLOB row (non-TEXT `data`) and an invalid JSON row in the middle.
    conn.execute(
        "INSERT INTO message VALUES ('msg_1500_blob', 'ses_db', 1500, X'deadbeef')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO part VALUES ('prt_02_bad_json', 'msg_2000', 2, '{not-json')",
        [],
    )
    .unwrap();
    drop(conn);

    // Normal chat reader and sidebar scanner keep the healthy rows instead of blanking the session.
    let parsed = parse_session_file("opencode", &address, &HashSet::new()).unwrap();
    assert!(parsed.messages.iter().any(|m| m.text == "hello opencode"));
    assert!(parsed.messages.iter().any(|m| m.text == "done"));

    let summary = scan_summary_file("opencode", &address, &HashSet::new()).unwrap();
    assert_eq!(summary.title, "hello opencode");
    assert!(summary.message_count >= 4);

    // Strict export refuses corrupt rows rather than silently dropping messages/parts.
    assert!(export_opencode_session(&address, &HashSet::new()).is_err());

    // Remove the BLOB message so only the bad JSON part remains; export must still fail strictly.
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute("DELETE FROM message WHERE id='msg_1500_blob'", [])
        .unwrap();
    drop(conn);
    assert!(export_opencode_session(&address, &HashSet::new()).is_err());
    assert!(parse_session_file("opencode", &address, &HashSet::new())
        .unwrap()
        .messages
        .iter()
        .any(|m| m.text == "done"));

    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn opencode_tree_export_fails_strictly_on_missing_meta_corrupt_json_overflow_and_unreadable_dir() {
    let dir = std::env::temp_dir().join(format!(
        "ccgui-opencode-tree-strict-{}",
        uuid::Uuid::new_v4()
    ));
    let storage = dir.join("storage");
    let meta = storage.join("session/proj/ses_tree.json");
    let msg_dir = storage.join("message/ses_tree");
    let part_dir = storage.join("part/msg_1");
    std::fs::create_dir_all(meta.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&msg_dir).unwrap();
    std::fs::create_dir_all(&part_dir).unwrap();
    std::fs::write(&meta, serde_json::json!({"id": "ses_tree"}).to_string()).unwrap();
    std::fs::write(
        msg_dir.join("msg_1.json"),
        serde_json::json!({"id": "msg_1", "role": "user", "time": {"created": 1}}).to_string(),
    )
    .unwrap();
    std::fs::write(
        part_dir.join("prt_1.json"),
        serde_json::json!({"type": "text", "text": "healthy tree message"}).to_string(),
    )
    .unwrap();

    // Healthy tree exports cleanly.
    let ok_rows = export_opencode_session(&meta, &HashSet::new()).unwrap();
    assert_eq!(ok_rows.len(), 1);
    assert_eq!(ok_rows[0].text, "healthy tree message");

    let extra = msg_dir.join("msg_2.json");
    for bad in [
        serde_json::json!({"id":"msg_2","role":"user","sessionID":"ses_other"}),
        serde_json::json!({"id":"msg_2"}),
        serde_json::json!({"role":"user"}),
        serde_json::json!({"id":"msg_3","role":"assistant"}),
    ] {
        std::fs::write(&extra, bad.to_string()).unwrap();
        assert!(export_opencode_session(&meta, &HashSet::new()).is_err());
    }
    std::fs::remove_file(extra).unwrap();
    let foreign = part_dir.join("prt_2.json");
    std::fs::write(
        &foreign,
        r#"{"type":"text","messageID":"msg_2","text":"foreign"}"#,
    )
    .unwrap();
    assert!(export_opencode_session(&meta, &HashSet::new()).is_err());
    std::fs::remove_file(foreign).unwrap();

    // 1. Corrupt part JSON: normal reader/scanner tolerate and keep healthy parts; strict export fails.
    let bad_part = part_dir.join("prt_2_bad.json");
    std::fs::write(&bad_part, "{broken").unwrap();
    let parsed = parse_session_file("opencode", &meta, &HashSet::new()).unwrap();
    assert_eq!(parsed.messages.len(), 1);
    assert!(export_opencode_session(&meta, &HashSet::new()).is_err());
    std::fs::remove_file(&bad_part).unwrap();

    // 2. Part count overflow (>512): strict export returns export_opencode_limit.
    for i in 2..=513 {
        std::fs::write(
            part_dir.join(format!("prt_{i:04}.json")),
            serde_json::json!({"type": "text", "text": ""}).to_string(),
        )
        .unwrap();
    }
    assert_eq!(
        export_opencode_session(&meta, &HashSet::new()).unwrap_err(),
        "export_opencode_limit"
    );
    for i in 2..=513 {
        std::fs::remove_file(part_dir.join(format!("prt_{i:04}.json"))).unwrap();
    }

    // 3. Unreadable part directory (non-NotFound I/O error): strict export fails instead of dropping parts.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&part_dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Skip assertion if running as root (root bypasses 0o000).
        if std::fs::read_dir(&part_dir).is_err() {
            assert!(export_opencode_session(&meta, &HashSet::new()).is_err());
            // Normal parse stays tolerant without panicking.
            let _ = parse_session_file("opencode", &meta, &HashSet::new()).unwrap();
        }
        std::fs::set_permissions(&part_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    // 4. Deleted session metadata file: strict export fails explicitly rather than returning empty.
    std::fs::remove_file(&meta).unwrap();
    assert!(export_opencode_session(&meta, &HashSet::new()).is_err());

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn opencode_v2_partial_migration_keeps_v1_readable() {
    let (dir, db) = opencode_db_fixture();
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TABLE session_v2(id TEXT PRIMARY KEY);
        INSERT INTO session_v2 VALUES('ses_db');",
    )
    .unwrap();
    let path = crate::history::opencode_db_session_path(&db, "ses_db");
    let parsed = parse_session_file("opencode", &path, &Default::default()).unwrap();
    assert_eq!(parsed.messages.last().unwrap().text, "done");
    drop(conn);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn opencode_v2_inline_corruption_and_limits_do_not_silently_truncate_exports() {
    let scratch = crate::history::fixtures::Scratch::new();
    let db = scratch.path("opencode.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(r#"CREATE TABLE session_v2(id TEXT PRIMARY KEY);
        INSERT INTO session_v2 VALUES('ses_test');
        CREATE TABLE session_message(id TEXT, session_id TEXT, type TEXT, seq INTEGER, time_created INTEGER, data TEXT);
        INSERT INTO session_message VALUES
           ('u','ses_test','user',1,1,'{"text":"问👋","files":[{"mime":"image/png","data":"YQ=="}]}'),
           ('bad','ses_test','assistant',2,2,'{'),
           ('a','ses_test','assistant',3,3,'{"content":[{"type":"reasoning","text":"分析"},{"type":"text","text":"结果"}]}');"#).unwrap();
    let address = crate::history::opencode_v2_db_session_path(&db, "ses_test");
    let export = || crate::history::extract::export_opencode_session(&address, &Default::default());
    let parsed = parse_session_file("opencode", &address, &Default::default()).unwrap();
    assert_eq!(parsed.messages.len(), 3);
    assert_eq!(parsed.messages[0].images, ["data:image/png;base64,YQ=="]);
    assert_eq!(parsed.messages[1].role, "thinking");
    assert_eq!(parsed.messages[2].text, "结果");
    assert!(export().is_err());
    conn.execute("DELETE FROM session_message WHERE id='bad'", [])
        .unwrap();
    assert_eq!(export().unwrap().len(), 3);
    let part = serde_json::json!({"type":"text","text":"a"});
    for n in [512, 513] {
        let data = serde_json::json!({"content":vec![part.clone(); n]});
        conn.execute(
            "UPDATE session_message SET data=?1 WHERE id='a'",
            [data.to_string()],
        )
        .unwrap();
        if n == 512 {
            assert_eq!(export().unwrap().last().unwrap().text.len(), n);
        } else {
            assert_eq!(export().unwrap_err(), "export_opencode_limit");
        }
    }
}

#[test]
fn opencode_v2_owned_images_mixed_parts_tool_errors_and_usage() {
    let scratch = crate::history::fixtures::Scratch::new();
    let file = scratch.path("opencode.db");
    let conn = rusqlite::Connection::open(&file).unwrap();
    conn.execute_batch(r#"CREATE TABLE session_v2(id TEXT PRIMARY KEY);
        INSERT INTO session_v2 VALUES('ses_x');
        CREATE TABLE session_message(id TEXT,session_id TEXT,type TEXT,seq INTEGER,time_created INTEGER,data TEXT);
        INSERT INTO session_message VALUES
        ('u','ses_x','user',1,1,'{"text":"","files":[{"mime":"image/png","uri":"media:abc"}]}'),
        ('a','ses_x','assistant',2,2,'{"content":[{"type":"text","text":"后半"}],"tokens":{"input":10,"output":5,"reasoning":2,"cache":{"read":100,"write":3}}}');
        CREATE TABLE session_part(session_id TEXT,message_id TEXT,ordinal INTEGER,data TEXT);
        INSERT INTO session_part VALUES
        ('ses_x','a',0,'{"type":"tool","name":"edit","id":"t","state":{"type":"failed","error":{"message":"denied"}}}'),
        ('ses_x','a',1,'{"type":"text","text":"前半"}');
        CREATE TABLE blob(hash TEXT,mime TEXT,data BLOB);
        CREATE TABLE blob_ref(session_id TEXT,message_id TEXT,hash TEXT);
        INSERT INTO blob VALUES('abc','image/png',X'61');
        INSERT INTO blob_ref VALUES('ses_x','u','abc');"#).unwrap();
    let path = crate::history::opencode_v2_db_session_path(&file, "ses_x");
    let export = || crate::history::extract::export_opencode_session(&path, &Default::default());
    for rows in [
        parse_session_file("opencode", &path, &Default::default())
            .unwrap()
            .messages,
        export().unwrap(),
    ] {
        assert_eq!(rows[0].images, ["data:image/png;base64,YQ=="]);
        assert_eq!(
            rows[1].result,
            Some(serde_json::json!({"text":"denied","isError":true}))
        );
        assert_eq!(rows[2].text, "前半后半");
        assert_eq!(rows[2].usage.as_ref().unwrap()["total_tokens"], 120);
    }
    conn.execute("UPDATE blob_ref SET message_id='a'", [])
        .unwrap();
    assert!(export().is_err());
    assert!(parse_session_file("opencode", &path, &Default::default())
        .unwrap()
        .messages
        .iter()
        .all(|m| m.images.is_empty()));
    conn.execute_batch(
        r#"UPDATE blob_ref SET message_id='u';
        WITH RECURSIVE nums(n) AS (SELECT 2 UNION ALL SELECT n+1 FROM nums WHERE n<511)
        INSERT INTO session_part SELECT 'ses_x','a',n,'{"type":"text","text":"x"}' FROM nums;"#,
    )
    .unwrap();
    assert_eq!(export().unwrap_err(), "export_opencode_limit");
}
