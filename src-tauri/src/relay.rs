//! Outbound relay client: the desktop dials a Cloudflare Worker (see
//! `deploy/worker`) and serves the LAN bridge's port through it, so a phone
//! can reach the app from anywhere without the desktop opening an inbound
//! port or configuring router port-forwarding.
//!
//! Wire protocol (one WebSocket to `<worker>/agent?key=<secret>`, JSON text
//! frames, base64 payloads):
//!
//! - worker → desktop: `{"t":"open","id":N,"path":"/…","method":"GET",
//!   "headers":{…}}` for HTTP (`"ws":true` for a socket), then `body` frames
//!   and an `end` for HTTP, or `data` frames for a socket.
//! - desktop → worker: `head` (HTTP status + headers), `data`, `close`, and
//!   `error` when the local hop fails.
//!
//! Every stream is served by a plain request against 127.0.0.1:<bridge port>,
//! so the bridge's token check and the per-device approval stay the only gate;
//! the Worker holds no policy beyond the shared key.

use parking_lot::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use tauri::Manager;
use tokio::sync::watch;

mod agent;
mod cloudflare;
mod forwarding;
mod pack;
mod session;
mod socket;
#[cfg(test)]
mod tests;
mod wire;

use agent::run_agent;
use pack::{deploy_pack, new_relay_key};

/// Marks traffic that arrived through the relay: the bridge requires the
/// pairing key for those requests only, so the LAN keeps upstream's model.
pub const VIA_HEADER: &str = "x-ccgui-via";

/// Headers that must never survive the hop: hop-by-hop ones have no meaning
/// across the relay, and `VIA_HEADER` is ours — a phone that sent its own copy
/// would otherwise decide how the bridge classifies the request.
const HOP_HEADERS: [&str; 9] = [
    "host",
    "connection",
    "keep-alive",
    "transfer-encoding",
    "upgrade",
    "content-length",
    "accept-encoding",
    "sec-websocket-extensions",
    VIA_HEADER,
];

#[derive(Default)]
pub struct RelayState {
    inner: Mutex<Option<Running>>,
}

struct Running {
    info: RelayInfo,
    stop: watch::Sender<bool>,
    /// Identifies the agent task that owns this entry. A superseded task (the
    /// user disconnected and reconnected while it sat in a dial) must neither
    /// write into its successor's state nor tear it down.
    generation: u64,
}

/// Hands every session a distinct id; see `Running::generation`.
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

#[derive(serde::Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct RelayInfo {
    /// Address the phone opens, with the key already in the path.
    pub url: String,
    /// Worker base the desktop dials.
    pub agent_url: String,
    pub connected: bool,
    /// Last failure, for the settings card.
    pub error: Option<String>,
}

/// `https://host` → `wss://host/agent?key=…`, `http://host` → `ws://…`.
fn agent_url(base: &str, key: &str) -> Result<String, String> {
    let base = base.trim();
    if base.is_empty() || base.ends_with("://") || key.trim().is_empty() {
        return Err("relay address and key are required".into());
    }
    let ws = if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}")
    } else if base.starts_with("ws://") || base.starts_with("wss://") {
        base.to_string()
    } else if base.contains("://") {
        return Err("invalid relay scheme".into());
    } else {
        format!("wss://{base}")
    };
    let parsed = reqwest::Url::parse(&ws).map_err(|_| "invalid relay address")?;
    if parsed.host().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err("invalid relay address".into());
    }
    let ws = ws.trim_end_matches('/');
    Ok(format!("{ws}/agent?key={}", urlencode(key)))
}

/// The address the phone opens. No token: through the relay the pairing key
/// is what authorizes a device, so the bare worker address is enough.
fn phone_url(base: &str) -> String {
    format!("{}/", base.trim().trim_end_matches('/'))
}

fn urlencode(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
}

/// Relay url + key to dial at launch, when 无人值守 was left on. The tunnel is
/// what makes the machine reachable without anyone at the desk, so an app
/// relaunch (update, crash, reboot) brings it back — but only for a user who
/// asked for that: the plain relay switch is session-only, and this marker is
/// the one piece of it that persists.
pub fn autostart_target(settings: &crate::settings::AppSettings) -> Option<(String, String)> {
    if settings.web_relay_unattended != Some(true) {
        return None;
    }
    let url = settings.web_relay_url.as_deref()?.trim();
    let key = settings.web_relay_key.as_deref()?.trim();
    if url.is_empty() || key.is_empty() {
        return None;
    }
    Some((url.to_string(), key.to_string()))
}

#[derive(serde::Deserialize)]
pub(crate) struct RelayTarget {
    url: String,
    key: String,
}

fn set_unattended(
    settings: &mut crate::settings::AppSettings,
    enabled: bool,
    target: Option<RelayTarget>,
) -> Result<(), String> {
    if enabled {
        // Older callers use the already committed pair. The WAN editor
        // supplies both fields together, even while another relay is live.
        if let Some(target) = target {
            let url = target.url.trim();
            let key = target.key.trim();
            agent_url(url, key)?;
            settings.web_relay_url = Some(url.into());
            settings.web_relay_key = Some(key.into());
        } else {
            agent_url(
                settings.web_relay_url.as_deref().unwrap_or_default(),
                settings.web_relay_key.as_deref().unwrap_or_default(),
            )?;
        }
    }
    settings.web_relay_unattended = Some(enabled);
    Ok(())
}

/// Caller holds settings_write_lock for the entire read, validate and commit.
fn persist_relay_unattended(
    enabled: bool,
    target: Option<RelayTarget>,
) -> Result<Option<String>, String> {
    let mut settings = crate::settings::read_settings()?;
    set_unattended(&mut settings, enabled, target)?;
    crate::settings::persist_settings_committed(&mut settings)
}

/// Remember the relay address a start was pointed at, so the settings fields
/// come back filled next time. The on/off position itself is *not* stored: the
/// switch is session-only, and a relaunch starts with the tunnel off until the
/// user turns it on again.
///
/// Caller must hold `crate::settings::settings_write_lock()`: the read and the
/// persist are one atomic read-modify-write, and starts linearize through that
/// lock together with their state swap.
fn persist_relay_target(url: &str, key: &str) -> Result<Option<String>, String> {
    let mut settings = crate::settings::read_settings()?;
    settings.web_relay_url = Some(url.to_string());
    settings.web_relay_key = Some(key.to_string());
    crate::settings::persist_settings_committed(&mut settings)
}

#[tauri::command]
pub async fn web_relay_start(
    app: tauri::AppHandle,
    url: String,
    key: String,
) -> Result<RelayInfo, String> {
    let url = url.trim().to_string();
    let key = key.trim().to_string();
    let agent = agent_url(&url, &key)?;
    let state = app.state::<crate::AppState>();
    let bridge_transition = state.web.lock_transition().await;
    let (bridge, bridge_created) = bridge_transition.ensure(app.clone()).await?;
    let bridge_token = bridge.token;

    let info = RelayInfo {
        url: phone_url(&url),
        agent_url: agent.clone(),
        connected: false,
        error: None,
    };
    let (stop_tx, stop_rx) = watch::channel(false);
    let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
    // Remembering the address and publishing the relay are one settings-lock
    // section, so two starts cannot interleave their state swaps, while the
    // disk write stays out of the relay.inner critical section. On failure an
    // existing relay remains untouched.
    let persisted = {
        let _settings_guard = crate::settings::settings_write_lock();
        match persist_relay_target(&url, &key) {
            Ok(warning) => {
                let mut guard = state.relay.inner.lock();
                if let Some(previous) = guard.take() {
                    let _ = previous.stop.send(true);
                }
                *guard = Some(Running {
                    info: info.clone(),
                    stop: stop_tx,
                    generation,
                });
                Ok(warning)
            }
            Err(error) => Err(error),
        }
    };
    let warning = match persisted {
        Ok(warning) => warning,
        Err(error) => {
            if bridge_created {
                bridge_transition.stop_if_token(&app, &bridge_token).await;
            }
            return Err(error);
        }
    };
    if let Some(warning) = warning {
        eprintln!("[relay] settings committed with warning: {warning}");
    }

    // Other windows may have cached a snapshot from before this start.
    crate::settings::announce_settings(&app);
    let handle = app.clone();
    tokio::spawn(async move {
        run_agent(handle, agent, stop_rx, generation).await;
    });
    Ok(info)
}

/// Save restart intent and its destination together. The WAN card can cancel
/// the immediate dial on navigation without leaving an old target enabled.
#[tauri::command]
pub(crate) fn web_relay_unattended_set(
    app: tauri::AppHandle,
    enabled: bool,
    target: Option<RelayTarget>,
) -> Result<(), String> {
    let warning = {
        let _guard = crate::settings::settings_write_lock();
        persist_relay_unattended(enabled, target)?
    };
    if let Some(warning) = warning {
        eprintln!("[relay] settings committed with warning: {warning}");
    }
    crate::settings::announce_settings(&app);
    Ok(())
}

/// Stop half of the switch. The switch position is session-only, so stopping is
/// purely runtime — but 无人值守 is cleared first: the user asked for the tunnel
/// to stop, and leaving the marker set would dial it again on the next launch
/// (persisting first means a failed write keeps the tunnel running instead of
/// half-applying). The address stays on file for the next start.
#[tauri::command]
pub fn web_relay_stop(app: tauri::AppHandle) -> Result<(), String> {
    let state = app.state::<crate::AppState>();
    let warning = {
        let _guard = crate::settings::settings_write_lock();
        persist_relay_unattended(false, None)?
    };
    if let Some(running) = state.relay.inner.lock().take() {
        let _ = running.stop.send(true);
    }
    if let Some(warning) = warning {
        eprintln!("[relay] settings committed with warning: {warning}");
    }
    crate::settings::announce_settings(&app);
    broadcast_relay(&app);
    Ok(())
}

#[tauri::command]
pub fn web_relay_status(app: tauri::AppHandle) -> Option<RelayInfo> {
    let state = app.state::<crate::AppState>();
    let guard = state.relay.inner.lock();
    guard.as_ref().map(|r| r.info.clone())
}

/// The Cloudflare Worker a user deploys on their own account, embedded at
/// build time so the settings page can hand it over without shipping the
/// repo next to the app (the deploy/ tree is not part of any bundle).
pub const WORKER_SOURCE: &str = include_str!("../../deploy/worker/src/index.js");

/// Write the deploy pack to `path`; returns the relay key baked into it (a
/// fresh one when the caller has none yet, so the pack and the GUI agree).
#[tauri::command]
pub fn relay_deploy_pack(path: String, key: Option<String>) -> Result<String, String> {
    let key = key
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(new_relay_key);
    std::fs::write(&path, deploy_pack(&key))
        .map_err(|error| format!("failed to write {path}: {error}"))?;
    Ok(key)
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayDeployResult {
    pub url: String,
    pub key: String,
    pub account_id: String,
    pub account_name: String,
}

/// Ship the Worker into the user's own account in one call: the Durable Object
/// class (via `migrations`), its binding, and the relay key all ride along in
/// the upload metadata, which is why nobody has to run wrangler. The relay URL
/// is only reported back — the settings page decides whether to fill it.
///
/// The key is always minted here: it is the only thing standing between the
/// `/agent` endpoint and whoever guesses it, so it must never be whatever the
/// settings field happened to hold (a leftover test value, a hand-typed
/// short string). The caller stores what comes back.
///
/// `account_id` is optional: user tokens can list their accounts, account-owned
/// ones (which Cloudflare now hands out as `cfat_…`) cannot, so for those the
/// page asks for the id instead.
#[tauri::command]
pub async fn relay_deploy(
    token: String,
    account_id: Option<String>,
) -> Result<RelayDeployResult, String> {
    cloudflare::deploy(token, account_id).await
}

fn set_connected(app: &tauri::AppHandle, generation: u64, connected: bool) {
    let state = app.state::<crate::AppState>();
    {
        let mut guard = state.relay.inner.lock();
        if let Some(running) = guard.as_mut().filter(|r| r.generation == generation) {
            running.info.connected = connected;
        }
    }
    broadcast_relay(app);
}

fn set_error(app: &tauri::AppHandle, generation: u64, message: String) {
    let state = app.state::<crate::AppState>();
    {
        let mut guard = state.relay.inner.lock();
        if let Some(running) = guard.as_mut().filter(|r| r.generation == generation) {
            running.info.error = (!message.is_empty()).then_some(message);
        }
    }
    broadcast_relay(app);
}

fn broadcast_relay(app: &tauri::AppHandle) {
    // Through the sink: the bridge forwards sink events to phones, plain
    // `app.emit` would stop at the webview.
    use crate::event_sink::Emit;
    app.state::<crate::AppState>()
        .emitters
        .emit_json("web://relay", "null");
}
