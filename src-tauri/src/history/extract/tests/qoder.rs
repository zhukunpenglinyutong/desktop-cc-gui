use super::*;

#[test]
fn qoder_line_skips_sidechains_and_reads_user_prompt() {
    let sidechain = serde_json::json!({
        "type": "user", "uuid": "hidden", "isSidechain": true,
        "humanInput": {"text": "hidden prompt"},
        "message": {"content": "hidden prompt"}
    });
    assert!(extract_qoder_line(&sidechain, ImageMode::Collect).is_empty());
    let sidechain_str = serde_json::json!({
        "type": "assistant", "isSidechain": "true",
        "message": {"content": "hidden answer"}
    });
    assert!(extract_qoder_line(&sidechain_str, ImageMode::Collect).is_empty());

    let user = serde_json::json!({
        "type": "user", "uuid": "user-1", "timestamp": "2026-08-22T00:00:00Z",
        "humanInput": {"text": "first prompt"},
        "message": {"content": "first prompt"}
    });
    let rows = extract_qoder_line(&user, ImageMode::Collect);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].role, "user");
    assert_eq!(rows[0].text, "first prompt");
}

#[test]
fn qoder_human_input_is_user_text_fallback() {
    let line = serde_json::json!({
        "type": "user", "uuid": "u1", "timestamp": "2026-08-22T00:00:00Z",
        "humanInput": {"text": "typed body"}
    });
    let rows = extract_qoder_line(&line, ImageMode::Collect);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].role, "user");
    assert_eq!(rows[0].text, "typed body");
}

/// qoder's toolUseResult envelope pairs with its tool_use call by id —
/// parallel calls finishing out of order must not cross-label.
#[test]
fn qoder_tool_result_pairs_with_call_id() {
    let call = |id: &str| {
        serde_json::json!({
            "type": "assistant", "uuid": id, "timestamp": "2026-08-22T00:00:01Z",
            "message": {"content": [
                {"type": "tool_use", "id": id, "name": "Read", "input": {"path": "README.md"}}
            ]}
        })
    };
    let result = |id: &str, body: &str| {
        serde_json::json!({
            "type": "user", "timestamp": "2026-08-22T00:00:02Z",
            "toolUseResult": {"ok": true},
            "message": {"content": [
                {"type": "tool_result", "tool_use_id": id, "content": body}
            ]}
        })
    };
    let lines = vec![
        call("tool-a"),
        call("tool-b"),
        result("tool-b", "body b"),
        result("tool-a", "body a"),
    ];
    let input = lines
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    let extractor: LineExtractor<'_> =
        Box::new(|value: &Value| extract_qoder_line(value, ImageMode::Collect));
    let parsed = collect_session(std::io::Cursor::new(input), &extractor, &HashSet::new());
    assert_eq!(parsed.messages.len(), 2);
    assert_eq!(parsed.messages[0].result, Some(serde_json::json!("body a")));
    assert_eq!(parsed.messages[1].result, Some(serde_json::json!("body b")));
}
