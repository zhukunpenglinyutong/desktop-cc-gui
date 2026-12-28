use super::*;
use crate::engine::ChildEntry;
use std::collections::HashMap;

/// The ring truncates by byte count: a naive drain start can land
/// mid-CJK and panic (killing the stderr capture task silently).
#[test]
fn ring_push_snaps_truncation_to_char_boundary() {
    let buf = Arc::new(Mutex::new(String::new()));
    ring_push(&buf, &"引擎错误".repeat(1000));
    // std Mutex stays: ring buffers are deliberately poison-tolerant
    // (a panicked capture task must not take down error reporting).
    let kept = buf.lock().unwrap_or_else(|p| p.into_inner());
    assert!(kept.len() <= 4096);
    assert!(kept.ends_with("引擎错误"));
}

/// Absent sides stay absent: a sparse report must never read as an
/// authoritative empty one.
#[test]
fn selection_payload_omits_unreported_sides() {
    assert_eq!(
        selection_payload(Some("claude-opus-5-5".to_string()), None),
        serde_json::json!({ "model": "claude-opus-5-5" })
    );
    assert_eq!(
        selection_payload(None, Some("xhigh".to_string())),
        serde_json::json!({ "effort": "xhigh" })
    );
    assert_eq!(
        selection_payload(Some(" ".to_string()), Some(String::new())),
        serde_json::json!({})
    );
}

#[tokio::test]
async fn launch_event_preserves_resolved_and_unresolved_alias_evidence() {
    struct Capture(Mutex<Vec<Value>>);
    impl event_sink::Emit for Capture {
        fn emit_json(&self, _: &str, payload: &str) {
            self.0
                .lock()
                .unwrap()
                .push(serde_json::from_str(payload).unwrap());
        }
    }
    let capture = Arc::new(Capture(Mutex::new(Vec::new())));
    let sink = event_sink::EventSink::new(capture.clone());
    let core = TurnCore {
        prompt_suggestions: false,
        sink,
        registry: Arc::new(ProcessRegistry::default()),
        engine_id: "claude".into(),
        run_id: "test".into(),
        db: None,
        followup: None,
    };
    let mut state = TurnState::new(None);
    for (model, reports_served) in [(Some("claude-opus-5-5".to_string()), true), (None, false)] {
        core.dispatch_event(
            &mut state,
            EngineEvent::Launch {
                model: Some("opus".into()),
                effort: Some("high".into()),
                comparison_model: Some(model),
                reports_served,
            },
        );
    }
    core.sink.flush();
    let emitted = capture.0.lock().unwrap();
    let events: Vec<_> = emitted
        .iter()
        .flat_map(|batch| batch.as_array().unwrap())
        .collect();
    assert_eq!(
        events[0]["data"],
        serde_json::json!({"model":"opus", "effort":"high", "comparisonModel":"claude-opus-5-5", "reportsServed":true})
    );
    assert_eq!(
        events[1]["data"],
        serde_json::json!({"model":"opus", "effort":"high", "comparisonModel":null})
    );
}

struct Noop;
impl event_sink::Emit for Noop {
    fn emit_json(&self, _: &str, _: &str) {}
}

#[tokio::test]
async fn slash_commands_only_accept_claude_init_and_ignore_late_reports() {
    let home = std::env::temp_dir().join(format!("slash-run-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
    let path = home.to_str().unwrap();
    db.0.lock()
        .execute(
            "INSERT INTO workspaces(id,path,name) VALUES('w',?1,'test')",
            [path],
        )
        .unwrap();
    let catalog = crate::slash_commands::snapshot::open(&db, path, &home).unwrap();
    let init = |engine: &str, names: Value, ended: bool| {
        let core = TurnCore {
            sink: event_sink::EventSink::new(Arc::new(Noop)),
            registry: Arc::new(ProcessRegistry::default()),
            engine_id: engine.into(),
            run_id: uuid::Uuid::new_v4().to_string(),
            db: None,
            followup: None,
            prompt_suggestions: false,
        };
        let mut state = TurnState::new(None);
        state.slash_catalog = Some(Arc::clone(&catalog));
        state.saw_done = ended;
        let line = serde_json::json!({
            "type": "system", "subtype": "init", "slash_commands": names,
        });
        let mut events = Vec::new();
        crate::engine::engine_by_id(engine)
            .unwrap()
            .parse_line(&line.to_string(), &mut events);
        for event in events {
            core.dispatch_event(&mut state, event);
        }
    };
    init("claude", serde_json::json!(["loop"]), false);
    init("codebuddy", serde_json::json!(["approve"]), false);
    init("claude", serde_json::json!(["late"]), true);
    assert_eq!(catalog.names(), ["loop"]);
    init("claude", serde_json::json!([]), false);
    assert!(catalog.names().is_empty());
    crate::slash_commands::snapshot::forget(&db, "w");
    drop(db);
    std::fs::remove_dir_all(&home).unwrap();
}

#[tokio::test]
async fn agy_session_id_records_launch_workspace_before_first_scan() {
    let dir = std::env::temp_dir().join(format!("ccgui-agy-launch-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = Arc::new(crate::db::Db::open_at(&dir.join("app.db")).unwrap());
    let project = r"D:\Projects\demo";
    db.0.lock()
        .execute(
            "INSERT INTO workspaces(id,path,name) VALUES('demo',?1,'demo')",
            [project],
        )
        .unwrap();
    let core = TurnCore {
        prompt_suggestions: false,
        sink: event_sink::EventSink::new(Arc::new(Noop)),
        registry: Arc::new(ProcessRegistry::default()),
        engine_id: "agy".into(),
        run_id: "agy-launch-workspace".into(),
        db: Some(Arc::clone(&db)),
        followup: None,
    };
    // A resumed tab may have inherited the wrong workspace from an old index.
    // Even a failed --conversation request can emit the native id.
    crate::mcp::register_run(&core.run_id, project);
    let mut resumed = TurnState::new(None);
    let mut events = Vec::new();
    crate::engine::agy::AgyEngine.parse_line(
        r#"{"event":"result","result":{"conversation_id":"old","status":"FAILED"}}"#,
        &mut events,
    );
    for event in events {
        core.dispatch_event(&mut resumed, event);
    }
    assert!(resumed.saw_error);
    assert_eq!(resumed.native_session_id.as_deref(), Some("old"));
    core.dispatch_event(&mut resumed, EngineEvent::SessionId("late".into()));
    let count: i64 = db
        .read()
        .query_row("SELECT COUNT(*) FROM session_workspaces", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0, "resuming must not establish a creation workspace");
    let mut created = TurnState::new(None);
    created.new_agy_workspace = Some(project.into());
    core.dispatch_event(&mut created, EngineEvent::SessionId("session".into()));
    core.dispatch_event(&mut created, EngineEvent::SessionId("session".into()));
    let owner: String = db
        .read()
        .query_row(
            "SELECT workspace_path FROM session_workspaces WHERE engine='agy' AND session_id='session'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(owner, project);
    db.0.lock()
        .execute("DELETE FROM workspaces WHERE id='demo'", [])
        .unwrap();
    let count: i64 = db
        .read()
        .query_row("SELECT COUNT(*) FROM session_workspaces", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0);
    drop(core);
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn reader_context_cleans_private_configs_on_completion_and_abort() {
    for abort in [false, true] {
        let directory =
            std::env::temp_dir().join(format!("ccgui-reader-cleanup-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("config.toml"), "temporary credential").unwrap();
        let mut command = Command::new(if cfg!(windows) { "cmd.exe" } else { "sh" });
        command.args(if cfg!(windows) {
            ["/c", "exit 0"]
        } else {
            ["-c", "exit 0"]
        });
        let mut child = command.spawn().unwrap();
        child.wait().await.unwrap();
        let ctx = RunContext {
            core: TurnCore {
                prompt_suggestions: false,
                sink: event_sink::EventSink::new(Arc::new(Noop)),
                registry: Arc::new(ProcessRegistry::default()),
                engine_id: "grok".into(),
                run_id: "test".into(),
                db: None,
                followup: None,
            },
            engine_impl: Box::new(grok::GrokEngine),
            pid: 0,
            preassigned_session_id: None,
            initial_model: None,
            comparison_model: None,
            initial_effort: None,
            child: Arc::new(TokioMutex::new(child)),
            killed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            cleanup_files: vec![directory.clone()],
            mcp_restore: None,
            stderr_buf: Arc::new(Mutex::new(String::new())),
            stdout_plain_buf: Arc::new(Mutex::new(String::new())),
            // Upstream's own constructor omits this Windows-only guard
            // field (E0063 on Windows); a plain test child owns no job.
            #[cfg(windows)]
            _tree_guard: None,
        };
        let task = tokio::spawn(async move {
            if abort {
                std::future::pending::<()>().await;
            }
            drop(ctx);
        });
        if abort {
            task.abort();
        }
        let result = task.await;
        assert_eq!(result.is_err(), abort);
        assert!(!directory.exists());
    }
}

/// Slot accounting must survive a reader that dies without reaching
/// either settle path (abort here; a panic inside dispatch is the same
/// shape). Nothing sweeps dead pids, so a stranded key pins a
/// concurrency slot until app exit and sending eventually wedges on
/// "too many concurrent runs".
#[tokio::test]
async fn dropping_a_run_context_frees_the_runs_concurrency_slot() {
    let mut command = Command::new(if cfg!(windows) { "cmd.exe" } else { "sh" });
    command.args(if cfg!(windows) {
        ["/c", "exit 0"]
    } else {
        ["-c", "exit 0"]
    });
    let mut child = command.spawn().unwrap();
    child.wait().await.unwrap();
    let registry = Arc::new(ProcessRegistry::default());
    let entry = ChildEntry {
        child: None,
        pid: 4242,
        run_id: "run-abort".into(),
        killed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        reader_abort: Arc::new(std::sync::OnceLock::new()),
        stdin: None,
        questions: Arc::new(Mutex::new(HashMap::new())),
        plans: Arc::new(Mutex::new(HashMap::new())),
    };
    registry.insert("run-abort".into(), entry.clone());
    registry.insert_alias("session-abort".into(), entry);
    let ctx = RunContext {
        core: TurnCore {
            prompt_suggestions: false,
            sink: event_sink::EventSink::new(Arc::new(Noop)),
            registry: Arc::clone(&registry),
            engine_id: "grok".into(),
            run_id: "run-abort".into(),
            db: None,
            followup: None,
        },
        engine_impl: Box::new(grok::GrokEngine),
        pid: 4242,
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
        #[cfg(windows)]
        _tree_guard: None,
    };
    let task = tokio::spawn(async move {
        let _held = ctx;
        std::future::pending::<()>().await;
    });
    task.abort();
    assert!(task.await.is_err());

    assert!(
        registry.get("run-abort").is_none(),
        "run-id key survived the abort"
    );
    assert!(
        registry.get("session-abort").is_none(),
        "session alias survived the abort"
    );
}

/// Virtual (host-stream) runs own no RunContext: the guard is what frees
/// their keys when the transport task is aborted instead of settling.
#[tokio::test]
async fn dropping_a_virtual_run_guard_frees_every_key_of_that_run() {
    let registry = Arc::new(ProcessRegistry::default());
    let entry = ChildEntry {
        child: None,
        pid: 5150,
        run_id: "run-v".into(),
        killed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        reader_abort: Arc::new(std::sync::OnceLock::new()),
        stdin: None,
        questions: Arc::new(Mutex::new(HashMap::new())),
        plans: Arc::new(Mutex::new(HashMap::new())),
    };
    registry.insert("run-v".into(), entry.clone());
    registry.insert_alias("session-v".into(), entry);
    // Another run's entry must be left alone.
    registry.insert(
        "run-other".into(),
        ChildEntry {
            child: None,
            pid: 5151,
            run_id: "run-other".into(),
            killed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            reader_abort: Arc::new(std::sync::OnceLock::new()),
            stdin: None,
            questions: Arc::new(Mutex::new(HashMap::new())),
            plans: Arc::new(Mutex::new(HashMap::new())),
        },
    );

    {
        let _guard = VirtualRunGuard::new(Arc::clone(&registry), "run-v".into(), 5150);
        assert!(registry.get("run-v").is_some());
    }

    assert!(registry.get("run-v").is_none());
    assert!(registry.get("session-v").is_none());
    assert!(
        registry.get("run-other").is_some(),
        "unrelated run was swept"
    );
}
