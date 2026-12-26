//! End-to-end send-path test: fake `claude` CLI on PATH emitting stream-json
//! NDJSON, real send_message command, real EventSink, events captured via
//! listen_global. Verifies the whole chain the UI depends on.

use ccgui_next_lib::config::ConfigStore;
use ccgui_next_lib::db::Db;
use ccgui_next_lib::engine::{self, ProcessRegistry};
use ccgui_next_lib::event_sink::{EventSink, ENGINE_EVENT_NAME};
use ccgui_next_lib::AppState;
use serde_json::Value;
use std::sync::{Arc, Mutex};
use tauri::{Listener, Manager};
/// Tests mutate process-global HOME/PATH; serialize them. Holding the std
/// guard across awaits is intentional here (test serialization, no deadlock:
/// each test awaits only its own child processes).
static ENV_LOCK: Mutex<()> = Mutex::new(());

fn temp_home(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("ccgui-send-test-{}-{}", tag, std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_fake_claude(dir: &std::path::Path) {
    let script = r#"#!/bin/sh
read -r line
echo '{"type":"system","subtype":"init","session_id":"fake-session-123","slash_commands":["test-plugin:loop"]}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"Hello "}}}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"from fake"}}}'
echo '{"type":"result","subtype":"success","session_id":"fake-session-123","usage":{"input_tokens":10,"output_tokens":5}}'
"#;
    let path = dir.join("claude");
    std::fs::write(&path, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn build_app(
    home: &std::path::Path,
) -> (tauri::App<tauri::test::MockRuntime>, Arc<Mutex<Vec<Value>>>) {
    std::env::set_var("HOME", home);
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    let state = AppState {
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
    };
    app.manage(state);
    app.manage(ConfigStore::default());

    let events: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&events);
    let handle = app.handle().clone();
    handle.listen_any(ENGINE_EVENT_NAME, move |event: tauri::Event| {
        if let Ok(batch) = serde_json::from_str::<Vec<Value>>(event.payload()) {
            captured.lock().unwrap().extend(batch);
        }
    });
    (app, events)
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn send_message_streams_events_end_to_end() {
    let _env_guard = ENV_LOCK.lock().unwrap();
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
    state.db.0.lock().execute(
        "INSERT INTO workspaces(id,path,name) VALUES('send-test',?1,'test')",
        [workspace.to_str().unwrap()],
    ).unwrap();

    let result = engine::send_message(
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
        None, // send_source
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

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn codebuddy_reuses_idle_process_and_restarts_after_close_or_timeout() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    let _env_guard = ENV_LOCK.lock().unwrap();
    let home = temp_home("codebuddy-reuse");
    let bin_dir = home.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let cli = bin_dir.join("codebuddy");
    std::fs::write(&cli, r#"#!/bin/sh
printf '%s\n' "$$" >> launches
echo '{"type":"system","subtype":"init","session_id":"buddy-session"}'
while IFS= read -r line; do
    case "$line" in
        *'"type":"user"'*)
            case "$line" in
                *buddy-diagnostics*) echo old-stdout; echo old-stderr >&2 ;;
                *buddy-error*) echo current-stdout; exit 3 ;;
            esac
            printf '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"%s"}}}\n' "$$"
            case "$line" in *buddy-broken*) exec 0<&- ;; esac
            echo '{"type":"result","subtype":"success","session_id":"buddy-session"}'
            case "$line" in *buddy-broken*) sleep 60 ;; esac
            ;;
    esac
done
"#).unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("PATH", format!("{}:/usr/bin:/bin", bin_dir.display()));
    let (app, events) = build_app(&home);
    let launches = home.join("launches");
    std::fs::write(&launches, "").unwrap();

    let send = |run: &'static str, session: Option<&'static str>, model: &'static str| {
        let app = &app;
        let events = &events;
        let home = &home;
        async move {
            let result = engine::send_message(
                app.state(), "codebuddy".into(), home.to_string_lossy().into_owned(),
                session.map(str::to_owned), run.into(), Vec::new(), None, None,
                Some(model.into()), None, None, None, Some(run.into()), None, None,
                None, // send_source
            ).await.unwrap();
            assert_eq!(result.run_id, run);
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if events.lock().unwrap().iter().any(|event| {
                        event["runId"] == run
                            && event["kind"] == if run == "buddy-error" { "error" } else { "done" }
                    }) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }).await.expect("turn did not complete");
            assert!(app.state::<AppState>().processes.0.lock().unwrap().is_empty());
        }
    };
    let launch_count = || std::fs::read_to_string(&launches).unwrap().lines().count();
    send("buddy-1", None, "model-a").await;
    send("buddy-2", Some("buddy-session"), "model-a").await;
    assert_eq!(launch_count(), 1);
    send("buddy-3", Some("buddy-session"), "model-b").await;
    assert_eq!(launch_count(), 2);

    // Native project MCP changes must invalidate the live process as well.
    std::fs::write(home.join(".mcp.json"), r#"{"mcpServers":{}}"#).unwrap();
    send("buddy-config", Some("buddy-session"), "model-b").await;
    assert_eq!(launch_count(), 3);

    let config = home.join(".mcp.json");
    let modified = std::fs::metadata(&config).unwrap().modified().unwrap();
    std::fs::write(&config, r#"{"mcpServers":[]}"#).unwrap();
    std::fs::File::open(&config).unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(modified)).unwrap();
    send("buddy-same-size-config", Some("buddy-session"), "model-b").await;
    assert_eq!(launch_count(), 4);

    engine::close_idle_codebuddy(app.state(), "buddy-session".into()).await.unwrap();
    send("buddy-4", Some("buddy-session"), "model-b").await;
    assert_eq!(launch_count(), 5);

    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(600)).await;
    tokio::task::yield_now().await;
    tokio::time::resume();
    send("buddy-5", Some("buddy-session"), "model-b").await;
    assert_eq!(launch_count(), 6);
    send("buddy-broken", Some("buddy-session"), "model-b").await;
    assert_eq!(launch_count(), 6);
    send("buddy-after-broken", Some("buddy-session"), "model-b").await;
    assert_eq!(launch_count(), 7);
    send("buddy-diagnostics", Some("buddy-session"), "model-b").await;
    engine::close_idle_codebuddy(app.state(), "buddy-session".into()).await.unwrap();
    send("buddy-after-idle-exit", Some("buddy-session"), "model-b").await;
    assert!(!events.lock().unwrap().iter().any(|event| {
        event["runId"] == "buddy-diagnostics" && event["kind"] == "warn"
    }));
    send("buddy-diagnostics-again", Some("buddy-session"), "model-b").await;
    send("buddy-error", Some("buddy-session"), "model-b").await;
    let captured = events.lock().unwrap();
    let error = captured.iter().find(|event| {
        event["runId"] == "buddy-error" && event["kind"] == "error"
    }).unwrap()["data"].as_str().unwrap();
    assert!(error.contains("current-stdout"), "{error}");
    assert!(!error.contains("old-stdout") && !error.contains("old-stderr"), "{error}");
}

/// The queue drains on `done`. On a turn that does not park its CLI (memory
/// tool, computer use, WSL, plugin sinks, unreadable config), the old process
/// is still exiting then: the next send must start, not be refused.
#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn codebuddy_send_right_after_done_starts_while_old_cli_exits() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    let _env_guard = ENV_LOCK.lock().unwrap();
    let home = temp_home("codebuddy-queue-after-done");
    let bin_dir = home.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let cli = bin_dir.join("codebuddy");
    std::fs::write(&cli, r#"#!/bin/sh
echo '{"type":"system","subtype":"init","session_id":"queue-session"}'
while IFS= read -r line; do
    case "$line" in
        *'"type":"user"'*) echo '{"type":"result","subtype":"success","session_id":"queue-session"}' ;;
    esac
done
sleep 0.3
"#).unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("PATH", format!("{}:/usr/bin:/bin", bin_dir.display()));
    // An oversized project MCP file disables reuse for this launch.
    std::fs::File::create(home.join(".mcp.json")).unwrap().set_len(5 * 1024 * 1024).unwrap();
    let (app, events) = build_app(&home);
    let send = |run: &'static str, session: Option<&'static str>| {
        let app = &app;
        let home = &home;
        async move {
            engine::send_message(
                app.state(), "codebuddy".into(), home.to_string_lossy().into_owned(),
                session.map(str::to_owned), run.into(), Vec::new(), None, None,
                None, None, None, None, Some(run.into()), None, None,
                None, // send_source
            ).await.map(|result| result.run_id)
        }
    };

    send("queue-1", None).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !events.lock().unwrap().iter().any(|e| e["runId"] == "queue-1" && e["kind"] == "done") {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.expect("turn did not complete");
    assert_eq!(send("queue-2", Some("queue-session")).await, Ok("queue-2".to_string()));
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn interrupt_kills_running_child() {
    let _env_guard = ENV_LOCK.lock().unwrap();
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
        None, // send_source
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
    let _env_guard = ENV_LOCK.lock().unwrap();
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

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn omp_send_uses_persisted_tier_and_model_without_touching_cli_config() {
    // On Windows `dirs::home_dir()` ignores `HOME`, so running this integration
    // test would write into the real user's `~/.ccgui-next/settings.json`.
    if cfg!(not(unix)) {
        return;
    }
    let _env_guard = ENV_LOCK.lock().unwrap();
    let home = temp_home("omp-tier");
    std::fs::create_dir_all(home.join(".ccgui-next")).unwrap();
    let bin_dir = home.join("bin");
    let log_dir = home.join("log");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&log_dir).unwrap();
    let script = bin_dir.join("omp");
    // Fake `omp --mode acp` daemon: responds to JSON-RPC handshake, session/new,
    // session/set_config_option, and session/prompt; records launch args and
    // applied model under `log_dir` (never relative cwd).
    let fake_acp = r##"#!/bin/sh
LOG="__LOG__"
printf '%s\n' "$@" > "$LOG/args-$$.txt"
n=0
while IFS= read -r line; do
  prefix=${line%%\"params\":*}
  id=$(printf '%s\n' "$prefix" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  method=$(printf '%s\n' "$prefix" | sed -n 's/.*"method":"\([^"]*\)".*/\1/p')
  [ -z "$id" ] && continue
  case "$method" in
    initialize)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1}}\n' "$id"
      ;;
    session/new)
      n=$((n + 1))
      sid="fake-omp-$n"
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"%s","configOptions":[]}}\n' "$id" "$sid"
      ;;
    session/set_config_option)
      model=$(printf '%s\n' "$line" | sed -n 's/.*"configId":"model","value":"\([^"]*\)".*/\1/p')
      if [ -n "$model" ]; then
        printf '%s\n' "$model" > "$LOG/last-model.txt"
      fi
      printf '{"jsonrpc":"2.0","id":%s,"result":{"configOptions":[]}}\n' "$id"
      ;;
    session/prompt)
      cp "$LOG/args-$$.txt" "$LOG/last-prompt-args.txt"
      psid=$(printf '%s\n' "$line" | sed -n 's/.*"sessionId":"\([^"]*\)".*/\1/p')
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"%s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"ok"}}}}\n' "$psid"
      printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "$id"
      ;;
    *)
      printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id"
      ;;
  esac
done
"##
    .replace("__LOG__", &log_dir.display().to_string());
    std::fs::write(&script, fake_acp).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::env::set_var("PATH", format!("{}:/usr/bin:/bin", bin_dir.display()));
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let (app, events) = build_app(&home);
    let mut settings = ccgui_next_lib::settings::AppSettings::default();
    for (model, tier) in [
        ("openai-codex/gpt-5.4", Some("priority")),
        ("openai-codex/gpt-5.4", Some("default")),
        ("openai-codex/gpt-5.4", None),
        ("openai/gpt-5.4", Some("priority")),
        ("anthropic/claude", Some("priority")),
        ("google/gemini", Some("priority")),
        ("openai-codex/gpt-5.4", Some("priority")),
    ] {
        let _ = std::fs::remove_file(log_dir.join("last-model.txt"));
        let _ = std::fs::remove_file(log_dir.join("last-prompt-args.txt"));
        settings.default_models.insert("omp".into(), model.into());
        settings.omp_openai_service_tier = tier.map(str::to_string);
        ccgui_next_lib::settings::update_app_settings(app.handle().clone(), settings.clone())
            .unwrap();
        events.lock().unwrap().clear();
        engine::send_message(
            app.state(),
            "omp".into(),
            workspace.to_string_lossy().into(),
            None,
            "hi".into(),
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
            None, // send_source
        )
        .await
        .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if events.lock().unwrap().iter().any(|e| e["kind"] == "done") {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "OMP did not complete");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let text = std::fs::read_to_string(log_dir.join("last-prompt-args.txt")).unwrap();
        let args: Vec<_> = text.lines().collect();
        assert!(
            args.windows(2).any(|a| a == ["--mode", "acp"]),
            "expected ACP daemon launch args: {args:?}"
        );
        let actual_tier = args
            .iter()
            .position(|a| *a == "--service-tier")
            .map(|i| args[i + 1]);
        let expected_tier = if model.starts_with("openai-codex/") {
            tier
        } else {
            None
        };
        assert_eq!(actual_tier, expected_tier, "model {model}");
        let applied_model = std::fs::read_to_string(log_dir.join("last-model.txt")).unwrap();
        assert_eq!(applied_model.trim(), model);
        assert!(events
            .lock()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "delta" && e["data"] == "ok"));
    }
    app.state::<AppState>().omp_daemon.kill_spawned();
    assert!(!home.join(".omp/agent/config.yml").exists());
}

/// Fake `codebuddy`: records the launch stdin frames, parks one
/// AskUserQuestion on `can_use_tool`, records the reply, then finishes with
/// the given result line.
#[cfg(unix)]
fn write_fake_codebuddy(dir: &std::path::Path, log: &std::path::Path, result: &Value) {
    let script = r##"#!/bin/sh
read -r l1; printf '%s\n' "$l1" > "__LOG__/1.json"
read -r l2; printf '%s\n' "$l2" > "__LOG__/2.json"
echo '{"type":"system","subtype":"init","session_id":"fake-cb-1"}'
echo '{"type":"control_request","request_id":"perm_1","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","tool_use_id":"call_ask_1","input":__INPUT__}}'
read -r l3; printf '%s\n' "$l3" > "__LOG__/3.json"
echo '__RESULT__'
"##
    .replace("__LOG__", &log.display().to_string())
    .replace("__INPUT__", &codebuddy_ask_input().to_string())
    .replace("__RESULT__", &result.to_string());
    let path = dir.join("codebuddy");
    std::fs::write(&path, script).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
fn codebuddy_ask_input() -> Value {
    serde_json::json!({
        "questions": [
            {"question": "Which color?", "header": "Color", "multiSelect": false,
             "options": [{"label": "Red", "description": "r"}, {"label": "Blue", "description": "b"}]},
            {"question": "Which pets?", "header": "Pets", "multiSelect": true,
             "options": [{"label": "Cat", "description": "c"}, {"label": "Dog", "description": "d"}]}
        ]
    })
}

/// One CodeBuddy turn through the real send → question → answer_question
/// chain; returns the captured events and the three stdin frames.
#[cfg(unix)]
async fn codebuddy_question_round(
    tag: &str,
    answers: Option<Value>,
    result: Value,
) -> (Vec<Value>, [Value; 3]) {
    let home = temp_home(tag);
    let bin_dir = home.join("bin");
    let log = home.join("log");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&log).unwrap();
    write_fake_codebuddy(&bin_dir, &log, &result);
    std::env::set_var("PATH", format!("{}:/usr/bin:/bin", bin_dir.display()));
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let (app, events) = build_app(&home);
    let run_id = format!("run-{tag}");
    engine::send_message(
        app.state(),
        "codebuddy".into(),
        workspace.to_string_lossy().into(),
        None,
        "ask me".into(),
        Vec::new(),
        None,
        None,
        None,
        None,
        Some("auto".into()),
        None,
        Some(run_id.clone()),
        None,
        None,
        None, // send_source
    )
    .await
    .unwrap();
    let wait_for = |kind: &'static str| {
        let events = Arc::clone(&events);
        async move {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                if let Some(event) = events
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|e| e["kind"] == kind)
                    .cloned()
                {
                    return event;
                }
                assert!(std::time::Instant::now() < deadline, "no {kind} event");
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        }
    };
    let question = wait_for("question").await;
    // The card renders the raw tool input, not the parked reply context.
    assert_eq!(question["data"]["input"], codebuddy_ask_input());
    assert_eq!(question["data"]["toolUseId"], "call_ask_1");
    engine::answer_question(
        app.state(),
        run_id,
        question["data"]["requestId"].as_str().unwrap().to_string(),
        answers,
    )
    .await
    .unwrap();
    wait_for("done").await;
    let frame = |n: u8| -> Value {
        let text = std::fs::read_to_string(log.join(format!("{n}.json"))).unwrap();
        serde_json::from_str(text.trim()).unwrap()
    };
    let captured = events.lock().unwrap().clone();
    (captured, [frame(1), frame(2), frame(3)])
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn claude_tool_permission_round_trips_through_stdin() {
    let _env_guard = ENV_LOCK.lock().unwrap();
    let home = temp_home("claude-approval");
    let bin_dir = home.join("bin");
    let workspace = home.join("ws");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let bin = bin_dir.join("claude");
    std::fs::write(&bin, r#"#!/bin/sh
read -r prompt
echo '{"type":"system","subtype":"init","session_id":"fake-approval"}'
echo '{"type":"control_request","request_id":"approve","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"pwd"}}}'
echo '{"type":"control_request","request_id":"deny","request":{"subtype":"can_use_tool","tool_name":"Glob","tool_use_id":"glob-request","input":{"pattern":"*.txt"}}}'
read -r allow
printf '%s
' "$allow" > allow.json
read -r deny
printf '%s
' "$deny" > deny.json
echo '{"type":"control_request","request_id":"cancel","request":{"subtype":"can_use_tool","tool_name":"Read","input":{"file_path":"/tmp/example"}}}'
echo '{"type":"control_cancel_request","request_id":"cancel"}'
echo '{"type":"control_request","request_id":"expire","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"pwd"}}}'
read -r expire
printf '%s\n' "$expire" > expire.json
echo '{"type":"control_request","request_id":"unfinished","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"pwd"}}}'
echo '{"type":"result","subtype":"success","session_id":"fake-approval","permission_denials":[{"tool_name":"Glob","tool_use_id":"glob-request","tool_input":{"path":"/tmp/request"}},{"tool_name":"Read","tool_use_id":"independent","tool_input":{"file_path":"/tmp/other"}},{"tool_name":"Glob","tool_input":{"path":"/tmp/no-id"}}],"usage":{"input_tokens":1,"output_tokens":1}}'
"#).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("PATH", format!("{}:/usr/bin:/bin", bin_dir.display()));
    let (app, events) = build_app(&home);
    let result = engine::send_message(
        app.state(),
        "claude".into(),
        workspace.to_string_lossy().into(),
        None,
        "check permissions".into(),
        Vec::new(),
        None,
        None,
        None,
        None,
        Some("auto".into()),
        None,
        None,
        None,
        None,
        None, // send_source
    )
    .await
    .unwrap();
    let wait_for = |kind: &'static str, id: Option<&'static str>| {
        let events = Arc::clone(&events);
        async move {
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                if let Some(event) = events
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|event| {
                        event["kind"] == kind
                            && id.is_none_or(|id| event["data"]["requestId"] == id)
                    })
                    .cloned()
                {
                    return event;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "missing {kind} {id:?}"
                );
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        }
    };
    let ask = wait_for("question", Some("approve")).await;
    assert_eq!(
        ask["data"]["permission"],
        serde_json::json!({
            "toolName": "Bash", "input": { "command": "pwd" },
        })
    );
    let denied_ask = wait_for("question", Some("deny")).await;
    assert_eq!(denied_ask["data"]["toolUseId"], "glob-request");
    let run = result.run_id;
    assert!(engine::answer_question(
        app.state(),
        run.clone(),
        "approve".into(),
        Some(serde_json::json!({ "decision": "allow", "updatedInput": {} })),
    )
    .await
    .is_err());
    let (first, second) = tokio::join!(
        engine::answer_question(
            app.state(),
            run.clone(),
            "approve".into(),
            Some(serde_json::json!({ "decision": "allow" }))
        ),
        engine::answer_question(
            app.state(),
            run.clone(),
            "approve".into(),
            Some(serde_json::json!({ "decision": "allow" }))
        ),
    );
    assert_ne!(first.is_ok(), second.is_ok());
    let allowed = wait_for("question_settled", Some("approve")).await;
    assert_eq!(
        allowed["data"],
        serde_json::json!({ "requestId": "approve", "decision": "allow" })
    );
    engine::answer_question(app.state(), run.clone(), "deny".into(), None)
        .await
        .unwrap();
    wait_for("question_settled", Some("cancel")).await;
    assert!(engine::answer_question(
        app.state(),
        run.clone(),
        "cancel".into(),
        Some(serde_json::json!({ "decision": "allow" })),
    )
    .await
    .is_err());
    wait_for("question", Some("expire")).await;
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(301)).await;
    tokio::time::resume();
    let expired = wait_for("question_settled", Some("expire")).await;
    assert_eq!(
        expired["data"],
        serde_json::json!({ "requestId": "expire" })
    );
    wait_for("question_settled", Some("unfinished")).await;
    wait_for("done", None).await;
    let frame = |file| -> Value {
        serde_json::from_str(&std::fs::read_to_string(workspace.join(file)).unwrap()).unwrap()
    };
    assert_eq!(
        frame("allow.json")["response"]["response"],
        serde_json::json!({
            "behavior": "allow", "updatedInput": { "command": "pwd" },
        })
    );
    // The model acts on the deny text: a user refusal must not read like a
    // timeout, and neither may pretend the other happened.
    let user_denied = frame("deny.json")["response"]["response"].clone();
    assert_eq!(user_denied["behavior"], "deny");
    assert_eq!(
        user_denied["message"],
        "The user denied permission for this Glob call."
    );
    let timed_out = frame("expire.json")["response"]["response"].clone();
    assert_eq!(timed_out["behavior"], "deny");
    assert!(
        timed_out["message"]
            .as_str()
            .is_some_and(|m| m.starts_with("Nobody answered the permission prompt for this Bash call")),
        "{timed_out}"
    );
    let events = events.lock().unwrap();
    let denials: Vec<_> = events
        .iter()
        .filter(|event| event["kind"] == "permission_denied")
        .map(|event| &event["data"]["toolUseId"])
        .collect();
    assert_eq!(
        denials,
        vec![&serde_json::json!("independent"), &Value::Null]
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| {
                event["kind"] == "question_settled" && event["data"]["requestId"] == "approve"
            })
            .count(),
        1
    );
}

/// CodeBuddy only offers AskUserQuestion to a stream-json host that declared
/// the capability in `initialize`, and reads replies as `{allowed,
/// updatedInput}` with string answers. A skip is its native `_action:
/// "skip_question"`; even if the CLI still reports the question in
/// `permission_denials`, no "permission required" card may appear.
#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn codebuddy_question_card_round_trips_and_skip_is_not_a_denial() {
    let _env_guard = ENV_LOCK.lock().unwrap();
    let done = serde_json::json!({
        "type": "result", "subtype": "success", "is_error": false,
        "session_id": "fake-cb-1", "permission_denials": []
    });
    let (events, [init, user, reply]) = codebuddy_question_round(
        "codebuddy-answer",
        Some(serde_json::json!({"Which color?": "Red", "Which pets?": ["Cat", "Dog"]})),
        done,
    )
    .await;
    assert_eq!(init["type"], "control_request");
    assert_eq!(init["request"]["subtype"], "initialize");
    assert_eq!(init["request"]["hasPrompt"], true);
    assert_eq!(init["request"]["capabilities"]["askUserQuestion"], true);
    assert_eq!(user["type"], "user");
    assert_eq!(reply["type"], "control_response");
    assert_eq!(reply["response"]["request_id"], "perm_1");
    let mut expected = codebuddy_ask_input();
    expected["answers"] = serde_json::json!({"Which color?": "Red", "Which pets?": "Cat, Dog"});
    assert_eq!(
        reply["response"]["response"],
        serde_json::json!({"allowed": true, "tool_use_id": "call_ask_1", "updatedInput": expected})
    );
    assert!(!events.iter().any(|e| e["kind"] == "permission_denied"));

    let declined = serde_json::json!({
        "type": "result", "subtype": "success", "is_error": false,
        "session_id": "fake-cb-1",
        "permission_denials": [{
            "tool_name": "AskUserQuestion", "tool_use_id": "call_ask_1",
            "tool_input": codebuddy_ask_input()
        }]
    });
    let (events, [_, _, reply]) =
        codebuddy_question_round("codebuddy-skip", None, declined).await;
    let mut expected = codebuddy_ask_input();
    expected["answers"] = serde_json::json!({"_action": "skip_question"});
    assert_eq!(
        reply["response"]["response"],
        serde_json::json!({"allowed": true, "tool_use_id": "call_ask_1", "updatedInput": expected})
    );
    assert!(
        !events.iter().any(|e| e["kind"] == "permission_denied"),
        "a skipped question surfaced as a permission card"
    );
}

// ---- PR #1566 review regressions ----

#[cfg(unix)]
const APPROVAL_INIT: &str = r#"echo '{"type":"system","subtype":"init","session_id":"bg-1"}'
"#;
#[cfg(unix)]
const APPROVAL_BACKGROUND_TASK: &str = r#"echo '{"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"a1"}]}'
"#;
#[cfg(unix)]
const APPROVAL_ASK: &str = r#"echo '{"type":"control_request","request_id":"bg","request":{"subtype":"can_use_tool","tool_name":"Bash","agent_id":"a1","input":{"command":"pwd"}}}'
"#;
#[cfg(unix)]
const APPROVAL_RESULT: &str = r#"echo '{"type":"result","subtype":"success","session_id":"bg-1"}'
"#;
#[cfg(unix)]
const APPROVAL_PLAN_EXIT: &str = r#"echo '{"type":"control_request","request_id":"exit","request":{"subtype":"can_use_tool","tool_name":"ExitPlanMode","input":{"plan":"1. edit a.ts"}}}'
"#;
#[cfg(unix)]
const APPROVAL_RECORD_REPLY: &str =
    "read -r reply\nprintf '%s\\n' \"$reply\" > reply.json\nsleep 30\n";

#[cfg(unix)]
fn fake_claude_app(
    tag: &str,
    body: &str,
) -> (
    tauri::App<tauri::test::MockRuntime>,
    Arc<Mutex<Vec<Value>>>,
    std::path::PathBuf,
) {
    use std::os::unix::fs::PermissionsExt;
    let home = temp_home(tag);
    let bin_dir = home.join("bin");
    let workspace = home.join("ws");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let _ = std::fs::remove_file(workspace.join("reply.json"));
    let bin = bin_dir.join("claude");
    std::fs::write(&bin, format!("#!/bin/sh\nread -r prompt\n{body}")).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("PATH", format!("{}:/usr/bin:/bin", bin_dir.display()));
    let (app, events) = build_app(&home);
    (app, events, workspace)
}

/// Fake `claude` that runs `body` after reading the prompt line.
#[cfg(unix)]
async fn start_approval_run(
    tag: &str,
    body: &str,
    permission: &str,
) -> (
    tauri::App<tauri::test::MockRuntime>,
    Arc<Mutex<Vec<Value>>>,
    String,
    std::path::PathBuf,
) {
    let (app, events, workspace) = fake_claude_app(tag, body);
    let run = engine::send_message(
        app.state(),
        "claude".into(),
        workspace.to_string_lossy().into(),
        None,
        "go".into(),
        Vec::new(),
        None,
        None,
        None,
        None,
        Some(permission.into()),
        None,
        None,
        None,
        None,
        None, // send_source
    )
    .await
    .unwrap()
    .run_id;
    (app, events, run, workspace)
}

/// Poll for up to 5s.
#[cfg(unix)]
async fn eventually<T>(mut found: impl FnMut() -> Option<T>) -> Option<T> {
    for _ in 0..250 {
        if let Some(value) = found() {
            return Some(value);
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    None
}

#[cfg(unix)]
fn position(events: &Mutex<Vec<Value>>, kind: &str) -> Option<usize> {
    events
        .lock()
        .unwrap()
        .iter()
        .position(|e| e["kind"] == kind)
}

#[cfg(unix)]
fn recorded_reply(workspace: &std::path::Path) -> Option<Value> {
    let reply = std::fs::read_to_string(workspace.join("reply.json")).ok()?;
    serde_json::from_str(&reply).ok()
}

/// A deny the host sent without asking anyone must say so, not read as the
/// user's own refusal.
#[cfg(unix)]
fn assert_unshown_deny(reply: &Value) {
    let response = &reply["response"]["response"];
    assert_eq!(response["behavior"], "deny");
    assert!(
        response["message"]
            .as_str()
            .is_some_and(|m| m.contains("could not be shown to the user")),
        "{response}"
    );
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_rechecks_engine_and_directory_grants() {
    use ccgui_next_lib::config::{set_engine_enabled, LOCAL_PROVIDER_ID};
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let body = [
        "printf '%s\\n' \"$@\" > launch-args\n",
        APPROVAL_INIT,
        APPROVAL_BACKGROUND_TASK,
        APPROVAL_RESULT,
        "read -r next\n",
    ]
    .concat();
    let (app, events, workspace) = fake_claude_app("parked-grants", &body);
    let home = workspace.parent().unwrap();
    assert_eq!(ccgui_next_lib::paths::app_home(), home.join(".ccgui-next"));
    std::fs::create_dir_all(home.join(".ccgui-next")).unwrap();
    let state = app.state::<AppState>();
    let send = |session| {
        engine::send_message(
            app.state(),
            "claude".into(),
            workspace.to_string_lossy().into(),
            session,
            "go".into(),
            Vec::new(),
            None,
            None,
            None,
            None,
            Some("auto".into()),
            Some(LOCAL_PROVIDER_ID.into()),
            None,
            None,
            None,
            None, // send_source
        )
    };
    let mut run = send(None).await.unwrap().run_id;
    eventually(|| position(&events, "done"))
        .await
        .expect("done");
    set_engine_enabled(app.state(), "claude".into(), false).unwrap();
    let disabled = send(Some("bg-1".into())).await;
    set_engine_enabled(app.state(), "claude".into(), true).unwrap();
    assert!(matches!(disabled, Err(e) if e.contains("disabled")));
    assert!(state.processes.is_awaiting_followup(&run));

    let extra = home.join("extra");
    std::fs::create_dir_all(&extra).unwrap();
    let path = extra.to_str().unwrap();
    for granted in [true, false] {
        if granted {
            state.db.add_granted_root(path).unwrap();
        } else {
            state.db.remove_granted_root(path).unwrap();
        }
        let next = send(Some("bg-1".into())).await.unwrap().run_id;
        assert_ne!(next, run);
        eventually(|| state.processes.is_awaiting_followup(&next).then_some(()))
            .await
            .expect("replacement parked");
        let args = std::fs::read_to_string(workspace.join("launch-args")).unwrap();
        assert_eq!(args.lines().any(|arg| arg == path), granted);
        run = next;
    }
    let _ = engine::interrupt_run(app.state(), run).await;
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn default_settings_reuse_parked_claude_process() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let body = [
        APPROVAL_INIT,
        APPROVAL_BACKGROUND_TASK,
        APPROVAL_RESULT,
        "read -r next\nprintf '%s\\n' \"$next\" > reply.json\n",
        "echo '{\"type\":\"system\",\"subtype\":\"background_tasks_changed\",\"tasks\":[]}'\n",
        APPROVAL_RESULT,
    ]
    .concat();
    let (app, events, run, workspace) = start_approval_run("default-followup", &body, "auto").await;
    eventually(|| position(&events, "done"))
        .await
        .expect("done");
    let next = engine::send_message(
        app.state(),
        "claude".into(),
        workspace.to_string_lossy().into(),
        Some("bg-1".into()),
        "continue".into(),
        Vec::new(),
        None,
        None,
        None,
        None,
        Some("auto".into()),
        None,
        None,
        None,
        None,
        None, // send_source
    )
    .await
    .unwrap();
    assert_ne!(next.run_id, run);
    assert!(!engine::interrupt_run(app.state(), run).await.unwrap());
    let line = eventually(|| recorded_reply(&workspace)).await.unwrap();
    assert!(line["message"]["content"].to_string().contains("continue"));
    eventually(|| {
        events
            .lock()
            .unwrap()
            .iter()
            .any(|e| e["runId"] == next.run_id && e["kind"] == "done")
            .then_some(())
    })
    .await
    .expect("empty reply must settle the new turn");
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn claude_prediction_reuse_initializes_once_and_honors_handoff_cancellation() {
    use ccgui_next_lib::settings::set_prompt_suggestions;
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for (tag, initially_on, disable_during_write, rejected) in [
        ("prediction-on", true, false, false),
        ("prediction-off", false, false, false),
        ("prediction-cancel", true, true, false),
        ("prediction-rejected", true, false, true),
    ] {
        // Read one byte, then block a payload larger than the pipe until
        // the test has finished changing the setting.
        let body = [
            r#"printf '%s\n' "$prompt" > frames
case "$prompt" in
  *initialize*) read -r first; printf '%s\n' "$first" >> frames ;;
esac
"#,
            if rejected {
                r#"echo '{"type":"control_response","response":{"request_id":"ccgui-prompt-suggestions","subtype":"error"}}'
"#
            } else {
                ""
            },
            APPROVAL_INIT,
            APPROVAL_BACKGROUND_TASK,
            APPROVAL_RESULT,
            r#"dd bs=1 count=1 > started 2>/dev/null
for i in $(seq 1 500); do
  [ -f release ] && break
  sleep 0.01
done
read -r next
printf '%s%s\n' "$(cat started)" "$next" >> frames
echo '{"type":"system","subtype":"background_tasks_changed","tasks":[]}'
"#,
            APPROVAL_RESULT,
            r#"echo '{"type":"prompt_suggestion","suggestion":"next step"}'
"#,
        ]
        .concat();
        let (app, events, ws) = fake_claude_app(tag, &body);
        assert!(ccgui_next_lib::paths::app_home().starts_with(ws.parent().unwrap()));
        std::fs::create_dir_all(ccgui_next_lib::paths::app_home()).unwrap();
        set_prompt_suggestions(app.handle().clone(), initially_on).unwrap();
        let send = |session, prompt| {
            engine::send_message(
                app.state(),
                "claude".into(),
                ws.to_string_lossy().into(),
                session,
                prompt,
                vec![],
                None,
                None,
                None,
                None,
                Some("auto".into()),
                None,
                None,
                None,
                None,
                Some("user".into()),
            )
        };
        let old = send(None, "go".into()).await.unwrap().run_id;
        eventually(|| position(&events, "done")).await.unwrap();
        assert!(app.state::<AppState>().processes.is_awaiting_followup(&old));
        if !initially_on {
            set_prompt_suggestions(app.handle().clone(), true).unwrap();
        }
        let next = send(Some("bg-1".into()), "x".repeat(256 * 1024));
        let release = async {
            eventually(|| (std::fs::metadata(ws.join("started")).ok()?.len() == 1).then_some(()))
                .await
                .expect("follow-up write started");
            if disable_during_write {
                set_prompt_suggestions(app.handle().clone(), false).unwrap();
            }
            std::fs::write(ws.join("release"), "").unwrap();
        };
        let (result, _) = tokio::join!(next, release);
        let run = result.unwrap().run_id;
        let expected = initially_on && !disable_during_write && !rejected;
        let suggested = || {
            events.lock().unwrap().iter().any(|e| {
                e["runId"] == run
                    && e["kind"] == "prompt_suggestion"
                    && e["data"]["text"] == "next step"
            })
        };
        eventually(|| {
            let finished = app
                .state::<AppState>()
                .processes
                .live_run_ids(std::slice::from_ref(&run))
                .is_empty();
            let done = events
                .lock()
                .unwrap()
                .iter()
                .any(|e| e["runId"] == run && e["kind"] == "done");
            (finished && done && (!expected || suggested())).then_some(())
        })
        .await
        .expect("second turn must settle");
        let frames = std::fs::read_to_string(ws.join("frames")).unwrap();
        let kinds: Vec<_> = frames
            .lines()
            .map(|line| {
                let frame: Value = serde_json::from_str(line).unwrap();
                frame["type"].as_str().unwrap().to_owned()
            })
            .collect();
        if initially_on {
            assert_eq!(kinds, ["control_request", "user", "user"]);
        } else {
            assert_eq!(kinds, ["user", "user"]);
        }
        assert_eq!(suggested(), expected, "{tag}");
    }
}

#[cfg(unix)]
async fn interject(
    app: &tauri::App<tauri::test::MockRuntime>,
    ws: &std::path::Path,
    id: &str,
    text: &str,
    effort: Option<&str>,
    images: Option<Vec<String>>,
) -> Result<String, String> {
    engine::send_message(
        app.state(),
        "claude".into(),
        ws.to_string_lossy().into(),
        Some("bg-1".into()),
        text.into(),
        vec![],
        None,
        images,
        None,
        effort.map(str::to_owned),
        Some("auto".into()),
        None,
        Some(id.into()),
        None,
        None,
        None, // send_source
    )
    .await
    .map(|result| result.run_id)
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_routes_to_current_channel_and_workspace() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let body = [
        "printf '%s %s %s\\n' \"$$\" \"$ANTHROPIC_BASE_URL\" \"$prompt\" >> received\n",
        APPROVAL_INIT, APPROVAL_BACKGROUND_TASK, APPROVAL_RESULT,
        "read -r next && printf '%s %s %s\\n' \"$$\" \"$ANTHROPIC_BASE_URL\" \"$next\" >> received\n",
    ].concat();
    let (app, _, ws) = fake_claude_app("channel-change", &body);
    let home = ws.parent().unwrap();
    let config = home.join(".ccgui-next/config.json");
    assert_eq!(ccgui_next_lib::paths::config_path(), config);
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    let other = home.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let mut previous = String::new();
    for (id, channel, host, dir) in [
        ("first", "a", "first.example", &ws),
        ("edited", "a", "edited.example", &ws),
        ("switched", "b", "other.example", &ws),
        ("moved", "b", "other.example", &other),
    ] {
        let settings = serde_json::json!({"claude":{"current":channel,"providers":{
            (channel):{"baseUrl":format!("https://{host}"),"model":"same"}
        }}});
        std::fs::write(&config, settings.to_string()).unwrap();
        interject(&app, dir, id, id, None, None).await.unwrap();
        eventually(|| {
            app.state::<AppState>()
                .processes
                .is_awaiting_followup(id)
                .then_some(())
        })
        .await
        .expect("process parked");
        let data = std::fs::read_to_string(dir.join("received")).unwrap();
        let line = data.lines().last().unwrap();
        assert!(line.contains(host) && line.contains(id), "{line}");
        let pid = line.split_whitespace().next().unwrap();
        assert_ne!(pid, previous);
        previous = pid.to_owned();
    }
    engine::interrupt_run(app.state(), "moved".into())
        .await
        .unwrap();
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_validates_images_before_replacement() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let body = [
        "echo $$ >> launches\n",
        APPROVAL_INIT,
        APPROVAL_BACKGROUND_TASK,
        APPROVAL_RESULT,
        "read -r next && echo \"$next\" > reply.json\n",
        APPROVAL_RESULT,
        "read -r more\n",
    ]
    .concat();
    let (app, events, old, ws) = start_approval_run("parked-images", &body, "auto").await;
    eventually(|| position(&events, "done")).await.unwrap();
    for effort in [None, Some("low")] {
        assert!(interject(
            &app,
            &ws,
            "bad",
            "invalid",
            effort,
            Some(vec!["missing.png".into()])
        )
        .await
        .is_err());
        assert!(app.state::<AppState>().processes.is_awaiting_followup(&old));
    }
    let image = || Some(vec!["data:image/png;base64,iVBORw0KGgo=".into()]);
    interject(&app, &ws, "retry", "valid", Some("medium"), image())
        .await
        .unwrap();
    eventually(|| {
        app.state::<AppState>()
            .processes
            .is_awaiting_followup("retry")
            .then_some(())
    })
    .await
    .unwrap();
    assert!(recorded_reply(&ws).unwrap().to_string().contains("valid"));
    assert_eq!(
        std::fs::read_to_string(ws.join("launches"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    interject(&app, &ws, "low", "changed", Some("low"), image())
        .await
        .unwrap();
    eventually(|| {
        app.state::<AppState>()
            .processes
            .is_awaiting_followup("low")
            .then_some(())
    })
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(ws.join("launches"))
            .unwrap()
            .lines()
            .count(),
        2
    );
    engine::interrupt_run(app.state(), "low".into())
        .await
        .unwrap();
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_settles_before_first_token_and_rejects_parallel_send() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for (tag, ending) in [
        (
            "early-error",
            r#"echo '{"type":"result","subtype":"error","is_error":true,"result":"failed"}'"#,
        ),
        ("early-eof", "exit 7"),
    ] {
        let body = [
            "echo $$ >> launches\n",
            APPROVAL_INIT,
            APPROVAL_BACKGROUND_TASK,
            APPROVAL_RESULT,
            "read -r next\ntouch received\nwhile [ ! -e release ]; do sleep 0.02; done\n",
            ending,
        ]
        .concat();
        let (app, events, old, ws) = start_approval_run(tag, &body, "auto").await;
        eventually(|| position(&events, "done")).await.unwrap();
        assert_eq!(
            interject(&app, &ws, "turn-a", "hello", None, None)
                .await
                .unwrap(),
            "turn-a"
        );
        eventually(|| ws.join("received").exists().then_some(()))
            .await
            .unwrap();
        assert!(!engine::interrupt_run(app.state(), old).await.unwrap());
        assert_eq!(
            interject(&app, &ws, "turn-b", "other", None, None)
                .await
                .unwrap_err(),
            "CCGUI_FOLLOWUP_CHANGED"
        );
        std::fs::write(ws.join("release"), "").unwrap();
        eventually(|| {
            events
                .lock()
                .unwrap()
                .iter()
                .any(|e| e["runId"] == "turn-a" && e["kind"] == "error")
                .then_some(())
        })
        .await
        .expect(tag);
        assert_eq!(
            std::fs::read_to_string(ws.join("launches"))
                .unwrap()
                .lines()
                .count(),
            1
        );
    }
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_stop_during_blocked_write_never_resends() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let body = [
        "echo $$ >> launches\n",
        APPROVAL_INIT,
        APPROVAL_BACKGROUND_TASK,
        APPROVAL_RESULT,
        "dd bs=1 count=1 > started 2>/dev/null\nexec sleep 30\n",
    ]
    .concat();
    let (app, events, old, ws) = start_approval_run("parked-stop", &body, "auto").await;
    eventually(|| position(&events, "done")).await.unwrap();
    let prompt = "x".repeat(512 * 1024);
    let send = interject(&app, &ws, "blocked", &prompt, None, None);
    let stop = async {
        eventually(|| (std::fs::metadata(ws.join("started")).ok()?.len() == 1).then_some(()))
            .await
            .expect("the CLI must have started reading the interjection");
        assert!(app.state::<AppState>().processes.is_awaiting_followup(&old));
        assert!(engine::interrupt_run(app.state(), "bg-1".into())
            .await
            .unwrap());
        let _ = engine::interrupt_run(app.state(), "blocked".into()).await;
    };
    let (sent, _) = tokio::join!(send, stop);
    assert!(sent.is_err());
    assert_eq!(
        std::fs::read_to_string(ws.join("launches"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_broken_pipe_restarts_once_without_cancellation() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let body = [
        "printf '%s\\n' \"$prompt\" >> received\n",
        "exec 0<&-\n",
        APPROVAL_INIT,
        APPROVAL_BACKGROUND_TASK,
        APPROVAL_RESULT,
        "exec sleep 30\n",
    ]
    .concat();
    let (app, events, _, ws) = start_approval_run("parked-broken", &body, "auto").await;
    eventually(|| position(&events, "done")).await.unwrap();
    interject(&app, &ws, "fallback", "fresh", None, None)
        .await
        .unwrap();
    eventually(|| {
        app.state::<AppState>()
            .processes
            .is_awaiting_followup("fallback")
            .then_some(())
    })
    .await
    .unwrap();
    let lines = std::fs::read_to_string(ws.join("received")).unwrap();
    assert_eq!(lines.lines().count(), 2);
    assert_eq!(lines.matches("fresh").count(), 1);
    engine::interrupt_run(app.state(), "fallback".into())
        .await
        .unwrap();
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn approval_pending_at_parked_done_still_gets_a_reply() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let body = [
        APPROVAL_INIT,
        APPROVAL_BACKGROUND_TASK,
        APPROVAL_ASK,
        APPROVAL_RESULT,
        APPROVAL_RECORD_REPLY,
    ]
    .concat();
    let (app, events, run, workspace) =
        start_approval_run("approval-bg-before", &body, "auto").await;
    eventually(|| position(&events, "done"))
        .await
        .expect("done");
    let reply = eventually(|| recorded_reply(&workspace)).await;
    let _ = engine::interrupt_run(app.state(), run).await;
    let reply = reply.expect("the parked CLI must receive a reply");
    assert_eq!(reply["response"]["request_id"], "bg");
    assert_unshown_deny(&reply);
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn approval_after_parked_done_is_denied_without_a_card() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let body = [
        APPROVAL_INIT,
        APPROVAL_BACKGROUND_TASK,
        APPROVAL_RESULT,
        "sleep 1\n",
        APPROVAL_ASK,
        APPROVAL_RECORD_REPLY,
    ]
    .concat();
    let (app, events, run, workspace) =
        start_approval_run("approval-bg-after", &body, "auto").await;
    eventually(|| position(&events, "done"))
        .await
        .expect("done");
    let reply = eventually(|| recorded_reply(&workspace)).await;
    let _ = engine::interrupt_run(app.state(), run).await;
    assert_unshown_deny(&reply.expect("the parked CLI must receive a reply"));
    assert!(position(&events, "question").is_none());
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn plan_exit_is_not_offered_as_a_one_off_tool_approval() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let body = [APPROVAL_INIT, APPROVAL_PLAN_EXIT, APPROVAL_RECORD_REPLY].concat();
    let (app, events, run, workspace) = start_approval_run("approval-plan", &body, "plan").await;
    let reply = eventually(|| recorded_reply(&workspace)).await;
    let _ = engine::interrupt_run(app.state(), run).await;
    assert_unshown_deny(&reply.expect("the CLI must receive a reply"));
    assert!(position(&events, "question").is_none());
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn pending_approval_reports_awaiting_user_until_decided() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let second_request = APPROVAL_ASK.replace(r#""request_id":"bg""#, r#""request_id":"bg-2""#);
    let body = [
        APPROVAL_INIT,
        APPROVAL_ASK,
        &second_request,
        "read -r first_reply\n",
        APPROVAL_RECORD_REPLY,
    ]
    .concat();
    let (app, events, run, _workspace) =
        start_approval_run("approval-activity", &body, "auto").await;
    eventually(|| {
        events
            .lock()
            .unwrap()
            .iter()
            .any(|event| event["kind"] == "question" && event["data"]["requestId"] == "bg-2")
            .then_some(())
    })
    .await
    .expect("both approvals pending");
    let waiting =
        serde_json::to_value(engine::run_activity(vec![run.clone()]).await.unwrap()).unwrap();
    engine::answer_question(
        app.state(),
        run.clone(),
        "bg".into(),
        Some(serde_json::json!({ "decision": "allow" })),
    )
    .await
    .unwrap();
    eventually(|| position(&events, "question_settled"))
        .await
        .expect("settled");
    let between =
        serde_json::to_value(engine::run_activity(vec![run.clone()]).await.unwrap()).unwrap();
    engine::answer_question(app.state(), run.clone(), "bg-2".into(), None)
        .await
        .unwrap();
    assert_eq!(between[0]["awaitingUser"], true);
    let after =
        serde_json::to_value(engine::run_activity(vec![run.clone()]).await.unwrap()).unwrap();
    let _ = engine::interrupt_run(app.state(), run).await;
    assert_eq!(
        waiting[0]["awaitingUser"], true,
        "waiting for the user is not reported"
    );
    assert_eq!(after[0]["awaitingUser"], false);
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn approval_write_failure_does_not_report_an_accepted_decision() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let body = [
        APPROVAL_INIT,
        "exec 0<&-\n",
        APPROVAL_ASK,
        "while [ ! -f reply.json ]; do sleep 0.02; done\n",
        APPROVAL_RESULT,
    ]
    .concat();
    let (app, events, run, workspace) =
        start_approval_run("approval-stdin-closed", &body, "auto").await;
    eventually(|| position(&events, "question"))
        .await
        .expect("approval");
    let error = engine::answer_question(
        app.state(),
        run.clone(),
        "bg".into(),
        Some(serde_json::json!({ "decision": "allow" })),
    )
    .await
    .expect_err("writing to a closed stdin must fail");
    assert!(error.contains("write to the session's stdin"), "{error}");
    assert!(position(&events, "question_settled").is_none());
    std::fs::write(workspace.join("reply.json"), []).unwrap();
    eventually(|| position(&events, "done"))
        .await
        .expect("done");
    let captured = events.lock().unwrap();
    let settled = captured
        .iter()
        .find(|e| e["kind"] == "question_settled")
        .expect("exit settles the failed approval");
    assert_eq!(settled["data"], serde_json::json!({ "requestId": "bg" }));
    assert!(
        captured
            .iter()
            .position(|e| e["kind"] == "question_settled")
            < captured.iter().position(|e| e["kind"] == "done")
    );
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn approval_failed_parked_deny_settles_and_ends_the_run() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let body = [
        APPROVAL_INIT,
        APPROVAL_BACKGROUND_TASK,
        "exec 0<&-\n",
        APPROVAL_ASK,
        APPROVAL_RESULT,
        "sleep 30\n",
    ]
    .concat();
    let (app, events, run, _) =
        start_approval_run("approval-parked-stdin-closed", &body, "auto").await;
    eventually(|| position(&events, "error"))
        .await
        .expect("failed deny is surfaced");
    let captured = events.lock().unwrap();
    let settled = captured
        .iter()
        .find(|e| e["kind"] == "question_settled")
        .expect("failed deny cancels the outstanding approval");
    assert_eq!(settled["data"], serde_json::json!({ "requestId": "bg" }));
    assert!(captured.iter().all(|e| e["kind"] != "done"));
    drop(captured);
    eventually(|| {
        (!app
            .state::<AppState>()
            .processes
            .0
            .lock()
            .unwrap()
            .contains_key(&run))
        .then_some(())
    })
    .await
    .expect("failed parked run no longer registered");
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_drains_auto_reply_during_partial_write() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let delta = |s: &str| {
        format!("echo '{{\"type\":\"stream_event\",\"event\":{{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"text_delta\",\"text\":\"{s}\"}}}}}}'\n")
    };
    let body = [
        APPROVAL_INIT,
        APPROVAL_BACKGROUND_TASK,
        APPROVAL_RESULT,
        "dd bs=1 count=1 >/dev/null 2>/dev/null\n",
        "echo '{\"type\":\"system\",\"subtype\":\"background_tasks_changed\",\"tasks\":[]}'\n",
        &delta("OLD-AUTO"),
        APPROVAL_RESULT,
        "read -r rest\n",
        &delta("NEW-ANSWER"),
        APPROVAL_RESULT,
    ]
    .concat();
    let (app, events, old, ws) = start_approval_run("partial-auto", &body, "auto").await;
    eventually(|| position(&events, "done")).await.unwrap();
    interject(&app, &ws, "new", &"x".repeat(512 * 1024), None, None)
        .await
        .unwrap();
    eventually(|| {
        events
            .lock()
            .unwrap()
            .iter()
            .any(|e| e["runId"] == "new" && e["kind"] == "done")
            .then_some(())
    })
    .await
    .unwrap();
    let replies: Vec<_> = events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "delta")
        .map(|e| (e["runId"].clone(), e["data"].clone()))
        .collect();
    assert_eq!(
        replies,
        vec![
            (Value::from(old), Value::from("OLD-AUTO")),
            (Value::from("new"), Value::from("NEW-ANSWER"))
        ]
    );
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_declines_questions_that_have_no_visible_owner() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for (tag, close) in [("parked-ask", false), ("parked-ask-closed", true)] {
        let body = [
            APPROVAL_INIT,
            APPROVAL_BACKGROUND_TASK,
            APPROVAL_RESULT,
            if close { "exec 0<&-\n" } else { "" },
            r#"echo '{"type":"control_request","parent_tool_use_id":"p","request_id":"ask","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[{"question":"which?"}]}}}'
"#,
            if close { "exec sleep 30\n" } else { APPROVAL_RECORD_REPLY },
        ].concat();
        let (app, events, old, ws) = start_approval_run(tag, &body, "auto").await;
        if close {
            let idx = eventually(|| position(&events, "error"))
                .await
                .expect("failed decline");
            assert_eq!(
                events.lock().unwrap()[idx]["data"],
                "CCGUI_FOLLOWUP_REPLY_FAILED"
            );
            assert!(!app.state::<AppState>().processes.is_awaiting_followup(&old));
        } else {
            let reply = eventually(|| recorded_reply(&ws)).await;
            let _ = engine::interrupt_run(app.state(), old).await;
            let reply = reply.expect("a parked question must not block the CLI");
            assert_eq!(reply["response"]["request_id"], "ask");
            assert_eq!(reply["response"]["response"]["behavior"], "deny");
        }
        assert!(position(&events, "question").is_none());
    }
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn committed_interjection_is_not_reported_as_unsent_on_old_turn_failure() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for (tag, end) in [
        (
            "queued-error",
            r#"echo '{"type":"result","subtype":"error_during_execution","is_error":true,"result":"old failed","session_id":"bg-1"}'"#,
        ),
        ("queued-eof", "exit 0"),
    ] {
        let body = [
            APPROVAL_INIT, APPROVAL_BACKGROUND_TASK, APPROVAL_RESULT,
            r#"dd bs=1 count=1 > user.json 2>/dev/null
echo '{"type":"system","subtype":"background_tasks_changed","tasks":[]}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"prior"}}}'
echo '{"type":"control_request","request_id":"bg","request":{"subtype":"elicitation"}}'
read -r rest || exit 1
printf '%s' "$rest" >> user.json
read -r control || exit 1
echo "$control" > reply.json
"#,
            end,
        ].concat();
        let (app, events, _, ws) = start_approval_run(tag, &body, "auto").await;
        eventually(|| position(&events, "done")).await.unwrap();
        let text = "x".repeat(512 * 1024);
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            interject(&app, &ws, "new", &text, None, None),
        )
        .await
        .unwrap();
        let received: Value =
            serde_json::from_slice(&std::fs::read(ws.join("user.json")).unwrap()).unwrap();
        assert_eq!(
            received["message"]["content"][0]["text"].as_str(),
            Some(text.as_str())
        );
        assert_eq!(recorded_reply(&ws).unwrap()["response"]["request_id"], "bg");
        assert_eq!(result.unwrap_err(), "CCGUI_FOLLOWUP_DELIVERY_UNKNOWN");
    }
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn control_reply_unblocks_auto_turn_before_interjection_ack() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let body = [
        APPROVAL_INIT,
        APPROVAL_BACKGROUND_TASK,
        APPROVAL_RESULT,
        r#"dd bs=1 count=1 >/dev/null 2>/dev/null
echo '{"type":"system","subtype":"background_tasks_changed","tasks":[]}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"prior"}}}'
echo '{"type":"control_request","request_id":"bg","request":{"subtype":"elicitation"}}'
read -r rest
read -r control
echo "$control" > reply.json
"#,
        APPROVAL_RESULT,
        r#"echo '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"next"}}}'
"#,
        APPROVAL_RESULT,
    ].concat();
    let (app, events, old, ws) = start_approval_run("auto-control", &body, "auto").await;
    eventually(|| position(&events, "done")).await.unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        interject(&app, &ws, "new", &"x".repeat(512 * 1024), None, None),
    )
    .await
    .expect("old turn blocked by the new frame")
    .unwrap();
    assert_eq!(
        recorded_reply(&ws).unwrap()["response"]["response"]["action"],
        "decline"
    );
    eventually(|| {
        events
            .lock()
            .unwrap()
            .iter()
            .any(|e| e["runId"] == "new" && e["kind"] == "done")
            .then_some(())
    })
    .await
    .unwrap();
    let replies: Vec<_> = events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "delta")
        .map(|e| (e["runId"].clone(), e["data"].clone()))
        .collect();
    assert_eq!(
        replies,
        vec![
            (Value::from(old), Value::from("prior")),
            (Value::from("new"), Value::from("next"))
        ]
    );
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_late_exit_preserves_new_question() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let body = [
        APPROVAL_INIT,
        "if [ -f second ]; then\n",
        APPROVAL_ASK,
        "read -r reply\nelse\n",
        APPROVAL_RESULT,
        "while [ ! -f release ]; do sleep 0.02; done\nfi\n",
    ]
    .concat();
    let (app, events, old, ws) = start_approval_run("late-exit", &body, "auto").await;
    eventually(|| position(&events, "done")).await.unwrap();
    std::fs::write(ws.join("second"), "").unwrap();
    interject(&app, &ws, "new", "next", None, None)
        .await
        .unwrap();
    eventually(|| position(&events, "question")).await.unwrap();
    let plans = app.state::<AppState>().processes.0.lock().unwrap()["new"]
        .plans
        .clone();
    plans
        .lock()
        .unwrap()
        .insert("new-plan".into(), serde_json::json!({"revision":1}));
    std::fs::write(ws.join("release"), "").unwrap();
    eventually(|| {
        app.state::<AppState>()
            .processes
            .live_run_ids(std::slice::from_ref(&old))
            .is_empty()
            .then_some(())
    })
    .await
    .unwrap();
    assert!(plans.lock().unwrap().contains_key("new-plan"));
    engine::answer_question(app.state(), "new".into(), "bg".into(), None)
        .await
        .unwrap();
    assert!(!events
        .lock()
        .unwrap()
        .iter()
        .any(|e| e["runId"] == old && e["kind"] == "question_settled"));
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_does_not_inherit_stderr() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let body = [
        APPROVAL_INIT,
        APPROVAL_BACKGROUND_TASK,
        "echo OLD_MARKER >&2\n",
        APPROVAL_RESULT,
        "read -r next\nexit 7\n",
    ]
    .concat();
    let (app, events, _, ws) = start_approval_run("stderr-reset", &body, "auto").await;
    eventually(|| position(&events, "done")).await.unwrap();
    interject(&app, &ws, "new", "next", None, None)
        .await
        .unwrap();
    let idx = eventually(|| position(&events, "error")).await.unwrap();
    let events = events.lock().unwrap();
    assert_eq!(events[idx]["runId"], "new");
    let error = events[idx]["data"].as_str().unwrap();
    assert!(
        error.contains('7') && !error.contains("OLD_MARKER"),
        "{error}"
    );
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_silent_followup_expires_without_resending() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let body = [
        APPROVAL_INIT,
        "echo \"$prompt\" >> received\nif [ -e second ]; then\n",
        APPROVAL_RESULT,
        "exit 0\nfi\n",
        APPROVAL_BACKGROUND_TASK,
        APPROVAL_RESULT,
        r#"echo '{"type":"system","subtype":"background_tasks_changed","tasks":[]}'
echo '{"type":"assistant","message":{"model":"waiting"}}'
read -r unwanted && echo "$unwanted" >> received
"#,
    ]
    .concat();
    let (app, events, old, ws) = start_approval_run("silent-followup", &body, "auto").await;
    eventually(|| position(&events, "model")).await.unwrap();
    assert!(app.state::<AppState>().processes.is_awaiting_followup(&old));
    for id in ["blocked-a", "blocked-b"] {
        assert_eq!(
            interject(&app, &ws, id, "blocked", None, None)
                .await
                .unwrap_err(),
            "CCGUI_FOLLOWUP_CHANGED"
        );
    }
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(121)).await;
    tokio::time::resume();
    eventually(|| position(&events, "error"))
        .await
        .expect("silent CLI must release the session");
    assert!(!app.state::<AppState>().processes.is_awaiting_followup(&old));
    std::fs::write(ws.join("second"), "").unwrap();
    interject(&app, &ws, "fresh", "retry-now", None, None)
        .await
        .unwrap();
    eventually(|| {
        events
            .lock()
            .unwrap()
            .iter()
            .any(|e| e["runId"] == "fresh" && e["kind"] == "done")
            .then_some(())
    })
    .await
    .unwrap();
    let received = std::fs::read_to_string(ws.join("received")).unwrap();
    assert_eq!(received.lines().count(), 2);
    assert!(!received.contains("blocked"));
    assert_eq!(received.matches("retry-now").count(), 1);
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_progress_extends_wait_and_new_tasks_reopen_input() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let body = [APPROVAL_INIT, APPROVAL_BACKGROUND_TASK, APPROVAL_RESULT,
        r#"echo '{"type":"system","subtype":"background_tasks_changed","tasks":[]}'
echo '{"type":"system","subtype":"api_retry","attempt":1,"max_retries":8,"retry_delay_ms":180000}'
while [ ! -f reopen ]; do sleep 0.02; done
"#,APPROVAL_BACKGROUND_TASK,
        "echo '{\"type\":\"assistant\",\"message\":{\"model\":\"ready\"}}'\nread -r next\necho \"$next\" > reply.json\n",
        APPROVAL_RESULT].concat();
    let (app, events, old, ws) = start_approval_run("retry-reopen", &body, "auto").await;
    eventually(|| position(&events, "retry")).await.unwrap();
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(181)).await;
    tokio::time::resume();
    std::fs::write(ws.join("reopen"), "").unwrap();
    eventually(|| position(&events, "model"))
        .await
        .expect("backoff must not kill the CLI");
    assert!(app.state::<AppState>().processes.is_awaiting_followup(&old));
    interject(&app, &ws, "new", "after-reopen", None, None)
        .await
        .unwrap();
    assert!(eventually(|| recorded_reply(&ws))
        .await
        .unwrap()
        .to_string()
        .contains("after-reopen"));
    assert!(position(&events, "error").is_none());
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_control_during_write_uses_a_separate_frame() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let elicit = r#"echo '{"type":"control_request","request_id":"bg","request":{"subtype":"elicitation"}}'
"#;
    for ask in [APPROVAL_ASK, elicit] {
        let body = [
            APPROVAL_INIT,
            APPROVAL_BACKGROUND_TASK,
            APPROVAL_RESULT,
            "dd bs=1 count=1 > user.json 2>/dev/null\n",
            ask,
            "read -r rest\nprintf '%s' \"$rest\" >> user.json\n",
            APPROVAL_RECORD_REPLY,
            APPROVAL_RESULT,
        ]
        .concat();
        let (app, events, _, ws) = start_approval_run("control-in-frame", &body, "auto").await;
        eventually(|| position(&events, "done")).await.unwrap();
        interject(&app, &ws, "next", &"x".repeat(524288), None, None)
            .await
            .unwrap();
        let reply = eventually(|| recorded_reply(&ws)).await.unwrap();
        let user: Value =
            serde_json::from_slice(&std::fs::read(ws.join("user.json")).unwrap()).unwrap();
        assert_eq!(user["type"], "user");
        assert_eq!(reply["response"]["request_id"], "bg");
        let response = &reply["response"]["response"];
        if ask == APPROVAL_ASK {
            assert_eq!(response["behavior"], "deny");
        } else {
            assert_eq!(response["action"], "decline");
        }
        assert!(position(&events, "error").is_none());
    }
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_restarts_on_workspace_mcp_config_change() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let body = [
        "echo $$ >> launches\n",
        APPROVAL_INIT,
        APPROVAL_BACKGROUND_TASK,
        APPROVAL_RESULT,
        "read -r next\nprintf '%s\\n' \"$next\" > reply.json\n",
        "echo '{\"type\":\"system\",\"subtype\":\"background_tasks_changed\",\"tasks\":[]}'\n",
        APPROVAL_RESULT,
    ]
    .concat();
    let (app, events, _, ws) = start_approval_run("mcp-drift", &body, "auto").await;
    eventually(|| position(&events, "done")).await.unwrap();
    // Mutating workspace .mcp.json must invalidate reuse and spawn a fresh process.
    std::fs::write(
        ws.join(".mcp.json"),
        r#"{"mcpServers":{"qa":{"command":"node","args":["server.js"]}}}"#,
    )
    .unwrap();
    interject(&app, &ws, "after-mcp", "continue", None, None)
        .await
        .unwrap();
    eventually(|| {
        let count = std::fs::read_to_string(ws.join("launches"))
            .ok()?
            .lines()
            .count();
        (count == 2).then_some(count)
    })
    .await
    .expect("workspace .mcp.json change should restart parked Claude");
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn omp_stop_then_mount_waits_for_release() {
    use std::os::unix::fs::PermissionsExt;
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let home = temp_home("omp-stop");
    let ws = home.join("ws");
    std::fs::create_dir_all(ws.join(".pi/extensions")).unwrap();
    let script = home.join("omp");
    let log = home.join("calls");
    std::fs::write(
        &script,
        r#"#!/bin/sh
printf '%s\n' "$*" >> "$HOME/calls"
case "$*" in *rpc-ui*) exit 0;; esac
while IFS= read -r line; do
  prefix=${line%%\"params\":*}
  id=$(printf '%s\n' "$prefix" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  method=$(printf '%s\n' "$prefix" | sed -n 's/.*"method":"\([^"]*\)".*/\1/p')
  printf '%s\n' "$method" >> "$HOME/calls"
  case "$method" in
    initialize) result='{"protocolVersion":1}' ;;
    session/prompt) pending=$id; continue ;;
    session/cancel)
      # Confirm only after the test has started the isolated resume.
      attempts=0
      while [ ! -f "$HOME/finish" ]; do
        attempts=$((attempts + 1))
        [ "$attempts" -le 300 ] || exit 1
        sleep 0.05
      done
      echo cancel-confirmed >> "$HOME/calls"
      id=$pending
      result='{"stopReason":"cancelled"}' ;;
    *) result='{"configOptions":[]}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#,
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (app, _events) = build_app(&home);
    assert!(ccgui_next_lib::paths::app_home().starts_with(&home));
    std::fs::create_dir_all(home.join(".ccgui-next")).unwrap();
    std::env::set_var("PATH", format!("{}:/usr/bin:/bin", home.display()));
    let send = || {
        engine::send_message(
            app.state(),
            "omp".into(),
            ws.to_string_lossy().into(),
            Some("omp-handoff".into()),
            "local test".into(),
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
            None, // send_source
        )
    };
    let first = send().await.unwrap();
    eventually(|| {
        std::fs::read_to_string(&log)
            .ok()
            .filter(|s| s.contains("session/prompt"))
    })
    .await
    .unwrap();
    assert!(engine::interrupt_run(app.state(), first.run_id)
        .await
        .unwrap());
    app.state::<AppState>()
        .db
        .0
        .lock()
        .execute(
            "INSERT INTO meta(key,value) VALUES('omp_workspace_extensions','1')",
            [],
        )
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(7), async {
        while !app
            .state::<AppState>()
            .processes
            .0
            .lock()
            .unwrap()
            .is_empty()
        {
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    let second = send();
    tokio::pin!(second);
    let waiting = tokio::time::timeout(std::time::Duration::from_millis(250), &mut second).await;
    std::fs::write(home.join("finish"), []).unwrap();
    assert!(waiting.is_err(), "isolated resume must wait for cancellation");
    assert!(send().await.is_err(), "concurrent attempts must not steal a reservation");
    second.await.unwrap();
    let trace = eventually(|| std::fs::read_to_string(&log).ok().filter(|s| s.contains("rpc-ui")))
        .await.expect("isolated OMP session never launched");
    app.state::<AppState>().omp_daemon.kill_spawned();
    let _ = std::fs::remove_dir_all(home);
    let confirmed = trace.find("cancel-confirmed").unwrap();
    let closed = trace.find("session/close").unwrap();
    assert!(confirmed < closed && closed < trace.find("rpc-ui").unwrap(), "{trace}");
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn omp_workspace_extension_prewarm_leaves_mcp_file_untouched() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let home = temp_home("omp-prewarm");
    let ws = home.join("ws");
    let (app, _) = build_app(&home);
    assert!(ccgui_next_lib::paths::app_home().starts_with(&home));
    std::fs::create_dir_all(home.join(".ccgui-next")).unwrap();
    std::fs::create_dir_all(ws.join(".pi/extensions")).unwrap();
    std::fs::create_dir_all(ws.join(".omp")).unwrap();
    std::fs::create_dir_all(home.join(".omp/agent")).unwrap();
    std::fs::write(
        home.join(".omp/agent/mcp.json"),
        r#"{"mcpServers":{"fixture":{"command":"test-only-no-launch","args":[]}}}"#,
    )
    .unwrap();
    std::fs::write(
        home.join(".ccgui-next/settings.json"),
        r#"{"mcpLaunchModes":{"omp_user:fixture":"onDemand"}}"#,
    )
    .unwrap();
    app.state::<AppState>()
        .db
        .0
        .lock()
        .execute(
            "INSERT INTO meta(key,value) VALUES('omp_workspace_extensions','1')",
            [],
        )
        .unwrap();
    let file = ws.join(".omp/mcp.json");
    let original = "{\"mcpServers\":{}}\n";
    std::fs::write(&file, original).unwrap();
    engine::prewarm_omp_session(
        app.state(),
        ws.to_string_lossy().into(),
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let final_doc = std::fs::read_to_string(file).unwrap();
    let _ = std::fs::remove_dir_all(home);
    assert_eq!(final_doc, original);
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn codex_manual_approval_uses_native_rpc_id_and_expires_without_consent() {
    use std::os::unix::fs::PermissionsExt;

    let _env_guard = ENV_LOCK.lock().unwrap();
    let home = temp_home("codex-manual");
    let bin_dir = home.join("bin");
    let workspace = home.join("ws");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let bin = bin_dir.join("codex");
    std::fs::write(&bin, r#"#!/bin/sh
read -r init
echo '{"id":1,"result":{}}'
read -r thread
echo '{"id":2,"result":{"thread":{"id":"fake-codex"},"sandbox":{"type":"readOnly"},"approvalPolicy":"on-request","approvalsReviewer":"user"}}'
read -r turn
echo '{"id":3,"result":{"turn":{"id":"turn"}}}'
echo '{"id":0,"method":"item/commandExecution/requestApproval","params":{"threadId":"fake-codex","turnId":"turn","itemId":"one","command":"echo check","cwd":"/tmp"}}'
read -r reply
printf '%s\n' "$reply" > reply.json
echo '{"id":"timeout","method":"item/commandExecution/requestApproval","params":{"threadId":"fake-codex","turnId":"turn","itemId":"two","command":"echo timeout","cwd":"/tmp"}}'
read -r expired
printf '%s\n' "$expired" > expired.json
echo '{"method":"turn/completed","params":{"threadId":"fake-codex","turn":{"id":"turn","status":"completed"}}}'
"#).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("PATH", format!("{}:/usr/bin:/bin", bin_dir.display()));
    let (app, events) = build_app(&home);
    let result = engine::send_message(
        app.state(), "codex".into(), workspace.to_string_lossy().into(),
        None, "check".into(), Vec::new(), None, None, None, None,
        Some("manual".into()), None, None, None, None,
        None, // send_source
    ).await.unwrap();
    let request = |item: &str| {
        events.lock().unwrap().iter()
            .find(|e| e["kind"] == "question" && e["data"]["toolUseId"] == item)
            .and_then(|e| e["data"]["requestId"].as_str().map(str::to_owned))
    };
    let id = eventually(|| request("one")).await.expect("command approval");
    assert!(id.starts_with("codex-approval-"));
    engine::answer_question(
        app.state(), result.run_id.clone(), id, Some(serde_json::json!({"decision":"allow"})),
    ).await.unwrap();
    let expired = eventually(|| request("two")).await.expect("second approval");
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(301)).await;
    tokio::time::resume();
    eventually(|| position(&events, "done")).await.expect("completion after timeout");
    let first = recorded_reply(&workspace).unwrap();
    assert_eq!(first["id"], 0);
    assert_eq!(first["result"], serde_json::json!({"decision":"accept"}));
    let second: Value = serde_json::from_str(
        &std::fs::read_to_string(workspace.join("expired.json")).unwrap(),
    ).unwrap();
    assert_eq!(second["id"], "timeout");
    assert_eq!(second["result"], serde_json::json!({"decision":"decline"}));
    assert!(events.lock().unwrap().iter().any(|e| e["kind"] == "question_settled"
        && e["data"] == serde_json::json!({"requestId":expired})));
    assert!(engine::answer_question(
        app.state(), result.run_id, expired, Some(serde_json::json!({"decision":"allow"})),
    ).await.is_err());
    drop(app);
    let _ = std::fs::remove_dir_all(home);
}
