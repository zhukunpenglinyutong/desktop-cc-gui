use super::*;

/// Real CLI v2.175.0 transcript schema: message lines with input_text /
/// output_text parts, top-level function_call / function_call_output,
/// file-history-snapshot / ai-title bookkeeping, ms epoch timestamps.
fn codebuddy_fixture_file(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "ccgui-codebuddy-extract-{tag}-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("sess-1.jsonl");
    std::fs::write(
            &file,
            concat!(
                "{\"type\":\"file-history-snapshot\",\"messageId\":\"m0\",\"snapshot\":{}}\n",
                "{\"type\":\"ai-title\",\"title\":\"会话标题\"}\n",
                "{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"帮我看看这个文件\"}],\"sessionId\":\"sess-1\",\"cwd\":\"/tmp/ws\",\"timestamp\":1761200000000}\n",
                "{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"好的，先读一下\"}],\"sessionId\":\"sess-1\",\"cwd\":\"/tmp/ws\",\"timestamp\":1761200001000,\"model\":\"hy4-preview\",\"usage\":{\"input_tokens\":12,\"output_tokens\":3}}\n",
                "{\"type\":\"function_call\",\"name\":\"Read\",\"arguments\":\"{\\\"path\\\":\\\"/tmp/ws/a.rs\\\"}\",\"call_id\":\"call-1\",\"timestamp\":1761200001500}\n",
                "{\"type\":\"function_call_output\",\"call_id\":\"call-1\",\"output\":\"file bytes\",\"timestamp\":1761200002000}\n",
                "{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"再看这张图\"},{\"type\":\"input_image\",\"image_url\":\"data:image/png;base64,aGk=\"}],\"sessionId\":\"sess-1\",\"cwd\":\"/tmp/ws\",\"timestamp\":1761200003000}\n",
            ),
        )
        .unwrap();
    file
}

#[test]
fn codebuddy_transcript_parses_messages_tools_and_images() {
    let file = codebuddy_fixture_file("parse");
    let parsed = parse_session_file("codebuddy", &file, &HashSet::new()).unwrap();
    let roles: Vec<&str> = parsed.messages.iter().map(|m| m.role.as_str()).collect();
    assert_eq!(roles, ["user", "assistant", "tool", "user"]);

    let user = &parsed.messages[0];
    assert_eq!(user.text, "帮我看看这个文件");
    assert_eq!(user.ts.as_deref(), Some("1761200000000"));

    let assistant = &parsed.messages[1];
    assert_eq!(assistant.text, "好的，先读一下");
    assert_eq!(assistant.model.as_deref(), Some("hy4-preview"));
    assert_eq!(
        assistant.usage.as_ref().unwrap()["input_tokens"],
        serde_json::json!(12)
    );

    let tool = &parsed.messages[2];
    assert_eq!(tool.text, "Read");
    assert_eq!(tool.path.as_deref(), Some("/tmp/ws/a.rs"));
    // function_call_output pairs back onto its call by call_id.
    assert_eq!(
        tool.result.as_ref().unwrap(),
        &serde_json::json!("file bytes")
    );

    let image_turn = &parsed.messages[3];
    assert_eq!(image_turn.text, "再看这张图");
    assert_eq!(image_turn.images, ["data:image/png;base64,aGk="]);

    std::fs::remove_dir_all(file.parent().unwrap()).ok();
}

#[test]
fn codebuddy_scan_summary_uses_first_user_text_and_ms_timestamps() {
    let file = codebuddy_fixture_file("scan");
    let summary = scan_summary_file("codebuddy", &file, &HashSet::new()).unwrap();
    assert_eq!(summary.title, "帮我看看这个文件");
    assert_eq!(summary.preview, "好的，先读一下");
    assert_eq!(summary.message_count, 4);
    assert_eq!(summary.first_ts, Some(1761200000000));
    assert_eq!(summary.last_ts, Some(1761200003000));
    std::fs::remove_dir_all(file.parent().unwrap()).ok();
}

#[test]
fn codebuddy_message_keeps_text_tool_order_and_usage() {
    let line = serde_json::json!({
        "type": "message",
        "role": "assistant",
        "content": [
            {"type": "output_text", "text": "先读文件"},
            {"type": "function_call", "name": "Read", "arguments": "{\"path\":\"/a\"}", "call_id": "c1"},
            {"type": "output_text", "text": "读完了"}
        ],
        "usage": {"input_tokens": 5, "output_tokens": 2},
        "model": "hy4-preview",
        "timestamp": 1761200000000_i64
    });
    let rows = extract_codebuddy_line(&line, ImageMode::Collect);
    let kinds: Vec<&str> = rows.iter().map(|row| row.role.as_str()).collect();
    assert_eq!(kinds, ["assistant", "tool", "assistant"]);
    assert_eq!(rows[0].text, "先读文件");
    assert_eq!(rows[2].text, "读完了");
    // usage/model ride the message's last content row, not the tool row.
    assert!(rows[0].usage.is_none());
    assert_eq!(
        rows[2].usage.as_ref().unwrap()["input_tokens"],
        serde_json::json!(5)
    );
    assert_eq!(rows[2].model.as_deref(), Some("hy4-preview"));

    // Tool-only content must not lose the turn's usage/model.
    let tool_only = serde_json::json!({
        "type": "message",
        "role": "assistant",
        "content": [
            {"type": "function_call", "name": "Read", "arguments": "{}", "call_id": "c2"}
        ],
        "usage": {"input_tokens": 1, "output_tokens": 1},
        "model": "glm-5.3"
    });
    let rows = extract_codebuddy_line(&tool_only, ImageMode::Collect);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].usage.is_some());
    assert_eq!(rows[0].model.as_deref(), Some("glm-5.3"));
}

#[test]
fn codebuddy_skips_bookkeeping_lines() {
    for line in [
        serde_json::json!({"type": "file-history-snapshot", "messageId": "m0", "snapshot": {}}),
        serde_json::json!({"type": "ai-title", "title": "t"}),
        serde_json::json!({"type": "message", "role": "system", "content": [{"type": "output_text", "text": "sys"}]}),
    ] {
        assert!(extract_codebuddy_line(&line, ImageMode::Collect).is_empty());
    }
}
