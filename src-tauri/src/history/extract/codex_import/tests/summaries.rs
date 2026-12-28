use super::*;

#[test]
fn codex_title_uses_only_the_first_clean_prompt_across_parts_and_rows() {
    let mut context = codex_message(
            "user",
            "# AGENTS.md instructions for /tmp/ws\n\n<INSTRUCTIONS><INSTRUCTIONS>规则</INSTRUCTIONS></INSTRUCTIONS>",
        );
    context["payload"]["content"].as_array_mut().unwrap().push(json!({
            "type": "input_text", "text": "<environment_context><cwd>/tmp/ws</cwd></environment_context>"
        }));
    let mut lines = vec![context, codex_message("user", " \u{feff}\n")];
    let summary = codex_scan(&codex_log(&lines));
    assert_eq!(summary.title, "");
    assert_eq!(summary.message_count, 0);
    lines.push(codex_message("user", "修复标题🙂"));
    lines.push(codex_message("user", "下一条"));
    let input = codex_log(&lines);
    let summary = codex_scan(&input);
    assert_eq!(summary.title, "修复标题🙂");
    assert_eq!(summary.message_count, 2);
    assert_eq!(
        user_row_lines("codex", input.as_bytes(), &HashSet::new()),
        [2, 3, usize::MAX]
    );
}

#[test]
fn codex_title_never_falls_back_to_raw_attachment_or_context_text() {
    for text in [
        "<file name=\"README.md\">private</file>",
        "[Image #1, 800x600]",
        "<environment_context>\n  <cwd>/tmp/ws</cwd>",
    ] {
        let mut lines = vec![codex_message("user", text)];
        let summary = codex_scan(&codex_log(&lines));
        assert_eq!(summary.message_count, 1);
        assert_eq!(summary.title, "");
        lines.push(codex_message("user", "第一条问题"));
        assert_eq!(codex_scan(&codex_log(&lines)).title, "第一条问题");
    }
}
