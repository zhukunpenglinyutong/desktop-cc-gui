use super::*;

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_drains_auto_reply_during_partial_write() {
    let _guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    let delta = |s: &str| {
        format!("echo '{{\"type\":\"stream_event\",\"event\":{{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"text_delta\",\"text\":\"{s}\"}}}}}}'\n")
    };
    let body = [
        APPROVAL_INIT,
        APPROVAL_BACKGROUND_TASK,
        APPROVAL_RESULT,
        "dd bs=1 count=1 >/dev/null 2>/dev/null\n",
        "echo '{\"type\":\"system\",\"subtype\":\"background_tasks_changed\",\"tasks\":[]}'\n",
        &delta("OLD-AUTO"),
        APPROVAL_RESULT,
        "read -r rest\n",
        &delta("NEW-ANSWER"),
        APPROVAL_RESULT,
    ]
    .concat();
    let (app, events, old, ws) = start_approval_run("partial-auto", &body, "auto").await;
    eventually(|| position(&events, "done")).await.unwrap();
    interject(&app, &ws, "new", &"x".repeat(512 * 1024), None, None)
        .await
        .unwrap();
    eventually(|| {
        events
            .lock()
            .unwrap()
            .iter()
            .any(|e| e["runId"] == "new" && e["kind"] == "done")
            .then_some(())
    })
    .await
    .unwrap();
    let replies: Vec<_> = events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "delta")
        .map(|e| (e["runId"].clone(), e["data"].clone()))
        .collect();
    assert_eq!(
        replies,
        vec![
            (Value::from(old), Value::from("OLD-AUTO")),
            (Value::from("new"), Value::from("NEW-ANSWER"))
        ]
    );
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_declines_questions_that_have_no_visible_owner() {
    let _guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    for (tag, close) in [("parked-ask", false), ("parked-ask-closed", true)] {
        let body = [
            APPROVAL_INIT,
            APPROVAL_BACKGROUND_TASK,
            APPROVAL_RESULT,
            if close { "exec 0<&-\n" } else { "" },
            r#"echo '{"type":"control_request","parent_tool_use_id":"p","request_id":"ask","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[{"question":"which?"}]}}}'
"#,
            if close { "exec sleep 30\n" } else { APPROVAL_RECORD_REPLY },
        ].concat();
        let (app, events, old, ws) = start_approval_run(tag, &body, "auto").await;
        if close {
            let idx = eventually(|| position(&events, "error"))
                .await
                .expect("failed decline");
            assert_eq!(
                events.lock().unwrap()[idx]["data"],
                "CCGUI_FOLLOWUP_REPLY_FAILED"
            );
            assert!(!app.state::<AppState>().processes.is_awaiting_followup(&old));
        } else {
            let reply = eventually(|| recorded_reply(&ws)).await;
            let _ = engine::interrupt_run(app.state(), old).await;
            let reply = reply.expect("a parked question must not block the CLI");
            assert_eq!(reply["response"]["request_id"], "ask");
            assert_eq!(reply["response"]["response"]["behavior"], "deny");
        }
        assert!(position(&events, "question").is_none());
    }
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn committed_interjection_is_not_reported_as_unsent_on_old_turn_failure() {
    let _guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    for (tag, end) in [
        (
            "queued-error",
            r#"echo '{"type":"result","subtype":"error_during_execution","is_error":true,"result":"old failed","session_id":"bg-1"}'"#,
        ),
        ("queued-eof", "exit 0"),
    ] {
        let body = [
            APPROVAL_INIT, APPROVAL_BACKGROUND_TASK, APPROVAL_RESULT,
            r#"dd bs=1 count=1 > user.json 2>/dev/null
echo '{"type":"system","subtype":"background_tasks_changed","tasks":[]}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"prior"}}}'
echo '{"type":"control_request","request_id":"bg","request":{"subtype":"elicitation"}}'
read -r rest || exit 1
printf '%s' "$rest" >> user.json
read -r control || exit 1
echo "$control" > reply.json
"#,
            end,
        ].concat();
        let (app, events, _, ws) = start_approval_run(tag, &body, "auto").await;
        eventually(|| position(&events, "done")).await.unwrap();
        let text = "x".repeat(512 * 1024);
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            interject(&app, &ws, "new", &text, None, None),
        )
        .await
        .unwrap();
        let received: Value =
            serde_json::from_slice(&std::fs::read(ws.join("user.json")).unwrap()).unwrap();
        assert_eq!(
            received["message"]["content"][0]["text"].as_str(),
            Some(text.as_str())
        );
        assert_eq!(recorded_reply(&ws).unwrap()["response"]["request_id"], "bg");
        assert_eq!(result.unwrap_err(), "CCGUI_FOLLOWUP_DELIVERY_UNKNOWN");
    }
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn control_reply_unblocks_auto_turn_before_interjection_ack() {
    let _guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    let body = [
        APPROVAL_INIT,
        APPROVAL_BACKGROUND_TASK,
        APPROVAL_RESULT,
        r#"dd bs=1 count=1 >/dev/null 2>/dev/null
echo '{"type":"system","subtype":"background_tasks_changed","tasks":[]}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"prior"}}}'
echo '{"type":"control_request","request_id":"bg","request":{"subtype":"elicitation"}}'
read -r rest
read -r control
echo "$control" > reply.json
"#,
        APPROVAL_RESULT,
        r#"echo '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"next"}}}'
"#,
        APPROVAL_RESULT,
    ].concat();
    let (app, events, old, ws) = start_approval_run("auto-control", &body, "auto").await;
    eventually(|| position(&events, "done")).await.unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        interject(&app, &ws, "new", &"x".repeat(512 * 1024), None, None),
    )
    .await
    .expect("old turn blocked by the new frame")
    .unwrap();
    assert_eq!(
        recorded_reply(&ws).unwrap()["response"]["response"]["action"],
        "decline"
    );
    eventually(|| {
        events
            .lock()
            .unwrap()
            .iter()
            .any(|e| e["runId"] == "new" && e["kind"] == "done")
            .then_some(())
    })
    .await
    .unwrap();
    let replies: Vec<_> = events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "delta")
        .map(|e| (e["runId"].clone(), e["data"].clone()))
        .collect();
    assert_eq!(
        replies,
        vec![
            (Value::from(old), Value::from("prior")),
            (Value::from("new"), Value::from("next"))
        ]
    );
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_late_exit_preserves_new_question() {
    let _guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    let body = [
        APPROVAL_INIT,
        "if [ -f second ]; then\n",
        APPROVAL_ASK,
        "read -r reply\nelse\n",
        APPROVAL_RESULT,
        "while [ ! -f release ]; do sleep 0.02; done\nfi\n",
    ]
    .concat();
    let (app, events, old, ws) = start_approval_run("late-exit", &body, "auto").await;
    eventually(|| position(&events, "done")).await.unwrap();
    std::fs::write(ws.join("second"), "").unwrap();
    interject(&app, &ws, "new", "next", None, None)
        .await
        .unwrap();
    eventually(|| position(&events, "question")).await.unwrap();
    let plans = app.state::<AppState>().processes.0.lock().unwrap()["new"]
        .plans
        .clone();
    plans
        .lock()
        .unwrap()
        .insert("new-plan".into(), serde_json::json!({"revision":1}));
    std::fs::write(ws.join("release"), "").unwrap();
    eventually(|| {
        app.state::<AppState>()
            .processes
            .live_run_ids(std::slice::from_ref(&old))
            .is_empty()
            .then_some(())
    })
    .await
    .unwrap();
    assert!(plans.lock().unwrap().contains_key("new-plan"));
    engine::answer_question(app.state(), "new".into(), "bg".into(), None)
        .await
        .unwrap();
    assert!(!events
        .lock()
        .unwrap()
        .iter()
        .any(|e| e["runId"] == old && e["kind"] == "question_settled"));
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_does_not_inherit_stderr() {
    let _guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    let body = [
        APPROVAL_INIT,
        APPROVAL_BACKGROUND_TASK,
        "echo OLD_MARKER >&2\n",
        APPROVAL_RESULT,
        "read -r next\nexit 7\n",
    ]
    .concat();
    let (app, events, _, ws) = start_approval_run("stderr-reset", &body, "auto").await;
    eventually(|| position(&events, "done")).await.unwrap();
    interject(&app, &ws, "new", "next", None, None)
        .await
        .unwrap();
    let idx = eventually(|| position(&events, "error")).await.unwrap();
    let events = events.lock().unwrap();
    assert_eq!(events[idx]["runId"], "new");
    let error = events[idx]["data"].as_str().unwrap();
    assert!(
        error.contains('7') && !error.contains("OLD_MARKER"),
        "{error}"
    );
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_silent_followup_expires_without_resending() {
    let _guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    let body = [
        APPROVAL_INIT,
        "echo \"$prompt\" >> received\nif [ -e second ]; then\n",
        APPROVAL_RESULT,
        "exit 0\nfi\n",
        APPROVAL_BACKGROUND_TASK,
        APPROVAL_RESULT,
        r#"echo '{"type":"system","subtype":"background_tasks_changed","tasks":[]}'
echo '{"type":"assistant","message":{"model":"waiting"}}'
read -r unwanted && echo "$unwanted" >> received
"#,
    ]
    .concat();
    let (app, events, old, ws) = start_approval_run("silent-followup", &body, "auto").await;
    eventually(|| position(&events, "model")).await.unwrap();
    assert!(app.state::<AppState>().processes.is_awaiting_followup(&old));
    for id in ["blocked-a", "blocked-b"] {
        assert_eq!(
            interject(&app, &ws, id, "blocked", None, None)
                .await
                .unwrap_err(),
            "CCGUI_FOLLOWUP_CHANGED"
        );
    }
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(121)).await;
    tokio::time::resume();
    eventually(|| position(&events, "error"))
        .await
        .expect("silent CLI must release the session");
    assert!(!app.state::<AppState>().processes.is_awaiting_followup(&old));
    std::fs::write(ws.join("second"), "").unwrap();
    interject(&app, &ws, "fresh", "retry-now", None, None)
        .await
        .unwrap();
    eventually(|| {
        events
            .lock()
            .unwrap()
            .iter()
            .any(|e| e["runId"] == "fresh" && e["kind"] == "done")
            .then_some(())
    })
    .await
    .unwrap();
    let received = std::fs::read_to_string(ws.join("received")).unwrap();
    assert_eq!(received.lines().count(), 2);
    assert!(!received.contains("blocked"));
    assert_eq!(received.matches("retry-now").count(), 1);
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_progress_extends_wait_and_new_tasks_reopen_input() {
    let _guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    let body = [APPROVAL_INIT, APPROVAL_BACKGROUND_TASK, APPROVAL_RESULT,
        r#"echo '{"type":"system","subtype":"background_tasks_changed","tasks":[]}'
echo '{"type":"system","subtype":"api_retry","attempt":1,"max_retries":8,"retry_delay_ms":180000}'
while [ ! -f reopen ]; do sleep 0.02; done
"#,APPROVAL_BACKGROUND_TASK,
        "echo '{\"type\":\"assistant\",\"message\":{\"model\":\"ready\"}}'\nread -r next\necho \"$next\" > reply.json\n",
        APPROVAL_RESULT].concat();
    let (app, events, old, ws) = start_approval_run("retry-reopen", &body, "auto").await;
    eventually(|| position(&events, "retry")).await.unwrap();
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(181)).await;
    tokio::time::resume();
    std::fs::write(ws.join("reopen"), "").unwrap();
    eventually(|| position(&events, "model"))
        .await
        .expect("backoff must not kill the CLI");
    assert!(app.state::<AppState>().processes.is_awaiting_followup(&old));
    interject(&app, &ws, "new", "after-reopen", None, None)
        .await
        .unwrap();
    assert!(eventually(|| recorded_reply(&ws))
        .await
        .unwrap()
        .to_string()
        .contains("after-reopen"));
    assert!(position(&events, "error").is_none());
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_control_during_write_uses_a_separate_frame() {
    let _guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    let elicit = r#"echo '{"type":"control_request","request_id":"bg","request":{"subtype":"elicitation"}}'
"#;
    for ask in [APPROVAL_ASK, elicit] {
        let body = [
            APPROVAL_INIT,
            APPROVAL_BACKGROUND_TASK,
            APPROVAL_RESULT,
            "dd bs=1 count=1 > user.json 2>/dev/null\n",
            ask,
            "read -r rest\nprintf '%s' \"$rest\" >> user.json\n",
            APPROVAL_RECORD_REPLY,
            APPROVAL_RESULT,
        ]
        .concat();
        let (app, events, _, ws) = start_approval_run("control-in-frame", &body, "auto").await;
        eventually(|| position(&events, "done")).await.unwrap();
        interject(&app, &ws, "next", &"x".repeat(524288), None, None)
            .await
            .unwrap();
        let reply = eventually(|| recorded_reply(&ws)).await.unwrap();
        let user: Value =
            serde_json::from_slice(&std::fs::read(ws.join("user.json")).unwrap()).unwrap();
        assert_eq!(user["type"], "user");
        assert_eq!(reply["response"]["request_id"], "bg");
        let response = &reply["response"]["response"];
        if ask == APPROVAL_ASK {
            assert_eq!(response["behavior"], "deny");
        } else {
            assert_eq!(response["action"], "decline");
        }
        assert!(position(&events, "error").is_none());
    }
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_restarts_on_workspace_mcp_config_change() {
    let _guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    let body = [
        "echo $$ >> launches\n",
        APPROVAL_INIT,
        APPROVAL_BACKGROUND_TASK,
        APPROVAL_RESULT,
        "read -r next\nprintf '%s\\n' \"$next\" > reply.json\n",
        "echo '{\"type\":\"system\",\"subtype\":\"background_tasks_changed\",\"tasks\":[]}'\n",
        APPROVAL_RESULT,
    ]
    .concat();
    let (app, events, _, ws) = start_approval_run("mcp-drift", &body, "auto").await;
    eventually(|| position(&events, "done")).await.unwrap();
    // Mutating workspace .mcp.json must invalidate reuse and spawn a fresh process.
    std::fs::write(
        ws.join(".mcp.json"),
        r#"{"mcpServers":{"qa":{"command":"node","args":["server.js"]}}}"#,
    )
    .unwrap();
    interject(&app, &ws, "after-mcp", "continue", None, None)
        .await
        .unwrap();
    eventually(|| {
        let count = std::fs::read_to_string(ws.join("launches"))
            .ok()?
            .lines()
            .count();
        (count == 2).then_some(count)
    })
    .await
    .expect("workspace .mcp.json change should restart parked Claude");
}
