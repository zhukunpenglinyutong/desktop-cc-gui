use super::*;

// Leave the prompt socket unanswered after receiving the complete request.
// The server can already be executing it, so Stop must reach a second socket.
async fn delayed_receipt(stop: bool) {
    let (listener, port) = bind_mock().await;
    let id = "oc-submission";
    let (core, req, emitter) = fixture(id);
    let registry = Arc::clone(&core.registry);
    let killed = Arc::clone(&registry.get(id).unwrap().killed);
    let turn = tokio::spawn(run_server_turn_with_probe_port(
        core,
        req,
        "ccgui-no-real-opencode-test-binary".into(),
        Arc::new(OpencodeServerState::default()),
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
            let result = super::super::submission::prompt(
                &core, &mut state, &server, "/tmp", "ses_2", &req, &killed,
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
    run_server_turn_with_probe_port(
        core,
        req,
        "ccgui-no-real-opencode-test-binary".into(),
        Arc::new(OpencodeServerState::default()),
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

#[test]
fn v2_prompt_payload_keeps_text_and_files_at_top_level() {
    use super::super::submission::v2_prompt_payload;

    let text_only = v2_prompt_payload("测试提问", Vec::new());
    assert_eq!(text_only, json!({ "text": "测试提问" }));
    assert!(text_only.get("prompt").is_none());
    assert!(text_only.get("files").is_none());

    let with_file = v2_prompt_payload(
        "看图",
        vec![json!({
            "uri": "data:image/png;base64,AA==",
            "source": { "type": "inline" },
        })],
    );
    assert_eq!(
        with_file,
        json!({
            "text": "看图",
            "files": [{
                "uri": "data:image/png;base64,AA==",
                "source": { "type": "inline" },
            }],
        })
    );
}

/// Capture the real HTTP bodies sent by `submission::prompt` over both surfaces:
/// V1 (`prompt_async`, which 1.18.32 resolves to via `probe`) and formal V2
/// (`/api/session/:id/prompt`, used by 2.2.5 / 2.4.0).
#[tokio::test]
async fn prompt_http_bodies_match_v1_and_formal_v2_contracts() {
    const DATA_URL: &str = "data:image/png;base64,AA==";

    for api in [ApiFlavor::V1, ApiFlavor::V2] {
        for with_image in [false, true] {
            let (listener, port) = bind_mock().await;
            let (core, mut req, _emitter) = fixture("http-body");
            req.prompt = "测试提问".to_string();
            if with_image {
                req.images = vec![DATA_URL.to_string()];
            }
            let killed = core.registry.get("http-body").unwrap().killed;
            let server = ServerHandle::from_json(&json!({
                "origin": format!("http://127.0.0.1:{port}"),
                "api": api.as_str(),
            }))
            .unwrap();

            let task = tokio::spawn(async move {
                let mut state = TurnState::new(None);
                super::super::submission::prompt(
                    &core, &mut state, &server, "/tmp", "ses_http", &req, &killed,
                )
                .await
            });

            let (mut socket, _) = listener.accept().await.unwrap();
            let (line, raw_body) = request(&mut socket).await;
            let body: Value = serde_json::from_slice(&raw_body).unwrap();
            match api {
                ApiFlavor::V1 => {
                    assert!(
                        line.starts_with("POST /session/ses_http/prompt_async?"),
                        "{line}"
                    );
                    assert!(line.contains("directory="), "{line}");
                    let mut parts = vec![json!({ "type": "text", "text": "测试提问" })];
                    if with_image {
                        parts.push(json!({
                            "type": "file",
                            "mime": "image/png",
                            "url": DATA_URL,
                        }));
                    }
                    assert_eq!(body, json!({ "parts": parts }));
                    respond_json(&mut socket, "true").await;
                }
                ApiFlavor::V2 => {
                    assert_eq!(line, "POST /api/session/ses_http/prompt HTTP/1.1");
                    let mut expected = json!({ "text": "测试提问" });
                    if with_image {
                        expected["files"] = json!([{
                            "uri": DATA_URL,
                            "source": { "type": "inline" },
                        }]);
                    }
                    assert_eq!(body, expected);
                    assert!(body.get("prompt").is_none());
                    assert!(body.get("resume").is_none());
                    respond_json(&mut socket, "{}").await;
                }
            }
            assert_eq!(task.await.unwrap(), Ok(true));
        }
    }
}
