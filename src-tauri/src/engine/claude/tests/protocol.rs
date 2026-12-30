use super::super::*;

#[test]
fn init_event_reports_mcp_servers_and_tools() {
    let line = serde_json::json!({
        "type": "system",
        "subtype": "init",
        "session_id": "s-1",
        "mcp_servers": [
            { "name": "alpha", "status": "connected" },
            { "name": "broken", "status": "failed" },
            { "name": "  " }
        ],
        "tools": ["Bash", "mcp__alpha__search", 7]
    })
    .to_string();
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(&line, &mut out);
    let (servers, tools) = out
        .iter()
        .find_map(|event| match event {
            EngineEvent::McpServers { servers, tools } => Some((servers, tools)),
            _ => None,
        })
        .expect("init must emit an MCP snapshot event");
    assert_eq!(
        servers,
        &vec![
            ("alpha".to_string(), Some("connected".to_string())),
            ("broken".to_string(), Some("failed".to_string())),
        ]
    );
    assert_eq!(
        tools,
        &vec!["Bash".to_string(), "mcp__alpha__search".to_string()]
    );

    // 没有 mcp_servers 的 init 不产生事件（不凭空造快照）。
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(
        &serde_json::json!({
            "type": "system",
            "subtype": "init",
            "session_id": "s-2",
            "mcp_servers": []
        })
        .to_string(),
        &mut out,
    );
    assert!(!out
        .iter()
        .any(|event| matches!(event, EngineEvent::McpServers { .. })));
}

#[test]
fn init_event_reports_advertised_slash_commands() {
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(
        &serde_json::json!({
            "type": "system",
            "subtype": "init",
            "session_id": "s-3",
            "slash_commands": ["loop", "  ", 7, "superpowers:brainstorming"]
        })
        .to_string(),
        &mut out,
    );
    let commands = out
        .iter()
        .find_map(|event| match event {
            EngineEvent::SlashCommands(commands) => Some(commands),
            _ => None,
        })
        .expect("init must emit the advertised command list");
    assert_eq!(
        commands,
        &vec!["loop".to_string(), "superpowers:brainstorming".to_string()]
    );

    // An init payload without the field advertises nothing.
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(
        &serde_json::json!({
            "type": "system",
            "subtype": "init",
            "session_id": "s-4"
        })
        .to_string(),
        &mut out,
    );
    assert!(!out
        .iter()
        .any(|event| matches!(event, EngineEvent::SlashCommands(_))));
}

#[test]
fn subagent_stream_does_not_change_parent_tool_state() {
    use serde_json::json;
    let engine = ClaudeEngine::new();
    let mut out = Vec::new();
    // 主、子代理共用块序号 0。子代理的增量和 stop 都不能改写主工具。
    let stream = |parent: Value, event: Value| {
        json!({"type":"stream_event","parent_tool_use_id":parent,"event":event}).to_string()
    };
    let start = |id: &str| {
        json!({"type":"content_block_start","index":0,
        "content_block":{"type":"tool_use","id":id,"name":"Read","input":{}}})
    };
    let input = |path: &str| {
        json!({"type":"content_block_delta","index":0,
        "delta":{"type":"input_json_delta","partial_json":json!({"file_path":path}).to_string()}})
    };
    let stop = json!({"type":"content_block_stop","index":0});
    engine.parse_line(&stream(Value::Null, start("parent")), &mut out);
    engine.parse_line(&stream(Value::Null, input("/parent")), &mut out);
    out.clear();
    for event in [
        json!({"type":"message_start","message":{"id":"sub"}}),
        start("child"),
        input("/child"),
        stop.clone(),
        json!({"type":"content_block_delta","index":1,
            "delta":{"type":"thinking_delta","thinking":"child thought"}}),
        json!({"type":"content_block_delta","index":2,
            "delta":{"type":"text_delta","text":"child answer"}}),
        json!({"type":"message_stop"}),
    ] {
        let line = stream(json!("agent1"), event);
        engine.parse_line(&line, &mut out);
        assert!(out.is_empty(), "{line}");
    }
    assert!(!engine.tool_names.lock().unwrap().contains_key("child"));
    engine.parse_line(&stream(Value::Null, stop), &mut out);
    assert_eq!(engine.tool_paths.lock().unwrap()["parent"], "/parent");
    assert!(engine.pending_tool_json.lock().unwrap().is_empty());
}

#[test]
fn subagent_content_filter_preserves_control_requests() {
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(
        &serde_json::json!({
            "type":"control_request", "request_id":"bg", "parent_tool_use_id":"agent1",
            "request":{"subtype":"can_use_tool","tool_name":"Read","input":{}}
        })
        .to_string(),
        &mut out,
    );
    assert!(
        matches!(out.as_slice(), [EngineEvent::ControlPermission { request_id, .. }] if request_id == "bg")
    );
}

#[test]
fn slash_commands_distinguish_disabled_from_malformed_reports() {
    for (payload, disabled) in [
        (serde_json::json!([]), true),
        (serde_json::json!(null), false),
        (serde_json::json!("invalid"), false),
        (serde_json::json!([7, "  "]), false),
    ] {
        let mut events = Vec::new();
        ClaudeEngine::new().parse_line(
            &serde_json::json!({
                "type": "system", "subtype": "init", "slash_commands": payload
            })
            .to_string(),
            &mut events,
        );
        let report = events.iter().find_map(|event| match event {
            EngineEvent::SlashCommands(names) => Some(names.as_slice()),
            _ => None,
        });
        assert_eq!(report, disabled.then_some(&[][..]), "{payload}");
    }
}

#[test]
fn local_command_output_reaches_the_chat() {
    // 本地命令不走模型：文本只在 `<synthetic>` assistant 快照与 result.result 里。
    let engine = ClaudeEngine::new();
    let mut out = Vec::new();
    for line in [
        serde_json::json!({
            "type": "assistant",
            "session_id": "s-local",
            "message": {
                "id": "m1", "model": "<synthetic>", "role": "assistant", "type": "message",
                "content": [{"type": "text", "text": "Estimated cost: $0.0000"}]
            }
        }),
        serde_json::json!({
            "type": "result", "subtype": "success", "is_error": false,
            "num_turns": 0, "session_id": "s-local",
            "result": "Estimated cost: $0.0000"
        }),
    ] {
        engine.parse_line(&line.to_string(), &mut out);
    }
    let shown = out.iter().any(|event| match event {
        EngineEvent::Delta(text) => text.contains("Estimated cost"),
        EngineEvent::Message { role, text, .. } => {
            role == "assistant" && text.contains("Estimated cost")
        }
        _ => false,
    });
    assert!(shown, "本地命令的输出没有产生任何文字事件：{out:?}");
    assert!(
        !out.iter()
            .any(|event| matches!(event, EngineEvent::Model(model) if model.starts_with('<'))),
        "`<synthetic>` 不应替换会话的模型显示：{out:?}"
    );
}

#[test]
fn assistant_snapshot_reports_the_served_selection() {
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(
        &serde_json::json!({
            "type": "assistant",
            "session_id": "s-1",
            "message": { "model": "claude-opus-4", "thinking_effort": "high" }
        })
        .to_string(),
        &mut out,
    );
    assert!(
        out.iter().any(|e| matches!(
            e,
            EngineEvent::Served { model: Some(model), effort: Some(effort) }
                if model == "claude-opus-4" && effort == "high"
        )),
        "got {out:?}"
    );

    // `<synthetic>` marks a message the CLI fabricated locally (an error
    // or an interrupt): not a served model, so no evidence is emitted.
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(
        &serde_json::json!({
            "type": "assistant",
            "message": { "model": "<synthetic>" }
        })
        .to_string(),
        &mut out,
    );
    assert!(
        !out.iter().any(|e| matches!(e, EngineEvent::Served { .. })),
        "got {out:?}"
    );

    // A top-level level is accepted only when the streamed assistant
    // event explicitly carries it.
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(
        &serde_json::json!({
            "type": "assistant",
            "session_id": "s-1",
            "effort": "max",
            "message": { "model": "claude-opus-4" }
        })
        .to_string(),
        &mut out,
    );
    assert!(
        out.iter()
            .any(|e| matches!(e, EngineEvent::Effort(level) if level == "max")),
        "got {out:?}"
    );
    assert!(
        out.iter().any(|e| matches!(
            e,
            EngineEvent::Served { model: Some(_), effort: Some(effort) } if effort == "max"
        )),
        "got {out:?}"
    );
}

#[test]
fn assistant_message_reports_actual_thinking_effort() {
    let line = serde_json::json!({
        "type": "assistant",
        "session_id": "s-1",
        "message": { "model": "claude-opus-4", "thinking_effort": "high" }
    })
    .to_string();
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(&line, &mut out);
    assert!(
        out.iter()
            .any(|e| matches!(e, EngineEvent::Effort(level) if level == "high")),
        "got {out:?}"
    );

    // Top-level fallback; blank values are ignored.
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(
        &serde_json::json!({ "type": "assistant", "thinking_effort": " low " }).to_string(),
        &mut out,
    );
    assert!(
        out.iter()
            .any(|e| matches!(e, EngineEvent::Effort(level) if level == "low")),
        "got {out:?}"
    );
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(
        &serde_json::json!({ "type": "assistant", "thinking_effort": "  " }).to_string(),
        &mut out,
    );
    assert!(
        !out.iter().any(|e| matches!(e, EngineEvent::Effort(_))),
        "got {out:?}"
    );
}

#[test]
fn assistant_snapshot_without_effort_keeps_it_unreported() {
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(
        &serde_json::json!({
            "type": "assistant",
            "session_id": "s-1",
            "message": { "model": "claude-opus-4" }
        })
        .to_string(),
        &mut out,
    );
    assert!(
        out.iter().any(|event| matches!(
            event,
            EngineEvent::Served { model: Some(model), effort: None }
                if model == "claude-opus-4"
        )),
        "model remains reported while effort stays unknown: {out:?}"
    );
    assert!(
        !out.iter()
            .any(|event| matches!(event, EngineEvent::Effort(_))),
        "missing stream effort must not be inferred: {out:?}"
    );
}

#[test]
    fn task_control_replies_and_lifecycle_keep_native_task_identity() {
        let engine = ClaudeEngine::new();
        let mut events = Vec::new();
        engine.parse_line(r#"{"type":"system","subtype":"task_started","task_id":"job1","tool_use_id":"call1","task_type":"local_bash","is_backgrounded":true}"#, &mut events);
        match &events[0] {
            EngineEvent::ClaudeTask { id, status, details } => {
                assert_eq!(id, "job1");
                assert_eq!(status, "running");
                assert_eq!(details["tool_use_id"], "call1");
                assert_eq!(details["is_backgrounded"], true);
            }
            event => panic!("unexpected task start: {event:?}"),
        }
        engine.parse_line(r#"{"type":"control_response","response":{"request_id":"ccgui-task-1","subtype":"success","response":{"output":"log"}}}"#, &mut events);
        match &events[1] {
            EngineEvent::TaskControlReply { request_id, result: Ok(result) } => {
                assert_eq!(request_id, "ccgui-task-1");
                assert_eq!(result["output"], "log");
            }
            event => panic!("unexpected task reply: {event:?}"),
        }
    }

    #[test]
fn ask_user_question_control_request_emits_question() {
    let line = serde_json::json!({
        "type": "control_request",
        "request_id": "req-1",
        "request": {
            "subtype": "can_use_tool",
            "tool_name": "AskUserQuestion",
            "tool_use_id": "call_1",
            "requires_user_interaction": true,
            "input": { "questions": [ { "question": "Q?", "header": "H",
                "options": [ {"label": "A", "description": "a"}, {"label": "B", "description": "b"} ] } ] }
        }
    })
    .to_string();
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(&line, &mut out);
    assert_eq!(out.len(), 1);
    match &out[0] {
        EngineEvent::Question {
            request_id,
            tool_use_id,
            input,
        } => {
            assert_eq!(request_id, "req-1");
            assert_eq!(tool_use_id.as_deref(), Some("call_1"));
            assert_eq!(input["questions"][0]["header"], "H");
        }
        other => panic!("expected question event, got {other:?}"),
    }
}

#[test]
fn tool_permission_response_is_scoped_to_one_request() {
    let input = serde_json::json!({ "command": "pwd", "description": "Show working directory" });
    let allow = tool_permission_response("approval-1", "Bash", Ok(&input));
    assert_eq!(allow["response"]["request_id"], "approval-1");
    assert_eq!(
        allow["response"]["response"],
        serde_json::json!({ "behavior": "allow", "updatedInput": input })
    );
    let deny = tool_permission_response("approval-1", "Bash", Err(ToolDenial::User));
    assert_eq!(deny["response"]["response"]["behavior"], "deny");
    assert!(deny["response"]["response"].get("updatedInput").is_none());
}

#[test]
fn tool_denial_text_tells_the_model_who_refused() {
    let message = |denial| {
        tool_permission_response("r", "Bash", Err(denial))["response"]["response"]["message"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let user = message(ToolDenial::User);
    let timeout = message(ToolDenial::Timeout);
    let unshown = message(ToolDenial::Unshown);
    assert_eq!(user, "The user denied permission for this Bash call.");
    assert!(timeout.starts_with("Nobody answered the permission prompt for this Bash call"));
    assert!(unshown.contains("could not be shown to the user"));
    // Only the user's own refusal may claim the user refused.
    for automatic in [&timeout, &unshown] {
        assert!(!automatic.contains("user denied"), "{automatic}");
        assert!(automatic.contains("Work around it"), "{automatic}");
    }
}

#[test]
fn tool_permission_request_preserves_input_for_approval() {
    let line = serde_json::json!({
        "type": "control_request",
        "request_id": "req-2",
        "request": { "subtype": "can_use_tool", "tool_name": "Bash", "input": { "command": "pwd" } }
    })
    .to_string();
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(&line, &mut out);
    match &out[..] {
        [EngineEvent::ControlPermission {
            request_id,
            tool_name,
            input,
            ..
        }] => {
            assert_eq!(request_id, "req-2");
            assert_eq!(tool_name, "Bash");
            assert_eq!(input, &serde_json::json!({ "command": "pwd" }));
        }
        other => panic!("expected tool permission request, got {other:?}"),
    }
}

#[test]
fn control_cancel_request_settles_the_question() {
    let line = serde_json::json!({
        "type": "control_cancel_request",
        "request_id": "req-3"
    })
    .to_string();
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(&line, &mut out);
    match &out[..] {
        [EngineEvent::QuestionSettled { request_id }] => assert_eq!(request_id, "req-3"),
        other => panic!("expected settled event, got {other:?}"),
    }
}

#[test]
fn mcp_elicitation_control_request_declines_in_place() {
    let line = serde_json::json!({
        "type": "control_request",
        "request_id": "req-elicit-1",
        "request": {
            "subtype": "elicitation",
            "mcp_server_name": "elicit-demo",
            "message": "Continue?",
            "requested_schema": { "type": "object", "properties": { "ok": { "type": "boolean" } } }
        }
    })
    .to_string();
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(&line, &mut out);
    match &out[..] {
        [EngineEvent::ElicitationDecline { request_id }] => {
            assert_eq!(request_id, "req-elicit-1");
        }
        other => panic!("expected elicitation decline event, got {other:?}"),
    }
}

#[test]
fn unknown_control_request_subtypes_error_in_place() {
    let line = serde_json::json!({
        "type": "control_request",
        "request_id": "req-unknown-1",
        "request": { "subtype": "future_ask", "payload": {} }
    })
    .to_string();
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(&line, &mut out);
    match &out[..] {
        [EngineEvent::ControlRequestError {
            request_id,
            subtype,
        }] => {
            assert_eq!(request_id, "req-unknown-1");
            assert_eq!(subtype, "future_ask");
        }
        other => panic!("expected control error event, got {other:?}"),
    }
}

#[test]
fn control_request_without_id_is_ignored() {
    let line = serde_json::json!({
        "type": "control_request",
        "request": { "subtype": "elicitation", "message": "Continue?" }
    })
    .to_string();
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(&line, &mut out);
    assert!(out.is_empty(), "no request_id, nothing to answer: {out:?}");
}
