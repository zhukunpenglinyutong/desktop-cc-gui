use super::*;

#[test]
fn codex_import_does_not_guess_when_multiple_calls_have_no_ids() {
    for count in 2..=5 {
        let mut lines = vec![codex_event("task_started", "external-import-turn-1")];
        lines.extend((0..count).map(|_| codex_message("assistant", IMPORT_CALL)));
        lines.extend((0..count).map(|_| codex_message("assistant", IMPORT_RESULT)));
        let rows = collect_session(
            codex_log(&lines).as_bytes(),
            &extractor_for("codex", ImageMode::Collect),
            &HashSet::new(),
        )
        .messages;
        assert_eq!(rows.len(), 2 * count);
        assert!(rows[..count].iter().all(|m| m.result.is_none()));
        assert!(rows[count..]
            .iter()
            .all(|m| m.role == "tool" && m.result.is_some()));
    }
}

#[test]
fn codex_import_never_pairs_a_late_or_duplicate_result_to_an_unrelated_call() {
    let input = codex_log(&[
        codex_event("task_started", "external-import-turn-1"),
        codex_message("assistant", IMPORT_CALL),
        codex_event("turn_aborted", "external-import-turn-1"),
        codex_event("task_started", "external-import-turn-2"),
        codex_message("assistant", IMPORT_RESULT),
        codex_message(
            "assistant",
            "[external_agent_tool_call: Read]\nfile_path: a.txt\n[/external_agent_tool_call]",
        ),
        codex_message("assistant", IMPORT_RESULT),
        codex_message("assistant", IMPORT_RESULT),
    ]);
    let rows = collect_session(
        input.as_bytes(),
        &extractor_for("codex", ImageMode::Collect),
        &HashSet::new(),
    )
    .messages;
    assert_eq!(rows.len(), 4);
    assert!(rows.iter().all(|m| m.role == "tool"));
    assert!(rows[0].result.is_none());
    assert_eq!(rows[2].text, "Read");
    assert!(rows[1..].iter().all(|m| m.result.is_some()));
}

fn timed_turn_message(role: &str, text: &str, turn: &str, timestamp: &str) -> Value {
    let mut message = codex_turn_message(role, text, turn);
    message["timestamp"] = json!(timestamp);
    message
}

fn native_patch_call() -> Value {
    json!({"type":"response_item","timestamp":"2026-12-01T12:01:00Z","payload":{
        "type":"function_call","name":"exec_command","call_id":"patch",
        "arguments":"{\"cmd\":\"apply_patch\"}"
    }})
}

fn patch_rollout(between: &[Value], receipt_turn: &str) -> String {
    let mut records = vec![
        codex_event("task_started", "a"),
        timed_turn_message("user", "更新文件", "a", "2026-12-01T12:00:00Z"),
        native_patch_call(),
    ];
    records.extend_from_slice(between);
    records.extend([
        json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":receipt_turn,
            "item":{"type":"FileChange","id":"patch","status":"completed",
                "changes":{"/work/marker.txt":{"type":"add","content":"marker\n"}}}}}),
        json!({"type":"response_item","payload":{"type":"function_call_output",
            "call_id":"patch","output":"updated marker.txt"}}),
        timed_turn_message("assistant", "已完成", receipt_turn, "2026-12-01T12:06:00Z"),
        codex_event("task_complete", receipt_turn),
    ]);
    codex_log(&records)
}

#[test]
fn codex_steering_history_keeps_patch_receipts_and_original_start_time() {
    let update = timed_turn_message("user", "也请检查格式", "a", "2026-12-01T12:05:00Z");
    let second = timed_turn_message("user", "检查文件", "a", "2026-12-01T12:05:30Z");
    for between in [vec![], vec![update.clone()], vec![update, second]] {
        let input = patch_rollout(&between, "a");
        let rows = collect_session(
            input.as_bytes(),
            &extractor_for("codex", ImageMode::Collect),
            &HashSet::new(),
        )
        .messages;
        assert_eq!(rows.len(), 3 + between.len());
        assert_eq!(rows[0].text, "更新文件");
        if !between.is_empty() {
            assert_eq!(rows[2].role, "user");
            assert_eq!(rows[2].text, "也请检查格式");
        }
        let tool = &rows[1];
        let reply = rows.last().unwrap();
        assert_eq!(tool.tool_call_id.as_deref(), Some("patch"));
        assert_eq!(reply.text, "已完成");
        assert_eq!(
            (tool.text.as_str(), tool.result.is_some(), reply.duration_ms),
            ("apply_patch", true, Some(360_000)),
            "intervening records: {between:?}"
        );
        let result = tool.result.as_ref().unwrap();
        assert_eq!(result["output"], "updated marker.txt");
        assert_eq!(
            result["details"]["perFileResults"][0]["path"],
            "/work/marker.txt"
        );
    }
}

#[test]
fn codex_steering_history_does_not_match_receipts_across_distinct_turn_ids() {
    let next = timed_turn_message("user", "另一个请求", "b", "2026-12-01T12:05:00Z");
    let mut missing = codex_message("user", "另一个请求");
    missing["timestamp"] = json!("2026-12-01T12:05:00Z");
    let mut conflict = timed_turn_message("user", "另一个请求", "a", "2026-12-01T12:05:00Z");
    conflict["payload"]["turn_id"] = json!("b");
    for between in [
        vec![missing],
        vec![conflict],
        vec![next.clone()],
        vec![
            codex_event("task_complete", "a"),
            codex_event("task_started", "b"),
            next,
        ],
    ] {
        let input = patch_rollout(&between, "b");
        let rows = collect_session(
            input.as_bytes(),
            &extractor_for("codex", ImageMode::Collect),
            &HashSet::new(),
        )
        .messages;
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[1].text, "exec_command");
        assert!(rows[1].result.is_none(), "intervening records: {between:?}");
        assert_eq!(rows[2].text, "另一个请求");
        assert_eq!(rows[3].duration_ms, Some(60_000));
    }
}
