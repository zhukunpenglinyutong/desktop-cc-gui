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
