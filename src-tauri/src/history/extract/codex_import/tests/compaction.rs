use super::*;

#[test]
fn codex_compaction_is_one_marker_and_never_the_previous_answer_or_preview() {
    let mut lines = vec![
        codex_event("task_started", "a"),
        codex_message("user", "问题"),
        codex_message("assistant", "真正的回复"),
        codex_event("task_complete", "a"),
    ];
    lines.extend(compact_turn());
    let next_line = lines.len();
    lines.push(codex_message("user", "继续"));
    let input = codex_log(&lines);
    let frames = HashSet::new();
    let rows = collect_session(
        input.as_bytes(),
        &extractor_for("codex", ImageMode::Collect),
        &frames,
    )
    .messages;
    assert_eq!(
        rows.iter()
            .map(|r| (r.role.as_str(), r.text.as_str()))
            .collect::<Vec<_>>(),
        [
            ("user", "问题"),
            ("assistant", "真正的回复"),
            (COMPACT_SUMMARY_ROLE, "摘要🙂"),
            ("user", "继续"),
        ]
    );
    assert_eq!(rows[2].ts.as_deref(), Some("2026-12-15T10:20:00Z"));
    assert_eq!(rows[2].usage.as_ref().unwrap()["total_tokens"], 4200);
    assert!(rows[1].usage.is_none());
    assert_eq!(
        user_row_lines("codex", input.as_bytes(), &frames),
        [1, next_line, usize::MAX]
    );
    let mut acc = ScanAcc::default();
    walk_lines(
        input.as_bytes(),
        &extractor_for("codex", ImageMode::SkipDataUrls),
        &frames,
        |_, row| acc.accept(row),
    )
    .unwrap();
    let scan = acc.finish();
    assert_eq!(scan.preview, "真正的回复");
    assert_eq!(scan.message_count, 4);
}

#[test]
fn codex_compaction_preserves_a_real_answer_even_with_identical_text() {
    for case in [
        "visible",
        "wrong_response",
        "wrong_turn",
        "conflict",
        "new_task",
        "no_summary",
        "missing_usage",
        "reordered",
    ] {
        let mut lines = compact_turn();
        match case {
                "visible" => lines.insert(1, json!({"type":"event_msg","payload":{
                    "type":"item_completed","turn_id":"b","item":{"type":"AgentMessage","id":"m2"}}})),
                "wrong_response" => lines[2]["payload"]["response_id"] = json!("other"),
                "wrong_turn" => lines[2]["payload"]["turn_id"] = json!("other"),
                "conflict" => lines[4]["payload"]["latest_token_usage_record"]["response_id"] = json!("other"),
                "new_task" => lines.insert(4, codex_event("task_started", "c")),
                "no_summary" => lines[4]["payload"]["message"] = json!(""),
                "missing_usage" => { lines.remove(2); },
                "reordered" => lines.swap(2, 4),
                _ => unreachable!(),
            }
        let rows = collect_session(
            codex_log(&lines).as_bytes(),
            &extractor_for("codex", ImageMode::Collect),
            &HashSet::new(),
        )
        .messages;
        assert_eq!(rows.len(), 2, "{case}");
        assert_eq!(rows[0].role, "assistant", "{case}");
        assert_eq!(rows[0].text, "摘要🙂");
        assert_eq!(rows[1].role, COMPACT_SUMMARY_ROLE);
        assert_eq!(
            rows[1].text,
            if case == "no_summary" {
                ""
            } else {
                "CLI prefix\n摘要🙂"
            }
        );
    }
}

#[test]
fn codex_compaction_without_a_summary_response_still_has_a_marker() {
    for text in ["", "summary without an assistant row"] {
        let input = codex_log(&[
            codex_message("assistant", "answer"),
            json!({"type":"compacted","payload":{"message":text}}),
            codex_message("assistant", "continued"),
        ]);
        let rows = collect_session(
            input.as_bytes(),
            &extractor_for("codex", ImageMode::Collect),
            &HashSet::new(),
        )
        .messages;
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].text, "answer");
        assert_eq!(rows[1].role, COMPACT_SUMMARY_ROLE);
        assert_eq!(rows[1].text, text);
        assert_eq!(rows[2].text, "continued");
    }
}

/// 摘要正文里可以**引用**本轮那条普通回答，但被引用的那段不是摘要本身。
/// CLI 记的 response id 配对上了也不行：只有正文逐字落在
/// `compacted.payload.message` 尾部才是本次压缩的摘要，否则回答原样留下。
#[test]
fn codex_compaction_keeps_an_answer_the_summary_only_quotes() {
    let input = codex_log(&[
        codex_event("task_started", "a"),
        codex_message("user", "举例"),
        codex_turn_message("assistant", "已完成", "a"),
        json!({"type":"token_usage_record","payload":{"turn_id":"a","response_id":"r1"}}),
        codex_turn_usage(10, 5),
        json!({"type":"compacted","payload":{
                "compaction_response_id":"r1",
                "message":"已完成之后我们继续讨论了别的事情",
                "latest_token_usage_record":{"turn_id":"a","response_id":"r1"}}}),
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
            (COMPACT_SUMMARY_ROLE, "已完成之后我们继续讨论了别的事情"),
        ]
    );
}

/// 侧栏扫描与历史解析共用同一份相邻性判断：老的 `/compact` 命令行（#1623
/// 之前把它当普通消息发出去）、它对这次命令的回复、随后单独那次压缩，
/// 历史 3 条，扫描也必须 3 条，预览留在最后一条真实回答上。会话以压缩结束
/// 时同理，预览不能被清空。
#[test]
fn codex_scan_matches_history_around_a_compaction_command() {
    let input = codex_log(&[
        codex_event("task_started", "a"),
        codex_message("user", "/compact"),
        codex_message("assistant", "先压缩，再继续。"),
        codex_event("task_complete", "a"),
        codex_event("task_started", "b"),
        json!({"type":"compacted","payload":{"message":"CLI prefix\nsummary"}}),
        codex_event("task_complete", "b"),
    ]);
    let rows = collect_session(
        input.as_bytes(),
        &extractor_for("codex", ImageMode::Collect),
        &HashSet::new(),
    )
    .messages;
    // The `/compact` row stays: a fork cut counts it.
    assert_eq!(
        rows.iter()
            .map(|r| (r.role.as_str(), r.text.as_str()))
            .collect::<Vec<_>>(),
        [
            ("user", "/compact"),
            ("assistant", "先压缩，再继续。"),
            (COMPACT_SUMMARY_ROLE, "CLI prefix\nsummary"),
        ]
    );
    let scan = codex_scan(&input);
    assert_eq!(scan.message_count, rows.len() as i64);
    assert_eq!(scan.preview, "先压缩，再继续。");

    // A plain conversation that ends on the compaction keeps the last real
    // answer as its preview instead of clearing it.
    let plain = codex_log(&[
        codex_event("task_started", "a"),
        codex_message("user", "问题"),
        codex_message("assistant", "真正的回复"),
        codex_event("task_complete", "a"),
        codex_event("task_started", "b"),
        json!({"type":"compacted","payload":{"message":"CLI prefix\n摘要"}}),
    ]);
    let plain_rows = collect_session(
        plain.as_bytes(),
        &extractor_for("codex", ImageMode::Collect),
        &HashSet::new(),
    )
    .messages;
    let scan = codex_scan(&plain);
    assert_eq!(scan.message_count, plain_rows.len() as i64);
    assert_eq!(scan.preview, "真正的回复");
}

/// 空会话压缩时没有 assistant 可以挂载最新用量，灰线自己就是那次快照的
/// 落点；正文为空也一样——标记本身就是信息。
#[test]
fn codex_compaction_of_an_empty_session_hangs_usage_on_the_marker() {
    for summary in ["", "摘要"] {
        let input = codex_log(&[
            codex_event("task_started", "a"),
            json!({"type":"compacted","payload":{"message":summary}}),
            codex_turn_usage(5_000, 699),
            codex_event("task_complete", "a"),
        ]);
        let rows = collect_session(
            input.as_bytes(),
            &extractor_for("codex", ImageMode::Collect),
            &HashSet::new(),
        )
        .messages;
        assert_eq!(rows.len(), 1, "{summary:?}");
        assert_eq!(rows[0].role, COMPACT_SUMMARY_ROLE);
        assert_eq!(rows[0].text, summary);
        assert_eq!(rows[0].usage.as_ref().unwrap()["total_tokens"], 5_699);
    }
}

#[test]
fn codex_compaction_preserves_unconfirmed_output_on_abort_failure_or_eof() {
    for end in [None, Some("turn_aborted"), Some("task_complete")] {
        let mut lines = compact_turn();
        lines.truncate(4);
        if let Some(kind) = end {
            let mut terminal = codex_event(kind, "b");
            terminal["payload"]["error"] = json!({"message":"failed"});
            lines.push(terminal);
        }
        let rows = collect_session(
            codex_log(&lines).as_bytes(),
            &extractor_for("codex", ImageMode::Collect),
            &HashSet::new(),
        )
        .messages;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].role, "assistant");
        assert_eq!(rows[0].text, "摘要🙂");
        assert_eq!(rows[0].usage.as_ref().unwrap()["total_tokens"], 4200);
    }
}
