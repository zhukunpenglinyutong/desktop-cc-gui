use super::*;
use crate::history::extract::opencode::{
    opencode_list_json, opencode_storage_root, read_json_file, MAX_OPENCODE_PARTS_PER_MESSAGE,
};

#[test]
fn opencode_export_matrix_preserves_failed_tool_receipts_and_image_counts() {
    use serde_json::json;
    let (dir, meta) = opencode_fixture();
    let parts = dir.join("storage/part");
    std::fs::write(parts.join("msg_1000/prt_02.json"), json!({
        "id":"prt_02", "sessionID":"ses_x", "messageID":"msg_1000",
        "type":"file", "mime":"image/png", "url":"data:image/png;base64,aGk="
    }).to_string()).unwrap();
    std::fs::write(parts.join("msg_2000/prt_02.json"), json!({
        "id":"prt_02", "sessionID":"ses_x", "messageID":"msg_2000",
        "type":"tool", "callID":"c1", "tool":"read",
        "state":{"status":"error","input":{"path":"missing"},"error":"no file"}
    }).to_string()).unwrap();
    let frames = HashSet::new();
    let quick = parse_session_file_for_export("opencode", &meta, &frames).unwrap();
    let full = export_opencode_session(&meta, &frames).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(quick.messages[0].image_count, Some(1));
    assert!(quick.messages[0].images.is_empty());
    assert_eq!(full[1].role, "thinking");
    assert_eq!(full[2].tool_call_id.as_deref(), Some("c1"));
    assert_eq!(full[2].result, Some(json!({"text":"no file","isError":true})));
    assert_eq!(full[3].text, "done");
    assert!(parse_session_bytes_for_export("opencode", b"", &frames).is_err());
}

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
    let tool_part = opencode_storage_root(&meta)
        .unwrap()
        .join("part/msg_2000/prt_02.json");
    let mut tool: Value = serde_json::from_slice(&std::fs::read(&tool_part).unwrap()).unwrap();
    tool["state"]["output"] = Value::String("x".repeat(270_000));
    std::fs::write(&tool_part, tool.to_string()).unwrap();
    let summary = scan_summary_file("opencode", &meta, &HashSet::new()).unwrap();
    assert_eq!(summary.title, "hello opencode");
    assert_eq!(summary.preview, "done");
    assert_eq!(summary.first_ts, Some(1_700_000_000_000));
    assert_eq!(summary.last_ts, Some(1_700_000_001_000));
    assert_eq!(summary.message_count, 4);
    let full = parse_session_file("opencode", &meta, &HashSet::new()).unwrap();
    assert_eq!(
        full.messages[2]
            .result
            .as_ref()
            .unwrap()
            .as_str()
            .unwrap()
            .len(),
        270_000
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn opencode_scan_skips_oversized_tree_tool_output_while_export_stays_strict() {
    let (dir, meta) = opencode_fixture();
    let tool_part = opencode_storage_root(&meta)
        .unwrap()
        .join("part/msg_2000/prt_02.json");
    let mut tool: Value = serde_json::from_slice(&std::fs::read(&tool_part).unwrap()).unwrap();
    tool["state"]["output"] = Value::String("x".repeat(2_100_000));
    std::fs::write(&tool_part, tool.to_string()).unwrap();

    let summary = scan_summary_file("opencode", &meta, &HashSet::new()).unwrap();
    assert_eq!(summary.title, "hello opencode");
    assert_eq!(summary.preview, "done");
    assert_eq!(summary.message_count, 4);

    let full = parse_session_file("opencode", &meta, &HashSet::new()).unwrap();
    assert_eq!(full.messages[2].text, "read");
    assert_eq!(
        full.messages[2]
            .result
            .as_ref()
            .unwrap()
            .as_str()
            .unwrap()
            .len(),
        2_100_000
    );

    // Scan skips an oversized incomplete part, while export still rejects it.
    let broken = format!(
        "{{\"type\":\"tool\",\"state\":{{\"output\":\"{}",
        "x".repeat(2_100_000)
    );
    std::fs::write(&tool_part, broken).unwrap();
    let summary = scan_summary_file("opencode", &meta, &HashSet::new()).unwrap();
    assert_eq!(summary.message_count, 4);
    assert!(parse_session_file("opencode", &meta, &HashSet::new()).is_err());
    assert!(parse_session_file_for_export("opencode", &meta, &HashSet::new()).is_err());
    assert!(export_opencode_session(&meta, &HashSet::new()).is_err());
    std::fs::remove_dir_all(&dir).ok();
}

/// minimax transcript line: content parts spell text/thinking/toolCall,
/// usage rides the assistant message, toolResult resolves by toolCallId,
/// and the ACP image-injection marker is stripped from user turns.
fn opencode_db_fixture() -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("ccgui-extract-db-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("opencode.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TABLE session(id TEXT PRIMARY KEY);
         INSERT INTO session VALUES('ses_db');
         CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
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
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute("UPDATE part SET data=?1 WHERE id='prt_03'", [serde_json::json!({"type":"tool","callID":"c1","tool":"read","state":{"status":"completed","input":{"path":"src/main.rs"},"output":"x".repeat(270_000)}}).to_string()]).unwrap();
    drop(conn);
    let parsed = parse_session_file("opencode", &address, &HashSet::new()).unwrap();
    let roles: Vec<&str> = parsed.messages.iter().map(|m| m.role.as_str()).collect();
    assert_eq!(roles, ["user", "thinking", "tool", "assistant"]);
    assert_eq!(parsed.messages[0].text, "hello opencode");
    assert_eq!(parsed.messages[2].text, "read");
    assert_eq!(parsed.messages[2].path.as_deref(), Some("src/main.rs"));
    assert_eq!(
        parsed.messages[2].result,
        Some(serde_json::json!("x".repeat(270_000)))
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
    assert_eq!(
        parsed.messages[2]
            .result
            .as_ref()
            .unwrap()
            .as_str()
            .unwrap()
            .len(),
        270_000
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn opencode_db_rejects_json_identity_redirects_in_scan_and_export() {
    for (table, data) in [
        (
            "message",
            serde_json::json!({"id": "msg_other", "role": "user"}),
        ),
        (
            "message",
            serde_json::json!({"sessionID": "ses_other", "role": "user"}),
        ),
        (
            "part",
            serde_json::json!({"id": "prt_other", "type": "text", "text": "wrong"}),
        ),
        (
            "part",
            serde_json::json!({"sessionID": "ses_other", "type": "text", "text": "wrong"}),
        ),
        (
            "part",
            serde_json::json!({"messageID": "msg_other", "type": "text", "text": "wrong"}),
        ),
    ] {
        let (dir, db) = opencode_db_fixture();
        let address = crate::history::opencode_db_session_path(&db, "ses_db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        if table == "message" {
            conn.execute(
                "UPDATE message SET data=?1 WHERE id='msg_1000'",
                [data.to_string()],
            )
            .unwrap();
        } else {
            conn.execute(
                "UPDATE part SET data=?1 WHERE id='prt_01'",
                [data.to_string()],
            )
            .unwrap();
        }
        drop(conn);
        let export_error = parse_session_file_for_export("opencode", &address, &HashSet::new())
            .err()
            .expect("mismatched OpenCode JSON identity must fail export");
        assert!(export_error.contains("does not match"), "{export_error}");
        let scan_error = scan_summary_file("opencode", &address, &HashSet::new())
            .err()
            .expect("mismatched OpenCode JSON identity must fail scan");
        assert!(scan_error.contains("does not match"), "{scan_error}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn opencode_db_checks_part_session_column_even_without_json_ids() {
    let (dir, db) = opencode_db_fixture();
    let address = crate::history::opencode_db_session_path(&db, "ses_db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        "
        ALTER TABLE part ADD COLUMN session_id TEXT NOT NULL DEFAULT 'ses_db';
        UPDATE part SET session_id='ses_other' WHERE id='prt_01';
    ",
    )
    .unwrap();
    let frames = HashSet::new();
    for error in [
        parse_session_file_for_export("opencode", &address, &frames).err(),
        scan_summary_file("opencode", &address, &frames).err(),
        parse_session_file("opencode", &address, &frames).err(),
    ] {
        let error = error.expect("cross-session part must not enter history");
        assert!(error.contains("does not match"), "{error}");
    }
    conn.execute("UPDATE part SET session_id='ses_db'", [])
        .unwrap();
    assert!(parse_session_file_for_export("opencode", &address, &frames).is_ok());
    drop(conn);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn opencode_db_scan_skips_oversized_tool_output_while_export_stays_strict() {
    let (dir, db) = opencode_db_fixture();
    let address = crate::history::opencode_db_session_path(&db, "ses_db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    let data = serde_json::json!({"type": "tool", "callID": "c1", "tool": "read",
        "state": {"status": "completed", "input": {"path": "src/main.rs"},
        "output": "x".repeat(2_100_000)}})
    .to_string();
    conn.execute("UPDATE part SET data=?1 WHERE id='prt_03'", [&data])
        .unwrap();
    drop(conn);

    let summary = scan_summary_file("opencode", &address, &HashSet::new()).unwrap();
    assert_eq!(summary.title, "hello opencode");
    assert_eq!(summary.preview, "done");
    assert_eq!(summary.message_count, 4);

    let parsed = parse_session_file("opencode", &address, &HashSet::new()).unwrap();
    assert_eq!(parsed.messages[2].text, "read");
    assert_eq!(
        parsed.messages[2]
            .result
            .as_ref()
            .unwrap()
            .as_str()
            .unwrap()
            .len(),
        2_100_000
    );

    // Scan skips an oversized incomplete part, while export still rejects it.
    let conn = rusqlite::Connection::open(&db).unwrap();
    let broken = format!(
        "{{\"type\":\"tool\",\"state\":{{\"output\":\"{}",
        "x".repeat(2_100_000)
    );
    conn.execute("UPDATE part SET data=?1 WHERE id='prt_03'", [&broken])
        .unwrap();
    drop(conn);
    let summary = scan_summary_file("opencode", &address, &HashSet::new()).unwrap();
    assert_eq!(summary.message_count, 4);
    assert!(parse_session_file("opencode", &address, &HashSet::new())
        .err()
        .unwrap()
        .contains("part JSON"));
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

fn export_message(engine: &str, role: &str, content: Value) -> Value {
    use serde_json::json;
    match engine {
        "codex" => {
            json!({"type":"response_item","payload":{"type":"message","role":role,"content":content}})
        }
        "claude" => json!({"type":role,"message":{"content":content}}),
        "pi" | "omp" => json!({"type":"message","message":{"role":role,"content":content}}),
        _ => unreachable!(),
    }
}

#[test]
fn strict_export_rejects_bad_text_blocks_before_lossy_extraction() {
    use serde_json::json;
    let scratch = crate::plugins::test_support::Scratch::new();
    let path = scratch.path("messages.jsonl");
    let frames = HashSet::new();
    for (engine, label, role, kind) in [
        ("pi", "pi", "assistant", "text"),
        ("omp", "omp", "user", "text"),
        ("claude", "Claude", "assistant", "text"),
        ("codex", "Codex", "user", "input_text"),
        ("codex", "Codex", "assistant", "output_text"),
    ] {
        let valid = json!({"type":kind,"text":"private transcript body"});
        let first = export_message(engine, role, json!([valid]));
        for bad in [
            json!({"type":kind}),
            json!({"type":kind,"text":null}),
            json!({"type":kind,"text":123}),
            json!({"type":kind,"text":{"private":"body"}}),
        ] {
            let broken = export_message(engine, role, json!([valid, bad]));
            let data = format!("{first}\n\n{broken}\n");
            std::fs::write(&path, &data).unwrap();
            assert!(!parse_session_file(engine, &path, &frames)
                .unwrap()
                .messages
                .is_empty());
            let expected = |source: &str| {
                format!(
                "incomplete {label} transcript {source} line 3: {kind} block requires a string text payload"
            )
            };
            assert_eq!(
                parse_session_file_for_export(engine, &path, &frames)
                    .err()
                    .unwrap(),
                expected(&path.display().to_string())
            );
            assert_eq!(
                parse_session_bytes_for_export(engine, data.as_bytes(), &frames)
                    .err()
                    .unwrap(),
                expected("remote")
            );
        }
    }
}

#[test]
fn strict_export_rejects_damaged_message_containers_after_a_good_turn() {
    use serde_json::json;
    for engine in ["pi", "omp", "claude", "codex"] {
        let first = export_message(engine, "user", json!("hello"));
        for content in [
            json!(123),
            Value::Null,
            json!({}),
            json!([null]),
            json!([{"type":123,"text":"lost"}]),
            json!([{"text":123}]),
        ] {
            let bad = export_message(engine, "assistant", content);
            let transcript = format!("{first}\n{bad}");
            let error =
                parse_session_bytes_for_export(engine, transcript.as_bytes(), &HashSet::new())
                    .err()
                    .expect("damaged visible message must not be skipped");
            assert!(error.contains("line 2"), "{error}");
        }
    }
}

#[test]
fn strict_export_leaves_non_message_records_and_non_text_parts_to_the_extractor() {
    use serde_json::json;
    for engine in ["pi", "omp", "claude", "codex"] {
        let (kind, parts, other) = match engine {
            "codex" => (
                "input_text",
                json!([
                    {"type":"input_image","image_url":"data:image/png;base64,AA=="}
                ]),
                json!({"type":"response_item","payload":{"type":"reasoning",
                "content":[{"type":"output_text"}],"summary":[{"type":"summary_text","text":"thinking"}]}}),
            ),
            "claude" => (
                "text",
                json!([
                    {"type":"image","source":{"data":"AA==","media_type":"image/png"}},
                    {"type":"tool_result","content":[{"type":"text"}]}
                ]),
                json!({"type":"system","message":{"content":[{"type":"text"}]}}),
            ),
            _ => (
                "text",
                json!([
                    {"type":"image","data":"AA==","mimeType":"image/png"}
                ]),
                json!({"type":"message","message":{"role":"toolResult","content":[{"type":"image"}]}}),
            ),
        };
        let image = export_message(engine, "user", parts);
        let prompt = export_message(engine, "user", json!([{"type":kind,"text":"hello"}]));
        let data = format!("{other}\n{image}\n{prompt}");
        let parsed =
            parse_session_bytes_for_export(engine, data.as_bytes(), &HashSet::new()).unwrap();
        assert!(
            parsed.messages.iter().any(|m| m.text == "hello"),
            "{engine}"
        );
        assert!(
            parsed
                .messages
                .iter()
                .any(|m| m.image_count == Some(1) && m.images.is_empty()),
            "{engine}"
        );
    }
}

#[test]
fn opencode_tree_rejects_redirected_parts_and_mismatched_ownership() {
    let (dir, meta) = opencode_fixture();
    let root = opencode_storage_root(&meta).unwrap();
    let msg = root.join("message/ses_x/msg_1000.json");
    let good = std::fs::read(&msg).unwrap();
    let rejects = || {
        assert!(parse_session_file_for_export("opencode", &meta, &HashSet::new()).is_err());
        assert!(scan_summary_file("opencode", &meta, &HashSet::new()).is_err());
    };
    for id in ["../part/msg_2000", "msg_2000", r"..\part\msg_2000"] {
        std::fs::write(&msg, serde_json::json!({"id":id,"role":"user"}).to_string()).unwrap();
        rejects();
    }
    std::fs::write(&msg, good).unwrap();
    let part = root.join("part/msg_1000/prt_01.json");
    std::fs::write(
        &part,
        r#"{"type":"text","text":"other","sessionID":"ses_other"}"#,
    )
    .unwrap();
    rejects();
    let parts = part.parent().unwrap();
    let moved = dir.join("foreign");
    std::fs::rename(parts, &moved).unwrap();
    std::fs::write(
        moved.join("prt_01.json"),
        r#"{"type":"text","text":"other"}"#,
    )
    .unwrap();
    // NTFS junctions need a physical target when TEMP uses a drive alias.
    let link = dunce::canonicalize(parts.parent().unwrap())
        .unwrap()
        .join("msg_1000");
    let physical_target = dunce::canonicalize(&moved).unwrap();
    assert!(crate::plugins::test_support::create_dir_link(
        &link,
        &physical_target
    ));
    rejects();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn opencode_live_tail_refreshes_from_three_to_four_without_duplicates() {
    let (dir, db) = opencode_db_fixture();
    let address = crate::history::opencode_db_session_path(&db, "ses_db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(r#"
        DELETE FROM part WHERE id IN ('prt_02','prt_03');
        INSERT INTO message VALUES ('m3','ses_db',1700000003000,'{"role":"user"}');
        INSERT INTO part VALUES ('p3','m3',6,'{"type":"text","text":"next"}');
        INSERT INTO message VALUES ('m4','ses_db',1700000004000,'{"role":"assistant","time":{"created":1700000004000}}');
    "#).unwrap();
    let frames = HashSet::new();
    let check_history = |expected: &[&str], last_reply: &str| {
        let parsed = parse_session_file("opencode", &address, &frames).unwrap();
        assert_eq!(
            parsed
                .messages
                .iter()
                .map(|m| m.text.as_str())
                .collect::<Vec<_>>(),
            expected
        );
        let summary = scan_summary_file("opencode", &address, &frames).unwrap();
        assert_eq!(summary.message_count, expected.len() as i64);
        assert_eq!(summary.preview, last_reply);
    };
    check_history(&["hello opencode", "done", "next"], "done");
    assert_eq!(
        export_opencode_session(&address, &frames).unwrap_err(),
        "export_incomplete"
    );
    assert_eq!(
        parse_session_file_for_export("opencode", &address, &frames)
            .err()
            .unwrap(),
        format!(
            "Incomplete OpenCode read {}: missing or invalid message parts",
            address.display()
        )
    );
    conn.execute_batch(r#"INSERT INTO part VALUES ('p4','m4',7,'{"type":"text","text":"final"}')"#)
        .unwrap();
    check_history(&["hello opencode", "done", "next", "final"], "final");
    assert_eq!(
        export_opencode_session(&address, &frames).unwrap()[3].text,
        "final"
    );
    assert_eq!(
        parse_session_file_for_export("opencode", &address, &frames)
            .unwrap()
            .messages
            .len(),
        4
    );
    drop(conn);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn opencode_only_tolerates_a_partless_unfinished_assistant_at_the_end() {
    let (dir, meta) = opencode_fixture();
    let storage = opencode_storage_root(&meta).unwrap();
    let tail = storage.join("message/ses_x/msg_3000.json");
    let frames = HashSet::new();
    let reject = || {
        for error in [
            parse_session_file("opencode", &meta, &frames)
                .err()
                .unwrap(),
            scan_summary_file("opencode", &meta, &frames).err().unwrap(),
        ] {
            assert!(
                error.contains("missing or invalid message parts"),
                "{error}"
            );
        }
    };
    for record in [
        r#"{"id":"msg_3000","role":"user"}"#,
        r#"{"id":"msg_3000","role":"assistant","time":{"completed":1700000004000}}"#,
        r#"{"id":"msg_3000","role":"assistant","finish":"stop"}"#,
        r#"{"id":"msg_3000","role":"assistant","error":{"name":"aborted"}}"#,
        r#"{"id":"msg_3000","role":"assistant","time":{"created":1700000000500}}"#,
    ] {
        std::fs::write(&tail, record).unwrap();
        reject();
    }
    std::fs::write(&tail, r#"{"id":"msg_3000","role":"assistant"}"#).unwrap();
    assert_eq!(
        parse_session_file("opencode", &meta, &frames)
            .unwrap()
            .messages
            .len(),
        4
    );
    let parts = storage.join("part/msg_3000");
    std::fs::create_dir_all(&parts).unwrap();
    std::fs::write(parts.join("bad.json"), "{}").unwrap();
    reject();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn opencode_errors_and_incomplete_reads_are_not_empty_sessions() {
    let scratch = crate::plugins::test_support::Scratch::new();
    let missing = scratch.path("opencode.db");
    let address = crate::history::opencode_db_session_path(&missing, "empty");
    assert!(parse_session_file("opencode", &address, &HashSet::new()).is_err());
    std::fs::write(&missing, "not sqlite").unwrap();
    assert!(parse_session_file("opencode", &address, &HashSet::new()).is_err());
    let (dir, db) = opencode_db_fixture();
    let address = crate::history::opencode_db_session_path(&db, "ses_db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    for malformed in [r#"{"type":"text"}"#, r#"{"type":"text","text":123}"#] {
        conn.execute("UPDATE part SET data=?1 WHERE id='prt_05'", [malformed])
            .unwrap();
        assert!(parse_session_file("opencode", &address, &HashSet::new())
            .err()
            .unwrap()
            .contains("text part requires a string"));
    }
    conn.execute("UPDATE part SET data='{broken' WHERE id='prt_05'", [])
        .unwrap();
    assert!(parse_session_file("opencode", &address, &HashSet::new())
        .err()
        .unwrap()
        .contains("part JSON"));
    conn.execute("DELETE FROM part", []).unwrap();
    assert!(parse_session_file("opencode", &address, &HashSet::new())
        .err()
        .unwrap()
        .contains("missing or invalid message parts"));
    conn.execute("DELETE FROM message", []).unwrap();
    assert!(parse_session_file("opencode", &address, &HashSet::new())
        .unwrap()
        .messages
        .is_empty());
    let absent = crate::history::opencode_db_session_path(&db, "absent");
    assert!(parse_session_file("opencode", &absent, &HashSet::new()).is_err());
    conn.execute("DROP TABLE part", []).unwrap();
    assert!(parse_session_file("opencode", &address, &HashSet::new()).is_err());
    drop(conn);
    std::fs::remove_dir_all(dir).unwrap();
    let (dir, meta) = opencode_fixture();
    let storage = opencode_storage_root(&meta).unwrap();
    let part = opencode_list_json(
        &storage.join("part/msg_1000"),
        MAX_OPENCODE_PARTS_PER_MESSAGE,
    )
    .unwrap();
    assert!(!part.is_empty());
    std::fs::write(&part[0], "{broken").unwrap();
    assert!(parse_session_file("opencode", &meta, &HashSet::new()).is_err());
    assert!(opencode_list_json(&storage.join("message/ses_x"), 0).is_err());
    let huge = scratch.path("huge.json");
    std::fs::write(&huge, r#"{"text":"oversized"}"#).unwrap();
    assert!(read_json_file(&huge, Some(4)).is_err());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn opencode_sqlite_513_parts_browse_and_scan_succeed_while_export_fails_closed() {
    let (dir, db) = opencode_db_fixture();
    let address = crate::history::opencode_db_session_path(&db, "ses_513");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute("INSERT INTO session(id) VALUES ('ses_513')", [])
        .unwrap();
    conn.execute(
        "INSERT INTO message(id, session_id, time_created, data) VALUES ('msg_user', 'ses_513', 1, ?1)",
        [r#"{"id":"msg_user","role":"user","time":{"created":1}}"#],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO part(id, message_id, time_created, data) VALUES ('prt_u0', 'msg_user', 1, ?1)",
        [r#"{"type":"text","text":"ask"}"#],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO message(id, session_id, time_created, data) VALUES ('msg_big', 'ses_513', 2, ?1)",
        [r#"{"id":"msg_big","role":"assistant","time":{"created":2}}"#],
    )
    .unwrap();
    for i in 0..513 {
        let pid = format!("prt_{i:04}");
        let data = serde_json::json!({"type": "text", "text": format!("part-{i}")}).to_string();
        conn.execute(
            "INSERT INTO part(id, message_id, time_created, data) VALUES (?1, 'msg_big', ?2, ?3)",
            rusqlite::params![pid, i as i64 + 1, data],
        )
        .unwrap();
    }
    drop(conn);

    let summary = scan_summary_file("opencode", &address, &HashSet::new())
        .expect("sidebar summary must tolerate >512 parts");
    assert!(summary.message_count >= 2);
    let parsed = parse_session_file("opencode", &address, &HashSet::new())
        .expect("history browsing must return bounded history for >512 parts");
    assert!(parsed.messages.iter().any(|m| m.role == "assistant"));
    let export_err = parse_session_file_for_export("opencode", &address, &HashSet::new())
        .err()
        .expect("strict export must fail closed on >512 parts");
    assert!(export_err.contains("part budget exceeded"), "{export_err}");

    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn opencode_requires_a_confirmed_final_abort_for_a_partless_message() {
    let (dir, db) = opencode_db_fixture();
    let address = crate::history::opencode_db_session_path(&db, "ses_db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    let frames = HashSet::new();
    conn.execute_batch(
        r#"
        DELETE FROM part WHERE id IN ('prt_02','prt_03');
        INSERT INTO message VALUES ('m3','ses_db',1700000003000,'{"role":"user"}');
        INSERT INTO part VALUES ('p3','m3',6,'{"type":"text","text":"next"}');
        INSERT INTO message VALUES ('m4','ses_db',1700000004000,'{"role":"assistant"}');
    "#,
    )
    .unwrap();
    let set_tail = |record: Value| {
        conn.execute(
            "UPDATE message SET data=?1 WHERE id='m4'",
            [record.to_string()],
        )
        .unwrap();
    };
    let reject = || {
        assert!(parse_session_file("opencode", &address, &frames).is_err());
        assert!(scan_summary_file("opencode", &address, &frames).is_err());
        assert!(parse_session_file_for_export("opencode", &address, &frames).is_err());
        assert!(export_opencode_session(&address, &frames).is_err());
    };
    let cancelled = serde_json::json!({"role":"assistant",
        "time":{"created":1700000004000i64,"completed":1700000004001i64},
        "error":{"name":"MessageAbortedError","data":{"message":"Operation aborted"}}});
    for (key, value) in [
        (
            "error",
            serde_json::json!({"name":"APIError","data":{"message":"aborted"}}),
        ),
        ("time", serde_json::json!({"created":1700000004000i64})),
        ("sessionID", serde_json::json!("other")),
        ("finish", serde_json::json!("stop")),
    ] {
        let mut malformed = cancelled.clone();
        malformed[key] = value;
        set_tail(malformed);
        reject();
    }
    set_tail(cancelled);
    let browse = parse_session_file("opencode", &address, &frames).unwrap();
    let summary = scan_summary_file("opencode", &address, &frames).unwrap();
    assert_eq!(
        (summary.message_count, summary.preview.as_str()),
        (4, "done")
    );
    let quick = parse_session_file_for_export("opencode", &address, &frames).unwrap();
    let dialog = export_opencode_session(&address, &frames).unwrap();
    for rows in [browse.messages, quick.messages, dialog] {
        assert_eq!(
            rows.iter()
                .map(|row| (row.role.as_str(), row.text.as_str()))
                .collect::<Vec<_>>(),
            [
                ("user", "hello opencode"),
                ("assistant", "done"),
                ("user", "next"),
                ("error", "Operation aborted")
            ]
        );
    }
    conn.execute_batch(
        r#"
        INSERT INTO message VALUES ('m5','ses_db',1700000005000,'{"role":"user"}');
        INSERT INTO part VALUES ('p5','m5',7,'{"type":"text","text":"later"}');
    "#,
    )
    .unwrap();
    reject();
    drop(conn);
    std::fs::remove_dir_all(dir).unwrap();
}
