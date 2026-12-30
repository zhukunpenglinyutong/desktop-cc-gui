use super::*;

#[test]
fn select_request_becomes_a_question_card() {
    let line = serde_json::json!({
        "type": "extension_ui_request",
        "id": "0192ab3cd4ef0123",
        "method": "select",
        "title": "部署到哪?",
        "options": ["staging (Recommended)", "prod", "Other (type your own)"],
        "optionDetails": [{ "description": "预发" }, {}, {}],
    })
    .to_string();
    let mut out = Vec::new();
    parse_pi_family_line(&line, &mut out);
    match &out[..] {
        [EngineEvent::Question {
            request_id, input, ..
        }] => {
            assert_eq!(request_id, "0192ab3cd4ef0123");
            assert_eq!(input["questions"][0]["question"], "部署到哪?");
            assert_eq!(
                input["questions"][0]["options"][0]["label"],
                "staging (Recommended)"
            );
            assert_eq!(input["questions"][0]["options"][0]["description"], "预发");
            assert_eq!(input["extui"]["method"], "select");
        }
        other => panic!("expected question event, got {other:?}"),
    }
}

#[test]
fn input_and_editor_requests_are_free_text_cards() {
    for method in ["input", "editor"] {
        let line = serde_json::json!({
            "type": "extension_ui_request",
            "id": "req-free",
            "method": method,
            "title": "随便说点啥",
        })
        .to_string();
        let mut out = Vec::new();
        parse_pi_family_line(&line, &mut out);
        match &out[..] {
            [EngineEvent::Question { input, .. }] => {
                assert_eq!(input["questions"][0]["options"], serde_json::json!([]));
                assert_eq!(input["extui"]["method"], method);
            }
            other => panic!("expected question event, got {other:?}"),
        }
    }
}

#[test]
fn confirm_request_maps_to_a_two_option_card_and_cancel_settles() {
    let line = serde_json::json!({
        "type": "extension_ui_request",
        "id": "req-confirm",
        "method": "confirm",
        "title": "继续吗",
        "message": "这会删除文件",
    })
    .to_string();
    let mut out = Vec::new();
    parse_pi_family_line(&line, &mut out);
    match &out[..] {
        [EngineEvent::Question { input, .. }] => {
            assert_eq!(input["questions"][0]["question"], "继续吗\n\n这会删除文件");
            assert_eq!(
                input["questions"][0]["options"][0]["label"],
                CONFIRM_YES_LABEL
            );
            assert_eq!(input["extui"]["method"], "confirm");
        }
        other => panic!("expected question event, got {other:?}"),
    }

    let cancel = serde_json::json!({
        "type": "extension_ui_request",
        "method": "cancel",
        "targetId": "req-confirm",
    })
    .to_string();
    let mut out = Vec::new();
    parse_pi_family_line(&cancel, &mut out);
    assert!(
        matches!(&out[..], [EngineEvent::QuestionSettled { request_id }] if request_id == "req-confirm"),
        "got {out:?}"
    );
}

#[test]
fn extension_ui_answer_frame_builds_the_response_per_method() {
    // select:input 的 value 原样回传(CLI 按 label 恒等匹配,自由文本兜底
    // 成选中项)。
    let frame = extension_ui_answer_frame(
        "select",
        "r1",
        Some(&serde_json::json!({ "部署到哪?": "prod" })),
    );
    assert_eq!(frame["type"], "extension_ui_response");
    assert_eq!(frame["id"], "r1");
    assert_eq!(frame["value"], "prod");

    // 自由文本同样走 value。
    let frame =
        extension_ui_answer_frame("editor", "r2", Some(&serde_json::json!({ "q": "随便" })));
    assert_eq!(frame["value"], "随便");

    // confirm 映射 confirmed 布尔。
    let yes = extension_ui_answer_frame(
        "confirm",
        "r3",
        Some(&serde_json::json!({ "q": CONFIRM_YES_LABEL })),
    );
    assert_eq!(yes["confirmed"], true);
    let no = extension_ui_answer_frame("confirm", "r3", Some(&serde_json::json!({ "q": "取消" })));
    assert_eq!(no["confirmed"], false);

    // 忽略 = cancelled。
    let cancel = extension_ui_answer_frame("select", "r4", None);
    assert_eq!(cancel["cancelled"], true);
}

#[test]
fn tool_execution_start_carries_args_path() {
    let line = serde_json::json!({
        "type": "tool_execution_start",
        "toolCallId": "tool_1",
        "toolName": "edit",
        "args": { "path": "src/app.tsx", "input": {} },
        "intent": "Adding chrome token"
    })
    .to_string();
    let mut out = Vec::new();
    parse_pi_family_line(&line, &mut out);
    match &out[0] {
        EngineEvent::Message {
            role,
            text,
            path,
            args,
            tool_call_id,
            ..
        } => {
            assert_eq!(role, "tool");
            assert_eq!(text, "edit · Adding chrome token");
            assert_eq!(path.as_deref(), Some("src/app.tsx"));
            assert_eq!(
                args,
                &Some(serde_json::json!({"path": "src/app.tsx", "input": {}}))
            );
            assert_eq!(tool_call_id.as_deref(), Some("tool_1"));
        }
        _ => panic!("expected tool message"),
    }

    // bash-style args carry no path key -> None. No file chip, but the
    // command still lands in `args` for the expandable panel.
    let line = serde_json::json!({
        "type": "tool_execution_start",
        "toolCallId": "tool_2",
        "toolName": "bash",
        "args": { "command": "ls" }
    })
    .to_string();
    let mut out = Vec::new();
    parse_pi_family_line(&line, &mut out);
    match &out[0] {
        EngineEvent::Message {
            path,
            args,
            tool_call_id,
            ..
        } => {
            assert_eq!(*path, None);
            assert_eq!(args, &Some(serde_json::json!({"command": "ls"})));
            assert_eq!(tool_call_id.as_deref(), Some("tool_2"));
        }
        _ => panic!("expected tool message"),
    }
}

#[test]
fn tool_execution_end_carries_tool_call_identity() {
    let line = serde_json::json!({
        "type": "tool_execution_end",
        "toolCallId": "tool_2",
        "toolName": "bash",
        "result": { "exitCode": 3 }
    })
    .to_string();
    let mut out = Vec::new();
    parse_pi_family_line(&line, &mut out);
    match &out[0] {
        EngineEvent::Message {
            tool_call_id,
            result,
            ..
        } => {
            assert_eq!(tool_call_id.as_deref(), Some("tool_2"));
            assert_eq!(result, &Some(serde_json::json!({"exitCode": 3})));
        }
        _ => panic!("expected tool result"),
    }
}

/// pi 1.3.0 failed edit, verbatim shape: isError only at the event top
/// level. It must reach the frontend inside `result`, or the failed edit
/// is indistinguishable from success.
#[test]
fn tool_execution_end_folds_top_level_is_error_into_result() {
    let parse = |line: serde_json::Value| {
        let mut out = Vec::new();
        parse_pi_family_line(&line.to_string(), &mut out);
        match out.into_iter().next() {
            Some(EngineEvent::Message { result, .. }) => result,
            _ => panic!("expected tool result"),
        }
    };
    let failed = parse(serde_json::json!({
        "type": "tool_execution_end",
        "toolCallId": "call_fail",
        "toolName": "edit",
        "result": { "content": [{ "type": "text", "text": "Could not find the exact text in a.txt." }], "details": {} },
        "isError": true
    }));
    assert_eq!(
        failed.as_ref().and_then(|r| r.get("isError")),
        Some(&serde_json::json!(true))
    );
    assert_eq!(
        failed.as_ref().and_then(|r| r.get("details")),
        Some(&serde_json::json!({}))
    );

    for raw in [
        serde_json::json!("failed"),
        serde_json::json!({"isError":false}),
        Value::Null,
    ] {
        let result = parse(serde_json::json!({
            "type":"tool_execution_end", "toolName":"edit", "isError":true, "result":raw
        }))
        .unwrap();
        assert_eq!(result["isError"], true);
        if raw.is_string() {
            assert_eq!(result["text"], raw);
        }
    }
    let succeeded = parse(serde_json::json!({
        "type": "tool_execution_end",
        "toolCallId": "call_ok",
        "toolName": "edit",
        "result": { "content": [], "details": { "diff": "-1 hello\n+1 hi" } },
        "isError": false
    }));
    assert_eq!(
        succeeded,
        Some(serde_json::json!({ "content": [], "details": { "diff": "-1 hello\n+1 hi" } }))
    );
}

#[test]
fn tool_execution_start_carries_todo_payload() {
    let line = serde_json::json!({
        "type": "tool_execution_start",
        "toolCallId": "tool_3",
        "toolName": "todo",
        "args": {
            "op": "init",
            "list": [
                {"phase": "scaffold", "items": ["scan files", "write code"]}
            ]
        }
    })
    .to_string();
    let mut out = Vec::new();
    parse_pi_family_line(&line, &mut out);
    match &out[0] {
        EngineEvent::Message {
            todos: Some(todos), ..
        } => {
            assert!(todos.replace);
            assert_eq!(todos.items.len(), 2);
            assert_eq!(todos.items[0].content, "scan files");
            assert_eq!(todos.items[0].status, "pending");
            assert_eq!(todos.items[1].content, "write code");
            assert_eq!(todos.items[1].status, "pending");
        }
        _ => panic!("expected tool message with todos"),
    }

    // Non-todo tool args carry no payload.
    let line = serde_json::json!({
        "type": "tool_execution_start",
        "toolCallId": "tool_4",
        "toolName": "bash",
        "args": { "command": "ls" }
    })
    .to_string();
    let mut out = Vec::new();
    parse_pi_family_line(&line, &mut out);
    match &out[0] {
        EngineEvent::Message { todos, .. } => assert!(todos.is_none()),
        _ => panic!("expected tool message"),
    }
}

/// The live path's only reliable todo source for this tool. Two real
/// gaps it covers: the start event carries no `args` for `todo` (so the
/// list would stay stale until the session was reloaded), and a
/// phase-wide `done` names a PHASE, which no task-keyed patch could
/// apply. `abandoned` is omp's own spelling for a dropped task and must
/// not read as still-to-do.
#[test]
fn tool_execution_end_carries_the_authoritative_todo_snapshot() {
    let line = serde_json::json!({
            "type": "tool_execution_end",
            "toolCallId": "tool_5",
            "toolName": "todo",
            "result": {
                "content": [{"type": "text", "text": "Remaining items (1)"}],
                "details": {
                    "phases": [
                        {"name": "scaffold", "tasks": [
                            {"content": "scan files", "status": "completed"},
                            {"content": "write code", "status": "running"}
                        ]},
                        {"name": "verify", "tasks": [
                            {"content": "run tests", "status": "pending"},
                            {"content": "update snapshots", "status": "abandoned"},
                            {"content": "await review", "status": "blocked", "blocker": "waiting on user"}
                        ]}
                    ],
                    "storage": "session"
                }
            }
        })
        .to_string();
    let mut out = Vec::new();
    parse_pi_family_line(&line, &mut out);
    match &out[0] {
        EngineEvent::Message {
            todos: Some(todos),
            patch,
            ..
        } => {
            // A full post-op list, not a delta: it replaces what the row holds.
            assert!(todos.replace);
            assert!(*patch, "must land on the in-flight todo row");
            let seen: Vec<(&str, &str)> = todos
                .items
                .iter()
                .map(|i| (i.content.as_str(), i.status.as_str()))
                .collect();
            assert_eq!(
                seen,
                [
                    ("scan files", "complete"),
                    ("write code", "active"),
                    ("run tests", "pending"),
                    ("update snapshots", "dropped"),
                    ("await review", "blocked"),
                ]
            );
        }
        other => panic!("expected a todo snapshot patch, got {other:?}"),
    }

    // A non-todo tool's result carries no list.
    let line = serde_json::json!({
        "type": "tool_execution_end",
        "toolName": "bash",
        "result": {"content": [{"type": "text", "text": "ok"}]}
    })
    .to_string();
    let mut out = Vec::new();
    parse_pi_family_line(&line, &mut out);
    match &out[0] {
        EngineEvent::Message { todos, .. } => assert!(todos.is_none()),
        other => panic!("expected tool result patch, got {other:?}"),
    }
}

#[test]
fn parallel_write_intents_change_only_display_and_receipts_keep_exact_ids() {
    let mut out = vec![];
    for (id, name, intent) in [
        ("plain", "write", None),
        ("named", "write", Some("Update summary")),
        ("failed", "write", Some("Read instead")),
        ("misleading", "read", Some("write")),
    ] {
        let line = serde_json::json!({
            "type":"tool_execution_start", "toolName":name, "toolCallId":id,
            "args":{"path":id,"content":"updated"}, "intent":intent
        });
        parse_pi_family_line(&line.to_string(), &mut out);
    }
    for (id, name) in [
        ("misleading", "read"),
        ("failed", "write"),
        ("named", "write"),
        ("plain", "write"),
    ] {
        let line = serde_json::json!({
            "type":"tool_execution_end", "toolName":name, "toolCallId":id,
            "isError": id == "failed", "result":{"status":"completed"}
        });
        parse_pi_family_line(&line.to_string(), &mut out);
    }
    assert_eq!(out.len(), 8);
    for (i, (id, label)) in [
        ("plain", "write"),
        ("named", "write · Update summary"),
        ("failed", "write · Read instead"),
        ("misleading", "read · write"),
    ]
    .into_iter()
    .enumerate()
    {
        assert!(matches!(&out[i], EngineEvent::Message {
            text, tool_call_id: Some(call), args: Some(args), patch: false, ..
        } if text == label && call == id && args["path"] == id));
        assert!(matches!(&out[7-i], EngineEvent::Message {
            text, tool_call_id: Some(call), result: Some(result), patch: true, ..
        } if call == id && text == if id == "misleading" { "read" } else { "write" }
            && (result["isError"] == true) == (id == "failed")));
    }
}
