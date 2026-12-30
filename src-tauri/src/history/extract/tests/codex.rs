use super::*;

#[test]
fn codex_reasoning_item_becomes_thinking_row() {
    let line: Value = serde_json::json!({
        "type": "response_item",
        "timestamp": "2026-09-05T11:12:16.469Z",
        "payload": {
            "type": "reasoning",
            "summary": [
                {"type": "summary_text", "text": "plan step one"},
                {"type": "summary_text", "text": "plan step two"}
            ]
        }
    });
    let rows = extract_codex_line(&line, ImageMode::Collect);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].role, "thinking");
    assert_eq!(rows[0].text, "plan step one\nplan step two");

    // Encrypted reasoning carries no visible summary -> no row.
    let encrypted: Value = serde_json::json!({
        "type": "response_item",
        "timestamp": "2026-09-05T11:12:16.469Z",
        "payload": {"type": "reasoning", "summary": [], "content": [{"type": "reasoning_text", "text": "hidden"}]}
    });
    assert!(extract_codex_line(&encrypted, ImageMode::Collect).is_empty());
}

#[test]
fn codex_exec_patch_uses_only_matching_structured_file_changes() {
    use serde_json::json;
    for (turn, status, expected) in [
        ("this", "completed", Some(1)),
        ("this", "declined", Some(0)),
        ("other", "completed", None),
    ] {
        let log = [
                json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"this"}}),
                json!({"type":"response_item","payload":{"type":"function_call","name":"exec_command",
                       "call_id":"patch","arguments":"{\"cmd\":\"apply_patch <<'PATCH'\"}"}}),
                json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":turn,
                       "item":{"type":"FileChange","id":"patch","status":status,
                       "changes":{"/work/marker.txt":{"type":"add","content":"marker\n"}}}}}),
                json!({"type":"response_item","payload":{"type":"function_call_output",
                       "call_id":"patch","output":"Success. Updated the following files:\nA bogus.txt\n"}}),
            ].map(|v| v.to_string()).join("\n");
        let rows = collect_session(
            std::io::Cursor::new(log),
            &extractor_for("codex", ImageMode::Collect),
            &HashSet::new(),
        )
        .messages;
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.args.as_ref().unwrap()["cmd"], "apply_patch <<'PATCH'");
        let result = row.result.as_ref().unwrap();
        if let Some(n) = expected {
            assert_eq!(row.text, "apply_patch");
            let files = result["details"]["perFileResults"].as_array().unwrap();
            assert_eq!(files.len(), n);
            if n > 0 {
                assert_eq!(files[0]["path"], "/work/marker.txt");
            }
            assert!(result["output"].as_str().unwrap().contains("bogus.txt"));
        } else {
            assert_eq!(row.text, "exec_command");
            assert!(result.is_string());
        }
    }
}

#[test]
fn codex_receipts_require_same_kind_id_and_request_even_when_reordered() {
    use serde_json::json;
    let call = |id| json!({"type":"function_call","name":"read","call_id":id,"arguments":"{}"});
    let output = |id, text| json!({"type":"function_call_output","call_id":id,"output":text});
    let records = [
        call("unfinished"),
        json!({"type":"event_msg","payload":{"type":"turn_aborted"}}),
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"next"}}),
        output("unfinished", "late"),
        call("A"),
        call("B"),
        output("  ", "stray"),
        output("", "also stray"),
        json!({"type":"custom_tool_call_output","call_id":"B","output":"wrong kind"}),
        output(" B ", "second"),
        output("B", "duplicate"),
        output("A", "first"),
        output("early", "early result"),
        call("early"),
        call("repeated"),
        call("repeated"),
        output("repeated", "ambiguous"),
    ];
    let log = records
        .into_iter()
        .map(|payload| {
            if payload["type"] == "event_msg" {
                payload.to_string()
            } else {
                json!({"type":"response_item", "payload":payload}).to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let rows = collect_session(
        std::io::Cursor::new(log),
        &extractor_for("codex", ImageMode::Collect),
        &HashSet::new(),
    )
    .messages;
    assert_eq!(
        rows.iter()
            .map(|m| m.result.as_ref().and_then(Value::as_str))
            .collect::<Vec<_>>(),
        [
            None,
            Some("first"),
            Some("second"),
            Some("early result"),
            None,
            None
        ]
    );
}

#[test]
fn codex_summary_and_search_skip_tool_payloads_but_keep_the_same_rows() {
    let mut input = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/codex-tool-history/sample.jsonl"
    ))
    .to_owned();
    input = input.replace(
        "\"success\"",
        &format!(
            r#"[{{"type":"input_image","image_url":"data:image/png;base64,{}"}}]"#,
            "A".repeat(50000)
        ),
    );
    let path = std::env::temp_dir().join(format!("codex-index-{}.jsonl", uuid::Uuid::new_v4()));
    std::fs::write(&path, input).unwrap();
    let frames = HashSet::new();
    let summary = scan_summary_file("codex", &path, &frames).unwrap();
    let indexed = parse_for_index("codex", &path, &frames).unwrap().messages;
    let full = parse_session_file("codex", &path, &frames)
        .unwrap()
        .messages;
    std::fs::remove_file(path).unwrap();
    assert_eq!(summary.message_count as usize, full.len());
    for row in &indexed {
        assert!(row.args.is_none() && row.result.is_none());
    }
    assert!(full[1].args.is_some());
    assert!(
        full[1].result.as_ref().unwrap()[0]["image_url"]
            .as_str()
            .unwrap()
            .len()
            > 50000
    );
    let projection = |messages: &[Message]| {
        messages
            .iter()
            .map(|m| (m.seq, m.role.clone(), m.text.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(projection(&indexed), projection(&full));
}

#[test]
fn codex_custom_tool_input_preserves_literal_text_in_history() {
    for input in [
        r#""example""#,
        "  first line\n  中文🚀\n",
        "  ",
        "",
        "null",
        "{\"x\": 1}",
    ] {
        let transcript = serde_json::json!({
            "type": "response_item",
            "payload": { "type": "custom_tool_call", "name": "editor", "call_id": "a", "input": input },
        });
        let parsed = collect_session(
            std::io::Cursor::new(transcript.to_string()),
            &extractor_for("codex", ImageMode::Collect),
            &HashSet::new(),
        );
        assert_eq!(parsed.messages.len(), 1);
        assert_eq!(parsed.messages[0].args, Some(serde_json::json!(input)));
    }
}

#[test]
fn codex_history_restores_tool_calls_and_matches_results_by_call_id() {
    let payloads = [
        serde_json::json!({"type":"function_call", "name":"exec_command", "call_id":"first", "arguments":"{\"cmd\":\"one\"}"}),
        serde_json::json!({"type":"function_call", "name":"exec_command", "call_id":"second", "arguments":"{\"cmd\":\"two\"}"}),
        serde_json::json!({"type":"function_call_output", "call_id":"second", "output":{"text":"second output"}}),
        serde_json::json!({"type":"function_call_output", "call_id":"first", "output":"first output"}),
        serde_json::json!({"type":"custom_tool_call", "name":"apply_patch", "call_id":"patch", "input":"patch text"}),
        serde_json::json!({"type":"custom_tool_call_output", "call_id":"patch", "output":"changed"}),
    ];
    let transcript = payloads
        .into_iter()
        .map(|payload| serde_json::json!({"type":"response_item", "payload":payload}).to_string())
        .collect::<Vec<_>>()
        .join("\n");
    let messages = collect_session(
        std::io::Cursor::new(transcript.into_bytes()),
        &extractor_for("codex", ImageMode::Collect),
        &HashSet::new(),
    )
    .messages;
    assert_eq!(messages.len(), 3);
    assert!(messages.iter().all(|message| message.role == "tool"));
    assert_eq!(messages[0].args, Some(serde_json::json!({"cmd":"one"})));
    assert_eq!(messages[0].result, Some(serde_json::json!("first output")));
    assert_eq!(
        messages[1].result,
        Some(serde_json::json!({"text":"second output"}))
    );
    assert_eq!(messages[2].args, Some(serde_json::json!("patch text")));
    assert_eq!(messages[2].result, Some(serde_json::json!("changed")));
}

#[test]
fn codex_token_count_uses_last_turn_not_session_total() {
    let line: Value = serde_json::json!({
        "type": "event_msg",
        "timestamp": "2026-09-10T04:54:08.090Z",
        "payload": {
            "type": "token_count",
            "info": {
                "total_token_usage": {
                    "input_tokens": 2741100,
                    "output_tokens": 11900,
                    "total_tokens": 2753000
                },
                "last_token_usage": {
                    "input_tokens": 34660,
                    "cached_input_tokens": 27520,
                    "output_tokens": 85,
                    "total_tokens": 34745
                },
                "model_context_window": 475000
            }
        }
    });
    let rows = extract_codex_line(&line, ImageMode::Collect);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].role, "__usage__");
    assert_eq!(rows[0].usage.as_ref().unwrap()["input_tokens"], 34660);
    assert_eq!(rows[0].usage.as_ref().unwrap()["total_tokens"], 34745);
    assert_eq!(
        rows[0].usage.as_ref().unwrap()["model_context_window"],
        475000
    );
}

#[test]
fn codex_token_count_prefers_last_usage_and_attaches_context_window() {
    let line: Value = serde_json::json!({
        "type": "event_msg",
        "timestamp": "2026-09-05T11:12:16.469Z",
        "payload": {
            "type": "token_count",
            "info": {
                "total_token_usage": {
                    "input_tokens": 200000,
                    "output_tokens": 5000,
                    "total_tokens": 205000
                },
                "last_token_usage": {
                    "input_tokens": 30000,
                    "cached_input_tokens": 15000,
                    "output_tokens": 500,
                    "total_tokens": 30500
                },
                "model_context_window": 1000000
            }
        }
    });
    let rows = extract_codex_line(&line, ImageMode::Collect);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].role, "__usage__");
    let usage = rows[0].usage.as_ref().expect("usage object");
    assert_eq!(
        usage.get("input_tokens").and_then(Value::as_i64),
        Some(30000)
    );
    assert_eq!(
        usage.get("cached_input_tokens").and_then(Value::as_i64),
        Some(15000)
    );
    assert_eq!(
        usage.get("total_tokens").and_then(Value::as_i64),
        Some(30500)
    );
    assert_eq!(
        usage.get("model_context_window").and_then(Value::as_i64),
        Some(1000000)
    );
}

#[test]
fn codex_function_results_follow_call_ids_in_reverse_completion_order() {
    let input = r#"{"type":"response_item","payload":{"type":"function_call","name":"read","call_id":"a","arguments":"{}"}}
{"type":"response_item","payload":{"type":"function_call","name":"list","call_id":"b","arguments":"{}"}}
{"type":"response_item","payload":{"type":"function_call_output","call_id":"b","output":"B"}}
{"type":"response_item","payload":{"type":"function_call_output","call_id":"a","output":"A"}}"#;
    let parsed = collect_session(
        std::io::Cursor::new(input),
        &extractor_for("codex", ImageMode::Collect),
        &HashSet::new(),
    );
    assert_eq!(parsed.messages.len(), 2);
    assert_eq!(parsed.messages[0].role, "tool");
    assert_eq!(parsed.messages[0].result, Some(Value::from("A")));
    assert_eq!(parsed.messages[1].result, Some(Value::from("B")));
}

#[test]
fn registered_codex_prompt_requires_the_exact_remainder_after_separate_context() {
    use serde_json::json;
    let scratch = crate::history::fixtures::Scratch::new();
    let path = scratch.path("turns.jsonl");
    let id = "e2bc8148-cdac-4828-a9a5-2f2f1280fd0c";
    let visible = "    你好 🐦\n\n  question";
    let frame = format!("\n\n<!-- ccgui:agent-start:{id} -->\n## Agent Role and Instructions\n\nAgent Name: Bird\n\nAgent Icon: 🪶\n\nBot Id: bird-1\n\nprivate instructions\nAgent Icon: private");
    let prompt = format!(
        "{visible}{frame}\n<!-- ccgui:agent-end:{id}:{} -->",
        frame.encode_utf16().count()
    );
    let accepted = HashSet::from([format!("agent:{}", agent_prompt_hash(&prompt))]);
    let input = |text: &str| json!({"type":"input_text","text":text});
    let record = |parts: Value| {
        json!({"type":"response_item","payload":{
            "type":"message","role":"user","content":parts
        }})
        .to_string()
    };
    let context = "<environment_context>\n  <cwd>/ws</cwd>\n</environment_context>";
    let rows = [
        record(json!([input(&prompt)])),
        record(
            json!([input(context), {"type":"input_image","image_url":"data:image/png;base64,AA=="}, input(&prompt.replace('\n', "\r\n"))]),
        ),
        record(json!([input("Quote: "), input(&prompt)])),
        record(json!([input(context), input(&format!(" {prompt}"))])),
        record(json!([input(&format!("{context}{prompt}"))])),
        record(json!([input(&format!("{prompt}\nAfter"))])),
    ];
    std::fs::write(&path, rows.join("\n")).unwrap();
    for parsed in [
        parse_session_file("codex", &path, &accepted).unwrap(),
        parse_session_file_for_export("codex", &path, &accepted).unwrap(),
    ] {
        assert_eq!(parsed.messages.len(), 6);
        for (index, message) in parsed.messages.iter().enumerate() {
            let wire = serde_json::to_value(message).unwrap();
            if index < 2 {
                assert_eq!(message.seq, index as i64 + 1);
                assert_eq!(message.text, visible);
                assert_eq!(
                    wire["agentBadge"],
                    json!({"name":"Bird","icon":"🪶","botId":"bird-1"})
                );
                assert!(!wire.to_string().contains("private"));
                assert!(!wire.to_string().contains("agent-start"));
            } else {
                assert!(wire.get("agentBadge").is_none());
                assert!(message.text.contains("private instructions"));
            }
        }
        let image = &parsed.messages[1];
        assert_eq!(image.image_count.unwrap_or(image.images.len() as u32), 1);
    }
    let unregistered = parse_session_file("codex", &path, &HashSet::new()).unwrap();
    assert_eq!(unregistered.messages[0].text, prompt);
    assert!(unregistered.messages[0].agent_badge.is_none());
}
