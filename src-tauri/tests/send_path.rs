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
    install_fake_claude(dir, script);
}

fn install_fake_claude(dir: &std::path::Path, script: &str) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("claude");
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::env::set_var("PATH", format!("{}:/usr/bin:/bin", dir.display()));
    }
    #[cfg(windows)]
    {
        // Exercise the same .cmd launcher used by Windows npm installations.
        let mut batch = String::from("@echo off\r\nset /p line=\r\n");
        for line in script.lines().skip(2) {
            if let Some(json) = line.strip_prefix("echo '").and_then(|s| s.strip_suffix('\'')) {
                batch.push_str(&format!("echo {json}\r\n"));
            } else {
                assert_eq!(line, "sleep 60");
                batch.push_str("ping -n 61 127.0.0.1 >nul\r\n");
            }
        }
        install_windows_claude(dir, &batch);
    }
}

#[cfg(windows)]
fn install_windows_claude(dir: &std::path::Path, batch: &str) {
    let home = dir.parent().unwrap();
    #[cfg(debug_assertions)]
    {
        *ccgui_next_lib::paths::INTEGRATION_HOME.write() = Some(home.to_owned());
    }
    // The Windows resolver searches APPDATA/npm *before* the registry PATH,
    // which in turn takes precedence over the test process's own PATH.
    let npm = dir.join("npm");
    std::fs::create_dir_all(&npm).unwrap();
    std::fs::write(npm.join("claude.cmd"), batch).unwrap();
    std::env::set_var("APPDATA", dir);
    std::env::set_var("USERPROFILE", home);
    std::env::set_var("LOCALAPPDATA", home.join("localappdata"));
    engine::resolve::clear_search_paths_cache();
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

fn fake_claude_app(
    tag: &str,
    body: &str,
) -> (
    tauri::App<tauri::test::MockRuntime>,
    Arc<Mutex<Vec<Value>>>,
    std::path::PathBuf,
) {
    let home = temp_home(tag);
    let bin_dir = home.join("bin");
    let workspace = home.join("ws");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let _ = std::fs::remove_file(workspace.join("reply.json"));
    #[cfg(unix)]
    install_fake_claude(&bin_dir, &format!("#!/bin/sh\nread -r prompt\n{body}"));
    #[cfg(windows)]
    {
        // Use the project's Node runtime for bidirectional NDJSON. cmd's
        // set /p can consume multiple piped lines in one read.
        std::fs::write(bin_dir.join("fixture.cjs"), body).unwrap();
        install_windows_claude(&bin_dir, "@echo off\r\nnode \"%~dp0..\\fixture.cjs\"\r\n");
    }
    let (app, events) = build_app(&home);
    (app, events, workspace)
}

/// Fake Claude using a shell body on Unix or a Node script on Windows.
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
async fn eventually<T>(mut found: impl FnMut() -> Option<T>) -> Option<T> {
    for _ in 0..250 {
        if let Some(value) = found() {
            return Some(value);
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    None
}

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

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_keeps_task_control_and_reports_exit_under_the_new_turn() {
    let _guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    #[cfg(unix)]
    let body = [
        APPROVAL_INIT,
        r#"echo "$$" >> processes
echo '{"type":"system","subtype":"task_started","task_id":"t","run_id":"r","tool_use_id":"c","is_backgrounded":true}'
echo '{"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"t","tool_use_id":"c"}]}'
"#,
        APPROVAL_RESULT,
        r#"reply_to_task() {
  read -r request || exit 1
  printf '%s\n' "$request" >> requests
  id=$(printf '%s' "$request" | sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
  printf '{"type":"control_response","response":{"request_id":"%s","subtype":"success","response":{"output":"OK"}}}\n' "$id"
}
reply_to_task
read -r next
reply_to_task
reply_to_task
"#,
    ].concat();
    #[cfg(windows)]
    let body = r#"
const fs = require('node:fs');
const lines = require('node:readline').createInterface({ input: process.stdin });
const send = frame => console.log(JSON.stringify(frame));
const task = { task_id: 't', tool_use_id: 'c' };
let turns = 0;
fs.appendFileSync('processes', process.pid + '\n');
lines.on('line', line => {
  const frame = JSON.parse(line);
  if (frame.type === 'user') {
    if (++turns === 1) {
      send({type:'system', subtype:'init', session_id:'bg-1'});
      send({type:'system', subtype:'task_started', ...task, run_id:'r', is_backgrounded:true});
      send({type:'system', subtype:'background_tasks_changed', tasks:[task]});
      send({type:'result', subtype:'success', session_id:'bg-1'});
    }
    return;
  }
  if (frame.type !== 'control_request') throw Error('unexpected frame');
  fs.appendFileSync('requests', line + '\n');
  send({type:'control_response', response:{request_id:frame.request_id, subtype:'success', response:{output:'OK'}}});
  if (frame.request.subtype === 'stop_task') {
    if (turns !== 2) throw Error('missing follow-up');
    lines.close();
    process.stdin.destroy();
  }
});
"#;
    let (app, events, old, ws) = start_approval_run("claude-owned-followup", &body, "auto").await;
    eventually(|| position(&events, "done")).await.unwrap();
    let control = |stop| engine::control_claude_task(
        app.state(), "bg-1".into(), "t".into(), Some("r".into()), stop, Some("c".into()),
    );
    assert_eq!(control(false).await.unwrap()["output"], "OK");
    let new = interject(&app, &ws, "ownership-next", "continue", None, None).await.unwrap();
    assert_ne!(old, new);
    assert_eq!(control(false).await.unwrap()["output"], "OK");
    control(true).await.unwrap();
    assert_eq!(std::fs::read_to_string(ws.join("processes")).unwrap().lines().count(), 1);
    let frames = std::fs::read_to_string(ws.join("requests")).unwrap();
    let requests = frames.lines().map(|line| serde_json::from_str::<Value>(line).unwrap()["request"].clone())
        .collect::<Vec<_>>();
    assert_eq!(requests, ["get_task_output", "get_task_output", "stop_task"].map(|subtype|
        serde_json::json!({"subtype":subtype,"task_id":"t"})));
    eventually(|| {
        events.lock().unwrap().iter().any(|e| {
            let task = &e["data"]["result"]["claudeTask"];
            e["runId"] == new && task["id"] == "t" && task["status"] == "stopped"
                && task["run_id"] == "r" && task["tool_use_id"] == "c"
        }).then_some(())
    }).await.expect("process exit settles the inherited task with its complete identity");
    assert_eq!(events.lock().unwrap().iter().filter(|e| {
        e["data"]["result"]["claudeTask"]["status"] == "stopped"
    }).count(), 1);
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
