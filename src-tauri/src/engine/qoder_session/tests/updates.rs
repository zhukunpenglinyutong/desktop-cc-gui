use super::*;

#[test]
fn maps_session_update_kinds() {
    let text =
        json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hello"}});
    assert_eq!(
        map_session_update(&text),
        QoderSessionUpdate::AgentMessageChunk {
            text: "hello".to_string()
        }
    );
    let thought = json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"thinking","thinking":"hmm"}});
    assert_eq!(
        map_session_update(&thought),
        QoderSessionUpdate::AgentThoughtChunk {
            text: "hmm".to_string()
        }
    );
    let tool = json!({"sessionUpdate":"tool_call","toolCallId":"call-1","title":"read","status":"pending","rawInput":{"path":"a.rs"}});
    assert_eq!(
        map_session_update(&tool),
        QoderSessionUpdate::ToolStarted {
            tool_id: "call-1".to_string(),
            tool_name: "read".to_string(),
            input: Some(json!({"path":"a.rs"})),
        }
    );
    // A completed snapshot carries the result instead of a start.
    let done = json!({"sessionUpdate":"tool_call","toolCallId":"call-1","title":"read","status":"completed","rawOutput":"ok"});
    assert_eq!(
        map_session_update(&done),
        QoderSessionUpdate::ToolCompleted {
            tool_id: "call-1".to_string(),
            tool_name: Some("read".to_string()),
            snapshot: true,
            input: None,
            output: Some(json!("ok")),
            error: None,
            failed: false,
        }
    );
    let failed = json!({"sessionUpdate":"tool_call_update","toolCallId":"call-2","status":"failed","content":[{"type":"content","content":{"type":"text","text":"boom"}}]});
    assert_eq!(
        map_session_update(&failed),
        QoderSessionUpdate::ToolCompleted {
            tool_id: "call-2".to_string(),
            tool_name: None,
            snapshot: false,
            input: None,
            output: Some(json!([{"type":"content","content":{"type":"text","text":"boom"}}])),
            error: Some("boom".to_string()),
            failed: true,
        }
    );
    // 仅带 status=failed 且无错误文本时，tool_call 与 tool_call_update 都必须保留 failed=true。
    let bare_update_fail =
        json!({"sessionUpdate":"tool_call_update","toolCallId":"call-2b","status":"failed"});
    assert_eq!(
        map_session_update(&bare_update_fail),
        QoderSessionUpdate::ToolCompleted {
            tool_id: "call-2b".to_string(),
            tool_name: None,
            snapshot: false,
            input: None,
            output: None,
            error: None,
            failed: true,
        }
    );
    let bare_call_fail = json!({"sessionUpdate":"tool_call","toolCallId":"call-2c","name":"edit","status":"failed","rawInput":{"path":"a.md"}});
    assert_eq!(
        map_session_update(&bare_call_fail),
        QoderSessionUpdate::ToolCompleted {
            tool_id: "call-2c".to_string(),
            tool_name: Some("edit".to_string()),
            snapshot: true,
            input: Some(json!({"path":"a.md"})),
            output: None,
            error: None,
            failed: true,
        }
    );
    // Concrete tool ids win over the human title: `_meta.<vendor>.toolName`
    // first (any vendor), then ACP `name`, then `title`, then `kind`.
    // Shared by every ACP driver (omp, grok, kimi, minimax, qoder).
    let named = json!({"sessionUpdate":"tool_call","toolCallId":"c3","name":"bash","title":"ls -la /secret","kind":"execute","status":"pending"});
    assert_eq!(extract_tool_name(&named).as_deref(), Some("bash"));
    let vendor =
        json!({"toolCallId":"c4","name":"bash","title":"ls","_meta":{"qoder":{"toolName":"Bash"}}});
    assert_eq!(extract_tool_name(&vendor).as_deref(), Some("Bash"));
    let other_vendor =
        json!({"toolCallId":"c5","title":"ls","_meta":{"acme":{"toolName":"shell"}}});
    assert_eq!(extract_tool_name(&other_vendor).as_deref(), Some("shell"));
    let titled = json!({"toolCallId":"c6","title":"read","kind":"read"});
    assert_eq!(extract_tool_name(&titled).as_deref(), Some("read"));
    let kind_only = json!({"toolCallId":"c7","kind":"edit"});
    assert_eq!(extract_tool_name(&kind_only).as_deref(), Some("edit"));
    // Updates without a usable id or text are ignored.
    assert_eq!(
        map_session_update(&json!({"sessionUpdate":"tool_call","status":"pending"})),
        QoderSessionUpdate::Ignore
    );
    assert_eq!(
        map_session_update(&json!({"sessionUpdate":"agent_message_chunk","content":{}})),
        QoderSessionUpdate::Ignore
    );
    // Notifications wrap the update under params.update.
    let wrapped =
        json!({"update":{"sessionUpdate":"agent_message_chunk","content":{"text":"wrapped"}}});
    assert_eq!(
        session_update_from_notification(&wrapped),
        QoderSessionUpdate::AgentMessageChunk {
            text: "wrapped".to_string()
        }
    );
}

#[test]
fn error_prefixed_chunks_are_detected() {
    assert!(is_error_prefixed_text("[Error] Network attempt failed"));
    assert!(is_error_prefixed_text("  [Error] boom"));
    assert!(!is_error_prefixed_text("hello [Error] later"));
}

#[test]
fn tool_completed_result_keeps_the_failure_flag_on_raw_output() {
    // 1. 仅 status=failed、无 output 与错误文本 → 顶层仍有 isError: true
    assert_eq!(
        tool_completed_result(None, None, true),
        json!({ "isError": true })
    );
    // 2. output 为 null 且失败（有/无错误文本）→ 包裹为对象并保留错误文本
    assert_eq!(
        tool_completed_result(Some(Value::Null), None, true),
        json!({ "output": null, "isError": true })
    );
    assert_eq!(
        tool_completed_result(Some(Value::Null), Some("boom".to_string()), true),
        json!({ "output": null, "text": "boom", "isError": true })
    );
    assert_eq!(
        tool_completed_result(
            Some(json!({"stdout": "partial"})),
            Some("boom".into()),
            true
        ),
        json!({ "stdout": "partial", "isError": true, "text": "boom" })
    );
    // 3. output 为对象且失败：补顶层 isError 并保留 details；已有 isError: false 必须被覆盖
    let raw = json!({
        "content": [{ "type": "text", "text": "boom" }],
        "details": { "isError": true, "error": "boom" }
    });
    let settled = tool_completed_result(Some(raw.clone()), Some("boom".to_string()), true);
    assert_eq!(settled["isError"], json!(true));
    assert_eq!(settled["details"], raw["details"]);

    let false_flag = json!({ "isError": false, "details": { "path": "a.md" } });
    let overridden = tool_completed_result(Some(false_flag), None, true);
    assert_eq!(overridden["isError"], json!(true));
    assert_eq!(overridden["details"], json!({ "path": "a.md" }));

    // 4. output 为字符串 / content 数组且失败 → 顶层 isError: true 且保留原始输出
    let str_fail = tool_completed_result(
        Some(json!("disk full")),
        Some("disk full".to_string()),
        true,
    );
    assert_eq!(str_fail, json!({ "isError": true, "output": "disk full" }));

    let blocks = json!([{ "type": "content", "content": { "type": "text", "text": "boom" } }]);
    let arr_fail = tool_completed_result(Some(blocks.clone()), Some("boom".to_string()), true);
    assert_eq!(arr_fail["isError"], json!(true));
    assert_eq!(arr_fail["text"], json!("boom"));
    assert_eq!(arr_fail["output"], blocks);

    // 5. 成功对照：对象、字符串、数组、null 均原样透传，不打失败标记
    let ok_obj = json!({ "isError": false, "details": { "path": "a.md", "diff": "-a\n+b" } });
    assert_eq!(
        tool_completed_result(Some(ok_obj.clone()), None, false),
        ok_obj
    );
    assert_eq!(
        tool_completed_result(Some(json!("ok")), None, false),
        json!("ok")
    );
    assert_eq!(
        tool_completed_result(Some(blocks.clone()), None, false),
        blocks
    );
    assert_eq!(tool_completed_result(None, None, false), Value::Null);
}

#[test]
fn text_blocks_keep_empty_explicit_values_and_nested_array_order() {
    let blocks = json!([
        "a", {"text":"", "thinking":"ignored"}, {"thinking":"b"},
        {"content":["中文", {"content":{"text":"🚀"}}]}, [{"text":"ignored"}],
        {"content":{"content":"ignored"}}, {"text":3,"thinking":"c"}, null
    ]);
    assert_eq!(extract_content_text(Some(&blocks)), "ab中文🚀c");
    assert_eq!(
        extract_content_text(Some(&json!({"content":"ignored"}))),
        ""
    );
}
