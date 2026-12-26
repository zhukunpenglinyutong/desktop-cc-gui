//! End-to-end terminal test: real PTY session via the terminal commands,
//! output captured from the batching terminal sink. Verifies the chain the
//! dock depends on: open spawns a shell in the given cwd, write reaches it,
//! output arrives as `terminal://output` batches, close kills the session.

use ccgui_next_lib::config::ConfigStore;
use ccgui_next_lib::db::Db;
use ccgui_next_lib::engine::ProcessRegistry;
use ccgui_next_lib::event_sink::EventSink;
use ccgui_next_lib::terminal::{self, TERMINAL_OUTPUT_EVENT};
use ccgui_next_lib::AppState;
use serde_json::Value;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{Listener, Manager};

fn temp_home(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "ccgui-terminal-test-{}-{}",
        tag,
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn build_app(home: &std::path::Path) -> tauri::App<tauri::test::MockRuntime> {
    std::env::set_var("HOME", home);
    let app = tauri::test::mock_builder()
        .invoke_handler(tauri::generate_handler![
            terminal::terminal_open,
            terminal::terminal_host_info,
            terminal::terminal_write,
            terminal::terminal_resize,
            terminal::terminal_close,
        ])
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState {
        db: Arc::new(Db::open_at(&home.join("app.db")).unwrap()),
        sink: EventSink::new(Arc::new(app.handle().clone())),
        terminal_sink: EventSink::with_name(Arc::new(app.handle().clone()), TERMINAL_OUTPUT_EVENT),
        plugin_sink: EventSink::with_name(
            Arc::new(app.handle().clone()),
            ccgui_next_lib::event_sink::PLUGIN_AGENT_EVENT_NAME,
        ),
        mission_sink: EventSink::with_name(
            Arc::new(app.handle().clone()),
            ccgui_next_lib::event_sink::MISSION_AGENT_EVENT_NAME,
        ),
        terminals: terminal::TerminalRegistry::default(),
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
    app
}

fn invoke(
    app: &tauri::App<tauri::test::MockRuntime>,
    cmd: &str,
    body: Value,
) -> Result<Value, Value> {
    static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let label = format!(
        "w-{}-{}",
        cmd,
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let webview = tauri::WebviewWindowBuilder::new(app, label, Default::default())
        .build()
        .unwrap();
    tauri::test::get_ipc_response(
        &webview,
        tauri::webview::InvokeRequest {
            cmd: cmd.into(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            // WebView2 maps the local Tauri scheme to an HTTP origin.
            url: if cfg!(windows) {
                "http://tauri.localhost"
            } else {
                "tauri://localhost"
            }
            .parse()
            .unwrap(),
            body: tauri::ipc::InvokeBody::Json(body),
            headers: Default::default(),
            invoke_key: tauri::test::INVOKE_KEY.to_string(),
        },
    )
    .map(|r| r.deserialize::<Value>().unwrap())
}

#[test]
fn terminal_session_roundtrip() {
    let home = temp_home("roundtrip");
    let app = build_app(&home);

    let batches: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&batches);
    app.handle()
        .listen_any(TERMINAL_OUTPUT_EVENT, move |event| {
            if let Ok(batch) = serde_json::from_str::<Vec<Value>>(event.payload()) {
                captured.lock().unwrap().extend(batch);
            }
        });

    // The default purpose remains interactive on both desktop platforms.
    let opened = invoke(
        &app,
        "terminal_open",
        serde_json::json!({ "id": "t1", "cwd": home, "cols": 80, "rows": 24 }),
    )
    .unwrap();
    assert!(opened["instanceId"]
        .as_str()
        .is_some_and(|id| !id.is_empty()));
    assert!(opened["host"]["shellPath"]
        .as_str()
        .is_some_and(|path| !path.is_empty()));
    let again = invoke(
        &app,
        "terminal_open",
        serde_json::json!({
            "id":"t1", "cwd":home, "cols":90, "rows":25, "purpose":"interactive"
        }),
    )
    .unwrap();
    assert_eq!(opened, again);
    let stale = serde_json::json!({"id":"t1","instanceId":"obsolete","authEngine":"pi","data":"echo stale\r"});
    for command in ["terminal_host_info", "terminal_write"] {
        assert_eq!(
            invoke(&app, command, stale.clone()).unwrap_err(),
            "CLI_TERMINAL_EXITED"
        );
    }
    assert_eq!(
        invoke(&app, "terminal_host_info", serde_json::json!({"id":"t1"})).unwrap(),
        opened["host"]
    );
    // Run a command whose output is a unique marker.
    #[cfg(windows)]
    let input = if opened["host"]["shellPath"]
        .as_str()
        .unwrap()
        .to_ascii_lowercase()
        .ends_with("cmd.exe")
    {
        "echo marker-%CD%\r"
    } else {
        "Write-Output ('marker-' + (6*7))\r"
    };
    #[cfg(unix)]
    let input = "echo marker-$((6*7))\n";
    let marker = if input.contains("%CD%") {
        format!("marker-{}", home.display())
    } else {
        "marker-42".to_string()
    };
    invoke(
        &app,
        "terminal_write",
        serde_json::json!({ "id": "t1", "data": input }),
    )
    .unwrap();

    // Wait for the marker to arrive (sink batches at 32ms; allow startup).
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut received = String::new();
    while Instant::now() < deadline {
        {
            let batches = batches.lock().unwrap();
            received = batches
                .iter()
                .filter(|p| p["id"] == "t1")
                .map(|p| p["data"].as_str().unwrap_or("").to_string())
                .collect();
        }
        if received.contains(&marker) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        received.contains(&marker),
        "expected shell output to contain marker-42, got: {received:?}"
    );

    // Resize must succeed against the live session.
    invoke(
        &app,
        "terminal_resize",
        serde_json::json!({ "id": "t1", "cols": 120, "rows": 40 }),
    )
    .unwrap();

    // Close kills the session; a write afterwards reports it missing.
    invoke(&app, "terminal_close", serde_json::json!({ "id": "t1" })).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !batches
        .lock()
        .unwrap()
        .iter()
        .any(|p| p["terminated"] == true)
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(20));
    }
    {
        let output = batches.lock().unwrap();
        assert!(output
            .iter()
            .all(|p| p["instanceId"] == opened["instanceId"]));
        assert_eq!(output.iter().filter(|p| p["terminated"] == true).count(), 1);
        assert_eq!(output.last().unwrap()["terminated"], true);
    }
    let err = invoke(
        &app,
        "terminal_write",
        serde_json::json!({ "id": "t1", "data": "echo again\n" }),
    )
    .unwrap_err();
    assert!(
        err.as_str()
            .unwrap_or("")
            .contains("Terminal session not found"),
        "expected not-found error after close, got: {err}"
    );
}

#[test]
fn terminal_open_rejects_missing_cwd() {
    let home = temp_home("bad-cwd");
    let app = build_app(&home);
    let err = invoke(
        &app,
        "terminal_open",
        serde_json::json!({
            "id": "t-x",
            "cwd": home.join("does-not-exist"),
            "cols": 80,
            "rows": 24,
        }),
    )
    .unwrap_err();
    assert!(
        err.as_str().unwrap_or("").contains("does not exist"),
        "expected cwd validation error, got: {err}"
    );
}

#[test]
fn installer_is_a_reservation_and_cannot_be_reopened_as_a_shell() {
    let home = temp_home("reserved");
    let app = build_app(&home);
    let args =
        serde_json::json!({"id":"reserved","cwd":home,"cols":80,"rows":24,"purpose":"installer"});
    let opened = invoke(&app, "terminal_open", args.clone()).unwrap();
    assert_eq!(opened["host"], Value::Null);
    assert!(opened["instanceId"].is_string());
    assert_eq!(invoke(&app, "terminal_open", args.clone()).unwrap(), opened);
    let mut wrong = args.clone();
    wrong["purpose"] = Value::String("interactive".into());
    assert!(invoke(&app, "terminal_open", wrong).is_err());
    invoke(
        &app,
        "terminal_write",
        serde_json::json!({"id":"reserved","data":"\u{3}"}),
    )
    .unwrap();
    let next = invoke(&app, "terminal_open", args).unwrap();
    assert_ne!(opened["instanceId"], next["instanceId"]);
    let stale =
        serde_json::json!({"id":"reserved","instanceId":opened["instanceId"],"data":"\u{3}"});
    assert_eq!(
        invoke(&app, "terminal_write", stale).unwrap_err(),
        "CLI_TERMINAL_EXITED"
    );
    assert_eq!(
        invoke(
            &app,
            "terminal_open",
            serde_json::json!({
                "id":"reserved","cwd":home,"cols":80,"rows":24,"purpose":"installer"
            })
        )
        .unwrap(),
        next
    );
    invoke(&app, "terminal_close", serde_json::json!({"id":"reserved"})).unwrap();
}
