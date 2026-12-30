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

fn install_fake_claude(home: &std::path::Path, hang: bool) {
    let events = if hang {
        r#"{"type":"system","subtype":"init","session_id":"fake-hang-1"}"#
    } else {
        r#"{"type":"system","subtype":"init","session_id":"fake-session-123","slash_commands":["test-plugin:loop"]}
{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"Hello "}}}
{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"from fake"}}}
{"type":"result","subtype":"success","session_id":"fake-session-123","usage":{"input_tokens":10,"output_tokens":5}}"#
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir = home.join("bin");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("claude");
        let wait = if hang { "sleep 60\n" } else { "" };
        let script = format!("#!/bin/sh\nread -r line\nprintf '%s\\n' '{events}'\n{wait}");
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::env::set_var("PATH", format!("{}:/usr/bin:/bin", dir.display()));
    }
    #[cfg(windows)]
    {
        // Use the same npm shim layout as codex_probe. Keep the real CLI
        // out of the search path and invalidate the previous test's paths.
        static NODE: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
        let node = NODE.get_or_init(|| which::which("node.exe").expect("Node.js for fake Claude"));
        let appdata = home.join("appdata");
        let dir = appdata.join("npm");
        std::fs::create_dir_all(&dir).unwrap();
        let shim = format!(
            "@echo off\r\n\"{}\" \"%~dp0fake-claude.cjs\"\r\n",
            node.display()
        );
        std::fs::write(dir.join("claude.cmd"), shim).unwrap();
        let wait = if hang {
            "setTimeout(() => {}, 60000);"
        } else {
            ""
        };
        let script = format!(
            r#"const input = require("node:readline").createInterface({{ input: process.stdin }});
input.once("line", () => {{
  input.close();
  process.stdin.pause();
  console.log({});
  {wait}
}});"#,
            serde_json::to_string(events).unwrap()
        );
        std::fs::write(dir.join("fake-claude.cjs"), script).unwrap();
        std::env::set_var("APPDATA", appdata);
        std::env::set_var("USERPROFILE", home.join("profile"));
        std::env::set_var("LOCALAPPDATA", home.join("localappdata"));
        let system =
            std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        std::env::set_var("PATH", std::env::join_paths([dir, system]).unwrap());
        ccgui_next_lib::engine::resolve::clear_search_paths_cache();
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
    )
    .await
    .map(|result| result.run_id)
}

/// Serialized tests replace HOME and PATH for their fake CLI. Restore both
/// before unlocking so a later test can never inherit the previous fixture.
struct TestEnv {
    home: Option<std::ffi::OsString>,
    path: Option<std::ffi::OsString>,
    _guard: std::sync::MutexGuard<'static, ()>,
}
impl TestEnv {
    fn preserve(guard: std::sync::MutexGuard<'static, ()>) -> Self {
        Self {
            home: std::env::var_os("HOME"),
            path: std::env::var_os("PATH"),
            _guard: guard,
        }
    }
}
impl Drop for TestEnv {
    fn drop(&mut self) {
        for (name, value) in [("HOME", &self.home), ("PATH", &self.path)] {
            match value {
                Some(saved) => std::env::set_var(name, saved),
                None => std::env::remove_var(name),
            }
        }
    }
}
#[path = "send_path/claude_control.rs"]
mod claude_control;
#[path = "send_path/claude_reuse.rs"]
mod claude_reuse;
#[path = "send_path/codebuddy.rs"]
mod codebuddy;
#[cfg(unix)]
#[path = "send_path/codex.rs"]
mod codex;
#[path = "send_path/launch.rs"]
mod launch;
#[path = "send_path/omp.rs"]
mod omp;
#[path = "send_path/permissions.rs"]
mod permissions;
