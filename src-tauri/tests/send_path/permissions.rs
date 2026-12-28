use super::*;

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn claude_tool_permission_round_trips_through_stdin() {
    let _env_guard = TestEnv::preserve(ENV_LOCK.lock().unwrap());
    let home = temp_home("claude-approval");
    let bin_dir = home.join("bin");
    let workspace = home.join("ws");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let bin = bin_dir.join("claude");
    std::fs::write(&bin, r#"#!/bin/sh
read -r prompt
echo '{"type":"system","subtype":"init","session_id":"fake-approval"}'
echo '{"type":"control_request","request_id":"approve","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"pwd"}}}'
echo '{"type":"control_request","request_id":"deny","request":{"subtype":"can_use_tool","tool_name":"Glob","tool_use_id":"glob-request","input":{"pattern":"*.txt"}}}'
read -r allow
printf '%s
' "$allow" > allow.json
read -r deny
printf '%s
' "$deny" > deny.json
echo '{"type":"control_request","request_id":"cancel","request":{"subtype":"can_use_tool","tool_name":"Read","input":{"file_path":"/tmp/example"}}}'
echo '{"type":"control_cancel_request","request_id":"cancel"}'
echo '{"type":"control_request","request_id":"expire","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"pwd"}}}'
read -r expire
printf '%s\n' "$expire" > expire.json
echo '{"type":"control_request","request_id":"unfinished","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"pwd"}}}'
echo '{"type":"result","subtype":"success","session_id":"fake-approval","permission_denials":[{"tool_name":"Glob","tool_use_id":"glob-request","tool_input":{"path":"/tmp/request"}},{"tool_name":"Read","tool_use_id":"independent","tool_input":{"file_path":"/tmp/other"}},{"tool_name":"Glob","tool_input":{"path":"/tmp/no-id"}}],"usage":{"input_tokens":1,"output_tokens":1}}'
"#).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("PATH", format!("{}:/usr/bin:/bin", bin_dir.display()));
    let (app, events) = build_app(&home);
    let result = engine::send_message(
        app.state(),
        "claude".into(),
        workspace.to_string_lossy().into(),
        None,
        "check permissions".into(),
        Vec::new(),
        None,
        None,
        None,
        None,
        Some("auto".into()),
        None,
        None,
        None,
        None,
        None, // send_source
    )
    .await
    .unwrap();
    let wait_for = |kind: &'static str, id: Option<&'static str>| {
        let events = Arc::clone(&events);
        async move {
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                if let Some(event) = events
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|event| {
                        event["kind"] == kind
                            && id.is_none_or(|id| event["data"]["requestId"] == id)
                    })
                    .cloned()
                {
                    return event;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "missing {kind} {id:?}"
                );
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        }
    };
    let ask = wait_for("question", Some("approve")).await;
    assert_eq!(
        ask["data"]["permission"],
        serde_json::json!({
            "toolName": "Bash", "input": { "command": "pwd" },
        })
    );
    let denied_ask = wait_for("question", Some("deny")).await;
    assert_eq!(denied_ask["data"]["toolUseId"], "glob-request");
    let run = result.run_id;
    assert!(engine::answer_question(
        app.state(),
        run.clone(),
        "approve".into(),
        Some(serde_json::json!({ "decision": "allow", "updatedInput": {} })),
    )
    .await
    .is_err());
    let (first, second) = tokio::join!(
        engine::answer_question(
            app.state(),
            run.clone(),
            "approve".into(),
            Some(serde_json::json!({ "decision": "allow" }))
        ),
        engine::answer_question(
            app.state(),
            run.clone(),
            "approve".into(),
            Some(serde_json::json!({ "decision": "allow" }))
        ),
    );
    assert_ne!(first.is_ok(), second.is_ok());
    let allowed = wait_for("question_settled", Some("approve")).await;
    assert_eq!(
        allowed["data"],
        serde_json::json!({ "requestId": "approve", "decision": "allow" })
    );
    engine::answer_question(app.state(), run.clone(), "deny".into(), None)
        .await
        .unwrap();
    wait_for("question_settled", Some("cancel")).await;
    assert!(engine::answer_question(
        app.state(),
        run.clone(),
        "cancel".into(),
        Some(serde_json::json!({ "decision": "allow" })),
    )
    .await
    .is_err());
    wait_for("question", Some("expire")).await;
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(301)).await;
    tokio::time::resume();
    let expired = wait_for("question_settled", Some("expire")).await;
    assert_eq!(
        expired["data"],
        serde_json::json!({ "requestId": "expire" })
    );
    wait_for("question_settled", Some("unfinished")).await;
    wait_for("done", None).await;
    let frame = |file| -> Value {
        serde_json::from_str(&std::fs::read_to_string(workspace.join(file)).unwrap()).unwrap()
    };
    assert_eq!(
        frame("allow.json")["response"]["response"],
        serde_json::json!({
            "behavior": "allow", "updatedInput": { "command": "pwd" },
        })
    );
    // The model acts on the deny text: a user refusal must not read like a
    // timeout, and neither may pretend the other happened.
    let user_denied = frame("deny.json")["response"]["response"].clone();
    assert_eq!(user_denied["behavior"], "deny");
    assert_eq!(
        user_denied["message"],
        "The user denied permission for this Glob call."
    );
    let timed_out = frame("expire.json")["response"]["response"].clone();
    assert_eq!(timed_out["behavior"], "deny");
    assert!(
        timed_out["message"].as_str().is_some_and(
            |m| m.starts_with("Nobody answered the permission prompt for this Bash call")
        ),
        "{timed_out}"
    );
    let events = events.lock().unwrap();
    let denials: Vec<_> = events
        .iter()
        .filter(|event| event["kind"] == "permission_denied")
        .map(|event| &event["data"]["toolUseId"])
        .collect();
    assert_eq!(
        denials,
        vec![&serde_json::json!("independent"), &Value::Null]
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| {
                event["kind"] == "question_settled" && event["data"]["requestId"] == "approve"
            })
            .count(),
        1
    );
}

/// CodeBuddy only offers AskUserQuestion to a stream-json host that declared
/// the capability in `initialize`, and reads replies as `{allowed,
/// updatedInput}` with string answers. A skip is its native `_action:
/// "skip_question"`; even if the CLI still reports the question in
/// `permission_denials`, no "permission required" card may appear.
#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn approval_pending_at_parked_done_still_gets_a_reply() {
    let _env_guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    let body = [
        APPROVAL_INIT,
        APPROVAL_BACKGROUND_TASK,
        APPROVAL_ASK,
        APPROVAL_RESULT,
        APPROVAL_RECORD_REPLY,
    ]
    .concat();
    let (app, events, run, workspace) =
        start_approval_run("approval-bg-before", &body, "auto").await;
    eventually(|| position(&events, "done"))
        .await
        .expect("done");
    let reply = eventually(|| recorded_reply(&workspace)).await;
    let _ = engine::interrupt_run(app.state(), run).await;
    let reply = reply.expect("the parked CLI must receive a reply");
    assert_eq!(reply["response"]["request_id"], "bg");
    assert_unshown_deny(&reply);
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn approval_after_parked_done_is_denied_without_a_card() {
    let _env_guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    let body = [
        APPROVAL_INIT,
        APPROVAL_BACKGROUND_TASK,
        APPROVAL_RESULT,
        "sleep 1\n",
        APPROVAL_ASK,
        APPROVAL_RECORD_REPLY,
    ]
    .concat();
    let (app, events, run, workspace) =
        start_approval_run("approval-bg-after", &body, "auto").await;
    eventually(|| position(&events, "done"))
        .await
        .expect("done");
    let reply = eventually(|| recorded_reply(&workspace)).await;
    let _ = engine::interrupt_run(app.state(), run).await;
    assert_unshown_deny(&reply.expect("the parked CLI must receive a reply"));
    assert!(position(&events, "question").is_none());
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn plan_exit_is_not_offered_as_a_one_off_tool_approval() {
    let _env_guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    let body = [APPROVAL_INIT, APPROVAL_PLAN_EXIT, APPROVAL_RECORD_REPLY].concat();
    let (app, events, run, workspace) = start_approval_run("approval-plan", &body, "plan").await;
    let reply = eventually(|| recorded_reply(&workspace)).await;
    let _ = engine::interrupt_run(app.state(), run).await;
    assert_unshown_deny(&reply.expect("the CLI must receive a reply"));
    assert!(position(&events, "question").is_none());
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn pending_approval_reports_awaiting_user_until_decided() {
    let _env_guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    let second_request = APPROVAL_ASK.replace(r#""request_id":"bg""#, r#""request_id":"bg-2""#);
    let body = [
        APPROVAL_INIT,
        APPROVAL_ASK,
        &second_request,
        "read -r first_reply\n",
        APPROVAL_RECORD_REPLY,
    ]
    .concat();
    let (app, events, run, _workspace) =
        start_approval_run("approval-activity", &body, "auto").await;
    eventually(|| {
        events
            .lock()
            .unwrap()
            .iter()
            .any(|event| event["kind"] == "question" && event["data"]["requestId"] == "bg-2")
            .then_some(())
    })
    .await
    .expect("both approvals pending");
    let waiting =
        serde_json::to_value(engine::run_activity(vec![run.clone()]).await.unwrap()).unwrap();
    engine::answer_question(
        app.state(),
        run.clone(),
        "bg".into(),
        Some(serde_json::json!({ "decision": "allow" })),
    )
    .await
    .unwrap();
    eventually(|| position(&events, "question_settled"))
        .await
        .expect("settled");
    let between =
        serde_json::to_value(engine::run_activity(vec![run.clone()]).await.unwrap()).unwrap();
    engine::answer_question(app.state(), run.clone(), "bg-2".into(), None)
        .await
        .unwrap();
    assert_eq!(between[0]["awaitingUser"], true);
    let after =
        serde_json::to_value(engine::run_activity(vec![run.clone()]).await.unwrap()).unwrap();
    let _ = engine::interrupt_run(app.state(), run).await;
    assert_eq!(
        waiting[0]["awaitingUser"], true,
        "waiting for the user is not reported"
    );
    assert_eq!(after[0]["awaitingUser"], false);
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn approval_write_failure_does_not_report_an_accepted_decision() {
    let _env_guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    let body = [
        APPROVAL_INIT,
        "exec 0<&-\n",
        APPROVAL_ASK,
        "while [ ! -f reply.json ]; do sleep 0.02; done\n",
        APPROVAL_RESULT,
    ]
    .concat();
    let (app, events, run, workspace) =
        start_approval_run("approval-stdin-closed", &body, "auto").await;
    eventually(|| position(&events, "question"))
        .await
        .expect("approval");
    let error = engine::answer_question(
        app.state(),
        run.clone(),
        "bg".into(),
        Some(serde_json::json!({ "decision": "allow" })),
    )
    .await
    .expect_err("writing to a closed stdin must fail");
    assert!(error.contains("write to the session's stdin"), "{error}");
    assert!(position(&events, "question_settled").is_none());
    std::fs::write(workspace.join("reply.json"), []).unwrap();
    eventually(|| position(&events, "done"))
        .await
        .expect("done");
    let captured = events.lock().unwrap();
    let settled = captured
        .iter()
        .find(|e| e["kind"] == "question_settled")
        .expect("exit settles the failed approval");
    assert_eq!(settled["data"], serde_json::json!({ "requestId": "bg" }));
    assert!(
        captured
            .iter()
            .position(|e| e["kind"] == "question_settled")
            < captured.iter().position(|e| e["kind"] == "done")
    );
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn approval_failed_parked_deny_settles_and_ends_the_run() {
    let _env_guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    let body = [
        APPROVAL_INIT,
        APPROVAL_BACKGROUND_TASK,
        "exec 0<&-\n",
        APPROVAL_ASK,
        APPROVAL_RESULT,
        "sleep 30\n",
    ]
    .concat();
    let (app, events, run, _) =
        start_approval_run("approval-parked-stdin-closed", &body, "auto").await;
    eventually(|| position(&events, "error"))
        .await
        .expect("failed deny is surfaced");
    let captured = events.lock().unwrap();
    let settled = captured
        .iter()
        .find(|e| e["kind"] == "question_settled")
        .expect("failed deny cancels the outstanding approval");
    assert_eq!(settled["data"], serde_json::json!({ "requestId": "bg" }));
    assert!(captured.iter().all(|e| e["kind"] != "done"));
    drop(captured);
    eventually(|| {
        (!app
            .state::<AppState>()
            .processes
            .0
            .lock()
            .unwrap()
            .contains_key(&run))
        .then_some(())
    })
    .await
    .expect("failed parked run no longer registered");
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn codex_manual_approval_uses_native_rpc_id_and_expires_without_consent() {
    use std::os::unix::fs::PermissionsExt;

    let _env_guard = TestEnv::preserve(ENV_LOCK.lock().unwrap());
    let home = temp_home("codex-manual");
    let bin_dir = home.join("bin");
    let workspace = home.join("ws");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let bin = bin_dir.join("codex");
    std::fs::write(&bin, r#"#!/bin/sh
read -r init
echo '{"id":1,"result":{}}'
read -r thread
echo '{"id":2,"result":{"thread":{"id":"fake-codex"},"sandbox":{"type":"readOnly"},"approvalPolicy":"on-request","approvalsReviewer":"user"}}'
read -r turn
echo '{"id":3,"result":{"turn":{"id":"turn"}}}'
echo '{"id":0,"method":"item/commandExecution/requestApproval","params":{"threadId":"fake-codex","turnId":"turn","itemId":"one","command":"echo check","cwd":"/tmp"}}'
read -r reply
printf '%s\n' "$reply" > reply.json
echo '{"id":"timeout","method":"item/commandExecution/requestApproval","params":{"threadId":"fake-codex","turnId":"turn","itemId":"two","command":"echo timeout","cwd":"/tmp"}}'
read -r expired
printf '%s\n' "$expired" > expired.json
echo '{"method":"turn/completed","params":{"threadId":"fake-codex","turn":{"id":"turn","status":"completed"}}}'
"#).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("PATH", format!("{}:/usr/bin:/bin", bin_dir.display()));
    let (app, events) = build_app(&home);
    let result = engine::send_message(
        app.state(),
        "codex".into(),
        workspace.to_string_lossy().into(),
        None,
        "check".into(),
        Vec::new(),
        None,
        None,
        None,
        None,
        Some("manual".into()),
        None,
        None,
        None,
        None,
        None, // send_source
    )
    .await
    .unwrap();
    let request = |item: &str| {
        events
            .lock()
            .unwrap()
            .iter()
            .find(|e| e["kind"] == "question" && e["data"]["toolUseId"] == item)
            .and_then(|e| e["data"]["requestId"].as_str().map(str::to_owned))
    };
    let id = eventually(|| request("one"))
        .await
        .expect("command approval");
    assert!(id.starts_with("codex-approval-"));
    engine::answer_question(
        app.state(),
        result.run_id.clone(),
        id,
        Some(serde_json::json!({"decision":"allow"})),
    )
    .await
    .unwrap();
    let expired = eventually(|| request("two"))
        .await
        .expect("second approval");
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(301)).await;
    tokio::time::resume();
    eventually(|| position(&events, "done"))
        .await
        .expect("completion after timeout");
    let first = recorded_reply(&workspace).unwrap();
    assert_eq!(first["id"], 0);
    assert_eq!(first["result"], serde_json::json!({"decision":"accept"}));
    let second: Value =
        serde_json::from_str(&std::fs::read_to_string(workspace.join("expired.json")).unwrap())
            .unwrap();
    assert_eq!(second["id"], "timeout");
    assert_eq!(second["result"], serde_json::json!({"decision":"decline"}));
    assert!(events
        .lock()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "question_settled"
            && e["data"] == serde_json::json!({"requestId":expired})));
    assert!(engine::answer_question(
        app.state(),
        result.run_id,
        expired,
        Some(serde_json::json!({"decision":"allow"})),
    )
    .await
    .is_err());
    drop(app);
    let _ = std::fs::remove_dir_all(home);
}
