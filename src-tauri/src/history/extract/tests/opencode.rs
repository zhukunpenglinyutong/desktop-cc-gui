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
            &HashSet::new(),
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

/// OpenCode ≥1.18 SQLite fixture: `message.data` / `part.data` carry the
/// same JSON shapes the tree files held; ids and order live in columns.
/// Also covers the flat `modelID` the db rows use versus the tree's nested
/// `model.modelID`.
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
