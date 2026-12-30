use super::*;
use crate::history::extract::opencode::opencode_message_rows;

#[test]
fn opencode_tree_and_sqlite_stop_at_pdf_only_questions_or_changed_parents() {
    use serde_json::json;
    for sqlite in [false, true] {
        for (pdf, parent) in [(true, Some("q2")), (true, None), (false, Some("q2"))] {
            let scratch = crate::history::fixtures::Scratch::new();
            let storage = scratch.0.join("storage");
            let db = scratch.0.join("opencode.db");
            let meta = storage.join("session/project/ses.json");
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
                 CREATE TABLE part(id TEXT PRIMARY KEY, message_id TEXT, time_created INTEGER, data TEXT);"
            ).unwrap();
            let write = |path: PathBuf, data: Value| {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, data.to_string()).unwrap();
            };
            let save = |id: &str, order: i64, mut message: Value, parts: &[Value]| {
                message["time"] = json!({"created": order});
                if sqlite {
                    conn.execute(
                        "INSERT INTO message VALUES(?1,'ses',?2,?3)",
                        rusqlite::params![id, order, message.to_string()],
                    )
                    .unwrap();
                } else {
                    message["id"] = json!(id);
                    write(storage.join(format!("message/ses/{id}.json")), message);
                }
                for (i, part) in parts.iter().enumerate() {
                    let key = format!("{id}_{i}");
                    if sqlite {
                        conn.execute(
                            "INSERT INTO part VALUES(?1,?2,?3,?4)",
                            rusqlite::params![key, id, i, part.to_string()],
                        )
                        .unwrap();
                    } else {
                        write(storage.join(format!("part/{id}/{key}.json")), part.clone());
                    }
                }
            };
            save(
                "q1",
                1,
                json!({"role":"user"}),
                &[json!({"type":"text","text":"one"})],
            );
            save(
                "A",
                2,
                json!({"role":"assistant","parentID":"q1"}),
                &[
                    json!({"type":"text","text":"first"}),
                    json!({"type":"step-finish","tokens":{"input":10,"output":10,"cache":{"read":90}}}),
                ],
            );
            if pdf {
                save(
                    "q2",
                    3,
                    json!({"role":"user"}),
                    &[json!({"type":"file","mime":"application/pdf","url":"file:///document.pdf"})],
                );
            }
            save(
                "B",
                4,
                json!({"role":"assistant","parentID":parent}),
                &[
                    json!({"type":"tool","tool":"read","callID":"tool-b","state":{"output":"ok"}}),
                    json!({"type":"step-finish","tokens":{"input":90,"output":20,"cache":{"read":10}}}),
                ],
            );
            let path = if sqlite {
                crate::history::opencode_db_session_path(&db, "ses")
            } else {
                write(meta.clone(), json!({"id":"ses"}));
                meta
            };
            let rows = parse_session_file("opencode", &path, &HashSet::new())
                .unwrap()
                .messages;
            assert_eq!(rows.len(), 3);
            assert_eq!(rows[2].role, "tool");
            assert_eq!(rows[2].result, Some(json!("ok")));
            assert!(rows[2].usage.is_none());
            let usage = rows[1].usage.as_ref().unwrap();
            assert_eq!(usage["output_tokens"], 10, "{sqlite} {pdf} {parent:?}");
            assert_eq!(usage["input_tokens"], 10);
            assert_eq!(usage["cache_read_input_tokens"], 90);
            assert_eq!(usage["total_tokens"], 110);
            assert_eq!(usage["context_usage"]["total_tokens"], 110);
        }
    }
}

#[test]
fn opencode_duration_preserves_rows_with_extreme_or_reversed_clock_values() {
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
fn opencode_sqlite_preserves_integer_floats_and_context_window() {
    let (dir, db) = opencode_db_fixture();
    let address = crate::history::opencode_db_session_path(&db, "ses_db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    let first = serde_json::json!({"type":"step-finish","tokens":{
        "input":10.0,"output":10.0,"cache":{"read":90.0},"model_context_window":1000
    }});
    conn.execute("INSERT INTO part VALUES('prt_035','msg_2000',3,?1)", [first.to_string()]).unwrap();
    drop(conn);
    let parsed = parse_session_file("opencode", &address, &HashSet::new()).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    let usage = parsed.messages.last().unwrap().usage.as_ref().unwrap();
    assert_eq!(usage["total_tokens"], 128);
    assert_eq!(usage["context_usage"]["total_tokens"], 18);
    assert_eq!(usage["model_context_window"], 1000);
    assert_eq!(usage["cache_read_input_tokens"], 91);
}

#[test]
fn opencode_bad_timestamps_cannot_panic_or_create_a_negative_duration() {
    use serde_json::json;
    for (created, completed) in [(10, 5), (i64::MIN, i64::MAX), (i64::MAX, -2)] {
        let rows = opencode_message_rows(
            &json!({"role":"assistant","time":{"created":created,"completed":completed}}),
            &[json!({"type":"text","text":"answer"})],
            ImageMode::Collect,
        );
        assert_eq!(fold_rows(rows).messages[0].duration_ms, None);
    }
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
fn combine_turn_usage_keeps_window_and_latest_occupancy_while_adding_counters() {
    let usage = combine_turn_usage(
        Some(serde_json::json!({"input_tokens": 110, "model_context_window": 128000, "context_usage": {"occupancy": 110}})),
        Some(serde_json::json!({"input_tokens": 120, "model_context_window": 128000, "context_usage": {"occupancy": 120}})),
    )
    .unwrap();
    assert_eq!(usage["model_context_window"], 128000);
    assert_eq!(usage["context_usage"]["occupancy"], 120);
    assert_eq!(usage["input_tokens"], 230);
}

#[test]
fn pending_usage_precedes_usage_attached_to_the_reply() {
    let rows = [("__usage__", 110), ("assistant", 120)]
        .into_iter()
        .map(|(role, total)| LineRow {
            usage: Some(serde_json::json!({"total_tokens": total})),
            ..LineRow::new(role, "answer".into(), None)
        })
        .collect();
    let parsed = fold_rows(rows);
    let usage = parsed.messages[0].usage.as_ref().unwrap();
    assert_eq!(usage["total_tokens"], 230);
    assert_eq!(usage["context_usage"]["total_tokens"], 120);
}

fn codex_reading(scope: usize, key: CodexUsageKey, output: i64, cached: i64) -> LineRow {
    LineRow {
        request_scope: scope,
        codex_usage_key: Some(key),
        usage: Some(serde_json::json!({
            "input_tokens": 100, "cached_input_tokens": cached,
            "output_tokens": output, "total_tokens": 100 + output
        })),
        ..LineRow::new("__usage__", String::new(), None)
    }
}

#[test]
fn codex_replaces_each_response_in_place_and_isolates_scopes() {
    use CodexUsageKey::Response;
    let mut a = codex_reading(1, Response("a".into()), 9, 88);
    a.usage.as_mut().unwrap()["model_context_window"] = Value::from(64_000);
    let mut b = codex_reading(1, Response("b".into()), 20, 10);
    b.role = "assistant".into();
    b.text = "done".into();
    b.usage.as_mut().unwrap()["model_context_window"] = Value::from(128_000);
    let messages = fold_rows(vec![
        a,
        b,
        codex_reading(1, Response("b".into()), 20, 10),
        codex_reading(1, Response("a".into()), 10, 90),
        codex_reading(2, Response("a".into()), 5, 0),
        LineRow {
            request_scope: 2,
            ..LineRow::new("assistant", "next".into(), None)
        },
    ]).messages;
    let first = messages[0].usage.as_ref().unwrap();
    assert_eq!(first["input_tokens"], 200);
    assert_eq!(first["cached_input_tokens"], 100);
    assert_eq!(first["output_tokens"], 30);
    assert_eq!(first["context_usage"]["total_tokens"], 120);
    assert_eq!(first["model_context_window"], 128_000);
    let next = messages[1].usage.as_ref().unwrap();
    assert_eq!(next["total_tokens"], 105);
    assert_eq!(next["cached_input_tokens"], 0);
    assert!(next.get("model_context_window").is_none());
}

#[test]
fn codex_legacy_snapshots_replace_and_ambiguous_usage_cannot_claim_cache() {
    use CodexUsageKey::{Ambiguous, Snapshot};
    for (key, expected) in [(Snapshot, Some(10)), (Ambiguous, None)] {
        let mut first = codex_reading(0, Snapshot, 10, 90);
        first.usage.as_mut().unwrap()["model_context_window"] = Value::from(64_000);
        let messages = fold_rows(vec![
            first,
            LineRow::new("assistant", "done".into(), None),
            codex_reading(0, key, 20, 10),
        ]).messages;
        let usage = messages[0].usage.as_ref().unwrap();
        assert_eq!(usage["total_tokens"], 120);
        assert_eq!(usage["model_context_window"], 64_000);
        assert_eq!(usage.get("cached_input_tokens").and_then(Value::as_i64), expected);
    }
}

#[test]
fn codex_session_totals_are_never_a_response() {
    let rows = extract_codex_line(
        &serde_json::json!({"type":"event_msg","payload":{"type":"token_count","info":{
            "total_token_usage":{"input_tokens":9000,"output_tokens":8000}
        }}}),
        ImageMode::Collect,
    );
    assert!(rows.is_empty());
}

fn opencode_test_rows(role: &str, parts: &[Value]) -> LineRows {
    opencode_message_rows(
        &serde_json::json!({"role": role}),
        parts,
        ImageMode::Collect,
    )
}

fn opencode_tool_turn(first: Value, split_messages: bool) -> Value {
    use serde_json::json;
    let mut rows = opencode_test_rows("user", &[json!({"type":"text","text":"question"})]);
    let mut parts = vec![
        json!({"type":"reasoning","text":"check"}),
        json!({"type":"tool","tool":"read"}),
        first,
    ];
    if split_messages {
        rows.extend(opencode_test_rows("assistant", &parts));
        parts.clear();
    }
    parts.extend([
        json!({"type":"text","text":"answer"}),
        json!({"type":"step-finish","tokens":{"input":90,"cache":{"read":10},"output":20}}),
    ]);
    rows.extend(opencode_test_rows("assistant", &parts));
    let mut messages = fold_rows(rows).messages;
    let answer = messages.pop().unwrap();
    assert_eq!(answer.role, "assistant");
    assert_eq!(answer.text, "answer");
    assert_eq!(messages.len(), 3);
    assert!(messages.iter().all(|row| row.usage.is_none()));
    answer.usage.unwrap()
}

#[test]
fn opencode_tool_step_usage_is_included_in_final_reply_cache_rate() {
    use serde_json::json;
    for split in [true, false] {
        let usage = opencode_tool_turn(
            json!({"type":"step-finish","tokens":{"input":10,"cache":{"read":90},"output":10}}),
            split,
        );
        assert_eq!(usage["input_tokens"], 100);
        assert_eq!(usage["cache_read_input_tokens"], 100);
        assert_eq!(usage["output_tokens"], 30);
        assert_eq!(usage["total_tokens"], 230);
        assert_eq!(usage["context_usage"]["total_tokens"], 120);
        let read = usage["cache_read_input_tokens"].as_u64().unwrap();
        let prompt = usage["input_tokens"].as_u64().unwrap()
            + read
            + usage["cache_creation_input_tokens"].as_u64().unwrap_or(0);
        assert_eq!(100 * read / prompt, 50);
    }
}

#[test]
fn opencode_incomplete_steps_suppress_only_the_aggregate_cache_reading() {
    use serde_json::json;
    for first in [
        json!({"type":"step-finish","tokens":{"cache":{"read":90},"output":10}}),
        json!({"type":"step-finish","tokens":{"input":10,"output":10}}),
        json!({"type":"step-finish"}),
    ] {
        for split in [true, false] {
            let usage = opencode_tool_turn(first.clone(), split);
            assert!(usage.get("cache_read_input_tokens").is_none(), "{first}");
            let known_prompt = match first.pointer("/tokens/cache/read") {
                Some(_) => 190,
                None if first.get("tokens").is_some() => 110,
                None => 100,
            };
            assert_eq!(usage["input_tokens"], known_prompt);
            assert_eq!(usage["context_usage"]["total_tokens"], 120);
            assert_eq!(usage["context_usage"]["cache_read_input_tokens"], 10);
            assert_eq!(usage["output_tokens"], if first.get("tokens").is_some() { 30 } else { 20 });
        }
    }
}

#[test]
fn opencode_usage_follows_the_last_visible_reply_and_stops_at_a_new_user() {
    use serde_json::json;
    let mut rows = opencode_test_rows("assistant", &[json!({"type":"text","text":"starting"})]);
    rows.extend(opencode_test_rows("assistant", &[
        json!({"type":"tool","tool":"read"}),
        json!({"type":"step-finish","tokens":{"input":10,"cache":{"read":0},"output":10}}),
    ]));
    rows.extend(opencode_test_rows("assistant", &[json!({"type":"text","text":"done"})]));
    rows.extend(opencode_test_rows("user", &[json!({"type":"text","text":"next"})]));
    rows.extend(opencode_test_rows("assistant", &[json!({"type":"step-finish"})]));
    rows.extend(opencode_test_rows("user", &[json!({"type":"text","text":"retry"})]));
    rows.extend(opencode_test_rows("assistant", &[
        json!({"type":"text","text":"retry done"}),
        json!({"type":"step-finish","tokens":{"input":4,"cache":{"read":1},"output":2}}),
    ]));
    let messages = fold_rows(rows).messages;
    assert_eq!(messages.len(), 6);
    assert!(messages[0].usage.is_none());
    assert!(messages[1].usage.is_none());
    assert_eq!(messages[2].usage.as_ref().unwrap()["cache_read_input_tokens"], 0);
    assert_eq!(messages[5].usage.as_ref().unwrap()["cache_read_input_tokens"], 1);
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
