use super::*;

/// End-to-end against the configured local host (skipped by default):
/// `cargo test --lib dsh_session -- --ignored --nocapture`.
/// Proves the full chain: ensure host → workspace/session → prompt →
/// assistantStream deltas → done, with session + usage events present.
#[tokio::test]
#[ignore = "needs a running dsh host at the configured origin"]
async fn streams_a_live_host_turn() {
    let emitter = Arc::new(CollectingEmitter(StdMutex::new(Vec::new())));
    let sink = EventSink::new(emitter.clone());
    let core = TurnCore {
        sink,
        registry: Arc::new(ProcessRegistry::default()),
        engine_id: "dsh".to_string(),
        run_id: "test-run".to_string(),
        db: None,
        followup: None,
    };
    let req = SendRequest {
        session_id: None,
        workspace: std::env::temp_dir(),
        prompt: "用一句话回答：1+1等于几？".to_string(),
        prompt_contributions: Vec::new(),
        native_compact: false,
        images: Vec::new(),
        model: None,
        effort: None,
        service_tier: None,
        permission: None,
        additional_dirs: Vec::new(),
        provider_id: None,
        computer_use: None,
        memory_bot: None,
        allowed_tools: None,
        no_tools: false,
        workspace_extensions: false,
    };
    run_host_turn(
        core,
        req,
        Arc::new(crate::dsh_host::DshHostState::default()),
        Arc::new(AtomicBool::new(false)),
        4_000_000_001,
    )
    .await;

    let events = emitter.0.lock().unwrap().clone();
    for raw in &events {
        println!("event: {raw}");
    }
    assert!(!events.is_empty(), "no events flushed");
    // The sink batches each flush as a JSON array of events.
    let mut kinds: Vec<(String, Value)> = Vec::new();
    for raw in &events {
        let flushed: Value = serde_json::from_str(raw).expect("flushed batch must be JSON");
        let batch = flushed.as_array().cloned().unwrap_or_else(|| vec![flushed]);
        for value in batch {
            kinds.push((
                value
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                value.get("data").cloned().unwrap_or(Value::Null),
            ));
        }
    }
    let session = kinds
        .iter()
        .find(|(kind, _)| kind == "session")
        .map(|(_, data)| data.as_str().unwrap_or("").to_string());
    let session = session.expect("session id must be announced");
    assert!(
        session.starts_with("session-"),
        "unexpected session id {session}"
    );
    let deltas: String = kinds
        .iter()
        .filter(|(kind, _)| kind == "delta")
        .filter_map(|(_, data)| data.as_str())
        .collect();
    assert!(!deltas.trim().is_empty(), "no streamed deltas: {kinds:?}");
    assert!(
        kinds.iter().any(|(kind, _)| kind == "done"),
        "turn never settled: {kinds:?}"
    );
    assert!(
        !kinds.iter().any(|(kind, _)| kind == "error"),
        "unexpected error event: {kinds:?}"
    );
}

/// Resume + tools: turn 2 reuses turn 1's session id (codemoss passes it
/// back as `session_id`), runs a tool, and projects a tool row plus its
/// result patch. Same live-host gate as `streams_a_live_host_turn`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs a running dsh host at the configured origin"]
async fn resumes_session_and_streams_tool_rows() {
    let run = |session_id: Option<String>, prompt: &str| {
        let prompt = prompt.to_string();
        async move {
            let emitter = Arc::new(CollectingEmitter(StdMutex::new(Vec::new())));
            let core = TurnCore {
                sink: EventSink::new(emitter.clone()),
                registry: Arc::new(ProcessRegistry::default()),
                engine_id: "dsh".to_string(),
                run_id: "test-run".to_string(),
                db: None,
                followup: None,
            };
            let req = SendRequest {
                session_id,
                workspace: std::env::temp_dir(),
                prompt,
                prompt_contributions: Vec::new(),
                native_compact: false,
                images: Vec::new(),
                model: None,
                effort: None,
                service_tier: None,
                permission: None,
                additional_dirs: Vec::new(),
                provider_id: None,
                computer_use: None,
                memory_bot: None,
                allowed_tools: None,
                no_tools: false,
                workspace_extensions: false,
            };
            run_host_turn(
                core,
                req,
                Arc::new(crate::dsh_host::DshHostState::default()),
                Arc::new(AtomicBool::new(false)),
                4_000_000_002,
            )
            .await;
            let events = emitter.0.lock().unwrap().clone();
            let kinds = collect_kinds(&events);
            (kinds, announced_session(&events))
        }
    };

    let (kinds1, session_id) = run(None, "用一句话回答：天空为什么是蓝色的？").await;
    assert!(
        !session_id.is_empty(),
        "turn 1 announced no session: {kinds1:?}"
    );
    assert!(
        !kinds1.iter().any(|(kind, _)| kind == "error"),
        "turn 1 errored: {kinds1:?}"
    );

    // Resume: every payload must carry the session id from the first
    // event on (TurnState preseeded), and the tool row must stream.
    let (kinds2, session_id2) = run(
        Some(session_id.clone()),
        "请用 bash 工具执行命令 echo codemoss-stream-check，然后告诉我输出内容。",
    )
    .await;
    assert_eq!(
        session_id2, session_id,
        "resumed turn changed the session id"
    );
    assert!(
        kinds2.iter().any(|(kind, data)| kind == "message"
            && data.get("role").and_then(Value::as_str) == Some("tool")),
        "no tool row streamed: {kinds2:?}"
    );
    assert!(
        kinds2.iter().any(|(kind, data)| kind == "message"
            && data.get("patch").and_then(Value::as_bool) == Some(true)
            && data.get("result").is_some()),
        "no tool result patch: {kinds2:?}"
    );
    assert!(kinds2.iter().any(|(kind, _)| kind == "done"), "{kinds2:?}");
    assert!(
        !kinds2.iter().any(|(kind, _)| kind == "error"),
        "turn 2 errored: {kinds2:?}"
    );
}
