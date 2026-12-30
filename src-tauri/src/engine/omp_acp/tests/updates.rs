use super::*;

#[tokio::test]
async fn metrics_omp_distinguishes_zero_missing_and_partial_bills() {
    let (core, _, _) = test_core("omp");
    let mut state = TurnState::new(None);
    for bill in [
        json!({}),
        json!({"outputTokens":3, "reasoningTokens":1}),
        json!({"totalTokens":0, "inputTokens":0, "outputTokens":0}),
    ] {
        let mut view = TurnView::default();
        for used in [87, 0] {
            handle_session_update(&core, &mut state, &mut view, &json!({
                "update":{"sessionUpdate":"usage_update", "used":used, "size":100}
            }));
        }
        finalize_turn_usage(&core, &mut state, &mut view, &json!({"usage":bill}));
        let last = view.last_usage.unwrap();
        assert_eq!(last["context_usage"]["input_tokens"], 0);
        assert!(last.get("input_tokens").is_none());
        for field in ["totalTokens", "inputTokens", "outputTokens", "reasoningTokens"] {
            assert_eq!(last.get(field), bill.get(field));
        }
    }
}

#[tokio::test]
async fn finalize_turn_usage_preserves_occupancy_separate_from_multi_step_billing() {
    let (core, _registry, emitter) = test_core("omp");
    let mut state = TurnState::new(Some("s-omp".to_string()));
    let mut view = TurnView::default();

    // End-of-turn `usage_update` carries true context occupancy & window.
    handle_session_update(
        &core,
        &mut state,
        &mut view,
        &json!({
            "sessionId": "s-omp",
            "update": {
                "sessionUpdate": "usage_update",
                "used": 42_000,
                "size": 256_000,
            }
        }),
    );
    // `session/prompt` result carries the multi-step billed sum across tool calls.
    let prompt_result = json!({
        "stopReason": "end_turn",
        "usage": {
            "inputTokens": 120_000,
            "outputTokens": 4_500,
            "cachedReadTokens": 180_000,
            "cachedWriteTokens": 15_000,
            "totalTokens": 319_500,
        }
    });
    finalize_turn_usage(&core, &mut state, &mut view, &prompt_result);
    core.sink.flush();

    let last = view.last_usage.as_ref().expect("combined usage");
    // Top-level preserves multi-step billing for the assistant message row.
    assert_eq!(last["totalTokens"], json!(319_500));
    assert_eq!(last["inputTokens"], json!(120_000));
    assert_eq!(last["outputTokens"], json!(4_500));
    assert_eq!(last["cacheRead"], json!(180_000));
    assert_eq!(last["cacheWrite"], json!(15_000));
    assert_eq!(last["model_context_window"], json!(256_000));
    // Dedicated `context_usage` keeps the true occupancy rather than the billed sum.
    assert_eq!(last["context_usage"]["input_tokens"], json!(42_000));
    assert_eq!(last["context_usage"]["total_tokens"], json!(42_000));
    assert_eq!(
        last["context_usage"]["model_context_window"],
        json!(256_000)
    );

    let emitted = emitter.0.lock().unwrap().join(" ");
    assert!(emitted.contains("\"kind\":\"usage\""), "{emitted}");
    assert!(emitted.contains("\"context_usage\""), "{emitted}");
}

#[tokio::test]
async fn finalize_turn_usage_falls_back_to_occupancy_when_prompt_usage_absent() {
    let (core, _registry, _emitter) = test_core("omp");
    let mut state = TurnState::new(Some("s-omp-2".to_string()));
    let mut view = TurnView::default();

    handle_session_update(
        &core,
        &mut state,
        &mut view,
        &json!({
            "sessionId": "s-omp-2",
            "update": {
                "sessionUpdate": "usage_update",
                "used": 18_500,
                "size": 200_000,
            }
        }),
    );
    finalize_turn_usage(
        &core,
        &mut state,
        &mut view,
        &json!({ "stopReason": "end_turn" }),
    );

    let last = view.last_usage.as_ref().expect("occupancy fallback");
    assert!(last.get("input_tokens").is_none());
    assert!(last.get("total_tokens").is_none());
    assert_eq!(last["context_usage"]["input_tokens"], json!(18_500));
    assert_eq!(last["context_usage"]["total_tokens"], json!(18_500));
    assert_eq!(last["model_context_window"], json!(200_000));
}

fn failed_tool_updates(core: &TurnCore, state: &mut TurnState, view: &mut TurnView) {
    // 1. 失败调用带 rawOutput（details.isError=true，顶层缺 isError）。
    handle_session_update(
        core,
        state,
        view,
        &json!({
            "sessionId": "s-omp",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call-1",
                "name": "edit",
                "status": "failed",
                "content": [{ "type": "content", "content": { "type": "text", "text": "Validation failed" } }],
                "rawOutput": {
                    "content": [{ "type": "text", "text": "Validation failed" }],
                    "details": { "isError": true, "error": "Validation failed" }
                }
            }
        }),
    );
    // 2. 仅 status=failed（无文本、无 rawOutput），先有 pending tool_call。
    handle_session_update(
        core,
        state,
        view,
        &json!({
            "sessionId": "s-omp",
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "t1",
                "title": "Edit a.md",
                "name": "edit",
                "status": "pending",
                "rawInput": { "path": "a.md" }
            }
        }),
    );
    handle_session_update(
        core,
        state,
        view,
        &json!({
            "sessionId": "s-omp",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "t1",
                "status": "failed"
            }
        }),
    );
}

fn remaining_tool_updates(core: &TurnCore, state: &mut TurnState, view: &mut TurnView) {
    // 3. 失败带 content 数组与 isError: false 对象。
    handle_session_update(
        core,
        state,
        view,
        &json!({
            "sessionId": "s-omp",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "t2",
                "name": "edit",
                "status": "failed",
                "content": [{ "type": "content", "content": { "type": "text", "text": "boom" } }]
            }
        }),
    );
    handle_session_update(
        core,
        state,
        view,
        &json!({
            "sessionId": "s-omp",
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "t3",
                "name": "edit",
                "status": "failed",
                "rawOutput": { "isError": false, "details": { "path": "a.md" } }
            }
        }),
    );
    // 4. 成功对照：正常完成保留原始 rawOutput，不打失败标记。
    handle_session_update(
        core,
        state,
        view,
        &json!({
            "sessionId": "s-omp",
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "t-ok",
                "title": "Edit ok.md",
                "name": "edit",
                "status": "pending",
                "rawInput": { "path": "ok.md" }
            }
        }),
    );
    handle_session_update(
        core,
        state,
        view,
        &json!({
            "sessionId": "s-omp",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "t-ok",
                "status": "completed",
                "rawOutput": { "details": { "path": "ok.md", "diff": "-a\n+b" } }
            }
        }),
    );
}

#[tokio::test]
async fn failed_tool_completion_keeps_the_failure_flag_on_raw_output() {
    let (core, _registry, emitter) = test_core("omp");
    let mut state = TurnState::new(None);
    let mut view = TurnView::default();

    failed_tool_updates(&core, &mut state, &mut view);
    remaining_tool_updates(&core, &mut state, &mut view);
    core.sink.flush();

    let events: Vec<Value> = emitter
        .0
        .lock()
        .unwrap()
        .iter()
        .flat_map(|raw| serde_json::from_str::<Vec<Value>>(raw).expect("event json"))
        .collect();
    let result_of = |id: &str| {
        events
            .iter()
            .find(|event| {
                event["kind"] == "message"
                    && event["data"]["toolCallId"] == id
                    && event["data"].get("result").is_some()
            })
            .unwrap_or_else(|| panic!("tool result event for {id}"))
            .pointer("/data/result")
            .cloned()
            .unwrap()
    };

    let r1 = result_of("call-1");
    assert_eq!(r1["isError"], json!(true));
    assert_eq!(r1["details"]["isError"], json!(true));

    let rt1 = result_of("t1");
    assert_eq!(rt1, json!({ "isError": true }));

    let rt2 = result_of("t2");
    assert_eq!(rt2["isError"], json!(true));
    assert_eq!(rt2["text"], json!("boom"));
    assert!(rt2["output"].is_array());

    let rt3 = result_of("t3");
    assert_eq!(rt3["isError"], json!(true));
    assert_eq!(rt3["details"]["path"], json!("a.md"));

    let rok = result_of("t-ok");
    assert!(rok.get("isError").is_none());
    assert_eq!(rok["details"]["path"], json!("ok.md"));
}
