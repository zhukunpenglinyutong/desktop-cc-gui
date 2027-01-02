use super::*;

// Give the app a real controlling terminal without changing the session of
// the shared test runner. Only the nested process runs the fake CLI.
#[cfg(unix)]
fn run_with_controlling_terminal(test: &str, flag: &str) {
    use portable_pty::{native_pty_system, CommandBuilder, PtySize};
    use std::io::Read;
    use std::time::{Duration, Instant};

    let pair = native_pty_system().openpty(PtySize::default()).unwrap();
    let mut command = CommandBuilder::new(std::env::current_exe().unwrap());
    command.args(["--exact", test, "--nocapture"]);
    command.env(flag, "1");
    let mut child = pair.slave.spawn_command(command).unwrap();
    drop(pair.slave);
    // macOS can hold the session leader in exit until we drain the PTY.
    let mut reader = pair.master.try_clone_reader().unwrap();
    let reader = std::thread::spawn(move || {
        let mut log = String::new();
        reader.read_to_string(&mut log).unwrap();
        log
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        let status = child.try_wait().unwrap();
        if reader.is_finished() {
            if let Some(status) = status {
                break status;
            }
        }
        if Instant::now() >= deadline {
            if status.is_none() {
                child.kill().unwrap();
                child.wait().unwrap();
            }
            panic!("PTY test did not finish");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    // A stale --exact filter also exits successfully. Require our marker.
    let log = reader.join().unwrap();
    assert!(
        status.success() && log.contains("tty-turn-complete"),
        "{log}"
    );
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn grandchild_reading_dev_tty_does_not_suspend_claude() {
    const FLAG: &str = "CCGUI_TEST_CLAUDE_IN_PTY";
    let _env_guard = TestEnv::preserve(ENV_LOCK.lock().unwrap());
    if std::env::var_os(FLAG).is_none() {
        return run_with_controlling_terminal(
            "launch::grandchild_reading_dev_tty_does_not_suspend_claude",
            FLAG,
        );
    }

    std::fs::File::open("/dev/tty").expect("the app must have a controlling terminal");
    // Simulate a helper prompting for a password. With only process_group(0),
    // this read stops both cat and the fake Claude before the first event.
    let body = r#"if /bin/cat /dev/tty > /dev/null 2>tty-error; then exit 1; fi
echo '{"type":"system","subtype":"init","session_id":"tty"}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"继续🙂"}}}'
echo '{"type":"result","subtype":"success","session_id":"tty"}'
"#;
    let (app, events, run, workspace) = start_approval_run("tty", body, "auto").await;
    if eventually(|| position(&events, "done")).await.is_none() {
        engine::interrupt_run(app.state(), run).await.unwrap();
        panic!("a descendant reading /dev/tty stalled the turn");
    }
    let error = std::fs::read_to_string(workspace.join("tty-error")).unwrap();
    assert!(error.contains("/dev/tty"), "{error}");
    let events = events.lock().unwrap();
    assert!(events
        .iter()
        .any(|e| e["kind"] == "delta" && e["data"] == "继续🙂"));
    assert_eq!(events.iter().filter(|e| e["kind"] == "done").count(), 1);
    assert!(!events.iter().any(|e| e["kind"] == "error"));
    assert!(app
        .state::<AppState>()
        .processes
        .0
        .lock()
        .unwrap()
        .is_empty());
    println!("tty-turn-complete");
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn noisy_descendant_does_not_keep_a_finished_cli_turn_open() {
    let _env_guard = TestEnv::preserve(ENV_LOCK.lock().unwrap());
    // A CLI wrapper can leave a logger writing to inherited stdout after
    // the direct child has exited. Keep the fixture finite even on failure.
    let body = r#"echo '{"type":"system","subtype":"init","session_id":"noisy"}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"尾声🙂"}}}'
(i=0; while [ "$i" -lt 100 ]; do echo heartbeat; i=$((i+1)); sleep 0.05; done) &
exit 0
"#;
    let (app, events, run, _) = start_approval_run("noisy-descendant", body, "auto").await;
    let settled = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        eventually(|| position(&events, "done")),
    )
    .await;
    if settled.is_err() {
        let _ = engine::interrupt_run(app.state::<AppState>(), run).await;
        panic!("CLI exited but a descendant retained the turn and its registry slot");
    }
    assert!(settled.unwrap().is_some());
    assert!(app
        .state::<AppState>()
        .processes
        .0
        .lock()
        .unwrap()
        .is_empty());
    let events = events.lock().unwrap();
    assert_eq!(events.iter().filter(|e| e["kind"] == "done").count(), 1);
    assert!(events
        .iter()
        .any(|e| e["kind"] == "delta" && e["data"] == "尾声🙂"));
    assert!(!events.iter().any(|e| e["kind"] == "error"));
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn send_message_streams_events_end_to_end() {
    let _env_guard = TestEnv::preserve(ENV_LOCK.lock().unwrap());
    let home = temp_home("stream");
    let bin_dir = home.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    write_fake_claude(&bin_dir);
    std::env::set_var("PATH", format!("{}:/usr/bin:/bin", bin_dir.display()));

    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();

    let (app, events) = build_app(&home);
    let state = app.state::<AppState>();

    app.manage(Arc::clone(&state.db));
    state
        .db
        .0
        .lock()
        .execute(
            "INSERT INTO workspaces(id,path,name) VALUES('send-test',?1,'test')",
            [workspace.to_str().unwrap()],
        )
        .unwrap();

    let result = engine::send_message(
        state,
        "claude".to_string(),
        workspace.to_string_lossy().to_string(),
        None,
        "hi".to_string(),
        vec![engine::PromptContribution {
            id: "private".into(),
            content: "hidden instructions".into(),
            placement: engine::PromptPlacement::SystemTail,
            visibility: "internal".into(),
            persistence: "turn".into(),
        }],
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await
    .expect("send_message must succeed");
    assert!(!result.run_id.is_empty());

    // Wait for the done event (events are batched at 32ms).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let kinds: Vec<String> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| e.get("kind").and_then(Value::as_str).map(str::to_string))
            .collect();
        if kinds.iter().any(|k| k == "done") {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no done event within 5s"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    let commands = ccgui_next_lib::slash_commands::list_slash_commands(
        app.state::<Arc<Db>>(),
        workspace.to_string_lossy().into_owned(),
    )
    .await
    .unwrap();
    assert!(commands.iter().any(|entry| {
        entry.kind == ccgui_next_lib::slash_commands::SlashEntryKind::Cli
            && entry.name == "test-plugin:loop"
    }));

    let collected = events.lock().unwrap();
    let kinds: Vec<&str> = collected
        .iter()
        .filter_map(|e| e.get("kind").and_then(Value::as_str))
        .collect();
    assert!(
        kinds.contains(&"session"),
        "session event missing: {kinds:?}"
    );
    assert!(kinds.contains(&"delta"), "delta events missing: {kinds:?}");

    let user: Vec<_> = collected
        .iter()
        .filter(|e| e["kind"] == "message" && e["data"]["role"] == "user")
        .collect();
    assert_eq!(user.len(), 1);
    assert_eq!(user[0]["runId"], result.run_id);
    assert_eq!(user[0]["data"]["text"], "hi");
    assert_eq!(user[0]["seq"], 0);
    assert_eq!(collected.first(), user.first().copied());

    let session_event = collected
        .iter()
        .find(|e| e.get("kind").and_then(Value::as_str) == Some("session"))
        .unwrap();
    assert_eq!(
        session_event.get("data").and_then(Value::as_str),
        Some("fake-session-123")
    );
    let delta_text: String = collected
        .iter()
        .filter(|e| e.get("kind").and_then(Value::as_str) == Some("delta"))
        .filter_map(|e| e.get("data").and_then(Value::as_str).map(str::to_string))
        .collect();
    assert_eq!(delta_text, "Hello from fake");

    let done = collected
        .iter()
        .find(|e| e.get("kind").and_then(Value::as_str) == Some("done"))
        .unwrap();
    assert_eq!(
        done.get("sessionId").and_then(Value::as_str),
        Some("fake-session-123")
    );

    // Process registry drained after exit.
    assert!(app
        .state::<AppState>()
        .processes
        .0
        .lock()
        .unwrap()
        .is_empty());
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn interrupt_kills_running_child() {
    let _env_guard = TestEnv::preserve(ENV_LOCK.lock().unwrap());
    let home = temp_home("interrupt");
    let bin_dir = home.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    // Fake engine that emits a session id then hangs forever.
    let script = r#"#!/bin/sh
read -r line
echo '{"type":"system","subtype":"init","session_id":"fake-hang-1"}'
sleep 60
"#;
    let path = bin_dir.join("claude");
    std::fs::write(&path, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::env::set_var("PATH", format!("{}:/usr/bin:/bin", bin_dir.display()));

    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();

    let (app, events) = build_app(&home);
    let state = app.state::<AppState>();
    engine::send_message(
        state,
        "claude".to_string(),
        workspace.to_string_lossy().to_string(),
        None,
        "hi".to_string(),
        Vec::new(),
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap();

    // Wait for the session event (child registered under native id).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let seen = events
            .lock()
            .unwrap()
            .iter()
            .any(|e| e.get("kind").and_then(Value::as_str) == Some("session"));
        if seen {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no session event within 5s"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    let killed = engine::interrupt_run(app.state::<AppState>(), "fake-hang-1".to_string())
        .await
        .unwrap();
    assert!(killed, "interrupt must find and kill the child");

    // Child exits shortly after start_kill.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if app
            .state::<AppState>()
            .processes
            .0
            .lock()
            .unwrap()
            .is_empty()
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "child still registered after kill"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// The JS side invokes with camelCase args (`workspacePath`, `sessionId`,
/// `imagePaths`) against snake_case Rust params; this drives the real IPC
/// router to prove that contract plus the command's presence in the handler.
#[test]
fn ipc_send_message_accepts_camel_case_args() {
    let _env_guard = TestEnv::preserve(ENV_LOCK.lock().unwrap());
    let home = temp_home("ipc");
    let bin_dir = home.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    write_fake_claude(&bin_dir);
    std::env::set_var("HOME", &home);
    std::env::set_var("PATH", format!("{}:/usr/bin:/bin", bin_dir.display()));
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();

    let app = tauri::test::mock_builder()
        .invoke_handler(tauri::generate_handler![engine::send_message])
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState {
        db: Arc::new(Db::open_at(&home.join("app.db")).unwrap()),
        sink: EventSink::new(Arc::new(app.handle().clone())),
        terminal_sink: EventSink::with_name(
            Arc::new(app.handle().clone()),
            ccgui_next_lib::terminal::TERMINAL_OUTPUT_EVENT,
        ),
        plugin_sink: EventSink::with_name(
            Arc::new(app.handle().clone()),
            ccgui_next_lib::event_sink::PLUGIN_AGENT_EVENT_NAME,
        ),
        mission_sink: EventSink::with_name(
            Arc::new(app.handle().clone()),
            ccgui_next_lib::event_sink::MISSION_AGENT_EVENT_NAME,
        ),
        terminals: ccgui_next_lib::terminal::TerminalRegistry::default(),
        processes: Arc::new(ProcessRegistry::default()),
        emitters: ccgui_next_lib::event_sink::BroadcastEmit::new(Arc::new(app.handle().clone())),
        web: ccgui_next_lib::web::WebAccessState::default(),
        relay: ccgui_next_lib::relay::RelayState::default(),
        dsh_host: Arc::new(ccgui_next_lib::dsh_host::DshHostState::default()),
        opencode_server: std::sync::Arc::new(
            ccgui_next_lib::engine::opencode_server::OpencodeServerState::default(),
        ),
        omp_daemon: std::sync::Arc::new(
            ccgui_next_lib::engine::omp_daemon::OmpDaemonState::default(),
        ),
        worktree_creations: ccgui_next_lib::git_worktree::CreationRegistry::default(),
    });
    app.manage(ConfigStore::default());
    let webview = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();

    let res = tauri::test::get_ipc_response(
        &webview,
        tauri::webview::InvokeRequest {
            cmd: "send_message".into(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: "tauri://localhost".parse().unwrap(),
            body: tauri::ipc::InvokeBody::Json(serde_json::json!({
                "engine": "claude",
                "workspacePath": workspace.to_string_lossy(),
                "sessionId": null,
                "prompt": "hi",
                "promptContributions": [],
                "imagePaths": null,
                "model": null,
            })),
            headers: Default::default(),
            invoke_key: tauri::test::INVOKE_KEY.to_string(),
        },
    );
    let body = res.unwrap_or_else(|e| panic!("IPC send_message failed: {e}"));
    let value = body.deserialize::<Value>().unwrap();
    let run_id = value.get("runId").and_then(Value::as_str).unwrap_or("");
    assert!(!run_id.is_empty(), "expected runId in response: {value}");
}

async fn blocked_send(
    state: &AppState,
    workspace: &std::path::Path,
    engine_id: &str,
    run: &str,
) -> Result<engine::SendResult, String> {
    engine::send_message_inner(
        state,
        engine_id.into(),
        workspace.to_string_lossy().into_owned(),
        Some("reserved-session".into()),
        "fixture".into(),
        Vec::new(),
        None,
        None,
        None,
        None,
        None,
        None,
        Some(run.into()),
        None,
        None,
    )
    .await
}

#[tokio::test]
async fn dropping_a_launch_releases_both_keys_and_preserves_later_reservations() {
    let _guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    let home = temp_home("cancel-reserved");
    let (app, _) = build_app(&home);
    let state = app.state::<AppState>();
    let read = state.db.read();
    // Hold preparation on its granted-roots query, after the first poll reserved
    // both keys but before any child could have been created.
    let mut pending = Box::pin(blocked_send(
        &state,
        &home,
        "no-such-engine",
        "reserve-drop",
    ));
    assert!(futures_util::poll!(&mut pending).is_pending());
    assert_eq!(state.processes.active_run_count(), 1);
    {
        let map = state.processes.0.lock().unwrap();
        assert_eq!(map.get("reserve-drop").unwrap().pid, 0);
        assert!(Arc::ptr_eq(
            &map["reserve-drop"].killed,
            &map["reserved-session"].killed
        ));
    }
    let duplicate = blocked_send(&state, &home, "no-such-engine", "reserve-drop").await;
    assert_eq!(duplicate.err().as_deref(), Some("run id already active"));
    drop(pending);
    drop(read);
    assert!(state.processes.0.lock().unwrap().is_empty());
    let failed = blocked_send(&state, &home, "no-such-engine", "reserve-drop").await;
    assert_eq!(
        failed.err().as_deref(),
        Some("unknown engine: no-such-engine")
    );
    assert_eq!(state.processes.active_run_count(), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn stop_during_launch_never_spawns_the_child_or_writes_a_prompt() {
    let _guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    let (app, events, workspace) = fake_claude_app(
        "cancel-before-spawn",
        "echo spawned > spawned\nread -r line\n",
    );
    let state = app.state::<AppState>();
    let read = state.db.read();
    let mut pending = Box::pin(blocked_send(&state, &workspace, "claude", "reserve-stop"));
    assert!(futures_util::poll!(&mut pending).is_pending());
    assert!(state.processes.kill("reserved-session"));
    drop(read);
    let result = pending.await;
    assert_eq!(result.err().as_deref(), Some("send cancelled"));
    state.sink.flush();
    assert!(events.lock().unwrap().is_empty());
    assert!(state.processes.0.lock().unwrap().is_empty());
    assert!(!workspace.join("spawned").exists());
}
