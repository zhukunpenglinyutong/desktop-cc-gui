//! DeepSeek Harness (DSH) local-host maintenance: probe/adopt/spawn/stop the
//! `dsh web` server. CLI version/update lives in [`crate::cli_lifecycle`].
//!
//! Wire protocol (0.1.2+ typert gateway, verified against tmd-cli's cli-dsh):
//! `POST {origin}/api/<namespace>/<method>` with
//! `{type:"client-request",rpcId,method,payload:{args}}` →
//! `{type:"server-response",rpcId,result:{ok:true,value}|{ok:false,error}}`.
//!
//! BrowserAuth (0.1.2+): every RPC requires the signed `dsh-auth-*` cookie.
//! Credential chain: the spawned host prints a one-time launch token
//! (`dsh web: http://…/?token=…`) on its output; we capture it, exchange it
//! via `GET /?token=…` (303 + set-cookie, no redirects), and persist the
//! cookie per-origin in `~/.ccgui-next/dsh-host-credentials.json`. The cookie
//! rides only on requests to the origin of the child this run spawned
//! (`trust::TRUSTED_ORIGIN`); anything else answering on the port never sees it.
//!
//! Ownership rule: only the `dsh web` child we spawned is tracked in
//! [`DshHostState`], restarted and killed (app exit / dsh_host_stop). A host
//! answering describe without our credentials is adopted as-is; anything else
//! on the port — a 401, a different HTTP service — is reported as "port
//! occupied" and left running. CC GUI never looks up and kills whatever
//! listens on a port: v1.2.0 did (`netstat` + `taskkill /T /F`, `lsof` +
//! `kill -KILL`) on every launch and took down other apps' services on 3080.

use crate::engine::resolve;
use crate::settings::AppSettings;
use serde::Serialize;
use serde_json::{Map, Value};
use std::path::Path;
use std::sync::Mutex;

mod lifecycle;
mod logs;
mod rpc;
mod trust;

pub(crate) use lifecycle::ensure_host;
use lifecycle::occupied_message;
pub use lifecycle::DshHostState;
pub(crate) use rpc::{
    host_call, host_call_rpc, model_catalog, probe_describe, HostRpcError, ProbeOutcome,
};
pub(crate) use trust::host_cookie;
use trust::{load_credentials, origin_trusted, HostCredentials};

const DEFAULT_HOST: &str = "127.0.0.1";
const DEFAULT_PORT: u16 = 3080;
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ==================== Config / status ====================

struct HostConfig {
    host: String,
    port: u16,
    origin: String,
    auto_start: bool,
}

impl HostConfig {
    fn from(settings: &AppSettings) -> Self {
        let host = settings
            .dsh_host
            .as_deref()
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .unwrap_or(DEFAULT_HOST)
            .to_string();
        let port = settings.dsh_port.filter(|p| *p > 0).unwrap_or(DEFAULT_PORT);
        let origin = format!("http://{host}:{port}");
        let auto_start = settings.dsh_auto_start != Some(false);
        Self {
            host,
            port,
            origin,
            auto_start,
        }
    }
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct DshHostStatus {
    pub installed: bool,
    pub version: Option<String>,
    pub host: String,
    pub port: u16,
    pub origin: String,
    pub auto_start: bool,
    pub running: bool,
    /// "spawned" when the answering host is our child, "adopted" when it
    /// predates us; null when nothing is running.
    pub ownership: Option<&'static str>,
    /// Normalized describe view (provider/model from the
    /// `agent-default-model` namespace) for the settings card.
    pub describe: Option<Value>,
    /// Web UI entry with the persisted launch token, when we hold one —
    /// BrowserAuth gates the web UI the same way it gates RPC.
    pub web_url: Option<String>,
    /// Set only when the host is not running and the probe produced an error.
    pub error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OkResult {
    pub ok: bool,
}
/// Configured `http://host:port` origin for the DSH host.
pub(crate) fn configured_origin(settings: &AppSettings) -> String {
    HostConfig::from(settings).origin
}

/// Autostart only when the user can actually be running DSH from CC GUI:
/// the switch is on, the engine is enabled in CLI 管理 and a `dsh` binary
/// resolves. Otherwise the port is not touched at all — no probe, no spawn.
pub(crate) fn autostart_allowed(settings: &AppSettings) -> bool {
    should_autostart(
        settings.dsh_auto_start,
        crate::config::ensure_engine_enabled("dsh").is_ok(),
        dsh_installed(settings),
    )
}

fn should_autostart(switch: Option<bool>, engine_enabled: bool, installed: bool) -> bool {
    switch != Some(false) && engine_enabled && installed
}

fn dsh_installed(settings: &AppSettings) -> bool {
    let bin = dsh_bin(settings);
    let path = Path::new(&bin);
    path.is_absolute() && path.is_file()
}

/// 0.1.2 describe value → the flat `{provider, model}` view the settings
/// card renders: both live under
/// `namespaces[ns="agent-default-model"].value`.
fn normalize_describe(value: &Value) -> Value {
    let entry = value
        .get("namespaces")
        .and_then(Value::as_array)
        .and_then(|namespaces| {
            namespaces.iter().find(|entry| {
                entry.get("ns").and_then(Value::as_str) == Some("agent-default-model")
            })
        });
    let inner = entry.and_then(|entry| entry.get("value")).cloned();
    let mut view = Map::new();
    for key in ["provider", "model"] {
        if let Some(text) = inner
            .as_ref()
            .and_then(|inner| inner.get(key))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            view.insert(key.to_string(), Value::String(text.to_string()));
        }
    }
    Value::Object(view)
}

/// `dsh` binary: settings `dshBin` override (validated) else PATH resolution.
fn dsh_bin(settings: &AppSettings) -> String {
    if let Some(custom) = settings.bin_override("dsh") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            match crate::settings::validate_bin_override(trimmed) {
                Ok(path) => return resolve::resolve_launchable_cli_binary(&path.to_string_lossy()),
                Err(reason) => {
                    eprintln!("[dsh] ignoring invalid dsh bin override: {reason}");
                }
            }
        }
    }
    resolve::resolve_launchable_cli_binary("dsh")
}

async fn status_snapshot(host_state: &DshHostState, settings: &AppSettings) -> DshHostStatus {
    host_state.reap_exited();
    let cfg = HostConfig::from(settings);
    let bin = dsh_bin(settings);
    let (cli, probe) = tokio::join!(
        crate::cli_lifecycle::probe_local_version("dsh", &bin),
        probe_describe(&cfg.origin)
    );
    let running = probe.is_live();
    let ownership = if running {
        Some(
            if host_state.spawned_origin().as_deref() == Some(cfg.origin.as_str()) {
                "spawned"
            } else {
                "adopted"
            },
        )
    } else {
        None
    };
    let ours = host_state.spawned_origin().as_deref() == Some(cfg.origin.as_str());
    let (describe, error) = match probe {
        ProbeOutcome::Live(value) => (Some(normalize_describe(&value)), None),
        // Our own child lost its credentials: 立即启动 restarts it.
        ProbeOutcome::Unauthorized if ours => (
            None,
            Some(
                "host 已运行但凭据无效（401）。点「立即启动」重新拉起，凭据会随之更新。"
                    .to_string(),
            ),
        ),
        ProbeOutcome::Unauthorized => (None, Some(occupied_message(cfg.port, "HTTP 401"))),
        ProbeOutcome::Answered(detail) => (None, Some(occupied_message(cfg.port, &detail))),
        ProbeOutcome::Down(error) => (None, Some(error)),
    };
    let web_url = compose_web_url(
        &cfg.origin,
        origin_trusted(&cfg.origin),
        load_credentials(&cfg.origin),
    );
    DshHostStatus {
        installed: cli.installed,
        version: cli.version,
        host: cfg.host,
        port: cfg.port,
        origin: cfg.origin.clone(),
        auto_start: cfg.auto_start,
        running,
        ownership,
        describe,
        web_url,
        error,
    }
}

/// The "open in browser" link carries the launch token, which the host trades
/// for its auth cookie: only offer it for the `dsh web` this run spawned
/// (same rule as the cookie), never for whatever else answers on the port.
fn compose_web_url(
    origin: &str,
    trusted: bool,
    credentials: Option<HostCredentials>,
) -> Option<String> {
    if !trusted {
        return None;
    }
    credentials.map(|credentials| format!("{origin}/?token={}", credentials.launch_token))
}

pub(crate) const HOST_CHANGED_EVENT: &str = "dsh-host://changed";

// ==================== Commands ====================

#[tauri::command]
pub async fn dsh_host_status(
    state: tauri::State<'_, crate::AppState>,
) -> Result<DshHostStatus, String> {
    let settings = crate::settings::read_settings().unwrap_or_default();
    Ok(status_snapshot(&state.dsh_host, &settings).await)
}

#[tauri::command]
pub async fn dsh_host_start(
    state: tauri::State<'_, crate::AppState>,
) -> Result<DshHostStatus, String> {
    let settings = crate::settings::read_settings().unwrap_or_default();
    ensure_host(&state.dsh_host, &settings).await?;
    crate::engine::models::invalidate_local_catalog("dsh");
    Ok(status_snapshot(&state.dsh_host, &settings).await)
}

#[tauri::command]
pub async fn dsh_host_stop(state: tauri::State<'_, crate::AppState>) -> Result<OkResult, String> {
    let settings = crate::settings::read_settings().unwrap_or_default();
    let cfg = HostConfig::from(&settings);
    lifecycle::stop_host(&state.dsh_host, &cfg).await
}

#[cfg(test)]
mod tests;
