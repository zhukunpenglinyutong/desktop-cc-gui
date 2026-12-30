use super::*;

#[test]
fn rollout_budget_targets_only_a_local_codex_session() {
    let id = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
    assert_eq!(rollout_budget_session("codex", true, Some(id)), Some(id));
    assert_eq!(rollout_budget_session("codex", false, Some(id)), None);
    assert_eq!(rollout_budget_session("claude", true, Some(id)), None);
    assert_eq!(rollout_budget_session("codex", true, None), None);
    assert_eq!(rollout_budget_session("codex", true, Some("  ")), None);
}

#[test]
fn rollout_budget_uses_the_launches_codex_home() {
    let home = PathBuf::from("E:/tmp/channel-codex-home");
    let mut command = Command::new("codex");
    command.env("CODEX_HOME", &home);
    assert_eq!(codex_home_for_command(&command), home);
}

/// Done with a background task pending settles the turn but parks the run
/// as idle-for-follow-up; the follow-up's first content reopens it, and a
/// done with nothing pending closes it for good.
#[tokio::test]
async fn done_with_pending_background_task_parks_and_resumes_the_run() {
    let emitter = Arc::new(CollectingEmitter::default());
    let registry = Arc::new(ProcessRegistry::default());
    let core = TurnCore {
        sink: event_sink::EventSink::new(emitter.clone()),
        registry: Arc::clone(&registry),
        engine_id: "claude".to_string(),
        run_id: "bg-run".to_string(),
        db: None,
        followup: Some(test_followup_prefs()),
    };
    let mut state = TurnState::new(Some("s-1".to_string()));
    let done = || EngineEvent::Done {
        session_id: None,
        usage: None,
    };

    core.dispatch_event(&mut state, EngineEvent::BackgroundTasks { pending: 1 });
    core.dispatch_event(&mut state, done());
    assert!(
        !state.saw_done,
        "the run must stay open for the follow-up turn"
    );
    assert_eq!(
        registry
            .awaiting_followup("s-1")
            .as_ref()
            .map(|a| a.run_id.as_str()),
        Some("bg-run")
    );

    let parked = registry.awaiting_followup("s-1").unwrap();
    core.dispatch_event(&mut state, EngineEvent::BackgroundTasks { pending: 0 });
    assert!(
        registry.is_awaiting_followup("bg-run"),
        "MCP still awaits the final answer"
    );
    assert!(registry.awaiting_followup("s-1").is_none());
    assert!(registry.take_awaiting_followup(&parked).is_none());
    core.dispatch_event(&mut state, EngineEvent::Delta("later".to_string()));
    assert!(state.followup_deadline.is_none());
    let send = deliver_to_idle_followup(&registry, &parked, "new", Some("late".into())).await;
    assert_eq!(send.unwrap_err(), "CCGUI_FOLLOWUP_CHANGED");
    assert!(
        registry.awaiting_followup("s-1").is_none(),
        "resumed run is no longer idle"
    );

    core.dispatch_event(&mut state, done());
    assert!(state.saw_done);
    core.sink.flush();
    let kinds: Vec<_> = emitter
        .0
        .lock()
        .unwrap()
        .iter()
        .map(|event| event["kind"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(kinds, ["done", "turn_resumed", "delta", "done"]);
}

#[tokio::test]
async fn terminal_error_cannot_be_followed_by_live_retry_events() {
    let emitter = Arc::new(CollectingEmitter::default());
    let core = TurnCore {
        sink: event_sink::EventSink::new(emitter.clone()),
        registry: Arc::new(ProcessRegistry::default()),
        engine_id: "omp".to_string(),
        run_id: "settled-run".to_string(),
        db: None,
        followup: None,
    };
    let mut state = TurnState::new(Some("session".to_string()));
    for event in [
        EngineEvent::Error("retry exhausted".to_string()),
        EngineEvent::Retry {
            attempt: 1,
            max: 50,
            message: "socket closed".to_string(),
        },
        EngineEvent::Warn("late request error".to_string()),
        EngineEvent::Done {
            session_id: None,
            usage: None,
        },
    ] {
        core.dispatch_event(&mut state, event);
    }
    core.sink.flush();
    let events = emitter.0.lock().unwrap();
    let kinds: Vec<_> = events
        .iter()
        .map(|event| event["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["error"], "a settled run must not send live events");
}

/// Old CLIs print startup failures (usage/config errors, node crashes)
/// to stdout as plain text: parse_line drops non-JSON lines, so the
/// settle path must fall back to the captured plain tail when stderr
/// is empty — otherwise the banner is a bare exit code.
#[tokio::test]
async fn plain_stdout_tail_surfaces_on_failed_exit_without_stderr() {
    let mut command = tokio::process::Command::new(if cfg!(windows) { "cmd" } else { "sh" });
    if cfg!(windows) {
        command.args(["/c", "echo error: unrecognized arguments: --json & exit 1"]);
    } else {
        command.args(["-c", "echo 'error: unrecognized arguments: --json'; exit 1"]);
    }
    let mut child = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let emitter = Arc::new(CollectingEmitter::default());
    let ctx = RunContext {
        core: TurnCore {
            sink: event_sink::EventSink::new(emitter.clone()),
            registry: Arc::new(ProcessRegistry::default()),
            engine_id: "codex".to_string(),
            run_id: "plain-stdout-run".to_string(),
            db: None,
            followup: None,
        },
        engine_impl: Box::new(codex::CodexEngine),
        pid: child.id().unwrap(),
        preassigned_session_id: None,
        initial_model: None,
        comparison_model: None,
        initial_effort: None,
        child: Arc::new(TokioMutex::new(child)),
        killed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        cleanup_files: Vec::new(),
        mcp_restore: None,
        stderr_buf: Arc::new(Mutex::new(String::new())),
        stdout_plain_buf: Arc::new(Mutex::new(String::new())),
        // See the pipe-retry constructor above.
        #[cfg(windows)]
        _tree_guard: None,
    };
    reader::run_reader(stdout, ctx).await;
    let events = std::mem::take(&mut *emitter.0.lock().unwrap());
    let last = events.last().unwrap();
    assert_eq!(last["kind"], "error");
    let data = last["data"].as_str().unwrap();
    assert!(data.contains("codex exited with status"), "{data}");
    assert!(data.contains("unrecognized arguments"), "{data}");
}

    /// The first turn settles at its result while the task stays live. EOF
    /// then stops only still-running native tasks without starting a turn.
#[tokio::test]
async fn claude_pending_background_task_still_settles_on_eof() {
    let events = replay_engine_output(
        "claude",
        Box::new(claude::ClaudeEngine::new()),
        &[
                claude_tasks_changed(&["bg1", "bg2"]),
                serde_json::json!({"type":"system","subtype":"task_notification","task_id":"bg2","status":"completed"}),
            claude_text_delta("started"),
            claude_result(),
        ],
    )
    .await;
    let kinds: Vec<_> = events
        .iter()
        .map(|event| event["kind"].as_str().unwrap())
        .collect();
        assert_eq!(kinds, ["message", "message", "message", "delta", "done", "message"], "{events:?}");
        assert_eq!(events[0]["data"]["result"]["claudeTask"]["status"], "running");
        assert_eq!(events[2]["data"]["result"]["claudeTask"]["status"], "completed");
        assert_eq!(events[5]["data"]["result"]["claudeTask"], serde_json::json!({
            "id": "bg1", "status": "stopped",
        }));
}

/// No background task: the first result is the end of the turn, exactly
/// as before.
#[tokio::test]
async fn claude_plain_turn_still_settles_on_first_result() {
    let events = replay_engine_output(
        "claude",
        Box::new(claude::ClaudeEngine::new()),
        &[claude_text_delta("hi"), claude_result()],
    )
    .await;
    let kinds: Vec<_> = events
        .iter()
        .map(|event| event["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["delta", "done"], "{events:?}");
}

#[tokio::test]
async fn legacy_agent_end_can_retry_and_recover_before_eof() {
    let events = replay_cli_output(&[
        serde_json::json!({"type":"turn_end","message":{"role":"assistant","stopReason":"error","errorMessage":"socket closed"}}),
        serde_json::json!({"type":"agent_end","messages":[{"role":"assistant","stopReason":"error","errorMessage":"socket closed"}]}),
        serde_json::json!({"type":"auto_retry_start","attempt":1,"maxAttempts":50}),
        serde_json::json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"recovered"}}),
        serde_json::json!({"type":"turn_end","message":{"role":"assistant","stopReason":"stop"}}),
        serde_json::json!({"type":"agent_end","messages":[{"role":"assistant","stopReason":"stop"}]}),
    ]).await;
    let kinds: Vec<_> = events
        .iter()
        .map(|event| event["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["retry", "delta", "done"]);
    assert_eq!(events[1]["data"], "recovered");
}

#[tokio::test]
async fn clean_eof_preserves_a_final_model_failure() {
    for failure in [
        serde_json::json!({"type":"turn_end","message":{"role":"assistant","stopReason":"error","errorMessage":"401 Invalid token"}}),
        serde_json::json!({"type":"auto_retry_end","success":false,"finalError":"socket closed"}),
    ] {
        let events = replay_cli_output(&[failure]).await;
        let last = events.last().unwrap();
        assert_eq!(
            last["kind"], "error",
            "clean process exit must not turn a failed request into success"
        );
        assert!(matches!(
            last["data"].as_str(),
            Some("401 Invalid token" | "socket closed")
        ));
        assert!(!events.iter().any(|event| event["kind"] == "done"));
    }
}
/// A background grandchild inheriting stdout keeps the pipe open after
/// the CLI exits, so EOF never comes. The child-exit watch must settle
/// the run anyway — drain the buffered lines, emit done, drain the
/// registry — instead of parking the reader (and the run's concurrency
/// slots) on the held pipe forever.
#[cfg(unix)]
#[tokio::test]
async fn child_exit_settles_run_despite_pipe_holding_grandchild() {
    let done_lines = [
        serde_json::json!({"type":"turn_end","message":{"role":"assistant","stopReason":"stop"}}),
        serde_json::json!({"type":"agent_end","messages":[{"role":"assistant","stopReason":"stop"}]}),
    ];
    let script = format!(
        "printf '%s\\n' {}; sleep 600 & exit 0",
        done_lines
            .iter()
            .map(|line| format!("'{line}'"))
            .collect::<Vec<_>>()
            .join(" ")
    );
    let mut command = tokio::process::Command::new("sh");
    command
        .arg("-c")
        .arg(script)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    // Match production: own process group, so the settle path's group
    // sweep also reaps the pipe-holding grandchild.
    command.process_group(0);
    let mut child = command.spawn().unwrap();
    let pid = child.id().unwrap();
    let stdout = child.stdout.take().unwrap();
    let child = Arc::new(TokioMutex::new(child));
    let emitter = Arc::new(CollectingEmitter::default());
    let registry = Arc::new(ProcessRegistry::default());
    let killed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    for key in ["pipe-held-run", "session-held"] {
        registry.insert(
            key.to_string(),
            ChildEntry {
                child: Some(Arc::clone(&child)),
                pid,
                run_id: "pipe-held-run".to_string(),
                killed: Arc::clone(&killed),
                reader_abort: Arc::new(std::sync::OnceLock::new()),
                stdin: None,
                questions: Arc::new(Mutex::new(HashMap::new())),
                plans: Arc::new(Mutex::new(HashMap::new())),
            },
        );
    }
    let ctx = RunContext {
        core: TurnCore {
            sink: event_sink::EventSink::new(emitter.clone()),
            registry: Arc::clone(&registry),
            engine_id: "omp".to_string(),
            run_id: "pipe-held-run".to_string(),
            db: None,
            followup: None,
        },
        engine_impl: Box::new(pi_family::omp()),
        pid,
        preassigned_session_id: Some("session-held".to_string()),
        initial_model: None,
        comparison_model: None,
        initial_effort: None,
        child,
        killed,
        cleanup_files: Vec::new(),
        mcp_restore: None,
        stderr_buf: Arc::new(Mutex::new(String::new())),
        stdout_plain_buf: Arc::new(Mutex::new(String::new())),
        // See the pipe-retry constructor above.
        #[cfg(windows)]
        _tree_guard: None,
    };
    // Unbounded on the old EOF-only reader: the sleep holds the pipe
    // for 600s. POST_EXIT_DRAIN settles this in well under a second.
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        reader::run_reader(stdout, ctx),
    )
    .await
    .expect("reader must settle after child exit, not park on the held pipe");
    let events = std::mem::take(&mut *emitter.0.lock().unwrap());
    let kinds: Vec<_> = events
        .iter()
        .map(|event| event["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        ["done"],
        "buffered turn events must survive the drain"
    );
    assert_eq!(
        registry.0.lock().unwrap().len(),
        0,
        "settled run must drain its registry entries"
    );
}
