use super::super::*;

#[test]
fn stream_message_boundaries_open_and_close_the_generation_window() {
    let engine = ClaudeEngine::new();
    let start = serde_json::json!({
        "type": "stream_event",
        // The CLI's pre-stream wait is not part of the decode window.
        "ttft_ms": 5000,
        "event": { "type": "message_start", "message": { "id": "msg_1" } }
    })
    .to_string();
    let stop = serde_json::json!({
        "type": "stream_event",
        "event": { "type": "message_stop" }
    })
    .to_string();
    let mut out = Vec::new();
    engine.parse_line(&start, &mut out);
    engine.parse_line(&stop, &mut out);
    assert_eq!(out.len(), 2);
    assert!(matches!(&out[0], EngineEvent::Generation { active: true }));
    assert!(matches!(&out[1], EngineEvent::Generation { active: false }));
}

#[test]
fn tool_use_block_start_emits_tool_message() {
    let line = serde_json::json!({
        "type": "stream_event",
        "event": {
            "type": "content_block_start",
            "index": 1,
            "content_block": { "type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {} }
        }
    })
    .to_string();
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(&line, &mut out);
    assert_eq!(out.len(), 2);
    assert!(matches!(
        &out[0],
        EngineEvent::Block {
            kind: Some("tool_input")
        }
    ));
    match &out[1] {
        EngineEvent::Message {
            role,
            text,
            args,
            tool_call_id,
            ..
        } => {
            assert_eq!(role, "tool");
            assert_eq!(text, "Bash");
            assert!(args.is_none());
            assert_eq!(tool_call_id.as_deref(), Some("toolu_1"));
        }
        _ => panic!("expected tool message"),
    }
}

#[test]
fn tool_use_input_json_delta_patches_args() {
    let engine = ClaudeEngine::new();
    let start = serde_json::json!({
        "type": "stream_event",
        "event": {
            "type": "content_block_start",
            "index": 1,
            "content_block": { "type": "tool_use", "id": "toolu_1", "name": "Read", "input": {} }
        }
    })
    .to_string();
    let delta = serde_json::json!({
        "type": "stream_event",
        "event": {
            "type": "content_block_delta",
            "index": 1,
            "delta": { "type": "input_json_delta", "partial_json": "{\"file_path\":\"src/a.ts\"}" }
        }
    })
    .to_string();
    let stop = serde_json::json!({
        "type": "stream_event",
        "event": { "type": "content_block_stop", "index": 1 }
    })
    .to_string();
    let mut out = Vec::new();
    engine.parse_line(&start, &mut out);
    engine.parse_line(&delta, &mut out);
    assert_eq!(out.len(), 2, "block marker + name-only tool row");
    out.clear();
    engine.parse_line(&stop, &mut out);
    assert_eq!(out.len(), 2);
    assert!(matches!(&out[0], EngineEvent::Block { kind: None }));
    match &out[1] {
        EngineEvent::Message {
            text,
            path,
            args,
            patch,
            tool_call_id,
            ..
        } => {
            assert_eq!(text, "Read");
            assert_eq!(path.as_deref(), Some("src/a.ts"));
            assert_eq!(args, &Some(serde_json::json!({"file_path": "src/a.ts"})));
            assert!(*patch);
            assert_eq!(tool_call_id.as_deref(), Some("toolu_1"));
        }
        _ => panic!("expected patched tool message"),
    }
}

#[test]
fn tool_result_is_attributed_via_tool_use_id() {
    let engine = ClaudeEngine::new();
    let start = serde_json::json!({
        "type": "stream_event",
        "event": {
            "type": "content_block_start",
            "index": 0,
            "content_block": { "type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {} }
        }
    })
    .to_string();
    let user = serde_json::json!({
        "type": "user",
        "message": {
            "content": [
                { "type": "tool_result", "tool_use_id": "toolu_1", "content": "On branch main" }
            ]
        }
    })
    .to_string();
    let mut out = Vec::new();
    engine.parse_line(&start, &mut out);
    out.clear();
    engine.parse_line(&user, &mut out);
    let patch = out
        .iter()
        .find(|e| {
            matches!(
                e,
                EngineEvent::Message {
                    patch: true,
                    result: Some(_),
                    ..
                }
            )
        })
        .expect("expected a tool result patch");
    match patch {
        EngineEvent::Message {
            text,
            result,
            patch,
            tool_call_id,
            ..
        } => {
            assert_eq!(text, "Bash");
            assert_eq!(result, &Some(serde_json::json!("On branch main")));
            assert!(*patch);
            assert_eq!(tool_call_id.as_deref(), Some("toolu_1"));
        }
        _ => unreachable!(),
    }
}

/// Live wire: TaskCreate and TaskGet both answer with a `toolUseResult`
/// of `{task:{id,subject,...}}`. Only the creation names a new todo id;
/// reading a task must not patch the list (it used to reset it to pending).
#[test]
fn task_create_result_carries_the_id_and_task_get_patches_nothing() {
    let engine = ClaudeEngine::new();
    let start = |id: &str, name: &str| {
        serde_json::json!({
            "type": "stream_event",
            "event": {
                "type": "content_block_start",
                "index": 0,
                "content_block": { "type": "tool_use", "id": id, "name": name, "input": {} }
            }
        })
        .to_string()
    };
    let answer = |id: &str, envelope: Value, text: &str| {
        serde_json::json!({
            "type": "user",
            "message": { "content": [
                { "type": "tool_result", "tool_use_id": id, "content": text }
            ]},
            "toolUseResult": envelope
        })
        .to_string()
    };
    let result_todos = |out: &[EngineEvent]| {
        out.iter()
            .find_map(|e| match e {
                EngineEvent::Message {
                    patch: true,
                    result: Some(_),
                    todos,
                    ..
                } => Some(todos.clone()),
                _ => None,
            })
            .expect("expected a tool result patch")
    };

    let mut out = Vec::new();
    engine.parse_line(&start("toolu_c", "TaskCreate"), &mut out);
    out.clear();
    engine.parse_line(
        &answer(
            "toolu_c",
            serde_json::json!({"task": {"id": "1", "subject": "A"}}),
            "Task #1 created successfully: A",
        ),
        &mut out,
    );
    let created = result_todos(&out).expect("TaskCreate result is a todo fact");
    assert_eq!(created.items[0].id.as_deref(), Some("1"));
    assert_eq!(created.items[0].content, "A");

    out.clear();
    engine.parse_line(&start("toolu_g", "TaskGet"), &mut out);
    out.clear();
    engine.parse_line(
        &answer(
            "toolu_g",
            serde_json::json!({"task": {"id": "1", "subject": "A", "description": "",
                "status": "completed", "blocks": [], "blockedBy": []}}),
            "Task #1: A\nStatus: completed\nDescription: ",
        ),
        &mut out,
    );
    assert!(
        result_todos(&out).is_none(),
        "TaskGet must not patch the todo list"
    );
}

#[test]
fn api_retry_system_event_reports_progress_without_settling() {
    let line = serde_json::json!({
        "type": "system",
        "subtype": "api_retry",
        "attempt": 3,
        "max_retries": 10,
        "retry_delay_ms": 9560,
        "error_status": 529,
        "error": "overloaded",
        "session_id": "s-1"
    })
    .to_string();
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(&line, &mut out);
    assert_eq!(out.len(), 2);
    match &out[1] {
        EngineEvent::Retry {
            attempt,
            max,
            message,
        } => {
            assert_eq!((*attempt, *max), (3, 10));
            assert!(message.contains("529"), "{message}");
            assert!(message.contains("9.6s"), "{message}");
        }
        other => panic!("expected retry progress, got {other:?}"),
    }
}

#[test]
fn api_retry_without_status_falls_back_to_error_text() {
    let line = serde_json::json!({
        "type": "system",
        "subtype": "api_retry",
        "attempt": 1,
        "max_retries": 10,
        "retry_delay_ms": 1000,
        "error_status": null,
        "error": "unknown"
    })
    .to_string();
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(&line, &mut out);
    match &out[0] {
        EngineEvent::Retry { message, .. } => {
            assert!(message.starts_with("API error;"), "{message}")
        }
        other => panic!("expected retry progress, got {other:?}"),
    }
}

#[test]
fn text_block_start_emits_only_the_activity_marker() {
    let line = serde_json::json!({
        "type": "stream_event",
        "event": {
            "type": "content_block_start",
            "index": 0,
            "content_block": { "type": "text", "text": "" }
        }
    })
    .to_string();
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(&line, &mut out);
    // No timeline content, only the run-activity marker.
    assert_eq!(out.len(), 1);
    assert!(matches!(&out[0], EngineEvent::Block { kind: Some("text") }));
}

#[test]
fn thinking_block_start_marks_silent_thinking() {
    let line = serde_json::json!({
        "type": "stream_event",
        "event": {
            "type": "content_block_start",
            "index": 0,
            "content_block": { "type": "thinking", "thinking": "" }
        }
    })
    .to_string();
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(&line, &mut out);
    assert_eq!(out.len(), 1);
    assert!(matches!(
        &out[0],
        EngineEvent::Block {
            kind: Some("thinking")
        }
    ));
}
