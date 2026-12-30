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

#[cfg(windows)]
pub(super) const RETRY_FIXTURE: &str = r#"
const fs = require('node:fs');
const send = obj => console.log(JSON.stringify(obj));
const roster = tasks => send({type:'system',subtype:'background_tasks_changed',tasks});
const result = () => send({type:'result',subtype:'success',session_id:'bg-1'});
let first = true;
require('node:readline').createInterface({input:process.stdin}).on('line', line => {
  fs.appendFileSync('prompts', line + '\n');
  if (!first) {
    roster([]);
    fs.writeFileSync('reply.json', line);
    result();
    return;
  }
  first = false;
  send({type:'system',subtype:'init',session_id:'bg-1'});
  roster([{task_id:'a1'}]);
  result();
  roster([]);
  send({type:'system',subtype:'api_retry',attempt:1,max_retries:8,retry_delay_ms:180000});
  const wait = setInterval(() => {
    if (!fs.existsSync('reopen')) return;
    clearInterval(wait);
    roster([{task_id:'a1'}]);
    send({type:'assistant',message:{model:'ready'}});
  }, 20);
});
"#;

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_progress_extends_wait_and_new_tasks_reopen_input() {
    let _guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    #[cfg(unix)]
    let body = [APPROVAL_INIT, APPROVAL_BACKGROUND_TASK, APPROVAL_RESULT,
        r#"echo '{"type":"system","subtype":"background_tasks_changed","tasks":[]}'
echo '{"type":"system","subtype":"api_retry","attempt":1,"max_retries":8,"retry_delay_ms":180000}'
while [ ! -f reopen ]; do sleep 0.02; done
"#,APPROVAL_BACKGROUND_TASK,
        "echo '{\"type\":\"assistant\",\"message\":{\"model\":\"ready\"}}'\nread -r next\necho \"$next\" > reply.json\n",
        APPROVAL_RESULT].concat();
    #[cfg(windows)]
    let body = RETRY_FIXTURE;
    #[cfg(windows)]
    fn recorded_reply(ws: &std::path::Path) -> Option<Value> {
        serde_json::from_slice(&std::fs::read(ws.join("reply.json")).ok()?).ok()
    }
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

// Exercise the public send and control commands against a fresh process for
// every delay. The ready model line is a stdout barrier after the roster.
#[cfg(unix)]
fn stopped_fixture(reverse: bool) -> String {
    let ack = r#"printf '{"type":"control_response","response":{"request_id":"%s","subtype":"success","response":{}}}\n' "$id"
"#;
    let stopped = r#"echo '{"type":"system","subtype":"task_updated","task_id":"a1","tool_use_id":"call","patch":{"status":"killed"}}'
echo '{"type":"system","subtype":"task_notification","task_id":"a1","tool_use_id":"call","status":"stopped"}'
echo '{"type":"system","subtype":"task_notification","task_id":"a1","tool_use_id":"call","status":"stopped"}'
echo '{"type":"system","subtype":"background_tasks_changed","tasks":[]}'
"#;
    [
        APPROVAL_INIT,
        r#"printf '%s\n' "$prompt" >> prompts
echo '{"type":"system","subtype":"task_started","task_id":"a1","tool_use_id":"call","is_backgrounded":true}'
echo '{"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"a1","tool_use_id":"call"}]}'
"#,
        APPROVAL_RESULT,
        r#"read -r request || exit 1
printf '%s\n' "$request" >> requests
id=$(printf '%s' "$request" | sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
"#,
        if reverse { stopped } else { ack },
        if reverse { ack } else { stopped },
        r#"echo '{"type":"assistant","message":{"model":"ready"}}'
while read -r next; do
  printf '%s\n' "$next" >> prompts
  echo '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"next reply"}}}'
  echo '{"type":"result","subtype":"success","session_id":"bg-1","num_turns":1}'
done
"#,
    ].concat()
}

#[cfg(windows)]
fn stopped_fixture(reverse: bool) -> String {
    r#"
const fs = require('node:fs');
const send = obj => console.log(JSON.stringify(obj));
const task = { task_id: 'a1', tool_use_id: 'call' };
let turns = 0;
require('node:readline').createInterface({input:process.stdin}).on('line', line => {
  const frame = JSON.parse(line);
  if (frame.type === 'user') {
    fs.appendFileSync('prompts', line + '\n');
    if (++turns === 1) {
      send({type:'system',subtype:'init',session_id:'bg-1'});
      send({type:'system',subtype:'task_started',...task,is_backgrounded:true});
      send({type:'system',subtype:'background_tasks_changed',tasks:[task]});
    } else {
      send({type:'stream_event',event:{type:'content_block_delta',delta:{type:'text_delta',text:'next reply'}}});
    }
    send({type:'result',subtype:'success',session_id:'bg-1',num_turns:1});
    return;
  }
  fs.appendFileSync('requests', line + '\n');
  const ack = () => send({type:'control_response',response:{request_id:frame.request_id,subtype:'success',response:{}}});
  const reverse = REVERSE;
  if (!reverse) ack();
  send({type:'system',subtype:'task_updated',...task,patch:{status:'killed'}});
  for (let i=0; i<2; ++i) send({type:'system',subtype:'task_notification',...task,status:'stopped'});
  send({type:'system',subtype:'background_tasks_changed',tasks:[]});
  if (reverse) ack();
  send({type:'assistant',message:{model:'ready'}});
});
"#.replace("REVERSE", if reverse { "true" } else { "false" })
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_manual_stop_allows_exactly_one_next_prompt() {
    let _guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    for (reverse, delay) in [
        (false, 0),
        (true, 0),
        (false, 250),
        (false, 1000),
        (false, 3000),
    ] {
        let tag = format!("manual-stop-{reverse}-{delay}");
        let (app, events, old, ws) =
            start_approval_run(&tag, &stopped_fixture(reverse), "auto").await;
        eventually(|| position(&events, "done"))
            .await
            .expect("initial done");
        engine::control_claude_task(
            app.state(),
            "bg-1".into(),
            "a1".into(),
            None,
            true,
            Some("call".into()),
        )
        .await
        .unwrap();
        if !reverse {
            eventually(|| position(&events, "model"))
                .await
                .expect("roster drained");
        }
        if delay > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
        }
        let next = interject(&app, &ws, &tag, "next prompt", None, None)
            .await
            .unwrap();
        assert_ne!(old, next);
        eventually(|| {
            events
                .lock()
                .unwrap()
                .iter()
                .any(|e| e["runId"] == next && e["kind"] == "done")
                .then_some(())
        })
        .await
        .expect("new turn done");
        let prompts = std::fs::read_to_string(ws.join("prompts")).unwrap();
        assert_eq!(prompts.lines().count(), 2, "{tag}");
        assert_eq!(
            prompts
                .lines()
                .filter(|s| s.contains("next prompt"))
                .count(),
            1,
            "{tag}"
        );
        let requests = std::fs::read_to_string(ws.join("requests")).unwrap();
        let frame: Value = serde_json::from_str(&requests).unwrap();
        assert_eq!(
            frame["request"],
            serde_json::json!({"subtype":"stop_task","task_id":"a1"})
        );
        let events = events.lock().unwrap();
        let turns: Vec<_> = events
            .iter()
            .filter_map(|e| match e["kind"].as_str()? {
                kind @ ("done" | "turn_resumed" | "delta" | "error") => Some(kind),
                _ => None,
            })
            .collect();
        assert_eq!(turns, ["done", "delta", "done"], "{tag}");
        assert!(events
            .iter()
            .any(|e| e["runId"] == next && e["data"] == "next reply"));
    }
}
