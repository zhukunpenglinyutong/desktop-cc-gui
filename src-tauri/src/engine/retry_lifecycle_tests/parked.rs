use super::*;

async fn parked_claude() -> (RunContext, TurnState) {
        parked_claude_with_runs("old", "new").await
    }

    async fn parked_claude_with_runs(old: &str, new: &str) -> (RunContext, TurnState) {
    let registry = Arc::new(ProcessRegistry::default());
    let mut child = tokio::process::Command::new(if cfg!(windows) { "sort" } else { "cat" })
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let pid = child.id().unwrap();
    let mut entry = ChildEntry {
        child: None,
        pid,
            run_id: old.into(),
        killed: Arc::default(),
        reader_abort: Arc::default(),
        stdin: Some(Arc::new(TokioMutex::new(child.stdin.take()))),
        questions: Arc::default(),
        plans: Arc::default(),
    };
    let killed = Arc::clone(&entry.killed);
        registry.insert(old.into(), entry.clone());
        registry.rekey(old, "session".into());
        entry.run_id = new.into();
    entry.killed = Arc::default();
    entry.pid = 0;
    entry.stdin = None;
        registry.insert(new.into(), entry);
    let ctx = RunContext {
        core: TurnCore {
            sink: event_sink::EventSink::new(Arc::new(CollectingEmitter::default())),
            registry,
            engine_id: "claude".into(),
                run_id: old.into(),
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
        activity::begin(old, "claude", pid);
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
        submit_parked_as(ctx, state, "new", payload).await
    }

    async fn submit_parked_as(
        ctx: &mut RunContext,
        state: &mut TurnState,
        new: &str,
        payload: Option<String>,
    ) -> Result<bool, String> {
    let registry = Arc::clone(&ctx.core.registry);
    let parked = registry.awaiting_followup("session").unwrap();
        let send = deliver_to_idle_followup(&registry, &parked, new, payload);
    let accept = async {
        let request = state.followup_rx.take().unwrap().await.unwrap();
        let mut request = reader::stage_claude_frame(request).await;
        let result = reader::accept_claude_turn(ctx, state, &mut request, false).await;
        request.reply.send(result).unwrap();
    };
    tokio::join!(send, accept).0
    }

    #[tokio::test]
    async fn claude_handoff_settles_each_unfinished_task_once_on_confirmed_exit() {
        let (old, new) = ("claude-exit-old", "claude-exit-new");
        let (mut ctx, mut state) = parked_claude_with_runs(old, new).await;
        let emitter = Arc::new(CollectingEmitter::default());
        ctx.core.sink = event_sink::EventSink::new(emitter.clone());
        for (id, status) in [("a", "running"), ("b", "paused"), ("c", "running"), ("c", "completed")] {
            ctx.core.dispatch_event(&mut state, EngineEvent::ClaudeTask {
                id: id.into(), status: status.into(),
                details: serde_json::json!({"tool_use_id":format!("call-{id}"),"run_id":format!("run-{id}")})
                    .as_object().unwrap().clone(),
            });
        }
        let owner = activity::claude_task_owner(old, "a").unwrap();
        assert!(submit_parked_as(&mut ctx, &mut state, new, Some("{}".into())).await.unwrap());
        assert_eq!(activity::claude_task_owner(new, "a"), Some(owner));
        assert!(activity::claude_task_owner(new, "b").is_none());
        ctx.core.registry.close_stdin(new);
        ctx.child.lock().await.wait().await.unwrap();
        ctx.settle_claude_tasks_on_exit(&mut state);
        ctx.settle_claude_tasks_on_exit(&mut state);
        ctx.core.sink.flush();
        let events = emitter.0.lock().unwrap();
        let stopped: Vec<_> = events.iter().filter(|event| {
            event["data"]["result"]["claudeTask"]["status"] == "stopped"
        }).collect();
        assert_eq!(stopped.len(), 2);
        for id in ["a", "b"] {
            assert!(stopped.iter().any(|event| event["runId"] == new &&
                event["data"]["result"]["claudeTask"] == serde_json::json!({
                    "id":id,"status":"stopped","tool_use_id":format!("call-{id}"),"run_id":format!("run-{id}")
                })));
        }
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
        let send = deliver_to_idle_followup(registry, &parked, "new", Some("stale".into()));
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
