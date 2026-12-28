use super::*;

#[test]
fn codex_import_restores_process_rows_and_real_user_boundaries() {
    let input = codex_log(&[
        codex_event("task_started", "external-import-turn-1"),
        codex_message("user", "请构建"),
        codex_message("assistant", IMPORT_CALL),
        codex_event("agent_message", ""),
        codex_message("assistant", IMPORT_RESULT),
        codex_message("assistant", "构建中"),
        codex_event("task_complete", "external-import-turn-1"),
        codex_event("task_started", "external-import-turn-2"),
        codex_message("user", IMPORT_NOTICE),
        codex_message("assistant", IMPORT_CALL),
        codex_message(
            "assistant",
            "[external_agent_tool_result: error]\nexit 1\n[/external_agent_tool_result]",
        ),
        codex_message("assistant", "检查完毕"),
        codex_event("task_complete", "external-import-turn-2"),
        codex_event("task_started", "native"),
        codex_message("user", "继续"),
    ]);
    let frames = HashSet::new();
    let rows = collect_session(
        input.as_bytes(),
        &extractor_for("codex", ImageMode::Collect),
        &frames,
    )
    .messages;
    assert_eq!(
        rows.iter()
            .map(|m| (m.role.as_str(), m.text.as_str()))
            .collect::<Vec<_>>(),
        [
            ("user", "请构建"),
            ("tool", "Bash"),
            ("assistant", "构建中"),
            ("tool", "task_notification"),
            ("tool", "Bash"),
            ("assistant", "检查完毕"),
            ("user", "继续")
        ]
    );
    assert_eq!(rows[1].args.as_ref().unwrap()["description"], "测试");
    assert_eq!(rows[1].args.as_ref().unwrap()["command"], "echo $X\n# 二行");
    assert_eq!(rows[1].result.as_ref().unwrap(), "# 标题\n---\n  输出🙂\n");
    assert_eq!(rows[3].result.as_ref().unwrap()["summary"], "完成");
    assert_eq!(rows[3].result.as_ref().unwrap()["status"], "completed");
    assert_eq!(rows[4].result.as_ref().unwrap()["is_error"], true);
    assert_eq!(rows[4].result.as_ref().unwrap()["stderr"], "exit 1");
    assert_eq!(
        user_row_lines("codex", input.as_bytes(), &frames),
        [1, 14, usize::MAX]
    );
    let mut acc = ScanAcc::default();
    walk_lines(
        input.as_bytes(),
        &extractor_for("codex", ImageMode::SkipDataUrls),
        &frames,
        |_, row| acc.accept(row),
    )
    .unwrap();
    let summary = acc.finish();
    assert_eq!(summary.message_count, rows.len() as i64);
    assert_eq!(summary.title, "请构建");
    assert_eq!(summary.preview, "检查完毕");
}

#[test]
fn codex_import_keeps_literal_examples_incomplete_records_and_attachments() {
    let mut image = codex_message("user", IMPORT_NOTICE);
    image["payload"]["content"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({"type":"input_image","image_url":"data:image/png;base64,aGk="}));
    let input = codex_log(&[
        codex_event("task_started", "external-import-turn-1"),
        codex_message("assistant", &format!("例子\n{IMPORT_CALL}")),
        codex_message("assistant", "[external_agent_tool_result]\n未结束"),
        codex_message("user", &format!("{IMPORT_NOTICE}\n解释一下")),
        codex_message("user", "<task-notification>示例</task-notification>"),
        image,
        codex_event("turn_aborted", "external-import-turn-1"),
        codex_message("assistant", IMPORT_CALL),
        codex_event("task_started", "external-import-turn-2"),
        codex_event("task_started", "native"),
        codex_message("user", IMPORT_NOTICE),
        codex_message("assistant", IMPORT_RESULT),
    ]);
    let rows = collect_session(
        input.as_bytes(),
        &extractor_for("codex", ImageMode::Collect),
        &HashSet::new(),
    )
    .messages;
    assert_eq!(rows.len(), 8);
    assert_eq!(rows[0].text, format!("例子\n{IMPORT_CALL}"));
    assert_eq!(rows[1].text, "[external_agent_tool_result]\n未结束");
    assert_eq!(rows[2].text, format!("{IMPORT_NOTICE}\n解释一下"));
    assert_eq!(rows[3].role, "user");
    assert_eq!(rows[4].images, ["data:image/png;base64,aGk="]);
    assert_eq!(rows[5].text, IMPORT_CALL);
    assert_eq!(rows[6].text, IMPORT_NOTICE);
    assert_eq!(rows[7].text, IMPORT_RESULT);
}

#[test]
fn repeated_import_notifications_keep_the_last_followup_as_the_fork_boundary() {
    let input = codex_log(&[
        codex_event("task_started", "external-import-turn-1"),
        codex_message("user", "开始"),
        codex_message("user", IMPORT_NOTICE),
        codex_message("user", IMPORT_NOTICE),
        codex_message("user", "下一轮"),
    ]);
    assert_eq!(
        user_row_lines("codex", input.as_bytes(), &HashSet::new()),
        [1, 4, usize::MAX]
    );
    assert_eq!(
        crate::history::codex_fork_lines(input.as_bytes(), &HashSet::new()),
        [3, 4, usize::MAX]
    );
    let parsed = collect_session(
        input.as_bytes(),
        &extractor_for("codex", ImageMode::Collect),
        &HashSet::new(),
    );
    assert_eq!(
        parsed
            .messages
            .iter()
            .map(|m| m.role.as_str())
            .collect::<Vec<_>>(),
        ["user", "tool", "tool", "user"]
    );
    assert_eq!(parsed.messages[1].result, parsed.messages[2].result);
}
