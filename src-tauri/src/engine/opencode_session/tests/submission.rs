use super::*;

#[tokio::test]
async fn cancel_during_submit_keeps_unknown_turn_guarded() {
    let mut run = ManagedTurn::start(ApiFlavor::V1, json!({"mode":"pending"})).await;
    run.turn.abort();
    assert!((&mut run.turn).await.unwrap_err().is_cancelled());
    assert!(run.registry.get("managed").is_none());
    assert!(run.registry.get("ses_mock1").is_none());
    run.assert_blocked().await;
    assert_eq!(stats(&run.handle).await["aborts"], 0);
    run.recover().await;
}

#[tokio::test]
async fn failed_abort_keeps_update_blocked() {
    for (api, abort) in [
        (ApiFlavor::V1, "refuse"),
        (ApiFlavor::V1, "timeout"),
        (ApiFlavor::V1, "disconnect"),
        (ApiFlavor::V2, "refuse"),
    ] {
        let mut run = ManagedTurn::start(api, json!({"abort":abort})).await;
        assert!(run.registry.kill("managed"));
        run.finish().await;
        assert!(events(&run.emitter)
            .iter()
            .any(|(k, v)| k == "error" && v == "CCGUI_OPENCODE_STOP_UNCONFIRMED"));
        run.assert_blocked().await;
        assert_eq!(stats(&run.handle).await["aborts"], 1);
        run.recover().await;
    }
}

#[tokio::test]
async fn confirmed_abort_or_rejection_needs_no_reconciliation() {
    for (api, mode) in [
        (ApiFlavor::V1, "reject"),
        (ApiFlavor::V1, "idle"),
        (ApiFlavor::V1, "lost"),
        (ApiFlavor::V2, "lost"),
    ] {
        let mut run = ManagedTurn::start(api, json!({"mode":mode})).await;
        run.finish().await;
        assert_eq!(run.state.update_requires_stop(run.bin.selected()), Ok(true));
        let report = stats(&run.handle).await;
        assert_eq!(report["checks"], 0);
        assert_eq!(report["aborts"], u32::from(mode == "lost"));
        run.state.kill_spawned();
    }
}

// Leave the prompt socket unanswered after receiving the complete request.
// The server can already be executing it, so Stop must reach a second socket.
async fn delayed_receipt(stop: bool) {
    let (listener, port) = bind_mock().await;
    let id = "oc-submission";
    let (core, req, emitter) = fixture(id);
    let registry = Arc::clone(&core.registry);
    let killed = Arc::clone(&registry.get(id).unwrap().killed);
    let server = Arc::new(OpencodeServerState::default());
    let turn = tokio::spawn(run_server_turn_with_probe_port(
        core,
        req,
        "ccgui-no-real-opencode-test-binary".into(),
        server.clone(),
        server.try_begin_turn().unwrap(),
        killed,
        4_000_000_201,
        port,
    ));
    let mut _stream = None;
    let _pending = loop {
        let (mut socket, _) = listener.accept().await.unwrap();
        let (line, _) = request(&mut socket).await;
        if line.starts_with("POST /session/ses_mock1/prompt_async") {
            break socket;
        }
        if !setup_request(&mut socket, &line).await {
            assert!(line.starts_with("GET /config"), "{line}");
            respond_json(&mut socket, "{}").await;
        }
        if line.starts_with("GET /event") {
            _stream = Some(socket);
        }
    };

    if stop {
        assert!(registry.kill(id));
    }
    let (mut socket, _) = listener.accept().await.unwrap();
    let (line, _) = request(&mut socket).await;
    assert!(line.starts_with("POST /session/ses_mock1/abort?"), "{line}");
    respond_json(&mut socket, "true").await;
    turn.await.unwrap();
    assert!(registry.get(id).is_none());
    assert!(registry.get("ses_mock1").is_none());
    let kinds = events(&emitter);
    assert_eq!(
        kinds
            .iter()
            .filter(|(k, _)| k == "done" || k == "error")
            .count(),
        1
    );
    assert!(
        kinds
            .iter()
            .any(|(k, _)| k == if stop { "done" } else { "error" }),
        "{kinds:?}"
    );
}

#[tokio::test]
async fn stop_interrupts_prompt_while_waiting_for_receipt() {
    tokio::time::timeout(Duration::from_secs(4), delayed_receipt(true))
        .await
        .expect("the prompt response must not block Stop");
}

#[tokio::test]
async fn timeout_interrupts_prompt_before_releasing_the_session() {
    tokio::time::timeout(Duration::from_secs(15), delayed_receipt(false))
        .await
        .expect("an ambiguous submission cannot be abandoned");
}

#[tokio::test]
async fn v2_lost_receipt_interrupts_only_the_owning_run() {
    for reassigned in [false, true] {
        let (listener, port) = bind_mock().await;
        let (core, req, emitter) = fixture("current");
        let killed = core.registry.get("current").unwrap().killed;
        let owner = if reassigned {
            fixture("successor").0.registry.get("successor").unwrap()
        } else {
            core.registry.get("current").unwrap()
        };
        core.registry.insert_alias("ses_2".into(), owner);
        let server = ServerHandle::from_json(&json!({
            "origin": format!("http://127.0.0.1:{port}"), "api": "v2",
        }))
        .unwrap();
        let task = tokio::spawn(async move {
            let mut state = TurnState::new(Some("ses_2".into()));
            let mut view = TurnView::default();
            let lifecycle = OpencodeServerState::default();
            let result = super::super::submission::prompt(
                &core, &mut state, &mut view, &lifecycle, &server, "/tmp", "ses_2", &req, &killed,
            )
            .await;
            core.sink.flush();
            result
        });
        let (mut socket, _) = listener.accept().await.unwrap();
        let (line, _) = request(&mut socket).await;
        assert!(
            line.starts_with("POST /api/session/ses_2/prompt "),
            "{line}"
        );
        drop(socket); // Request received, no response.
        if reassigned {
            tokio::select! {
                _ = listener.accept() => panic!("must not interrupt a successor"),
                result = task => assert_eq!(result.unwrap(), Ok(false)),
            }
            assert!(events(&emitter)
                .iter()
                .any(|(kind, message)| kind == "error"
                    && message == "CCGUI_OPENCODE_STOP_UNCONFIRMED"));
        } else {
            let (mut socket, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept())
                .await
                .unwrap()
                .unwrap();
            let (line, _) = request(&mut socket).await;
            assert!(
                line.starts_with("POST /api/session/ses_2/interrupt "),
                "{line}"
            );
            respond_json(&mut socket, "true").await;
            assert!(task
                .await
                .unwrap()
                .unwrap_err()
                .starts_with("CCGUI_OPENCODE_RECEIPT_LOST"));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn rejected_resend_cannot_broadcast_a_terminal_for_another_clients_session() {
    let (core, mut req, emitter) = fixture("rejected");
    let registry = core.registry.clone();
    let launch = registry.get("rejected").unwrap();
    let mut owner = fixture("owner").0.registry.get("owner").unwrap();
    owner.pid += 1;
    registry.insert_alias("ses_busy".into(), owner);
    req.session_id = Some("ses_busy".into());
    let server = Arc::new(OpencodeServerState::default());
    run_server_turn_with_probe_port(
        core,
        req,
        "ccgui-no-real-opencode-test-binary".into(),
        server.clone(),
        server.try_begin_turn().unwrap(),
        launch.killed,
        launch.pid,
        0,
    )
    .await;
    assert_eq!(registry.get("ses_busy").unwrap().run_id, "owner");
    assert!(registry.get("rejected").is_none());
    assert_eq!(
        events(&emitter),
        vec![("error".into(), json!("CCGUI_OPENCODE_SESSION_BUSY"))]
    );
    let batch: Value = serde_json::from_str(&emitter.0.lock().unwrap()[0]).unwrap();
    let error = batch.get(0).unwrap_or(&batch);
    assert_eq!(error["runId"], "rejected");
    assert!(error["sessionId"].is_null());
}

#[tokio::test(start_paused = true)]
async fn immediate_resend_waits_for_previous_stop_and_claims_the_session() {
    let (core, _, _) = fixture("next");
    let next = core.registry.get("next").unwrap();
    let previous = fixture("previous").0.registry.get("previous").unwrap();
    let previous_pid = previous.pid;
    let previous_killed = previous.killed.clone();
    core.registry.insert_alias("ses_2".into(), previous);
    assert_eq!(
        super::super::submission::claim_session(&core, "ses_2", &next.killed).await,
        Err("CCGUI_OPENCODE_SESSION_BUSY".into())
    );
    previous_killed.store(true, Ordering::SeqCst);
    let registry = Arc::clone(&core.registry);
    let release = tokio::spawn(async move {
        tokio::time::sleep(KILL_POLL).await;
        assert_eq!(registry.get("ses_2").unwrap().run_id, "previous");
        registry.remove_if_pid("ses_2", previous_pid);
    });
    assert!(
        super::super::submission::claim_session(&core, "ses_2", &next.killed)
            .await
            .unwrap()
    );
    release.await.unwrap();
    let owner = core.registry.get("ses_2").unwrap();
    assert_eq!(owner.run_id, "next");
    assert!(Arc::ptr_eq(&owner.killed, &next.killed));
}
