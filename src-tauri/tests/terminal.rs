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
use std::path::{Path, PathBuf};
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

struct CloseTerminal<'a> {
    app: &'a tauri::App<tauri::test::MockRuntime>,
    id: &'a str,
}

impl Drop for CloseTerminal<'_> {
    fn drop(&mut self) {
        let result = invoke(
            self.app,
            "terminal_close",
            serde_json::json!({"id": self.id}),
        );
        if !std::thread::panicking() {
            result.unwrap();
        }
    }
}

struct FixtureRoot(PathBuf);

impl Drop for FixtureRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// The integration binary links the production settings reader. On Windows
// changing HOME cannot redirect Known Folders. Run this case as a private
// portable installation, never touching the developer's settings or another
// test's process-wide home.
#[test]
fn terminal_runs_selected_executable_and_reports_conflicts() {
    let exe = std::env::current_exe().unwrap();
    let fixture = "ccgui-terminal-portable";
    if exe.file_stem().unwrap() == fixture {
        let root = exe.parent().unwrap();
        assert_eq!(ccgui_next_lib::paths::app_home(), root.join("app"));
        std::fs::create_dir(root.join("app")).unwrap();
        check_terminal_overrides(root);
        return;
    }
    #[cfg(windows)]
    let parent = [
        Some(exe.parent().unwrap().to_owned()),
        Some(std::env::temp_dir()),
        dirs::public_dir(),
    ]
    .into_iter()
    .flatten()
    .find(|p| !p.starts_with(dirs::home_dir().unwrap()))
    .expect("portable test installation outside user profile");
    #[cfg(unix)]
    let parent = dirs::cache_dir().unwrap(); // /tmp overrides fail validation
    let root = FixtureRoot(parent.join(format!("ccgui pty {}", uuid::Uuid::new_v4())));
    std::fs::create_dir_all(&root.0).unwrap();
    let child = root
        .0
        .join(fixture)
        .with_extension(std::env::consts::EXE_EXTENSION);
    if std::fs::hard_link(&exe, &child).is_err() {
        std::fs::copy(&exe, &child).unwrap();
    }
    std::fs::write(
        root.0.join("portable-data.json"),
        serde_json::json!({"appHome":root.0.join("app")}).to_string(),
    )
    .unwrap();
    let status = std::process::Command::new(child)
        .args([
            "--exact",
            "terminal_runs_selected_executable_and_reports_conflicts",
            "--nocapture",
        ])
        .env("HOME", root.0.join("home"))
        .status()
        .unwrap();
    assert!(status.success());
}

fn script_fixture(dir: &Path, name: &str, marker: &str, version: &str) -> PathBuf {
    #[cfg(windows)]
    {
        let bin = dir.join(format!("{name}.cmd"));
        std::fs::write(&bin, format!("@echo {marker} {version} %~f0\r\n")).unwrap();
        bin
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let bin = dir.join(name);
        std::fs::write(&bin, format!("#!/bin/sh\necho \"{marker} {version} $0\"\n")).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        bin
    }
}

#[cfg(windows)]
fn native_codex_fixture(dir: &Path, marker: &str) -> PathBuf {
    use std::io::Write;
    // A real PE is required to distinguish native execution from a .cmd
    // shim. Report the image path from inside the process that actually ran.
    let bin = dir.join("codex.exe");
    let mut rustc = std::process::Command::new("rustc")
        .args(["--crate-name", "codex", "-o"])
        .arg(&bin)
        .arg("-")
        .current_dir(dir)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(rustc.stdin.take().unwrap(),
        r#"fn main() {{ println!("{marker} 2.0 {{}}", std::env::current_exe().unwrap().display()); }}"#
    ).unwrap();
    assert!(rustc.wait().unwrap().success());
    bin
}

// PowerShell can flush early console input while initializing PSReadLine.
// Retry only this idempotent readiness check, never the command under test.
fn wait_for_powershell(name: &str, send: impl Fn(&str), received: impl Fn(&str) -> bool) {
    let version = match name.to_ascii_lowercase().as_str() {
        "pwsh.exe" => "host-version-7.",
        "powershell.exe" => "host-version-5.1.",
        _ => return,
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while !received(version) {
        assert!(Instant::now() < deadline, "{name} never reported {version}");
        send("Write-Output ('host-version-' + $PSVersionTable.PSVersion.ToString())\r");
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn check_terminal_overrides(root: &Path) {
    let (a, b, cwd) = (root.join("A"), root.join("B"), root.join("clean"));
    for dir in [&a, &b, &cwd, &root.join("home")] {
        std::fs::create_dir(dir).unwrap();
    }
    let marker = uuid::Uuid::new_v4().simple().to_string();
    let claude = script_fixture(&a, "claude", &marker, "1.0");
    script_fixture(&a, "codex", &marker, "1.0");
    #[cfg(windows)]
    let codex = native_codex_fixture(&b, &marker);
    #[cfg(unix)]
    let codex = script_fixture(&b, "codex", &marker, "2.0");
    let app = build_app(&root.join("home"));
    let mut settings = ccgui_next_lib::settings::AppSettings::default();
    settings
        .bin_overrides
        .insert("claudeBin".into(), serde_json::json!(claude));
    settings
        .bin_overrides
        .insert("codexBin".into(), serde_json::json!(codex));
    #[cfg(unix)]
    let shells = [("preferred", "interactive", None)];
    #[cfg(windows)]
    let shells = {
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        let ps = system.join(r"WindowsPowerShell\v1.0\powershell.exe");
        [
            ("preferred", "interactive", None),
            (
                "powershell.exe",
                "interactive",
                Some(ps.to_str().unwrap().to_owned()),
            ),
            ("cmd.exe", "legacyCmd", None),
        ]
    };
    for (id, purpose, shell) in shells {
        settings.terminal_shell_path = shell;
        std::fs::write(
            ccgui_next_lib::paths::settings_path(),
            serde_json::to_vec(&settings).unwrap(),
        )
        .unwrap();
        let args = serde_json::json!({"id":id,"purpose":purpose,"cwd":cwd,"cols":400,"rows":30});
        let opened = invoke(&app, "terminal_open", args.clone()).unwrap();
        let close = CloseTerminal { app: &app, id };
        let output = Arc::new(Mutex::new(String::new()));
        let captured = Arc::clone(&output);
        let instance = opened["instanceId"].clone();
        let listener = app
            .handle()
            .listen_any(TERMINAL_OUTPUT_EVENT, move |event| {
                let batch: Vec<Value> = serde_json::from_str(event.payload()).unwrap();
                for payload in batch {
                    if payload["instanceId"] == instance {
                        captured
                            .lock()
                            .unwrap()
                            .push_str(payload["data"].as_str().unwrap());
                    }
                }
            });
        let host = Path::new(opened["host"]["shellPath"].as_str().unwrap());
        let name = host.file_name().unwrap().to_string_lossy();
        if id != "preferred" {
            assert!(
                name.eq_ignore_ascii_case(id),
                "unexpected fallback to {name}"
            );
        }
        let send = |data: &str| {
            invoke(
                &app,
                "terminal_write",
                serde_json::json!({"id":id, "instanceId":opened["instanceId"], "data":data}),
            )
            .unwrap();
        };
        wait_for_powershell(&name, &send, |version| {
            output.lock().unwrap().contains(version)
        });
        let expected = format!("{marker} 2.0 {}", codex.display());
        send(if cfg!(windows) {
            "codex --version\r"
        } else {
            "codex --version\n"
        });
        let start = Instant::now();
        while !output.lock().unwrap().contains(&expected) {
            if start.elapsed() >= Duration::from_secs(20) {
                // Do not dump the user's shell startup output on failure.
                let text = output.lock().unwrap();
                let matched = text.find(&marker).map(|start| {
                    text[start..]
                        .bytes()
                        .zip(expected.bytes())
                        .take_while(|(a, b)| a == b)
                        .count()
                });
                panic!(
                    "{name} did not report {expected} ({} bytes, echoed: {}, host version: {}, stale: {}, matched bytes: {matched:?})",
                    text.len(), text.contains("--version"), text.contains("host-version-"),
                    text.contains(&format!("{marker} 1.0"))
                );
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        app.handle().unlisten(listener);
        eprintln!("{name} ran {expected}");
        drop(close);

        let crossed = script_fixture(&b, "claude", &marker, "1.0");
        let result = invoke(&app, "terminal_open", args);
        if result.is_ok() {
            drop(CloseTerminal { app: &app, id });
        }
        assert_eq!(result.unwrap_err(), "CLI_PATH_CONFLICT");
        std::fs::remove_file(crossed).unwrap();
    }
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
    let close = CloseTerminal {
        app: &app,
        id: "t1",
    };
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
    let send = |data: &str| {
        invoke(
            &app,
            "terminal_write",
            serde_json::json!({ "id": "t1", "data": data }),
        )
        .unwrap();
    };
    let output = || {
        batches
            .lock()
            .unwrap()
            .iter()
            .filter(|p| p["id"] == "t1")
            .filter_map(|p| p["data"].as_str())
            .collect::<String>()
    };
    let shell = Path::new(opened["host"]["shellPath"].as_str().unwrap());
    let name = shell.file_name().unwrap().to_string_lossy();
    wait_for_powershell(&name, &send, |version| output().contains(version));
    send(input);

    // Wait for the marker to arrive (sink batches at 32ms; allow startup).
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut received = String::new();
    while Instant::now() < deadline {
        received = output();
        if received.contains(&marker) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        received.contains(&marker),
        "shell did not report the expected marker ({} bytes received)",
        received.len()
    );

    // Resize must succeed against the live session.
    invoke(
        &app,
        "terminal_resize",
        serde_json::json!({ "id": "t1", "cols": 120, "rows": 40 }),
    )
    .unwrap();

    // Close kills the session; a write afterwards reports it missing.
    drop(close);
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
