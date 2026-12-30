use super::*;

/// 维护者复核 #1631 给出的记录顺序：压缩发生在上一轮 `task_complete` 之后，
/// 新一轮没有新的 assistant 正文，CLI 把上一轮的「已完成」写进了
/// `compacted.payload.message`。轮次边界必须保住那条回答，压缩后的上下文
/// 占用也只能挂在灰线上，不能回头改写已经完成的回答。
#[test]
fn codex_compaction_keeps_the_previous_turns_answer_and_its_usage() {
    let input = codex_log(&[
        codex_event("task_started", "a"),
        codex_message("user", "举例"),
        codex_turn_message("assistant", "已完成", "a"),
        codex_turn_usage(30_000, 20_100),
        codex_event("task_complete", "a"),
        codex_event("task_started", "b"),
        codex_turn_usage(30_000, 20_100),
        // CLI 0.177.1 can report a new request even when it emitted no
        // summary message. A repeated snapshot alone masks the overwrite.
        json!({"type":"token_usage_record","payload":{"turn_id":"b","response_id":"r2"}}),
        codex_turn_usage(1_250, 17),
        json!({"type":"compacted","timestamp":"2026-12-15T10:20:00Z",
                "payload":{"message":"CLI prefix\n已完成","compaction_response_id":"r2",
                    "latest_token_usage_record":{"turn_id":"b","response_id":"r2"}}}),
        codex_turn_usage(5_000, 699),
        codex_event("task_complete", "b"),
    ]);
    let rows = collect_session(
        input.as_bytes(),
        &extractor_for("codex", ImageMode::Collect),
        &HashSet::new(),
    )
    .messages;

    assert_eq!(
        rows.iter()
            .map(|r| (r.role.as_str(), r.text.as_str()))
            .collect::<Vec<_>>(),
        [
            ("user", "举例"),
            ("assistant", "已完成"),
            (COMPACT_SUMMARY_ROLE, "CLI prefix\n已完成"),
        ]
    );
    // The finished answer keeps its own input/output breakdown...
    let answer = rows[1].usage.as_ref().expect("the answer keeps its usage");
    assert_eq!(answer["input_tokens"], 30_000);
    assert_eq!(answer["output_tokens"], 20_100);
    assert_eq!(answer["total_tokens"], 50_100);
    // ...and the post-compaction reading lands on the marker.
    assert_eq!(rows[2].usage.as_ref().unwrap()["total_tokens"], 5_699);
}

#[test]
fn codex_usage_never_reaches_back_across_a_turn_or_an_abort() {
    for boundary in [
        codex_event("task_started", "b"),
        codex_event("turn_aborted", "a"),
        codex_event("task_complete", "a"),
        codex_message("user", "继续"),
        json!({"type":"session_meta","payload":{}}),
    ] {
        let input = codex_log(&[
            codex_event("task_started", "a"),
            codex_message("assistant", "第一轮"),
            codex_turn_usage(100, 11),
            boundary.clone(),
            codex_turn_usage(900, 22),
            codex_event("task_started", "c"),
            codex_message("assistant", "第三轮"),
            codex_turn_usage(200, 33),
        ]);
        let rows = collect_session(
            input.as_bytes(),
            &extractor_for("codex", ImageMode::Collect),
            &HashSet::new(),
        )
        .messages;
        assert_eq!(
            rows[0].usage.as_ref().unwrap()["total_tokens"],
            111,
            "{boundary}"
        );
        assert_eq!(
            rows.last().unwrap().usage.as_ref().unwrap()["total_tokens"],
            233
        );
    }
}

#[test]
fn codex_pairs_only_a_command_from_the_same_confirmed_task() {
    for (between, paired) in [
        (vec![], true),
        (vec![codex_event("task_complete", "b")], false),
        (vec![codex_event("turn_aborted", "b")], false),
        (vec![codex_event("task_started", "c")], false),
        (vec![codex_event("task_started", "b")], false),
        (
            vec![json!({"type":"turn_context","payload":{"turn_id":"c"}})],
            false,
        ),
        (vec![codex_message("user", "继续")], false),
        (vec![codex_message("assistant", "·")], false),
        (vec![codex_message("assistant", "普通回答")], false),
    ] {
        let mut lines = compact_turn();
        lines.insert(1, codex_turn_message("user", "/compact", "b"));
        lines.splice(2..2, between.clone());
        let input = codex_log(&lines);
        let rows = collect_session(
            input.as_bytes(),
            &extractor_for("codex", ImageMode::Collect),
            &HashSet::new(),
        )
        .messages;
        assert_eq!(rows[0].role, "user");
        assert_eq!(rows[0].text, "/compact");
        let marker = rows.last().unwrap();
        assert_eq!(marker.role, COMPACT_SUMMARY_ROLE);
        let wire = serde_json::to_value(marker).unwrap();
        assert_eq!(
            wire["compactCommandSeq"].as_i64(),
            paired.then_some(1),
            "{between:?}"
        );
        assert_eq!(codex_scan(&input).message_count, rows.len() as i64);
    }
}

#[test]
fn codex_compaction_requires_consistent_ids_and_keeps_fork_ordinals() {
    for case in [
        "identified",
        "missing_latest",
        "missing_command_id",
        "wrong_marker_id",
        "wrong_response",
    ] {
        let mut lines = compact_turn();
        let mut command = codex_turn_message("user", "/compact", "b");
        let payload = &mut lines[4]["payload"];
        match case {
            "missing_latest" => payload["latest_token_usage_record"] = Value::Null,
            "missing_command_id" => command = codex_message("user", "/compact"),
            "wrong_marker_id" => payload["turn_id"] = json!("other"),
            "wrong_response" => {
                payload["latest_token_usage_record"]["response_id"] = json!("other")
            }
            _ => {}
        }
        lines.insert(1, command);
        let next = lines.len();
        lines.push(codex_message("user", "下一轮"));
        let input = codex_log(&lines);
        let frames = HashSet::new();
        let rows = collect_session(
            input.as_bytes(),
            &extractor_for("codex", ImageMode::Collect),
            &frames,
        )
        .messages;
        let marker = rows
            .iter()
            .find(|r| r.role == COMPACT_SUMMARY_ROLE)
            .unwrap();
        let paired = matches!(case, "identified" | "missing_latest");
        assert_eq!(marker.compact_command_seq, paired.then_some(1), "{case}");
        assert_eq!(
            user_row_lines("codex", input.as_bytes(), &frames),
            [1, next, usize::MAX]
        );
        if matches!(case, "wrong_marker_id" | "wrong_response") {
            assert_eq!(rows[1].role, "assistant", "{case}");
        }
    }
}

#[test]
fn codex_late_usage_does_not_change_a_new_reply_or_marker() {
    let mut late = codex_turn_usage(1_250, 17);
    late["payload"]["turn_id"] = json!("older");
    let mut lines = compact_turn();
    lines.insert(4, late.clone());
    lines.insert(6, codex_turn_usage(5_000, 699));
    lines.insert(7, late);
    let parsed = collect_session(
        codex_log(&lines).as_bytes(),
        &extractor_for("codex", ImageMode::Collect),
        &HashSet::new(),
    );
    assert_eq!(parsed.messages.len(), 1);
    assert_eq!(
        parsed.messages[0].usage.as_ref().unwrap()["total_tokens"],
        5_699
    );
}
