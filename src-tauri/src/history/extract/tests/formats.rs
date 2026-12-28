use super::*;

#[test]
fn kimi_prompt_row_recovers_image_paths() {
    let prompt = crate::engine::images::kimi_prompt_with_images(
        "what is this",
        &["/tmp/a.png".to_string(), "b.jpg".to_string()],
        Path::new("/tmp"),
    );
    let line: Value = serde_json::json!({
        "type": "turn.prompt",
        "time": 1757493136000i64,
        "input": prompt,
    });
    let rows = extract_kimi_line(&line);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].role, "user");
    assert_eq!(rows[0].text, "what is this");
    // `PathBuf::join` normalizes "/"-rooted refs per platform ("/tmp/a.png"
    // stays verbatim, "b.jpg" joins with the platform separator), so
    // compare Path equality instead of string equality.
    let got: Vec<std::path::PathBuf> = rows[0]
        .images
        .iter()
        .map(std::path::PathBuf::from)
        .collect();
    assert_eq!(
        got,
        vec![
            std::path::PathBuf::from("/tmp/a.png"),
            std::path::Path::new("/tmp").join("b.jpg"),
        ]
    );
}

#[test]
fn grok_skips_synthetic_reason_and_leaves_envelope_to_normalize() {
    let reminder: Value = serde_json::json!({
        "type": "user",
        "synthetic_reason": "system_reminder",
        "content": [{"type": "text", "text": "<system-reminder>skills</system-reminder>"}]
    });
    assert!(extract_grok_line(&reminder).is_empty());

    let context: Value = serde_json::json!({
        "type": "user",
        "content": [{"type": "text", "text": "<user_info>\nOS Version: macos\n</user_info>"}]
    });
    let context_rows = extract_grok_line(&context);
    assert_eq!(context_rows.len(), 1);
    assert!(
        normalize_extracted_row(context_rows.into_iter().next().unwrap(), &HashSet::new())
            .is_none()
    );

    let query: Value = serde_json::json!({
        "type": "user",
        "prompt_index": 0,
        "content": [{
            "type": "text",
            "text": "<image_files>\n1. /tmp/a.png\n</image_files>\n\n<user_query>Grok CLI 的历史记录怎么没出现？</user_query>"
        }]
    });
    let rows = extract_grok_line(&query);
    assert_eq!(rows.len(), 1);
    let normalized =
        normalize_extracted_row(rows.into_iter().next().unwrap(), &HashSet::new()).unwrap();
    assert_eq!(normalized.role, "user");
    assert_eq!(normalized.text, "Grok CLI 的历史记录怎么没出现？");

    let mentioned = LineRow::new(
        "user",
        "please look at <user_info> in grok logs, not the typed <user_query>".into(),
        None,
    );
    let kept = normalize_extracted_row(mentioned, &HashSet::new()).unwrap();
    assert_eq!(
        kept.text,
        "please look at <user_info> in grok logs, not the typed <user_query>"
    );
}

#[test]
fn grok_reasoning_summary_becomes_thinking() {
    let line: Value = serde_json::json!({
        "type": "reasoning",
        "summary": [
            {"type": "summary_text", "text": "first thought"},
            {"type": "summary_text", "text": "second thought"}
        ]
    });
    let rows = extract_grok_line(&line);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].role, "thinking");
    assert_eq!(rows[0].text, "first thought\nsecond thought");
}

/// minimax transcript line: content parts spell text/thinking/toolCall,
/// usage rides the assistant message, toolResult resolves by toolCallId,
/// and the ACP image-injection marker is stripped from user turns.
#[test]
fn minimax_lines_project_roles_parts_usage_and_images() {
    let rows = extract_line_messages(
        "minimax",
        &serde_json::json!({
            "message_id": "m1", "turn_id": "t1",
            "message": {"role": "user", "content": [
                {"type": "text", "text": "看这张图"},
                {"type": "text", "text": "\n\n<!-- ccgui:minimax-image-attachments -->\n附件如下\n1. /tmp/pic.png\n<image path=\"/tmp/pic.png\"></image>\n"}
            ], "timestamp": 1_700_000_000_000i64}
        }),
        ImageMode::SkipDataUrls,
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].role, "user");
    assert_eq!(rows[0].text, "看这张图");
    assert_eq!(rows[0].images, vec!["/tmp/pic.png".to_string()]);

    let rows = extract_line_messages(
        "minimax",
        &serde_json::json!({
            "message_id": "m2", "turn_id": "t1",
            "message": {"role": "assistant", "content": [
                {"type": "thinking", "thinking": "想一下"},
                {"type": "text", "text": "答案是 "},
                {"type": "text", "text": "42"},
                {"type": "toolCall", "id": "call-9", "name": "read_file", "arguments": {"path": "/tmp/a"}}
            ], "timestamp": 1_700_000_001_000i64,
            "model": "minimax/MiniMax-M2.7",
            "usage": {"input": 10, "output": 5, "totalTokens": 15, "cacheRead": 2}}
        }),
        ImageMode::SkipDataUrls,
    );
    assert_eq!(
        rows.iter().map(|r| r.role.as_str()).collect::<Vec<_>>(),
        ["thinking", "assistant", "tool", "__usage__"]
    );
    assert_eq!(rows[1].text, "答案是 42");
    assert_eq!(rows[1].model.as_deref(), Some("minimax/MiniMax-M2.7"));
    assert_eq!(rows[2].text, "read_file");
    assert_eq!(rows[2].tool_call_id.as_deref(), Some("call-9"));
    assert_eq!(rows[3].usage.as_ref().unwrap()["total_tokens"], 15);

    let rows = extract_line_messages(
        "minimax",
        &serde_json::json!({
            "message_id": "m3", "turn_id": "t1",
            "message": {"role": "toolResult", "toolCallId": "call-9",
                "content": [{"type": "text", "text": "文件内容"}],
                "timestamp": 1_700_000_002_000i64}
        }),
        ImageMode::SkipDataUrls,
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].role, "__tool_result__");
    assert_eq!(rows[0].tool_call_id.as_deref(), Some("call-9"));
    assert_eq!(rows[0].result.as_ref().unwrap()["text"], "文件内容");
}
