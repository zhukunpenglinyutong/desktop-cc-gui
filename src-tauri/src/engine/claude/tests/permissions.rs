use super::super::*;

#[test]
fn tool_result_permission_denial_surfaces_path() {
    let line = serde_json::json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [{
                "type": "tool_result",
                "tool_use_id": "toolu_1",
                "is_error": true,
                "content": [{
                    "type": "text",
                    "text": "Claude requested permissions to read from C:\\dev\\frontend, but you haven't granted it yet."
                }]
            }]
        }
    })
    .to_string();
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(&line, &mut out);
    assert_eq!(
        out.len(),
        2,
        "the denial card plus the call's activity settle marker"
    );
    assert!(matches!(
        &out[1],
        EngineEvent::ToolSettled { tool_call_id: Some(id), .. } if id == "toolu_1"
    ));
    match &out[0] {
        EngineEvent::PermissionDenied {
            tool,
            path,
            message,
            ..
        } => {
            assert_eq!(*tool, None);
            assert_eq!(path.as_deref(), Some(r"C:\dev\frontend"));
            assert!(message.contains("requested permissions"));
        }
        _ => panic!("expected permission denial"),
    }
}

#[test]
fn tool_result_denial_resolves_path_from_tool_input() {
    let engine = ClaudeEngine::new();
    let start = serde_json::json!({
        "type": "stream_event",
        "event": {
            "type": "content_block_start",
            "index": 0,
            "content_block": { "type": "tool_use", "id": "toolu_9", "name": "Read", "input": {} }
        }
    })
    .to_string();
    let delta = serde_json::json!({
        "type": "stream_event",
        "event": {
            "type": "content_block_delta",
            "index": 0,
            "delta": { "type": "input_json_delta", "partial_json": "{\"file_path\":\"/etc/hosts\"}" }
        }
    })
    .to_string();
    let stop = serde_json::json!({
        "type": "stream_event",
        "event": { "type": "content_block_stop", "index": 0 }
    })
    .to_string();
    // Pathless denial text: nothing for extract_absolute_path to find.
    let denial = serde_json::json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [{
                "type": "tool_result",
                "tool_use_id": "toolu_9",
                "is_error": true,
                "content": "Claude requested permissions to read this file, but you haven't granted it yet."
            }]
        }
    })
    .to_string();
    let mut out = Vec::new();
    for line in [&start, &delta, &stop, &denial] {
        engine.parse_line(line, &mut out);
    }
    let denial = out
        .iter()
        .find(|e| matches!(e, EngineEvent::PermissionDenied { .. }))
        .expect("expected permission denial");
    match denial {
        EngineEvent::PermissionDenied {
            tool,
            path,
            tool_use_id,
            ..
        } => {
            assert_eq!(tool.as_deref(), Some("Read"));
            assert_eq!(path.as_deref(), Some("/etc/hosts"));
            assert_eq!(tool_use_id.as_deref(), Some("toolu_9"));
        }
        _ => unreachable!(),
    }
}

#[test]
fn tool_result_non_error_and_non_denial_stay_silent() {
    for (is_error, text) in [
        (
            false,
            "Claude requested permissions to read from /etc, but you haven't granted it yet.",
        ),
        (true, "file not found: /tmp/missing.txt"),
        (true, "mv: /tmp/a: Permission denied"),
        (true, "permission denied: docker"),
        (
            true,
            "Exit code 1\nThe operation requires approval outside workspace",
        ),
        (
            true,
            "Exit code 1\nClaude requested permissions to run Bash, but you haven't granted it yet.",
        ),
    ] {
        let line = serde_json::json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": "toolu_1",
                    "is_error": is_error,
                    "content": text
                }]
            }
        })
        .to_string();
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(&line, &mut out);
        // Nothing for the timeline: only the activity marker that ends the call.
        assert!(
            matches!(
                &out[..],
                [EngineEvent::ToolSettled { tool_call_id: Some(id), .. }] if id == "toolu_1"
            ),
            "is_error={is_error} text={text} out={out:?}"
        );
    }
}

#[test]
fn failed_tool_result_ends_the_call_in_run_activity() {
    // A failing command comes back as an is_error tool_result (real
    // transcripts: "Exit code 1\n…"). The timeline skips it, but the
    // run-activity panel must not keep listing the call as running.
    let engine = ClaudeEngine::new();
    let id = "claude-failed-tool-activity";
    let lines = [
        serde_json::json!({"type": "stream_event", "event": {"type": "message_start", "message": {}}}),
        serde_json::json!({"type": "stream_event", "event": {
            "type": "content_block_start", "index": 0,
            "content_block": {"type": "tool_use", "id": "toolu_f", "name": "Bash", "input": {}}
        }}),
        serde_json::json!({"type": "stream_event", "event": {
            "type": "content_block_delta", "index": 0,
            "delta": {"type": "input_json_delta", "partial_json": "{\"command\":\"pnpm test\"}"}
        }}),
        serde_json::json!({"type": "stream_event", "event": {"type": "content_block_stop", "index": 0}}),
        serde_json::json!({"type": "stream_event", "event": {"type": "message_stop"}}),
    ];
    let feed = |line: &Value| {
        let mut out = Vec::new();
        engine.parse_line(&line.to_string(), &mut out);
        for event in &out {
            crate::engine::activity::observe(id, "claude", event);
        }
    };
    for line in &lines {
        feed(line);
    }
    let running = crate::engine::activity::snapshot(&[id.to_string()]);
    assert_eq!(running[0].tools.len(), 1, "the command is running");
    feed(
        &serde_json::json!({"type": "user", "message": {"role": "user", "content": [{
            "type": "tool_result", "tool_use_id": "toolu_f", "is_error": true,
            "content": "Exit code 1\nFAIL"
        }]}}),
    );
    let settled = crate::engine::activity::snapshot(&[id.to_string()]);
    crate::engine::activity::end(id);
    assert!(
        settled[0].tools.is_empty(),
        "a failed command is no longer running"
    );
}

#[test]
fn successful_tool_output_with_permission_language_reaches_the_tool_row() {
    let text = "permission denied and requires approval are examples in this file";
    let line = serde_json::json!({
        "type": "user",
        "message": { "content": [{
            "type": "tool_result",
            "tool_use_id": "toolu_1",
            "is_error": false,
            "content": text
        }] }
    })
    .to_string();
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(&line, &mut out);
    assert!(
        matches!(
            out.as_slice(),
            [EngineEvent::Message {
                patch: true,
                tool_call_id: Some(id),
                result: Some(Value::String(result)),
                ..
            }] if id == "toolu_1" && result == text
        ),
        "{out:?}"
    );
}

#[test]
fn result_permission_denials_emit_structured_events() {
    let line = serde_json::json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "session_id": "s-1",
        "permission_denials": [{
            "tool_name": "Read",
            "tool_use_id": "toolu_1",
            "tool_input": { "file_path": "/Users/x/secrets/key.pem" }
        }]
    })
    .to_string();
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(&line, &mut out);
    assert_eq!(out.len(), 2);
    match &out[0] {
        // The same call's mid-turn copy carries this id too: the
        // frontend matches the two by it.
        EngineEvent::PermissionDenied {
            tool,
            path,
            tool_use_id,
            ..
        } => {
            assert_eq!(tool.as_deref(), Some("Read"));
            assert_eq!(path.as_deref(), Some("/Users/x/secrets/key.pem"));
            assert_eq!(tool_use_id.as_deref(), Some("toolu_1"));
        }
        _ => panic!("expected permission denial"),
    }
    assert!(matches!(out[1], EngineEvent::Done { .. }));
}

/// A declined AskUserQuestion is the user's answer, not a grantable
/// permission. CodeBuddy 2.179 lists it in `permission_denials` (shape
/// copied from a real run) and its mid-turn result reads "Permission
/// denied by SDK"; neither may raise a "permission required" card.
#[test]
fn declined_question_never_surfaces_as_permission_denial() {
    let engine = ClaudeEngine::new();
    let start = serde_json::json!({
        "type": "stream_event",
        "event": {
            "type": "content_block_start",
            "index": 0,
            "content_block": {
                "type": "tool_use", "id": "call_ask_1", "name": "AskUserQuestion", "input": {}
            }
        }
    })
    .to_string();
    let stop = serde_json::json!({
        "type": "stream_event",
        "event": { "type": "content_block_stop", "index": 0 }
    })
    .to_string();
    let declined = serde_json::json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [{
                "type": "tool_result",
                "tool_use_id": "call_ask_1",
                "is_error": true,
                "content": [{ "type": "text", "text": "Permission denied by SDK" }]
            }]
        }
    })
    .to_string();
    let result = serde_json::json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "session_id": "s-1",
        "permission_denials": [{
            "tool_name": "AskUserQuestion",
            "tool_use_id": "call_ask_1",
            "tool_input": { "questions": [{ "question": "Which color?", "header": "Color" }] }
        }]
    })
    .to_string();
    let mut out = Vec::new();
    for line in [&start, &stop, &declined, &result] {
        engine.parse_line(line, &mut out);
    }
    assert!(
        !out.iter()
            .any(|e| matches!(e, EngineEvent::PermissionDenied { .. })),
        "declined question surfaced as a permission denial: {out:?}"
    );
    assert!(matches!(out.last(), Some(EngineEvent::Done { .. })));
}

#[test]
fn extract_absolute_path_handles_windows_and_posix() {
    assert_eq!(
        extract_absolute_path("read from C:\\dev\\proj, but"),
        Some(r"C:\dev\proj".to_string())
    );
    assert_eq!(
        extract_absolute_path("write to \"/etc/hosts\"."),
        Some("/etc/hosts".to_string())
    );
    assert_eq!(extract_absolute_path("no path here"), None);
}
