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
        EngineEvent::PromptSuggestion {
            text: Some("late".into()),
            session_id: None,
        },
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

#[tokio::test]
async fn prompt_prediction_cancelled_while_waiting_for_stdin_never_reaches_peer() {
    // 对端以退出码报告实际收到的帧数，不能用前端是否收到建议来代替。
    let script = r#"
        let count = 0;
        require('node:readline').createInterface({ input: process.stdin })
          .on('line', () => ++count).on('close', () => { process.exitCode = count; });
    "#;
    for fallback in [false, true] {
        let mut child = Command::new("node")
            .args(["-e", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdin = Arc::new(TokioMutex::new(child.stdin.take()));
        let mut server = AppServer::new(stdin.clone(), child.stdout.take().unwrap());
        let lock = stdin.lock().await;
        let killed = AtomicBool::new(false);
        let pending = async {
            let deadline = Instant::now() + Duration::from_secs(3);
            if fallback {
                request_prediction_sample(&mut server, "s", "t", &killed, deadline).await
            } else {
                predict_until(&mut server, "s", "t", &killed, deadline, || true).await
            }
        };
        tokio::pin!(pending);
        tokio::select! {
            biased;
            _ = &mut pending => panic!("应等待写锁"),
            _ = std::future::ready(()) => {}
        }
        killed.store(true, Ordering::SeqCst);
        drop(lock);
        assert!(pending.await.is_none());
        stdin.lock().await.take();
        let status = timeout(Duration::from_secs(5), child.wait())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(status.code(), Some(0), "fallback={fallback}");
    }
}

#[tokio::test]
async fn prompt_prediction_settles_fast_and_acknowledged_turns_once() {
    // 使用独立设置，确保主请求真的发出，不依赖开发机开关。
    let _home = crate::engine::launch_tests::ScratchHome::new();
    let dir = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
    assert!(crate::paths::settings_path().starts_with(&dir));
    std::fs::create_dir_all(crate::paths::app_home()).unwrap();
    std::fs::write(
        crate::paths::settings_path(),
        r#"{"promptSuggestions":true}"#,
    )
    .unwrap();
    let peer = r#"
const send = v => process.stdout.write(JSON.stringify(v) + '\n');
const threadId = 'thread-123', turn = {id:'t',status:'completed'};
require('node:readline').createInterface({input:process.stdin}).on('line', line => {
  const {id,method} = JSON.parse(line);
  if (method === 'initialize') return send({id,result:{}});
  if (method === 'config/read') return send({id,result:{config:{model_provider:null}}});
  if (method === 'thread/resume') return send({id,result:{modelProvider:'openai',thread:{id:threadId}}});
  if (method === 'turn/start') {
    const ack = () => send({id,result:{turn}});
    if (process.argv[1] === 'first') ack();
    if (process.argv[1] !== 'unknown') send({method:'turn/started',params:{threadId,turn}});
    send({method:'turn/completed',params:{threadId,turn}});
    if (process.argv[1] !== 'first') ack();
    return;
  }
  if (method !== 'thread/prediction/request') throw new Error(method);
  send({id,result:{}});
  send({method:'thread/prediction/updated',params:{threadId,sourceTurnId:'t',result:{type:'completed',text:'next'}}});
});
"#;
    for order in ["last", "first", "unknown"] {
        let (mut core, registry, emitter) = test_core();
        core.prompt_suggestions = true;
        registry.allow_prompt_suggestions(&core.run_id, true);
        let killed = registry.get(&core.run_id).unwrap().killed;
        let mut req = compact_request();
        req.native_compact = false;
        req.prompt = "test".into();
        let mut command = Command::new("node");
        command.args(["-e", peer, order]);
        let mut spawned = spawn_app_server(&mut command, &req.workspace).unwrap();
        let mut state = TurnState::new(req.session_id.clone());
        let mut view = TurnView::default();
        let result = timeout(
            Duration::from_secs(8),
            handshake_and_turn(
                &mut spawned.server,
                &core,
                &mut state,
                &mut view,
                &req,
                &killed,
                None,
            ),
        )
        .await;
        teardown(&mut spawned.child).await;
        result.unwrap().unwrap();
        assert_eq!(
            registry.prediction(&core.run_id).is_some(),
            order != "unknown"
        );
        let events = flushed(&core, &emitter);
        let done = events.iter().filter(|(kind, _)| kind == "done").count();
        assert_eq!(done, usize::from(order != "unknown"), "{order}");
        let suggestions: Vec<_> = events
            .iter()
            .filter(|(kind, _)| kind == "prompt_suggestion")
            .map(|(_, data)| data["text"].as_str())
            .collect();
        if order == "unknown" {
            assert!(suggestions.is_empty());
        } else {
            assert_eq!(suggestions, [Some("next")], "{order}");
        }
    }
}
