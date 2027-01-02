use super::*;

async fn parked_claude() -> (RunContext, TurnState) {
    parked_claude_with(false).await
}

async fn parked_claude_with(prompt_suggestions: bool) -> (RunContext, TurnState) {
    let registry = Arc::new(ProcessRegistry::default());
    // Windows sort 会改变多帧的先后，使用无缓冲的原样回显。
    let mut child = tokio::process::Command::new("node")
        .args(["-e", "process.stdin.pipe(process.stdout)"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let pid = child.id().unwrap();
    let mut entry = ChildEntry {
        child: None,
        pid,
        run_id: "old".into(),
        killed: Arc::default(),
        reader_abort: Arc::default(),
        stdin: Some(Arc::new(TokioMutex::new(child.stdin.take()))),
        questions: Arc::default(),
        plans: Arc::default(),
    };
    let killed = Arc::clone(&entry.killed);
    registry.insert("old".into(), entry.clone());
    registry.rekey("old", "session".into());
    entry.run_id = "new".into();
    entry.killed = Arc::default();
    entry.pid = 0;
    entry.stdin = None;
    registry.insert("new".into(), entry);
    let ctx = RunContext {
        core: TurnCore {
            prompt_suggestions,
            sink: event_sink::EventSink::new(Arc::new(CollectingEmitter::default())),
            registry,
            engine_id: "claude".into(),
            run_id: "old".into(),
            db: None,
            followup: Some(test_followup_prefs()),
        },
        engine_impl: Box::new(claude::ClaudeEngine::new()),
        pid,
        preassigned_session_id: Some("session".into()),
        initial_model: None,
        comparison_model: None,
        initial_effort: None,
        child: Arc::new(TokioMutex::new(child)),
        killed,
        cleanup_files: Vec::new(),
        mcp_restore: None,
        stderr_buf: Arc::default(),
        stdout_plain_buf: Arc::default(),
        #[cfg(windows)]
        _tree_guard: None,
    };
    let mut state = TurnState::new(Some("session".into()));
    ctx.core
        .dispatch_event(&mut state, EngineEvent::BackgroundTasks { pending: 1 });
    ctx.core.dispatch_event(
        &mut state,
        EngineEvent::Done {
            session_id: None,
            usage: None,
        },
    );
    (ctx, state)
}

async fn submit_parked(
    ctx: &mut RunContext,
    state: &mut TurnState,
    payload: Option<String>,
) -> Result<bool, String> {
    let registry = Arc::clone(&ctx.core.registry);
    let parked = registry.awaiting_followup("session").unwrap();
    let send = deliver_to_idle_followup(&registry, &parked, "new", payload, None);
    let accept = async {
        let request = state.followup_rx.take().unwrap().await.unwrap();
        let mut request = reader::stage_claude_frame(request).await;
        let result = reader::accept_claude_turn(ctx, state, &mut request, false).await;
        request.reply.send(result).unwrap();
    };
    tokio::join!(send, accept).0
}

#[tokio::test]
async fn followup_prediction_needs_launch_capability_and_current_user_send() {
    let (off, _) = parked_claude_with(false).await;
    let off_waiting = off
        .core
        .registry
        .awaiting_followup("session")
        .expect("off-initialized run parks");
    assert!(!off_waiting.prompt_suggestions);
    assert_eq!(followup_prompt_suggestions(&off_waiting, Some(7)), None);

    let (on, _) = parked_claude_with(true).await;
    let on_waiting = on
        .core
        .registry
        .awaiting_followup("session")
        .expect("on-initialized run parks");
    assert!(on_waiting.prompt_suggestions);
    assert_eq!(followup_prompt_suggestions(&on_waiting, Some(7)), Some(7));
    assert_eq!(followup_prompt_suggestions(&on_waiting, None), None);
}

#[tokio::test]
async fn send_during_idle_followup_is_written_to_the_live_process() {
    use tokio::io::AsyncReadExt;
    let (mut ctx, mut state) = parked_claude().await;
    let payload = r#"{"type":"user"}"#;
    assert!(submit_parked(&mut ctx, &mut state, Some(payload.into()))
        .await
        .unwrap());
    assert_eq!(ctx.core.run_id, "new");
    assert!(!ctx.core.registry.is_awaiting_followup("old"));
    assert!(!ctx.core.registry.kill("old"));
    assert_eq!(ctx.core.registry.get("session").unwrap().run_id, "new");
    ctx.core.registry.close_stdin("new");
    let mut echoed = String::new();
    let mut stdout = ctx.child.lock().await.stdout.take().unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(20),
        stdout.read_to_string(&mut echoed),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(echoed.trim(), payload);
}

#[tokio::test]
async fn send_with_drifted_settings_kills_the_idle_process_and_falls_back() {
    let (mut ctx, mut state) = parked_claude().await;
    let mut prefs = test_followup_prefs();
    prefs.signature = Some([1; 32]);
    assert!(!ctx.core.followup.as_ref().unwrap().can_reuse(&prefs));
    assert!(!submit_parked(&mut ctx, &mut state, None).await.unwrap());
    assert!(ctx.killed.load(std::sync::atomic::Ordering::SeqCst));
}

#[test]
fn different_resolved_claude_program_requires_restart() {
    let original = test_followup_prefs();
    let mut next = original.clone();
    next.bin = "/opt/other/claude".into();
    assert!(!original.can_reuse(&next));
}

#[test]
fn plain_send_never_reuses_a_parked_computer_use_process() {
    let mut prefs = test_followup_prefs();
    prefs.signature = None;
    assert!(!prefs.can_reuse(&test_followup_prefs()));
    assert!(!prefs.can_reuse(&prefs));
}

#[tokio::test]
async fn send_without_a_writable_idle_process_falls_back_to_launch() {
    let (mut ctx, mut state) = parked_claude().await;
    let registry = Arc::clone(&ctx.core.registry);
    assert!(registry.awaiting_followup("missing").is_none());
    registry
        .get("old")
        .unwrap()
        .stdin
        .unwrap()
        .lock()
        .await
        .take();
    assert!(!submit_parked(&mut ctx, &mut state, Some("{}".into()))
        .await
        .unwrap());
    assert!(registry.awaiting_followup("session").is_none());
    assert!(ctx.killed.load(std::sync::atomic::Ordering::SeqCst));
    assert!(!registry
        .get("new")
        .unwrap()
        .killed
        .load(std::sync::atomic::Ordering::SeqCst));
}

#[tokio::test]
async fn delayed_stdin_does_not_write_after_automatic_resume_or_repark() {
    for repark in [false, true] {
        let (ctx, mut state) = parked_claude().await;
        let registry = &ctx.core.registry;
        let parked = registry.awaiting_followup("session").unwrap();
        let lock = registry
            .get("old")
            .unwrap()
            .stdin
            .unwrap()
            .lock_owned()
            .await;
        let send = deliver_to_idle_followup(registry, &parked, "new", Some("stale".into()), None);
        tokio::pin!(send);
        tokio::select! {
            biased;
            result = &mut send => panic!("should wait for stdin: {result:?}"),
            _ = tokio::task::yield_now() => {}
        }
        ctx.core
            .dispatch_event(&mut state, EngineEvent::Delta("auto".into()));
        if repark {
            ctx.core.dispatch_event(
                &mut state,
                EngineEvent::Done {
                    session_id: None,
                    usage: None,
                },
            );
        }
        drop(lock);
        assert_eq!(send.await.unwrap_err(), "CCGUI_FOLLOWUP_CHANGED");
        assert_eq!(registry.is_awaiting_followup("old"), repark);
        assert_eq!(registry.get("session").unwrap().run_id, "old");
    }
}

#[tokio::test]
async fn stopped_request_never_falls_back_after_a_broken_pipe() {
    let (mut ctx, mut state) = parked_claude().await;
    ctx.core
        .registry
        .get("old")
        .unwrap()
        .stdin
        .unwrap()
        .lock()
        .await
        .take();
    assert!(ctx.core.registry.kill("new"));
    assert!(
        submit_parked(&mut ctx, &mut state, Some("cancelled".into()))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn claude_prediction_reuse_controls_the_peer_before_any_ineligible_turn() {
    use tokio::io::AsyncReadExt;
    for (source, disabled, expected) in [
        ("user", false, 3),
        ("user", true, 2),
        ("plugin", false, 2),
        ("autoResume", false, 2),
    ] {
        let (mut ctx, mut state) = parked_claude_with(true).await;
        let registry = Arc::clone(&ctx.core.registry);
        let parked = registry.awaiting_followup("session").unwrap();
        let generation = prompt_suggestions::user_chat(Some(source), None)
            .then(|| registry.prediction_generation());
        if disabled {
            registry.cancel_predictions();
        }
        let send = deliver_to_idle_followup(
            &registry,
            &parked,
            "new",
            Some(r#"{"type":"user"}"#.to_string()),
            generation,
        );
        let accept = async {
            let request = state.followup_rx.take().unwrap().await.unwrap();
            let mut request = reader::stage_claude_frame(request).await;
            let result =
                reader::accept_claude_turn(&mut ctx, &mut state, &mut request, false).await;
            request.reply.send(result).unwrap();
        };
        assert!(tokio::join!(send, accept).0.unwrap());
        registry.close_stdin("new");
        let mut stdout = ctx.child.lock().await.stdout.take().unwrap();
        let mut echoed = String::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            stdout.read_to_string(&mut echoed),
        )
        .await
        .unwrap()
        .unwrap();
        let mut prediction = true;
        let mut calls = 1;
        for line in echoed.lines() {
            let frame: Value = serde_json::from_str(line).unwrap();
            if frame["type"] == "user" {
                calls += 1 + i32::from(prediction);
            } else {
                assert_eq!(frame["request"]["subtype"], "apply_flag_settings");
                prediction = frame["request"]["settings"]["env"]
                    ["CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION"]
                    != "false";
            }
        }
        assert_eq!(calls, expected, "{source}, disabled={disabled}");
    }
}
