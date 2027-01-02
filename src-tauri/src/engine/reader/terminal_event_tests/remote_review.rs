use super::*;
use crate::engine::{registry::ChildEntry, ChatInput};

const WORKSPACE: &str = "D:/shared-project";
const SESSION: &str = "review-claude-session";

fn observed_core(
    engine: &str,
    run: &str,
    collector: &Arc<Collector>,
    registry: &Arc<ProcessRegistry>,
) -> TurnCore {
    TurnCore {
        sink: event_sink::EventSink::new(collector.clone()),
        registry: registry.clone(),
        engine_id: engine.into(),
        run_id: run.into(),
        db: None,
        followup: None,
    }
}

#[tokio::test]
async fn remote_review_claude_exit_keeps_request_identity() {
    // The child is this test binary. Its only protocol message confirms the
    // native session, so the real reader must synthesize the terminal error.
    const CHILD: &str = "CCGUI_TEST_CLAUDE_INIT_THEN_EXIT";
    if std::env::var(CHILD).as_deref() == Ok("exit-7") {
        use std::io::Write as _;
        let mut stdout = std::io::stdout().lock();
        writeln!(
            stdout,
            "\n{}",
            serde_json::json!({
                "type":"system", "subtype":"init", "session_id":SESSION
            })
        )
        .unwrap();
        stdout.flush().unwrap();
        std::process::exit(7);
    }

    let collector = Arc::new(Collector::default());
    let registry = Arc::new(ProcessRegistry::default());
    let run = "review-claude-first";
    let core = observed_core("claude", run, &collector, &registry);
    let prompt = "继续检查";
    registry.track_remote_turn(
        run,
        ChatInput::Remote
            .observed_turn(run, WORKSPACE, None, prompt, None)
            .unwrap(),
    );

    let test = concat!(
        module_path!(),
        "::remote_review_claude_exit_keeps_request_identity"
    );
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", test.split_once("::").unwrap().1, "--nocapture"])
        .env(CHILD, "exit-7")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command.spawn().unwrap();
    let pid = child.id().unwrap();
    let stdout = child.stdout.take().unwrap();
    let child = Arc::new(TokioMutex::new(child));
    let killed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    registry.insert(
        run.into(),
        ChildEntry {
            child: Some(child.clone()),
            pid,
            run_id: run.into(),
            killed: killed.clone(),
            reader_abort: Default::default(),
            stdin: None,
            questions: Default::default(),
            plans: Default::default(),
        },
    );
    let context = RunContext {
        core,
        engine_impl: Box::new(crate::engine::claude::ClaudeEngine::new()),
        pid,
        preassigned_session_id: None,
        initial_model: None,
        comparison_model: None,
        initial_effort: None,
        child: child.clone(),
        killed,
        cleanup_files: vec![],
        mcp_restore: None,
        stderr_buf: Default::default(),
        stdout_plain_buf: Default::default(),
        #[cfg(windows)]
        _tree_guard: None,
    };
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        run_reader(stdout, context),
    )
    .await
    .expect("Claude fixture did not terminate");
    assert_eq!(
        child.lock().await.try_wait().unwrap().unwrap().code(),
        Some(7)
    );
    assert_eq!(registry.active_run_count(), 0);
    assert!(registry.take_remote_turn(run).is_none());

    // Retry the same text under a distinct request on the confirmed session.
    let retry = "review-claude-retry";
    let core = observed_core("claude", retry, &collector, &registry);
    registry.track_remote_turn(
        retry,
        ChatInput::Remote
            .observed_turn(retry, WORKSPACE, Some(SESSION), prompt, None)
            .unwrap(),
    );
    let mut state = TurnState::new(Some(SESSION.into()));
    core.dispatch_event(&mut state, EngineEvent::Delta("检查完成".into()));
    core.dispatch_event(
        &mut state,
        EngineEvent::Done {
            session_id: None,
            usage: None,
        },
    );
    core.sink.flush();

    let events = collector.0.lock().unwrap();
    let questions: Vec<_> = events
        .iter()
        .filter(|e| e.get("remotePrompt").is_some())
        .collect();
    assert_eq!(questions.len(), 2);
    let terminals: Vec<_> = events
        .iter()
        .filter(|e| matches!(e["kind"].as_str(), Some("done" | "error")))
        .collect();
    assert_eq!(terminals.len(), 2);
    for (i, (request, kind)) in [(run, "error"), (retry, "done")].into_iter().enumerate() {
        assert_eq!(questions[i]["remotePrompt"]["text"], prompt);
        assert_eq!(questions[i]["remoteRequestId"], request);
        assert_eq!(terminals[i]["kind"], kind);
        assert_eq!(terminals[i]["runId"], request);
        assert_eq!(terminals[i]["sessionId"], SESSION);
        assert_eq!(terminals[i]["remoteRequestId"], request);
        assert_eq!(terminals[i]["workspacePath"], WORKSPACE);
        assert_eq!(
            terminals[i]["remoteTurnStartedAt"],
            questions[i]["remotePrompt"]["ts"]
        );
        assert!(terminals[i].get("remotePrompt").is_none());
    }
}

#[tokio::test]
async fn remote_review_desktop_image_only_prompt_omits_local_paths() {
    let collector = Arc::new(Collector::default());
    let registry = Arc::new(ProcessRegistry::default());
    let run = "review-image-only";
    let core = observed_core("codex", run, &collector, &registry);
    let paths = [
        r"C:\private\截图-private.png".to_string(),
        "D:/local/private-photo.jpeg".to_string(),
    ];
    registry.track_remote_turn(
        run,
        ChatInput::Desktop
            .observed_turn(run, WORKSPACE, None, "", Some(&paths))
            .unwrap(),
    );
    let mut state = TurnState::new(None);
    core.dispatch_event(&mut state, EngineEvent::SessionId("thread".into()));
    core.dispatch_event(
        &mut state,
        EngineEvent::Done {
            session_id: None,
            usage: None,
        },
    );
    core.sink.flush();

    let events = collector.0.lock().unwrap();
    let prompts: Vec<_> = events
        .iter()
        .filter_map(|e| e.get("remotePrompt"))
        .collect();
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0]["text"], "");
    assert!(prompts[0]["images"].is_null());
    let wire = serde_json::to_string(&*events).unwrap();
    assert!(!wire.contains("private"));
}

#[tokio::test]
async fn remote_review_late_session_correction_keeps_workspace_without_replaying_prompt() {
    for terminal in [
        EngineEvent::Done {
            session_id: None,
            usage: None,
        },
        EngineEvent::Error("failed".into()),
    ] {
        let collector = Arc::new(Collector::default());
        let registry = Arc::new(ProcessRegistry::default());
        let run = "review-late-correction";
        let core = observed_core("codex", run, &collector, &registry);
        registry.track_remote_turn(
            run,
            ChatInput::Desktop
                .observed_turn(run, WORKSPACE, Some("provisional"), "继续", None)
                .unwrap(),
        );
        let mut state = TurnState::new(Some("provisional".into()));
        core.dispatch_event(&mut state, EngineEvent::Delta("answer".into()));
        core.dispatch_event(&mut state, terminal);
        core.dispatch_event(&mut state, EngineEvent::SessionId("corrected".into()));
        core.sink.flush();

        let events = collector.0.lock().unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|e| e.get("remotePrompt").is_some())
                .count(),
            1
        );
        let correction = events.last().unwrap();
        assert_eq!(correction["kind"], "session");
        assert_eq!(correction["sessionId"], "corrected");
        assert_eq!(correction["workspacePath"], WORKSPACE);
        assert!(correction.get("remotePrompt").is_none());
    }
}
