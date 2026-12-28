use super::*;

#[tokio::test]
async fn prompt_prediction_handles_notification_before_or_after_ack() {
    for before in [true, false] {
        let script = format!(
            r#"
            require('readline').createInterface({{ input: process.stdin }}).once('line', line => {{
                const request = JSON.parse(line);
                const prediction = {{ method: 'thread/prediction/updated', params: {{
                    threadId: request.params.threadId, sourceTurnId: request.params.sourceTurnId,
                    result: {{ type: 'completed', text: 'next prompt' }}
                }} }};
                const ack = {{ id: request.id, result: {{}} }};
                for (const value of {order}) console.log(JSON.stringify(value));
            }});
        "#,
            order = if before {
                "[prediction, ack]"
            } else {
                "[ack, prediction]"
            }
        );
        let mut child = Command::new("node")
            .arg("-e")
            .arg(script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdin = Arc::new(TokioMutex::new(child.stdin.take()));
        let mut server = AppServer::new(stdin, child.stdout.take().unwrap());
        let text = request_prediction(
            &mut server,
            "s1",
            "t1",
            &Arc::new(AtomicBool::new(false)),
            || true,
        )
        .await;
        assert_eq!(text.as_deref(), Some("next prompt"));
        teardown(&mut child).await;
    }
}

#[tokio::test]
async fn unsupported_prompt_prediction_is_not_a_chat_error() {
    let script = r#"require('readline').createInterface({ input: process.stdin }).on('line', line => {
        const request = JSON.parse(line);
        console.log(JSON.stringify({ id: request.id, error: { code: -32601, message: 'Method not found' } }));
    });"#;
    let mut child = Command::new("node")
        .arg("-e")
        .arg(script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let stdin = Arc::new(TokioMutex::new(child.stdin.take()));
    let mut server = AppServer::new(stdin, child.stdout.take().unwrap());
    assert_eq!(
        request_prediction(
            &mut server,
            "s1",
            "t1",
            &Arc::new(AtomicBool::new(false)),
            || true
        )
        .await,
        None
    );
    teardown(&mut child).await;
}

#[tokio::test]
async fn prompt_prediction_model_errors_do_not_trigger_another_model_call() {
    let script = r#"require('readline').createInterface({ input: process.stdin }).on('line', line => {
        const request = JSON.parse(line);
        if (request.method === 'thread/prediction/request') {
            console.log(JSON.stringify({ id: request.id, error: { code: -32000, message: 'model error' } }));
        } else {
            console.log(JSON.stringify({ id: request.id, result: { sourceTurnId: 't1', text: 'must not retry' } }));
        }
    });"#;
    let mut child = Command::new("node")
        .arg("-e")
        .arg(script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let stdin = Arc::new(TokioMutex::new(child.stdin.take()));
    let mut server = AppServer::new(stdin, child.stdout.take().unwrap());
    assert_eq!(
        request_prediction(
            &mut server,
            "s1",
            "t1",
            &Arc::new(AtomicBool::new(false)),
            || true
        )
        .await,
        None
    );
    teardown(&mut child).await;
}

#[tokio::test]
async fn prompt_prediction_rechecks_settings_before_request_and_fallback() {
    let script = r#"require('readline').createInterface({ input: process.stdin }).on('line', line => {
        const request = JSON.parse(line);
        console.log(JSON.stringify({ id: request.id, error: { code: -32601, message: 'not implemented yet' } }));
    });"#;
    // 关闭发生在回复结束前，或发生在主请求与备用采样之间。
    for initially_enabled in [false, true] {
        let mut child = Command::new("node")
            .arg("-e")
            .arg(script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdin = Arc::new(TokioMutex::new(child.stdin.take()));
        let mut server = AppServer::new(stdin, child.stdout.take().unwrap());
        let enabled = AtomicBool::new(initially_enabled);
        let killed = Arc::new(AtomicBool::new(false));
        let first_id = server.next_id;
        let text = request_prediction(&mut server, "s1", "t1", &killed, || {
            enabled.swap(false, Ordering::SeqCst)
        })
        .await;
        assert_eq!(server.next_id - first_id, u64::from(initially_enabled));
        assert_eq!(text, None);
        assert!(!killed.load(Ordering::SeqCst));
        teardown(&mut child).await;
    }
}

#[tokio::test]
async fn prompt_prediction_fallback_requires_matching_source_turn() {
    let script = r#"require('readline').createInterface({ input: process.stdin }).on('line', line => {
        const request = JSON.parse(line);
        if (request.method === 'thread/prediction/request') {
            console.log(JSON.stringify({ id: request.id, error: { code: -32601, message: 'not implemented yet' } }));
        } else if (request.method === 'thread/sample' && request.params.threadId === 's1'
            && request.params.expectedTurnId === 't1' && request.params.disableMcp === true
            && request.params.interruptOnCancel === true && request.params.stream === false) {
            console.log(JSON.stringify({ id: request.id, result: {
                sourceTurnId: process.argv[1] || undefined, text: 'next prompt'
            } }));
        } else {
            console.log(JSON.stringify({ id: request.id, error: { code: -32600, message: 'bad request' } }));
        }
    });"#;
    for (source, expected) in [("t1", Some("next prompt")), ("other", None), ("", None)] {
        let mut child = Command::new("node")
            .arg("-e")
            .arg(script)
            .arg(source)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdin = Arc::new(TokioMutex::new(child.stdin.take()));
        let mut server = AppServer::new(stdin, child.stdout.take().unwrap());
        let killed = Arc::new(AtomicBool::new(false));
        let text = request_prediction(&mut server, "s1", "t1", &killed, || true).await;
        assert_eq!(text.as_deref(), expected);
        teardown(&mut child).await;
    }
}

#[tokio::test]
async fn prediction_requires_completion_of_the_current_turn() {
    let (core, _, emitter) = test_core();
    let mut state = TurnState::new(Some("s".into()));
    let mut view = TurnView {
        thread_id: Some("s".into()),
        turn_id: Some("current".into()),
        ..Default::default()
    };
    for status in ["completed", "failed"] {
        let old = json!({"method":"turn/completed","params":{
            "threadId":"s","turn":{"id":"old","status":status}
        }});
        assert!(matches!(
            route(&core, &mut state, &mut view, &old),
            Handled::Ignore
        ));
        assert!(!view.prediction_eligible);
    }
    assert!(flushed(&core, &emitter).is_empty());
    let missing_id = json!({"method":"turn/completed","params":{
        "threadId":"s","turn":{"status":"completed"}
    }});
    assert!(matches!(
        route(&core, &mut state, &mut view, &missing_id),
        Handled::Ended
    ));
    assert!(!view.prediction_eligible);
    let current = json!({"method":"turn/completed","params":{
        "threadId":"s","turn":{"id":"current","status":"completed"}
    }});
    assert!(matches!(
        route(&core, &mut state, &mut view, &current),
        Handled::Ended
    ));
    assert!(view.prediction_eligible);
}

#[tokio::test]
async fn codex_prediction_revocation_is_final_for_an_active_turn() {
    let (mut core, registry, emitter) = test_core();
    core.prompt_suggestions = true;
    registry.allow_prompt_suggestions(&core.run_id, true);
    let mut state = TurnState::new(Some("s".into()));
    registry.cancel_predictions();
    // Opening the setting again must only affect later sends.
    registry.allow_prompt_suggestions("next", true);
    let owner = registry.get(&core.run_id).unwrap();
    assert!(!core.complete_for_prediction(&mut state, None, &owner.killed));
    assert!(state.saw_done);
    core.dispatch_event(
        &mut state,
        EngineEvent::PromptSuggestion(Some("late".into())),
    );
    let events = flushed(&core, &emitter);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, "done");
}

#[tokio::test]
async fn prediction_settles_pending_questions_before_done() {
    let (mut core, registry, emitter) = test_core();
    core.prompt_suggestions = true;
    registry.allow_prompt_suggestions(&core.run_id, true);
    let old = registry.get(&core.run_id).unwrap();
    old.questions
        .lock()
        .unwrap()
        .insert("card".into(), json!({}));
    let mut state = TurnState::new(Some("s".into()));
    assert!(core.complete_for_prediction(&mut state, None, &old.killed));
    assert!(old.questions.lock().unwrap().is_empty());
    let events = flushed(&core, &emitter);
    assert_eq!(
        events.iter().map(|e| e.0.as_str()).collect::<Vec<_>>(),
        ["question_settled", "done"]
    );
}

#[tokio::test]
async fn prediction_cleanup_leaves_the_next_turn_questions_intact() {
    let (mut core, registry, _) = test_core();
    core.prompt_suggestions = true;
    registry.allow_prompt_suggestions(&core.run_id, true);
    let old = registry.get(&core.run_id).unwrap();
    let mut state = TurnState::new(Some("session".into()));
    assert!(core.complete_for_prediction(&mut state, None, &old.killed));
    let next = ChildEntry {
        run_id: "new-run".into(),
        pid: old.pid + 1,
        questions: Arc::new(Mutex::new(HashMap::new())),
        ..old.clone()
    };
    next.questions
        .lock()
        .unwrap()
        .insert("new-card".into(), json!({}));
    registry.insert("new-run".into(), next.clone());
    registry.insert_alias("session".into(), next);
    settle(
        &core,
        &mut state,
        &TurnView::default(),
        Ok(()),
        &old.killed,
        old.pid,
        Some("session".into()),
    )
    .await;
    assert_eq!(registry.take_questions("new-run"), ["new-card"]);
    assert!(registry.get(&core.run_id).is_none());
}

#[tokio::test]
async fn prediction_sample_declines_server_requests_without_deadlocking() {
    let script = r#"
        let sampleId = null;
        require('readline').createInterface({ input: process.stdin }).on('line', line => {
            const msg = JSON.parse(line);
            if (msg.method === 'thread/prediction/request') {
                console.log(JSON.stringify({ id: msg.id, error: { code: -32601, message: 'not implemented yet' } }));
            } else if (msg.method === 'thread/sample') {
                sampleId = msg.id;
                console.log(JSON.stringify({ id: 'srv-1', method: 'item/commandExecution/requestApproval', params: {} }));
            } else if (msg.id === 'srv-1' && msg.result && msg.result.decision === 'decline') {
                console.log(JSON.stringify({ id: sampleId, result: { sourceTurnId: 't1', text: 'declined safely' } }));
            }
        });
    "#;
    let mut child = Command::new("node")
        .arg("-e")
        .arg(script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let stdin = Arc::new(TokioMutex::new(child.stdin.take()));
    let mut server = AppServer::new(stdin, child.stdout.take().unwrap());
    assert_eq!(
        request_prediction(
            &mut server,
            "s1",
            "t1",
            &Arc::new(AtomicBool::new(false)),
            || true
        )
        .await
        .as_deref(),
        Some("declined safely")
    );
    teardown(&mut child).await;
}

#[tokio::test]
async fn stale_prediction_cannot_settle_a_same_id_successor() {
    let (mut core, registry, emitter) = test_core();
    core.prompt_suggestions = true;
    let old = registry.get(&core.run_id).unwrap();
    let next = ChildEntry {
        pid: old.pid + 1,
        killed: Arc::default(),
        questions: Arc::default(),
        ..old.clone()
    };
    next.questions
        .lock()
        .unwrap()
        .insert("new-card".into(), json!({}));
    registry.insert(core.run_id.clone(), next);
    registry.allow_prompt_suggestions(&core.run_id, true);
    let mut state = TurnState::new(None);
    assert!(!core.complete_for_prediction(&mut state, None, &old.killed));
    assert!(flushed(&core, &emitter).is_empty());
    assert_eq!(registry.active_run_count(), 1);
    assert_eq!(registry.take_questions(&core.run_id), ["new-card"]);
}
