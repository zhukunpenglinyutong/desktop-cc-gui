//! MCP server (设置 → MCP 服务): lets another app on this computer, such as
//! a bot, open PR worktrees and drive CC GUI sessions the user can watch.
//!
//! Its switch and token live in their own owner-only file, not in
//! AppSettings, which `get_app_settings` hands to LAN web clients; none of
//! these commands are in web/dispatch.rs's allowlist. (A LAN client can still
//! read files and run sessions itself; this keeps the token out of its way,
//! it is not a boundary against it.)

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{Emitter, Manager};

mod protocol;
mod runs;
mod tools;

pub const PORT: u16 = 14300;
/// Idle keep-alive connections close at once on shutdown; this only bounds a
/// connection that will not.
const STOP_GRACE: std::time::Duration = std::time::Duration::from_secs(3);
/// Tells the settings page to re-read the status (a client connected).
const CHANGED_EVENT: &str = "mcp-server://changed";

#[derive(Default)]
pub struct McpServerState {
    running: Mutex<Option<Running>>,
    /// Serializes switching on, off and rotating.
    transition: tokio::sync::Mutex<()>,
    pending: Mutex<HashMap<String, tokio::sync::oneshot::Sender<Result<Value, String>>>>,
    clients: Mutex<BTreeMap<String, McpClient>>,
    runs: Arc<runs::Runs>,
    /// Why the launch-time start failed, shown on the settings page.
    start_error: Mutex<Option<String>>,
    /// tools/list entries for the tools plugins offer, synced by the window.
    plugin_tools: Mutex<Vec<Value>>,
}

/// A tool a plugin offers (`ctx.mcp.registerTool`), as the window syncs it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginTool {
    name: String,
    description: String,
    input_schema: Value,
}

struct Running {
    token: String,
    server: tauri::async_runtime::JoinHandle<()>,
    stop: tokio::sync::watch::Sender<bool>,
    tap_id: u64,
}

/// The user stopped a run in CC GUI (`key`: run or session id).
pub fn note_interrupted(app: &tauri::AppHandle, key: &str) {
    if let Some(state) = app.try_state::<McpServerState>() {
        let processes = &app.state::<crate::AppState>().processes;
        state
            .runs
            .note_interrupted(key, |id| processes.is_awaiting_followup(id));
    }
}

impl McpServerState {
    fn token(&self) -> Option<String> {
        self.running
            .lock()
            .as_ref()
            .map(|running| running.token.clone())
    }

    fn saw_client(&self, app: &tauri::AppHandle, info: &Value) {
        let name = info["name"]
            .as_str()
            .unwrap_or("unknown")
            .chars()
            .take(80)
            .collect::<String>();
        let version = info["version"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(40)
            .collect();
        self.clients.lock().insert(
            name.clone(),
            McpClient {
                name,
                version,
                last_seen_at: now_ms(),
            },
        );
        let _ = app.emit_to("main", CHANGED_EVENT, ());
    }
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct McpClient {
    name: String,
    version: String,
    last_seen_at: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerInfo {
    enabled: bool,
    running: bool,
    url: String,
    token: String,
    clients: Vec<McpClient>,
    start_error: Option<String>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Stored {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    token: String,
}

fn stored_path() -> std::path::PathBuf {
    crate::paths::app_home().join("mcp-server.json")
}

fn read_stored() -> Result<Stored, String> {
    match std::fs::read_to_string(stored_path()) {
        Ok(text) => {
            serde_json::from_str(&text).map_err(|error| format!("mcp-server.json: {error}"))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Stored::default()),
        Err(error) => Err(format!("mcp-server.json: {error}")),
    }
}

fn write_stored(stored: &Stored) -> Result<(), String> {
    let text = serde_json::to_string_pretty(stored).map_err(|error| error.to_string())?;
    crate::settings::atomic_write(&stored_path(), &text)
}

fn new_token() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or_default()
}

fn info(app: &tauri::AppHandle) -> Result<McpServerInfo, String> {
    let stored = read_stored()?;
    let state = app.state::<McpServerState>();
    let running = state.running.lock().is_some();
    let start_error = state.start_error.lock().clone();
    let mut clients: Vec<McpClient> = state.clients.lock().values().cloned().collect();
    clients.sort_by_key(|client| std::cmp::Reverse(client.last_seen_at));
    Ok(McpServerInfo {
        enabled: stored.enabled,
        running,
        url: format!("http://127.0.0.1:{PORT}/mcp"),
        token: stored.token,
        clients,
        start_error,
    })
}

async fn start(app: &tauri::AppHandle, token: String) -> Result<(), String> {
    let state = app.state::<McpServerState>();
    if state.running.lock().is_some() {
        return Ok(());
    }
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, PORT))
        .await
        .map_err(|error| format!("port_in_use: {PORT}: {error}"))?;
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let router = protocol::router(app.clone(), stopped.clone());
    let server = tauri::async_runtime::spawn(async move {
        let mut stopped = stopped;
        let shutdown = async move {
            let _ = stopped.wait_for(|stopped| *stopped).await;
        };
        if let Err(error) = axum::serve(listener, router)
            .with_graceful_shutdown(shutdown)
            .await
        {
            eprintln!("[mcp-server] stopped: {error}");
        }
    });
    let tap_id = app
        .state::<crate::AppState>()
        .emitters
        .add(Arc::new(runs::Tap(Arc::clone(&state.runs))));
    *state.running.lock() = Some(Running {
        token,
        server,
        stop,
        tap_id,
    });
    *state.start_error.lock() = None;
    Ok(())
}

/// Ends waiting requests at once and returns once the port is free again.
async fn stop(app: &tauri::AppHandle) {
    let state = app.state::<McpServerState>();
    let Some(running) = state.running.lock().take() else {
        return;
    };
    app.state::<crate::AppState>()
        .emitters
        .remove(running.tap_id);
    state.clients.lock().clear();
    let _ = running.stop.send(true);
    let server = running.server;
    if tokio::time::timeout(STOP_GRACE, server).await.is_err() {
        eprintln!("[mcp-server] did not stop within {STOP_GRACE:?}");
    }
}

#[tauri::command]
pub fn mcp_server_status(app: tauri::AppHandle) -> Result<McpServerInfo, String> {
    info(&app)
}

#[tauri::command]
pub async fn mcp_server_set_enabled(
    app: tauri::AppHandle,
    enabled: bool,
) -> Result<McpServerInfo, String> {
    let state = app.state::<McpServerState>();
    let _transition = state.transition.lock().await;
    *state.start_error.lock() = None;
    let mut stored = read_stored()?;
    if enabled {
        if stored.token.is_empty() {
            stored.token = new_token();
            write_stored(&stored)?;
        }
        start(&app, stored.token.clone()).await?;
    } else {
        stop(&app).await;
    }
    stored.enabled = enabled;
    write_stored(&stored)?;
    info(&app)
}

/// Takes effect at once: clients holding the old token are refused.
#[tauri::command]
pub async fn mcp_server_rotate_token(app: tauri::AppHandle) -> Result<McpServerInfo, String> {
    let state = app.state::<McpServerState>();
    let _transition = state.transition.lock().await;
    let mut stored = read_stored()?;
    stored.token = new_token();
    write_stored(&stored)?;
    if let Some(running) = state.running.lock().as_mut() {
        running.token = stored.token.clone();
    }
    info(&app)
}

/// The window's current list of the tools plugins offer.
#[tauri::command]
pub fn mcp_server_set_plugin_tools(
    app: tauri::AppHandle,
    tools: Vec<PluginTool>,
) -> Result<(), String> {
    let entries = tools::plugin_tool_entries(tools)?;
    *app.state::<McpServerState>().plugin_tools.lock() = entries;
    Ok(())
}

/// The desktop window's answer to an `mcp-server://request`.
#[tauri::command]
pub fn mcp_server_reply(
    app: tauri::AppHandle,
    request_id: String,
    result: Option<Value>,
    error: Option<String>,
) -> Result<(), String> {
    let reply = app
        .state::<McpServerState>()
        .pending
        .lock()
        .remove(&request_id);
    if let Some(reply) = reply {
        let _ = reply.send(match error {
            Some(error) => Err(error),
            None => Ok(result.unwrap_or(Value::Null)),
        });
    }
    Ok(())
}

/// Turns the server back on at launch when the user left it on.
pub fn spawn_autostart(app: &tauri::AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<McpServerState>();
        let _transition = state.transition.lock().await;
        let started = match read_stored() {
            Ok(stored) if stored.enabled && !stored.token.is_empty() => {
                start(&app, stored.token).await
            }
            Ok(_) => Ok(()),
            Err(error) => Err(error),
        };
        if let Err(error) = started {
            eprintln!("[mcp-server] autostart failed: {error}");
            *state.start_error.lock() = Some(error);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_settings_round_trip_and_default_to_off() {
        let _home = crate::paths::HOME_ENV_LOCK.lock();
        let dir = std::env::temp_dir().join(format!("ccgui-mcp-server-{}", uuid::Uuid::new_v4()));
        let previous = std::env::var_os("HOME");
        std::env::set_var("HOME", &dir);
        std::fs::create_dir_all(crate::paths::app_home()).unwrap();

        let fresh = read_stored().unwrap();
        assert!(!fresh.enabled);
        assert!(fresh.token.is_empty());

        write_stored(&Stored {
            enabled: true,
            token: "t".into(),
        })
        .unwrap();
        let read = read_stored().unwrap();
        assert!(read.enabled);
        assert_eq!(read.token, "t");

        match previous {
            Some(home) => std::env::set_var("HOME", home),
            None => std::env::remove_var("HOME"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_tokens_are_long_and_distinct() {
        let first = new_token();
        assert_eq!(first.len(), 64);
        assert_ne!(first, new_token());
    }
}
