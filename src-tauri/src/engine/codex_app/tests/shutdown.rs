use super::*;

#[cfg(unix)]
use crate::engine::qoder_session::KILL_POLL;

#[cfg(unix)]
async fn wait_for_child(pid_file: &Path) -> i32 {
    timeout(Duration::from_secs(3), async {
        loop {
            if let Some(pid) = std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|text| text.trim().parse::<i32>().ok())
                .filter(|pid| *pid > 0)
            {
                break pid;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}

#[cfg(unix)]
#[tokio::test]
async fn plugin_codex_interrupt_during_handshake_waits_for_process_exit() {
    let (mut core, registry, emitter) = test_core();
    let mut entry = registry.get("test-run").unwrap();
    registry.remove_if_pid("test-run", entry.pid);
    core.run_id = "pa-relay-codex-interrupt".into();
    entry.run_id = core.run_id.clone();
    let killed = entry.killed.clone();
    let virtual_pid = entry.pid;
    registry.insert(core.run_id.clone(), entry);
    let directory =
        std::env::temp_dir().join(format!("ccgui-codex-interrupt-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).unwrap();
    let pid_file = directory.join("pid");
    let mut command = Command::new("sh");
    command.args([
        "-c",
        &format!(
            "echo $$ > '{}'; read ignored; exec sleep 30",
            pid_file.display()
        ),
    ]);
    let request = SendRequest {
        session_id: None,
        workspace: directory.clone(),
        prompt: "hi".into(),
        prompt_contributions: Vec::new(),
        native_compact: false,
        images: vec![],
        model: None,
        effort: None,
        service_tier: None,
        permission: None,
        additional_dirs: vec![],
        provider_id: None,
        computer_use: None,
        memory_bot: None,
        allowed_tools: None,
        no_tools: false,
        workspace_extensions: false,
    };
    let built = BuiltCommand {
        command,
        stdin_payload: None,
        keep_stdin_open: true,
        cleanup_files: vec![],
        mcp_restore: None,
        preassigned_session_id: None,
    };
    let run_id = core.run_id.clone();
    let sink = core.sink.clone();
    let task = tokio::spawn(run_app_server_turn(
        core,
        request,
        built,
        killed,
        virtual_pid,
    ));

    let child_pid = wait_for_child(&pid_file).await;
    assert!(registry.kill(&run_id));
    timeout(Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unsafe { libc::kill(child_pid, 0) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
    assert_eq!(registry.active_run_count(), 0);
    sink.flush();
    let events: Vec<Value> = emitter
        .0
        .lock()
        .unwrap()
        .iter()
        .flat_map(|raw| serde_json::from_str::<Vec<Value>>(raw).unwrap())
        .collect();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event["kind"].as_str(), Some("done" | "error")))
            .count(),
        1
    );
    assert_eq!(events.last().unwrap()["kind"], "done");
    std::fs::remove_dir_all(directory).unwrap();
}

/// A turn has no wall-clock cap: one silent past 30 minutes (a long build,
/// a user away from a question card) still ends on its own completion
/// instead of being cut off as "turn timed out". The paused clock races
/// the pump's idle ticks forward, so 31 minutes pass in milliseconds.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_turn_silent_past_thirty_minutes_runs_to_its_own_completion() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView::default();
    let directory =
        std::env::temp_dir().join(format!("ccgui-codex-long-turn-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).unwrap();
    let release = directory.join("release");
    let completed = json!({
        "method": "turn/completed",
        "params": { "threadId": "t1", "turn": { "id": "turn-1", "status": "completed" } },
    });
    let mut command = Command::new("sh");
    command.args([
        "-c",
        &format!(
            "while [ ! -e '{}' ]; do sleep 0.05; done; echo '{completed}'; exec sleep 30",
            release.display(),
        ),
    ]);
    let mut spawned = spawn_app_server(&mut command, &directory).unwrap();
    let killed = Arc::new(AtomicBool::new(false));
    let started = TurnStarted {
        thread_id: "t1".into(),
        turn_id: Some("turn-1".into()),
    };
    let begun = Instant::now();
    let (result, ()) = tokio::join!(
        pump_turn_to_end(
            &mut spawned.server,
            &core,
            &mut state,
            &mut view,
            &started,
            &killed,
        ),
        async {
            tokio::time::sleep(Duration::from_secs(31 * 60)).await;
            std::fs::write(&release, b"").unwrap();
        },
    );
    let elapsed = begun.elapsed();
    teardown(&mut spawned.child).await;
    let _ = std::fs::remove_dir_all(&directory);
    result.unwrap();
    assert!(elapsed >= Duration::from_secs(31 * 60), "{elapsed:?}");
    assert!(flushed(&core, &emitter).is_empty());
}

/// Without a wall-clock cap, Stop is what ends a hung turn: the pump asks
/// the CLI to interrupt and, when it never answers, still gives up after
/// the settle window instead of waiting forever.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn stopping_a_hung_turn_gives_up_after_the_settle_window() {
    let (core, _registry, _emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView::default();
    let directory =
        std::env::temp_dir().join(format!("ccgui-codex-hung-turn-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).unwrap();
    let received = directory.join("received");
    let mut command = Command::new("sh");
    // The shell keeps stdout open (a hung CLI, not an exited one) while
    // cat records what the driver sends.
    command.args([
        "-c",
        &format!("cat > '{}'; exec sleep 30", received.display()),
    ]);
    let mut spawned = spawn_app_server(&mut command, &directory).unwrap();
    let killed = Arc::new(AtomicBool::new(false));
    let started = TurnStarted {
        thread_id: "t1".into(),
        turn_id: Some("turn-1".into()),
    };
    // A broken settle window would spin forever; the outer bound turns
    // that into a failure (it costs nothing on the paused clock).
    let (result, stopped_at) = timeout(Duration::from_secs(40 * 60), async {
        tokio::join!(
            pump_turn_to_end(
                &mut spawned.server,
                &core,
                &mut state,
                &mut view,
                &started,
                &killed,
            ),
            async {
                tokio::time::sleep(Duration::from_secs(31 * 60)).await;
                killed.store(true, Ordering::SeqCst);
                Instant::now()
            },
        )
    })
    .await
    .expect("Stop must end a hung turn");
    let settled_in = stopped_at.elapsed();
    let sent = recorded(&received, "\"turn/interrupt\"");
    teardown(&mut spawned.child).await;
    let _ = std::fs::remove_dir_all(&directory);
    assert_eq!(result.unwrap_err(), CANCELLED);
    assert!(
        settled_in <= INTERRUPT_SETTLE_TIMEOUT + KILL_POLL * 2,
        "{settled_in:?}"
    );
    assert!(sent.contains("\"turn/interrupt\""), "{sent}");
}

/// Paused time races past the child process, so wait on the wall clock
/// for `cat` to record what the driver sent before tearing it down.
#[cfg(unix)]
fn recorded(path: &Path, needle: &str) -> String {
    for _ in 0..300 {
        let sent = std::fs::read_to_string(path).unwrap_or_default();
        if sent.contains(needle) {
            return sent;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    std::fs::read_to_string(path).unwrap_or_default()
}

#[tokio::test]
async fn delayed_codex_settlement_cannot_drain_the_same_id_successors_question() {
    let (core, registry, emitter) = test_core();
    let current = registry.get(&core.run_id).unwrap();
    current
        .questions
        .lock()
        .unwrap()
        .insert("q".into(), Value::Null);
    let answer = registry
        .register_pending_rpc_reply(&core.run_id, "a")
        .unwrap();
    let mut state = TurnState::new(Some("thread-1".into()));
    settle(
        &core,
        &mut state,
        &TurnView::default(),
        Ok(()),
        &Arc::new(AtomicBool::new(true)),
        current.pid - 1,
        None,
    )
    .await;
    assert!(current.questions.lock().unwrap().contains_key("q"));
    assert_eq!(registry.active_run_count(), 1);
    assert!(registry.resolve_pending_rpc_reply(&core.run_id, "a", Ok(json!("ack"))));
    assert_eq!(answer.await.unwrap().unwrap(), json!("ack"));
    assert!(flushed(&core, &emitter).is_empty());
}

#[tokio::test]
async fn removed_codex_plugin_run_still_flushes_its_confirmed_terminal_without_a_successor() {
    let (mut core, registry, emitter) = test_core();
    let entry = registry.get(&core.run_id).unwrap();
    registry.remove_run_if_pid(&core.run_id, entry.pid);
    core.run_id = "pa-already-removed".into();
    let mut state = TurnState::new(None);
    core.dispatch_event(
        &mut state,
        EngineEvent::Done {
            session_id: None,
            usage: None,
        },
    );
    assert!(flushed(&core, &emitter).is_empty());
    settle(
        &core,
        &mut state,
        &TurnView::default(),
        Ok(()),
        &entry.killed,
        entry.pid,
        None,
    )
    .await;
    assert_eq!(
        emitter.0.lock().unwrap().len(),
        1,
        "exit must flush the pending terminal"
    );
    let events = flushed(&core, &emitter);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, "done");
}
