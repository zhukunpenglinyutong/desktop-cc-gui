//! LAN web access: serves the built frontend over HTTP and bridges the full
//! Tauri command/event surface over a token-authenticated WebSocket, so the
//! same UI can run in a phone browser against the desktop backend.
//!
//! Security model: the bridge exposes terminal shells and file read/write, so
//! the persisted token must be available before it starts; the WS handshake
//! and the /file route reject anything without it. The token rides in the URL
//! (?token=…) because <img> tags cannot set auth headers.

mod wire;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use parking_lot::Mutex;

use axum::extract::ws::{Message, WebSocket};
use axum::extract::{ConnectInfo, Query, State as AxumState, WebSocketUpgrade};
use axum::http::{header, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use tauri::Manager;
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use uuid::Uuid;

use crate::event_sink::Emit;

mod dispatch;
mod history_revision;

use self::dispatch::dispatch;

/// Managed inside AppState; holds the running server, if any.
#[derive(Default)]
pub struct WebAccessState {
    inner: Mutex<Option<Running>>,
    transition: tokio::sync::Mutex<()>,
}

impl WebAccessState {
    /// Current loopback port for new relay streams; never cache across starts.
    pub fn bridge_port(&self) -> Option<u16> {
        self.inner.lock().as_ref().map(|running| running.info.port)
    }

    fn take_if_token(&self, token: &str) -> Option<Running> {
        let mut guard = self.inner.lock();
        if guard
            .as_ref()
            .is_some_and(|running| running.info.token == token)
        {
            guard.take()
        } else {
            None
        }
    }

    pub(crate) async fn lock_transition(&self) -> WebAccessTransition<'_> {
        WebAccessTransition {
            _guard: self.transition.lock().await,
        }
    }
}

pub(crate) struct WebAccessTransition<'a> {
    _guard: tokio::sync::MutexGuard<'a, ()>,
}

impl WebAccessTransition<'_> {
    pub(crate) async fn ensure(
        &self,
        app: tauri::AppHandle,
    ) -> Result<(WebAccessInfo, bool), String> {
        ensure_web_access_locked(app).await
    }

    pub(crate) fn stop_if_token(&self, app: &tauri::AppHandle, token: &str) {
        let state = app.state::<crate::AppState>();
        if let Some(running) = state.web.take_if_token(token) {
            stop_running(&state, running);
        }
    }
}

struct Running {
    info: WebAccessInfo,
    emit_id: u64,
    shutdown: Option<oneshot::Sender<()>>,
    stop_watch: watch::Sender<bool>,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LanIpEntry {
    pub ip: String,
    pub label: String,
    pub interface_name: Option<String>,
}

#[derive(serde::Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct WebAccessInfo {
    pub url: String,
    pub port: u16,
    pub token: String,
    pub lan_ip: String,
    pub available_ips: Vec<LanIpEntry>,
}

/// A browser that reached the bridge. Rows are created by the request itself;
/// `approved_at` is what lets it through, and only the desktop can set it.
#[derive(serde::Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct WebDevice {
    pub id: String,
    pub user_agent: String,
    pub created_at: i64,
    pub last_seen_at: i64,
    pub approved_at: Option<i64>,
    /// Name the user gave this device; empty falls back to the user agent.
    pub name: Option<String>,
}

/// A relayed socket is the only thing that means "someone is driving this
/// machine from outside": LAN browsers and the desktop's own UI are local, and
/// the relay being connected on its own says nothing — the tunnel idles open.
static REMOTE_SESSIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Tells the UI to show the 远程控制中 badge the moment the first remote
/// socket arrives, and to drop it when the last one leaves.
fn notify_remote(app: &tauri::AppHandle, active: bool) {
    use crate::event_sink::Emit;
    let payload = serde_json::json!({ "active": active }).to_string();
    let _ = app
        .state::<crate::AppState>()
        .emitters
        .emit_json("web://remote", &payload);
}

/// Counts one remote socket: increments on the way in, decrements (and fires
/// the event on the 0→1 / 1→0 edges) on the way out, whatever path it takes.
struct RemoteSession {
    app: tauri::AppHandle,
    counted: bool,
}

impl RemoteSession {
    fn enter(app: &tauri::AppHandle, relayed: bool) -> Self {
        let counted = relayed;
        if counted {
            let now = REMOTE_SESSIONS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if now == 0 {
                notify_remote(app, true);
            }
        }
        Self {
            app: app.clone(),
            counted,
        }
    }
}

impl Drop for RemoteSession {
    fn drop(&mut self) {
        if !self.counted {
            return;
        }
        if REMOTE_SESSIONS.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) == 1 {
            notify_remote(&self.app, false);
        }
    }
}

/// Is anyone driving this machine from outside right now?
#[tauri::command]
pub fn remote_control_active() -> bool {
    REMOTE_SESSIONS.load(std::sync::atomic::Ordering::SeqCst) > 0
}

/// Tell every attached UI (webview and phones) that the device list moved.
/// Plain `app.emit` would only reach the webview: the bridge forwards what
/// goes through the sink.
pub fn notify_devices(app: &tauri::AppHandle) {
    app.state::<crate::AppState>()
        .emitters
        .emit_json("web://devices", "null");
}

#[tauri::command]
pub fn web_devices(app: tauri::AppHandle) -> Result<Vec<WebDevice>, String> {
    app.state::<crate::AppState>().db.web_devices()
}

/// Mint a fresh pairing key on demand — the same path the automatic rotation
/// takes (one-time use, then a timer). Desktop-only: a phone that could rotate
/// the key would lock every other device out.
#[tauri::command]
pub fn rotate_web_pair_key(app: tauri::AppHandle) -> Result<String, String> {
    crate::settings::rotate_web_auth_key(&app)?;
    Ok(crate::settings::get_app_settings()?
        .web_auth_key
        .unwrap_or_default())
}

/// Give a paired device a name the user will recognise in the list.
#[tauri::command]
pub async fn web_device_rename(
    app: tauri::AppHandle,
    id: String,
    name: String,
) -> Result<bool, String> {
    let db = Arc::clone(&app.state::<crate::AppState>().db);
    let ok = tauri::async_runtime::spawn_blocking(move || db.web_device_set_name(&id, &name))
        .await
        .map_err(|e| e.to_string())??;
    notify_devices(&app);
    Ok(ok)
}

#[tauri::command]
pub async fn web_device_revoke(app: tauri::AppHandle, id: String) -> Result<bool, String> {
    let db = Arc::clone(&app.state::<crate::AppState>().db);
    let ok = tauri::async_runtime::spawn_blocking(move || db.web_device_revoke(&id))
        .await
        .map_err(|e| e.to_string())??;
    notify_devices(&app);
    Ok(ok)
}

/// Let a paired device in. The pairing request created the row; this is the
/// only thing that flips it to approved, so a key without a human on the
/// desktop never grants access.
#[tauri::command]
pub async fn web_device_approve(app: tauri::AppHandle, id: String) -> Result<bool, String> {
    let db = Arc::clone(&app.state::<crate::AppState>().db);
    let ok = tauri::async_runtime::spawn_blocking(move || db.web_device_approve(&id, now_ms()))
        .await
        .map_err(|e| e.to_string())??;
    notify_devices(&app);
    Ok(ok)
}

#[tauri::command]
pub async fn web_access_start(app: tauri::AppHandle) -> Result<WebAccessInfo, String> {
    let state = app.state::<crate::AppState>();
    let transition = state.web.lock_transition().await;
    transition
        .ensure(app.clone())
        .await
        .map(|(info, _created)| info)
}

/// Token creation and rotation share the same locked read-modify-write as
/// other dedicated settings commands. A rejected write must not publish a
/// transient credential; a committed warning must not discard a durable one.
fn web_access_settings(rotate_token: bool) -> Result<(crate::settings::AppSettings, bool), String> {
    let _guard = crate::settings::settings_write_lock();
    let mut settings = crate::settings::read_settings()?;
    if !rotate_token
        && settings.web_access_token.as_ref().is_some_and(|token| !token.trim().is_empty())
    {
        return Ok((settings, false));
    }
    settings.web_access_token = Some(format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()));
    if let Some(warning) = crate::settings::persist_settings_committed(&mut settings)? {
        eprintln!("[web] token committed with warning: {warning}");
    }
    Ok((settings, true))
}

/// Ensure the bridge exists and report whether this invocation published it.
/// The ownership bit lets callers roll back only their own newly-created
/// bridge when a later operation fails.
async fn ensure_web_access_locked(app: tauri::AppHandle) -> Result<(WebAccessInfo, bool), String> {
    let state = app.state::<crate::AppState>();
    if let Some(running) = state.web.inner.lock().as_ref() {
        return Ok((running.info.clone(), false));
    }

    let (mut settings, token_changed) = web_access_settings(false)?;
    if token_changed {
        crate::settings::announce_settings(&app);
    }
    let token = settings.web_access_token.take().expect("persisted web access token");

    // Lagging receivers drop events rather than back-pressuring the app.
    let (events_tx, _) = broadcast::channel::<String>(512);
    let emit_id = state.emitters.add(Arc::new(WsEmit {
        tx: events_tx.clone(),
    }));
    let (stop_watch, _) = watch::channel(false);
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

    let bind_port = settings.web_access_port.unwrap_or(0);
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, bind_port))
        .await
        .map_err(|e| {
            if bind_port > 0 {
                format!("端口 {bind_port} 绑定失败（可能已被占用或权限不足）: {e}")
            } else {
                format!("bind: {e}")
            }
        })?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("local_addr: {e}"))?
        .port();

    let ctx = WebCtx {
        app: app.clone(),
        token: token.clone().into(),
        events: events_tx,
        stop: stop_watch.subscribe(),
    };
    let router = build_router(ctx);
    tokio::spawn(async move {
        // Connect info is what tells a genuine relay hop (loopback) from a LAN
        // browser that merely wrote the header — see `relayed`.
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async {
            let _ = shutdown_rx.await;
        })
        .await;
    });

    let available_ips = available_lan_ips();
    let lan_ip = lan_ip().unwrap_or_else(|| {
        available_ips
            .first()
            .map(|e| e.ip.clone())
            .unwrap_or_else(|| "127.0.0.1".to_string())
    });
    let info = WebAccessInfo {
        url: format!("http://{lan_ip}:{port}/?token={token}"),
        port,
        token,
        lan_ip,
        available_ips,
    };
    let mut candidate = Some(Running {
        info: info.clone(),
        emit_id,
        shutdown: Some(shutdown_tx),
        stop_watch,
    });
    let existing = {
        let mut guard = state.web.inner.lock();
        if let Some(running) = guard.as_ref() {
            Some(running.info.clone())
        } else {
            *guard = candidate.take();
            None
        }
    };
    if let Some(existing) = existing {
        stop_running(&state, candidate.expect("unpublished bridge candidate"));
        Ok((existing, false))
    } else {
        Ok((info, true))
    }
}

fn stop_running(state: &crate::AppState, mut running: Running) {
    // Close live sockets first (watch), then stop accepting (oneshot).
    let _ = running.stop_watch.send(true);
    if let Some(shutdown) = running.shutdown.take() {
        let _ = shutdown.send(());
    }
    state.emitters.remove(running.emit_id);
}

#[tauri::command]
pub async fn web_access_stop(app: tauri::AppHandle) -> Result<(), String> {
    let state = app.state::<crate::AppState>();
    let _transition = state.web.lock_transition().await;
    if let Some(running) = state.web.inner.lock().take() {
        stop_running(&state, running);
    }
    Ok(())
}

#[tauri::command]
pub fn web_access_status(app: tauri::AppHandle) -> Option<WebAccessInfo> {
    let state = app.state::<crate::AppState>();
    let guard = state.web.inner.lock();
    guard.as_ref().map(|running| {
        let mut info = running.info.clone();
        info.available_ips = available_lan_ips();
        info
    })
}

#[tauri::command]
pub fn web_access_available_ips() -> Vec<LanIpEntry> {
    available_lan_ips()
}

#[tauri::command]
pub fn web_access_rotate_token(app: tauri::AppHandle) -> Result<String, String> {
    let (settings, _) = web_access_settings(true)?;
    crate::settings::announce_settings(&app);
    Ok(settings.web_access_token.expect("persisted web access token"))
}

// ==================== Device gate ====================

/// Cookie carrying the device id. `HttpOnly`: it is the whole credential for an
/// approved device, and no script on any surface reads it. Lax rather than
/// `Secure`: the phone arrives by tapping a link, and the bridge is plain http
/// on the LAN, so `Secure` would never be sent at all.
const DEVICE_COOKIE: &str = "ccgui_device";
/// A device that keeps polling must not write to sqlite on every asset hit.
const TOUCH_INTERVAL_MS: i64 = 60_000;

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn cookie_value(headers: &axum::http::HeaderMap) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    raw.split(';').find_map(|part| {
        let (name, value) = part.trim().split_once('=')?;
        (name == DEVICE_COOKIE && !value.is_empty()).then(|| value.to_string())
    })
}

fn user_agent(headers: &axum::http::HeaderMap) -> String {
    headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .chars()
        .take(200)
        .collect()
}

/// Did this request actually come through the relay? The desktop's relay
/// client is the only thing that dials the bridge on loopback and tags the hop
/// — so both have to hold. Trusting the header alone let any LAN browser claim
/// to be tunneled and skip the token, and the LAN is supposed to stay on
/// upstream's token-only model.
fn relayed(headers: &axum::http::HeaderMap, peer: SocketAddr) -> bool {
    peer.ip().is_loopback()
        && headers
            .get(crate::relay::VIA_HEADER)
            .is_some_and(|value| value == "relay")
}

/// Is the `?token=` still needed? On the LAN it always is (upstream's model) —
/// the token is what keeps a stranger on the same Wi-Fi out. Through the relay
/// the device approval is the credential and the phone URL deliberately carries
/// no token, so the token has no part to play there at all.
fn token_required(headers: &axum::http::HeaderMap, peer: SocketAddr) -> bool {
    !relayed(headers, peer)
}

/// Does this request have to pair first? The relay path answers to the device
/// list, not to the switch: an approved device walks straight in, and one that
/// is not approved gets the pairing page. The switch only decides whether that
/// page can lead anywhere — with it off there is nothing to pair with, and
/// `unlock_handler` says so.
fn needs_unlock(relayed: bool, device: Option<&WebDevice>) -> bool {
    relayed && !device.is_some_and(|d| d.approved_at.is_some())
}

/// What the request may do.
enum Gate {
    /// Device approved: serve normally, carrying its id for the WS tick.
    Allowed(String),
    /// Unknown or unapproved: this page instead of the app.
    Waiting(Response),
}

/// Every entry point asks this before doing work. On the LAN the token URL is
/// the whole story (upstream's model). Through the relay the device list is:
/// an approved device is served, an unknown one gets the pairing page.
fn gate(ctx: &WebCtx, headers: &axum::http::HeaderMap, peer: SocketAddr) -> Gate {
    let db = ctx.app.state::<crate::AppState>().db.clone();
    let relayed = relayed(headers, peer);
    let now = now_ms();
    let device = cookie_value(headers).and_then(|id| db.web_device_get(&id).ok().flatten());

    if !needs_unlock(relayed, device.as_ref()) {
        if let Some(device) = device.as_ref() {
            if now - device.last_seen_at >= TOUCH_INTERVAL_MS {
                let _ = db.web_device_touch(&device.id, "", now);
            }
        }
        return Gate::Allowed(device.map(|d| d.id).unwrap_or_default());
    }

    // A cookie that no longer resolves (revoked, or a fresh browser): mint a
    // new one so the unlock can name the device it approves.
    let (id, first_seen, stale) = match &device {
        Some(device) => (
            device.id.clone(),
            false,
            now - device.last_seen_at >= TOUCH_INTERVAL_MS,
        ),
        None => (Uuid::new_v4().simple().to_string(), true, false),
    };
    if stale {
        let _ = db.web_device_touch(&id, "", now);
    }
    // A row only exists once this browser submitted a correct key, so its
    // presence means "paired, waiting for the desktop to approve" — showing
    // the key form again would read as the pairing having failed.
    let html = match device {
        Some(_) => waiting_page(),
        None => unlock_page(None),
    };
    Gate::Waiting(unlock_response(html, &id, first_seen))
}

/// Key page: entered once per browser, then that browser is remembered.
fn unlock_page(error: Option<&str>) -> String {
    let message = match error {
        Some(text) => format!("<p class=\"err\">{text}</p>"),
        None => String::new(),
    };
    format!(
        r#"<!doctype html>
<html lang="zh-CN"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>CC GUI 需要配对密钥</title>
<style>
:root{{color-scheme:dark}}
*{{box-sizing:border-box}}
body{{margin:0;height:100vh;display:flex;align-items:center;justify-content:center;
background:#141414;color:#ebebeb;font:15px/1.6 -apple-system,system-ui,"Segoe UI",sans-serif}}
.card{{width:320px;padding:26px 24px;border:1px solid #2c2c2c;border-radius:16px;background:#1b1b1b}}
h1{{margin:0 0 14px;font-size:17px;font-weight:600}}
code{{display:inline-block;margin:6px 0 2px;padding:4px 10px;border-radius:8px;
background:#242424;color:#a7e05f;font:600 16px/1.4 ui-monospace,SFMono-Regular,Menlo,monospace;letter-spacing:.08em}}
p{{margin:10px 0 0;color:#a3a3a3;font-size:13.5px}}
.err{{color:#ff7b72}}
input{{width:100%;margin:14px 0 10px;padding:10px 12px;border-radius:10px;border:1px solid #333;
background:#101010;color:#ebebeb;font:600 18px/1.3 ui-monospace,SFMono-Regular,Menlo,monospace;
letter-spacing:.16em;text-transform:uppercase;outline:none}}
input:focus{{border-color:#4b5563}}
button{{width:100%;padding:10px;border:0;border-radius:10px;background:#3b82f6;color:#fff;font-weight:600;font-size:15px}}
</style></head>
<body><div class="card">
<h1>输入配对密钥</h1>
<form method="post" action="/unlock">
<input name="key" autocomplete="off" autocapitalize="characters" spellcheck="false" placeholder="8 位密钥" autofocus>
<button type="submit">配对</button>
</form>
{message}
<p>密钥在电脑上的「设置 → 远程访问」里显示：每串密钥只能配对一台设备，配对成功后自动更换。配对后还需在电脑上点一次「授权」，本设备才能进入。</p>
</div>
</body></html>"#
    )
}

/// Page shown after a correct pairing key, until the desktop approves the
/// device. It reloads itself, so the approval lands without the user doing
/// anything on the phone — and it must reload `/`, not the current URL: this
/// document is the answer to `POST /unlock`, so a bare refresh would ask for
/// that path again and drop the phone into the SPA's fallback.
fn waiting_page() -> String {
    r#"<!doctype html>
<html lang="zh-CN"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<meta http-equiv="refresh" content="2; url=/">
<title>CC GUI 等待授权</title>
<style>
:root{color-scheme:dark}
*{box-sizing:border-box}
body{margin:0;height:100vh;display:flex;align-items:center;justify-content:center;
background:#141414;color:#ebebeb;font:15px/1.6 -apple-system,system-ui,"Segoe UI",sans-serif}
.card{width:320px;padding:26px 24px;border:1px solid #2c2c2c;border-radius:16px;background:#1b1b1b}
h1{margin:0 0 10px;font-size:17px;font-weight:600}
p{margin:10px 0 0;color:#a3a3a3;font-size:13.5px}
.dot{display:inline-block;width:8px;height:8px;margin-right:8px;border-radius:50%;
background:#a7e05f;animation:pulse 1.2s ease-in-out infinite}
@keyframes pulse{0%,100%{opacity:.35}50%{opacity:1}}
</style></head>
<body><div class="card">
<h1><span class="dot"></span>等待电脑端授权</h1>
<p>密钥已提交。请在电脑的「设置 → 远程访问 → 授权访问」里找到这台设备，点「授权」。</p>
<p>授权后本页会自动进入，无需操作。</p>
</div>
</body></html>"#
        .to_string()
}

/// Page + cookie for a device that still has to unlock.
fn unlock_response(html: String, device: &str, set_cookie: bool) -> Response {
    let cookie =
        format!("{DEVICE_COOKIE}={device}; Path=/; Max-Age=31536000; SameSite=Lax; HttpOnly");
    let mut builder = Response::builder()
        .status(StatusCode::FORBIDDEN)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8");
    if set_cookie && !device.is_empty() {
        builder = builder.header(header::SET_COOKIE, cookie);
    }
    builder
        .body(axum::body::Body::from(html))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// `POST /unlock`: spend the pairing key on this device and file a request the
/// desktop still has to approve.
async fn unlock_handler(
    AxumState(ctx): AxumState<WebCtx>,
    headers: axum::http::HeaderMap,
    body: String,
) -> Response {
    let db = ctx.app.state::<crate::AppState>().db.clone();
    let device = match cookie_value(&headers) {
        Some(id) => id,
        None => {
            return unlock_response(
                unlock_page(Some("浏览器没有拿到设备标识，请重新打开链接")),
                "",
                true,
            )
        }
    };
    let submitted = form_field(&body, "key").unwrap_or_default().to_uppercase();
    // Compare and rotate in one locked step, straight off disk: a cached read
    // is a second old at worst, and a second is long enough for two devices to
    // spend the same code. The switch being off (nothing to pair with) and a
    // wrong key are the same answer here — a caller that could tell them apart
    // would learn whether pairing is even possible.
    match crate::settings::consume_web_auth_key(&ctx.app, &submitted) {
        Ok(true) => {}
        Ok(false) => return unlock_response(unlock_page(Some("密钥不正确")), &device, false),
        Err(_) => {
            return unlock_response(
                unlock_page(Some("无法读取本机设置，请重试")),
                &device,
                false,
            )
        }
    }

    // The device is remembered but NOT approved — only the desktop's 授权 does
    // that, which is the whole point of the switch: holding the key alone never
    // lets a browser in.
    let _ = db.web_device_touch(&device, &user_agent(&headers), now_ms());
    notify_devices(&ctx.app);
    unlock_response(waiting_page(), &device, false)
}

/// `application/x-www-form-urlencoded` field lookup.
fn form_field(body: &str, name: &str) -> Option<String> {
    body.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key == name).then(|| url_decode(value))
    })
}

fn url_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let Ok(byte) = u8::from_str_radix(&value[i + 1..i + 3], 16) {
                    out.push(byte as char);
                    i += 3;
                } else {
                    out.push('%');
                    i += 1;
                }
            }
            other => {
                out.push(other as char);
                i += 1;
            }
        }
    }
    out
}

// ==================== Server ====================

#[derive(Clone)]
struct WebCtx {
    app: tauri::AppHandle,
    token: Arc<str>,
    events: broadcast::Sender<String>,
    stop: watch::Receiver<bool>,
}

fn build_router(ctx: WebCtx) -> Router {
    Router::new()
        .route("/unlock", post(unlock_handler).get(unlock_get))
        .route("/ws", get(ws_handler))
        .route("/file", get(file_handler))
        .route("/plugin-asset/{*asset_path}", get(plugin_asset_handler).options(plugin_asset_handler))
        .fallback(get(static_handler))
        .with_state(ctx)
}

/// `GET /unlock` is what a phone asks for when it reloads the page the POST
/// landed on, or opens it again from history. Send it to the root: the gate
/// then decides between the pairing form, the waiting page and the app.
async fn unlock_get() -> Response {
    (StatusCode::SEE_OTHER, [(header::LOCATION, "/")], "").into_response()
}

/// Pushes the sink event stream into the broadcast channel as WS frames.
struct WsEmit {
    tx: broadcast::Sender<String>,
}

impl Emit for WsEmit {
    fn emit_json(&self, name: &str, raw_json: &str) {
        let Ok(name) = serde_json::to_string(name) else {
            return;
        };
        let _ = self.tx.send(format!(
            "{{\"type\":\"event\",\"name\":{name},\"payload\":{raw_json}}}"
        ));
    }
}

#[derive(Deserialize)]
struct TokenQuery {
    /// Optional on purpose: through the relay the URL carries no token at all
    /// (an approved device is the credential), and a required field makes the
    /// extractor answer 400 before the handler gets to decide. That 400 was
    /// what killed every relayed socket — the phone's `/ws` never came up, so
    /// the web UI rendered with no data in it.
    #[serde(default)]
    token: Option<String>,
    protocol: Option<String>,
    encoding: Option<String>,
}

async fn ws_handler(
    AxumState(ctx): AxumState<WebCtx>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(q): Query<TokenQuery>,
    headers: axum::http::HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    match gate(&ctx, &headers, peer) {
        Gate::Waiting(page) => return page,
        Gate::Allowed(device) => {
            let supplied = q.token.as_deref().unwrap_or_default();
            if token_required(&headers, peer) && supplied != &*ctx.token {
                return StatusCode::FORBIDDEN.into_response();
            }
            let wire = wire::Encoding::negotiate(q.protocol.as_deref(), q.encoding.as_deref());
            ws.on_upgrade(move |socket| handle_socket(ctx, socket, device, relayed(&headers, peer), wire))
        }
    }
}

// Split a single serialized JSON snapshot on UTF-8 boundaries. Because valid
// JSON contains no raw control bytes, re-encoding a slice into `exportChunk`
// escapes only `"` and `\` (at most 2x, <= 512 KiB), staying under the 1 MiB
// Cloudflare Worker WebSocket frame cap even after the relay's base64 wrapper.
const EXPORT_CHUNK_BYTES: usize = 256 * 1024;
// Under gzip negotiation, a snapshot up to 7 MiB stays below the 16 MiB
// `MAX_GZIP_BYTES` / `MAX_DECODED_BYTES` limit even under worst-case 2x JSON
// escaping, and fits in a single compressed binary frame when <= 512 KiB.
const SINGLE_GZIP_EXPORT_MIN_BYTES: usize = 16 * 1024;
const SINGLE_GZIP_EXPORT_MAX_BYTES: usize = 7 * 1024 * 1024;
const MAX_RELAY_BINARY_EXPORT_BYTES: usize = 512 * 1024;

fn export_chunks(mut text: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if text.is_empty() { return None; }
        let mut end = text.len().min(EXPORT_CHUNK_BYTES);
        while !text.is_char_boundary(end) { end -= 1; }
        let (chunk, rest) = text.split_at(end);
        text = rest;
        Some(chunk)
    })
}

async fn send_export_chunks(
    out: &mpsc::Sender<Message>,
    wire: wire::Encoding,
    req_id: &Value,
    cmd: &str,
    snapshot: &str,
) -> Option<usize> {
    // Prefer a single compressed frame when it fits safely under the relay
    // frame cap. Avoid sending many binary export chunks back-to-back: binary
    // frames bypass the client's synchronous text fast-path and can trip its
    // 256-frame / 32 MiB async decode backlog limit.
    if matches!(wire, wire::Encoding::Gzip)
        && (SINGLE_GZIP_EXPORT_MIN_BYTES..=SINGLE_GZIP_EXPORT_MAX_BYTES).contains(&snapshot.len())
    {
        let single =
            json!({"type":"exportChunk","id":req_id,"index":0,"payload":snapshot}).to_string();
        if let Message::Binary(bytes) = wire.response(cmd, single).await {
            if bytes.len() <= MAX_RELAY_BINARY_EXPORT_BYTES {
                return out.send(Message::Binary(bytes)).await.ok().map(|()| 1);
            }
        }
    }
    let mut count = 0usize;
    for (index, part) in export_chunks(snapshot).enumerate() {
        let chunk =
            json!({"type":"exportChunk","id":req_id,"index":index,"payload":part}).to_string();
        if out.send(Message::Text(chunk.into())).await.is_err() {
            return None;
        }
        count += 1;
    }
    Some(count)
}

#[derive(Deserialize)]
struct InvokeReq {
    #[serde(rename = "type")]
    kind: String,
    id: Value,
    cmd: String,
    #[serde(default)]
    args: Value,
}

async fn handle_socket(ctx: WebCtx, socket: WebSocket, device: String, remote: bool, wire: wire::Encoding) {
    // Counted for as long as this socket lives, however it ends.
    let _remote_session = RemoteSession::enter(&ctx.app, remote);
    let (mut ws_tx, mut ws_rx) = socket.split();
    if ws_tx.send(wire.hello(env!("CARGO_PKG_VERSION"))).await.is_err() {
        return;
    }

    // Outbound: invoke responses (mpsc) + broadcast events, merged.
    let (out_tx, mut out_rx) = mpsc::channel::<Message>(256);
    let mut events_rx = ctx.events.subscribe();
    let mut stop_writer = ctx.stop.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                msg = out_rx.recv() => match msg {
                    Some(m) => if ws_tx.send(m).await.is_err() { break },
                    None => break,
                },
                ev = events_rx.recv() => match ev {
                    Ok(m) => if ws_tx.send(Message::Text(m.into())).await.is_err() { break },
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                _ = stop_writer.changed() => break,
            }
        }
    });

    // Inbound: each invoke runs in its own task — long-running commands
    // (send_message) must not stall the read loop or other requests.
    let mut stop_reader = ctx.stop.clone();
    // Re-checked slowly: revoking a device must drop the sockets it already
    // holds, not just its next request.
    let mut approval = tokio::time::interval(std::time::Duration::from_secs(5));
    loop {
        tokio::select! {
            msg = ws_rx.next() => {
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        let Ok(req) = serde_json::from_str::<InvokeReq>(&text) else { continue };
                        if req.kind != "invoke" { continue; }
                        let app = ctx.app.clone();
                        let out = out_tx.clone();
                        tokio::spawn(async move {
                            let chunked = req.cmd == "load_all_session_messages" && req.args["chunked"] == true;
                            let frame = if chunked {
                                match dispatch::dispatch_export_json(&app, req.args).await {
                                    Ok(snapshot) => {
                                        let Some(count) = send_export_chunks(
                                            &out,
                                            wire,
                                            &req.id,
                                            &req.cmd,
                                            &snapshot,
                                        )
                                        .await
                                        else {
                                            return;
                                        };
                                        Message::Text(
                                            json!({"type":"response","id":req.id,"ok":true,"chunked":true,"chunks":count})
                                                .to_string()
                                                .into(),
                                        )
                                    }
                                    Err(error) => Message::Text(
                                        json!({"type": "response", "id": req.id, "ok": false, "error": error})
                                            .to_string()
                                            .into(),
                                    ),
                                }
                            } else {
                                match dispatch(&app, &req.cmd, req.args).await {
                                    Ok(payload) => {
                                        let text = json!({"type": "response", "id": req.id, "ok": true, "payload": payload}).to_string();
                                        wire.response(&req.cmd, text).await
                                    }
                                    Err(error) => Message::Text(
                                        json!({"type": "response", "id": req.id, "ok": false, "error": error})
                                            .to_string()
                                            .into(),
                                    ),
                                }
                            };
                            let _ = out.send(frame).await;
                        });
                    }
                    // Ping/pong handled by tungstenite; ignore the rest.
                    Some(Ok(_)) => {}
                    Some(Err(_)) | None => break,
                }
            }
            _ = stop_reader.changed() => break,
            _ = approval.tick() => {
                // Approval outlives the switch — an approved device keeps its
                // socket with the switch off — so revocation is checked on the
                // same terms. An anonymous browser has no row to revoke.
                if device.is_empty() {
                    continue;
                }
                let approved = ctx
                    .app
                    .state::<crate::AppState>()
                    .db
                    .web_device_get(&device)
                    .ok()
                    .flatten()
                    .is_some_and(|d| d.approved_at.is_some());
                if !approved {
                    // Returning drops both halves: the writer task's channel
                    // closes with out_tx, so the socket goes with us.
                    break;
                }
            }
        }
    }
}

// ==================== Static frontend ====================

/// Static files resolve through Tauri's own embedded frontendDist (the same
/// bytes the webview loads), so dist/ is not duplicated in the binary by a
/// second embed. Dev builds fall back to reading dist/ from disk inside
/// Tauri, keeping the embedded copy from going stale across `pnpm build` runs.
fn load_static(app: &tauri::AppHandle, rel: &str) -> Option<(Vec<u8>, String)> {
    if rel.split('/').any(|seg| seg == "..") {
        return None;
    }
    let asset = app.asset_resolver().get(rel.to_string())?;
    Some((asset.bytes, asset.mime_type))
}

async fn static_handler(
    AxumState(ctx): AxumState<WebCtx>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    uri: Uri,
) -> Response {
    if let Gate::Waiting(page) = gate(&ctx, &headers, peer) {
        return page;
    }
    let rel = uri.path().trim_start_matches('/');
    let rel = if rel.is_empty() { "index.html" } else { rel };
    // SPA fallback: unknown paths still get the app shell.
    match load_static(&ctx.app, rel).or_else(|| load_static(&ctx.app, "index.html")) {
        Some((bytes, mime)) => ([(header::CONTENT_TYPE, mime)], bytes).into_response(),
        None => (
            StatusCode::SERVICE_UNAVAILABLE,
            "frontend not built — run `pnpm build` first",
        )
            .into_response(),
    }
}

pub(crate) fn content_type(path: &str) -> &'static str {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "pdf" => "application/pdf",
        "txt" | "md" => "text/plain; charset=utf-8",
        "wasm" => "application/wasm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "m4a" => "audio/mp4",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        _ => "application/octet-stream",
    }
}

// ==================== /file (authorized preview images) ====================

#[derive(Deserialize)]
struct FileQuery {
    path: String,
    /// Optional for the same reason as `TokenQuery`: relayed requests carry no
    /// token, and a missing field here would 400 an image the phone is loading
    /// before the gate below could allow it.
    #[serde(default)]
    token: Option<String>,
}

async fn file_handler(
    AxumState(ctx): AxumState<WebCtx>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Query(q): Query<FileQuery>,
) -> Response {
    if let Gate::Waiting(page) = gate(&ctx, &headers, peer) {
        return page;
    }
    let supplied = q.token.as_deref().unwrap_or_default();
    if token_required(&headers, peer) && supplied != &*ctx.token {
        return StatusCode::FORBIDDEN.into_response();
    }
    let db = ctx.app.state::<crate::AppState>().db.clone();
    // The read touches the database and the disk; keep it off the async workers.
    let read = tokio::task::spawn_blocking(move || {
        read_scoped_file(Path::new(&q.path), &db)
    })
    .await
    .ok()
    .flatten();
    let Some((bytes, mime)) = read else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut response = Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .body(axum::body::Body::from(bytes))
        .expect("image response");
    // Same headers as the desktop protocol: `nosniff`, `no-store` and, for
    // SVG, the CSP that blocks script when the URL is opened directly.
    for (name, value) in crate::files::image_response_headers(mime) {
        response.headers_mut().insert(
            axum::http::HeaderName::from_static(name),
            axum::http::HeaderValue::from_static(value),
        );
    }
    response
}

async fn plugin_asset_handler(
    AxumState(ctx): AxumState<WebCtx>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    method: axum::http::Method,
    uri: Uri,
) -> Response {
    if let Gate::Waiting(page) = gate(&ctx, &headers, peer) {
        return page;
    }
    // Do not use Path: axum decodes that extractor, and a second decode in
    // the shared protocol would turn literal percent sequences into traversal.
    let Some((credential, asset_path)) = uri.path().strip_prefix("/plugin-asset/").and_then(|path| path.split_once('/')) else {
        return crate::plugins::asset_protocol::rejection(StatusCode::BAD_REQUEST).map(axum::body::Body::from);
    };
    if token_required(&headers, peer) && credential != &*ctx.token {
        return crate::plugins::asset_protocol::rejection(StatusCode::FORBIDDEN).map(axum::body::Body::from);
    }
    let prefix = format!("/plugin-asset/{credential}");
    let path = format!("/{asset_path}");
    crate::plugins::asset_protocol::handle(&method, &path, uri.query(), &prefix).await.map(axum::body::Body::from)
}

/// Preview images for the Markdown surface — the same reader the desktop
/// `ccgui-asset` protocol uses, so a file is served or refused identically in
/// both modes. `files::read_scoped_image` canonicalizes the request and the
/// boundary roots, denies first, re-reads the grants on every call, and answers
/// only for image types: nothing here can hand a page (or any other document)
/// to a browser sitting on the web app's own origin.
fn read_scoped_file(path: &Path, db: &crate::db::Db) -> Option<(Vec<u8>, &'static str)> {
    crate::files::read_scoped_image(path, db)
}

// ==================== Misc ====================

/// Best-effort LAN address for the QR/URL. Interface enumeration prefers
/// RFC1918 addresses: a phone on the same Wi-Fi can always reach those, while
/// full-tunnel VPNs (ClashX enhanced mode's 198.18.0.0/15, utun CGNAT) would
/// otherwise win the default-route heuristic below.
fn lan_ip() -> Option<String> {
    let ips = interface_ips();
    let pick = ips
        .iter()
        .find(|ip| ip.is_private())
        .or_else(|| {
            ips.iter()
                .find(|ip| !ip.is_loopback() && !ip.is_link_local() && !is_benchmark_range(ip))
        })
        .copied();
    if let Some(ip) = pick {
        return Some(ip.to_string());
    }
    // Fallback: a UDP "connect" picks the outbound interface without sending
    // a single packet.
    let socket = std::net::UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket
        .connect((std::net::Ipv4Addr::new(192, 0, 2, 1), 80))
        .ok()?;
    let ip = socket.local_addr().ok()?.ip();
    if ip.is_loopback() {
        None
    } else {
        Some(ip.to_string())
    }
}

/// 198.18.0.0/15 — reserved for benchmarks, hijacked by VPN fake interfaces.
fn is_benchmark_range(ip: &std::net::Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 198 && (o[1] & 0xFE) == 18
}

#[cfg(unix)]
fn native_interface_ips() -> Vec<(std::net::Ipv4Addr, String)> {
    use std::net::Ipv4Addr;
    let mut out = Vec::new();
    let mut addrs: *mut libc::ifaddrs = std::ptr::null_mut();
    unsafe {
        if libc::getifaddrs(&mut addrs) != 0 || addrs.is_null() {
            return out;
        }
        let mut cur = addrs;
        while !cur.is_null() {
            let ifa = &*cur;
            let sa = ifa.ifa_addr;
            if !sa.is_null() && (*sa).sa_family == libc::AF_INET as libc::sa_family_t {
                let sin = sa as *const libc::sockaddr_in;
                let ip = Ipv4Addr::from(u32::from_be((*sin).sin_addr.s_addr));
                let name = if !ifa.ifa_name.is_null() {
                    std::ffi::CStr::from_ptr(ifa.ifa_name)
                        .to_string_lossy()
                        .to_string()
                } else {
                    String::new()
                };
                out.push((ip, name));
            }
            cur = ifa.ifa_next;
        }
        libc::freeifaddrs(addrs);
    }
    out
}

#[cfg(windows)]
fn native_interface_ips() -> Vec<(std::net::Ipv4Addr, String)> {
    use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS};
    use windows::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
        GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows::Win32::Networking::WinSock::{AF_INET, AF_UNSPEC, SOCKADDR_IN};

    let mut out = Vec::new();
    let mut size: u32 = 16384;
    let mut buf: Vec<u8> = vec![0u8; size as usize];

    // The buffer can grow between calls; retry with the reported size, and
    // only parse the buffer once a call actually succeeded — otherwise the
    // tail of a stale buffer would surface as phantom adapters.
    let mut succeeded = false;
    for _ in 0..3 {
        let ret = unsafe {
            GetAdaptersAddresses(
                AF_UNSPEC.0 as u32,
                GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER,
                None,
                Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
                &mut size,
            )
        };
        if ret == ERROR_SUCCESS.0 {
            succeeded = true;
            break;
        } else if ret == ERROR_BUFFER_OVERFLOW.0 {
            buf.resize(size as usize, 0);
        } else {
            return out;
        }
    }
    if !succeeded {
        return out;
    }

    let mut cur = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
    while !cur.is_null() {
        let adapter = unsafe { &*cur };
        let name = unsafe { adapter.FriendlyName.to_string().unwrap_or_default() };
        let mut unicast = adapter.FirstUnicastAddress;
        while !unicast.is_null() {
            let u = unsafe { &*unicast };
            if let Some(sockaddr_ptr) = std::ptr::NonNull::new(u.Address.lpSockaddr) {
                let family = unsafe { sockaddr_ptr.as_ref().sa_family };
                if family == AF_INET {
                    let sin = unsafe { sockaddr_ptr.cast::<SOCKADDR_IN>().as_ref() };
                    let addr_u32 = unsafe { sin.sin_addr.S_un.S_addr };
                    let ip = std::net::Ipv4Addr::from(addr_u32.to_ne_bytes());
                    out.push((ip, name.clone()));
                }
            }
            unicast = u.Next;
        }
        cur = adapter.Next;
    }
    out
}

#[cfg(not(any(unix, windows)))]
fn native_interface_ips() -> Vec<(std::net::Ipv4Addr, String)> {
    Vec::new()
}

fn interface_ips() -> Vec<std::net::Ipv4Addr> {
    let mut out: Vec<std::net::Ipv4Addr> = native_interface_ips().into_iter().map(|(ip, _)| ip).collect();
    if out.is_empty() {
        let networks = sysinfo::Networks::new_with_refreshed_list();
        for (_name, data) in &networks {
            for ip_net in data.ip_networks() {
                if let std::net::IpAddr::V4(ipv4) = ip_net.addr {
                    out.push(ipv4);
                }
            }
        }
    }
    out
}

fn is_tailscale(ip: &std::net::Ipv4Addr, iface: Option<&str>) -> bool {
    let o = ip.octets();
    let is_cgnat = o[0] == 100 && (o[1] & 0xC0) == 64; // 100.64.0.0/10
    let is_named = iface.is_some_and(|name| name.to_lowercase().contains("tailscale"));
    is_cgnat || is_named
}

fn format_ip_label(ip: &std::net::Ipv4Addr, iface: Option<&str>) -> String {
    let ip_str = ip.to_string();
    if ip.is_loopback() {
        return format!("{ip_str} (Localhost)");
    }
    if is_tailscale(ip, iface) {
        if let Some(name) = iface {
            if name.to_lowercase().contains("tailscale") {
                return format!("{ip_str} ({name})");
            }
        }
        // Matched on the 100.64.0.0/10 CGNAT range alone: ISPs also use it
        // for carrier-grade NAT, so don't claim the adapter is Tailscale.
        return format!("{ip_str} (CGNAT)");
    }
    if let Some(name) = iface {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            return format!("{ip_str} ({trimmed})");
        }
    }
    ip_str
}

pub fn available_lan_ips() -> Vec<LanIpEntry> {
    let mut entries = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for (ipv4, interface_name) in native_interface_ips() {
        if ipv4.is_unspecified() || ipv4.is_link_local() || is_benchmark_range(&ipv4) {
            continue;
        }
        let ip_str = ipv4.to_string();
        if seen.insert(ip_str.clone()) {
            let label = format_ip_label(&ipv4, Some(&interface_name));
            entries.push(LanIpEntry {
                ip: ip_str,
                label,
                interface_name: if interface_name.is_empty() {
                    None
                } else {
                    Some(interface_name)
                },
            });
        }
    }

    let networks = sysinfo::Networks::new_with_refreshed_list();
    for (interface_name, data) in &networks {
        for ip_net in data.ip_networks() {
            if let std::net::IpAddr::V4(ipv4) = ip_net.addr {
                if ipv4.is_unspecified() || ipv4.is_link_local() || is_benchmark_range(&ipv4) {
                    continue;
                }
                let ip_str = ipv4.to_string();
                if seen.insert(ip_str.clone()) {
                    let label = format_ip_label(&ipv4, Some(interface_name));
                    entries.push(LanIpEntry {
                        ip: ip_str,
                        label,
                        interface_name: Some(interface_name.clone()),
                    });
                }
            }
        }
    }

    if let Some(primary) = lan_ip() {
        if seen.insert(primary.clone()) {
            let label = if let Ok(parsed) = primary.parse::<std::net::Ipv4Addr>() {
                format_ip_label(&parsed, None)
            } else {
                primary.clone()
            };
            entries.push(LanIpEntry {
                ip: primary,
                label,
                interface_name: None,
            });
        }
    }

    let loopback = "127.0.0.1".to_string();
    if seen.insert(loopback.clone()) {
        entries.push(LanIpEntry {
            ip: loopback,
            label: "127.0.0.1 (Localhost)".to_string(),
            interface_name: Some("Loopback".to_string()),
        });
    }

    entries.sort_by(|a, b| {
        let score = |e: &LanIpEntry| -> i32 {
            if let Ok(ip) = e.ip.parse::<std::net::Ipv4Addr>() {
                if is_tailscale(&ip, e.interface_name.as_deref()) {
                    return 0;
                }
                if ip.is_private() {
                    return 1;
                }
                if ip.is_loopback() {
                    return 3;
                }
                2
            } else {
                2
            }
        };
        score(a).cmp(&score(b)).then_with(|| a.ip.cmp(&b.ip))
    });

    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_chunks_preserve_unicode_and_bound_large_frames() {
        let snapshot = format!("{}{}", "x".repeat(262143), "中文🙂\"".repeat(1_800_000));
        let parts: Vec<_> = export_chunks(&snapshot).collect();
        assert!(snapshot.len() > 16 << 20);
        assert!(parts.iter().all(|part| json!({"payload":part}).to_string().len() < 16 << 20));
        assert_eq!(parts.concat(), snapshot);
    }

    #[test]
    fn chunked_export_frames_roundtrip_filtered_messages_end_to_end() {
        let messages = vec![
            crate::history::Message {
                seq: 1,
                compact_command_seq: None,
                role: "user".into(),
                text: "请分析以下日志 中文🙂".into(),
                ts: Some("1700000000000".into()),
                path: None,
                tool_call_id: None,
                args: None,
                result: None,
                todos: None,
                usage: None,
                model: None,
                effort: None,
                duration_ms: None,
                images: vec!["ccgui-image:abc.png".into(), "ccgui-image:def.png".into()],
            },
            crate::history::Message {
                seq: 2,
                compact_command_seq: None,
                role: "thinking".into(),
                text: "secret reasoning".into(),
                ts: None,
                path: None,
                tool_call_id: None,
                args: None,
                result: None,
                todos: None,
                usage: None,
                model: None,
                effort: None,
                duration_ms: None,
                images: vec![],
            },
            crate::history::Message {
                seq: 3,
                compact_command_seq: None,
                role: "tool".into(),
                text: "read".into(),
                ts: None,
                path: Some("src/main.rs".into()),
                tool_call_id: Some("call-1".into()),
                args: Some(json!({"path": "src/main.rs"})),
                result: Some(Value::String("测".repeat(10_010))),
                todos: None,
                usage: Some(json!({"input_tokens": 100})),
                model: None,
                effort: None,
                duration_ms: None,
                images: vec![],
            },
            crate::history::Message {
                seq: 4,
                compact_command_seq: None,
                role: "assistant".into(),
                text: "最终结论：".to_string() + &"数据块".repeat(95_000),
                ts: None,
                path: None,
                tool_call_id: None,
                args: None,
                result: None,
                todos: None,
                usage: None,
                model: Some("gpt-5".into()),
                effort: None,
                duration_ms: None,
                images: vec![],
            },
        ];
        let args = json!({"includeTools": true, "includeThinking": false, "chunked": true});
        let snapshot = dispatch::export_payload_json(messages, &args).unwrap();
        let req_id = json!(42);
        let mut wire_frames = Vec::new();
        let mut count = 0usize;
        for (index, part) in export_chunks(&snapshot).enumerate() {
            wire_frames.push(
                json!({"type":"exportChunk","id":req_id,"index":index,"payload":part}).to_string(),
            );
            count += 1;
        }
        assert!(count > 1, "snapshot should span multiple chunks");
        wire_frames.push(
            json!({"type":"response","id":req_id,"ok":true,"chunked":true,"chunks":count}).to_string(),
        );

        // Reassemble using the exact transport protocol expectations.
        let mut chunks = Vec::new();
        let mut completed: Option<usize> = None;
        for raw in &wire_frames {
            assert!(raw.len() < 16 << 20);
            let frame: Value = serde_json::from_str(raw).unwrap();
            match frame["type"].as_str() {
                Some("exportChunk") => {
                    assert_eq!(frame["id"], req_id);
                    assert_eq!(frame["index"].as_u64().unwrap() as usize, chunks.len());
                    chunks.push(frame["payload"].as_str().unwrap().to_owned());
                }
                Some("response") => {
                    assert_eq!(frame["ok"], true);
                    assert_eq!(frame["chunked"], true);
                    completed = Some(frame["chunks"].as_u64().unwrap() as usize);
                }
                other => panic!("unexpected frame {other:?}"),
            }
        }
        assert_eq!(completed, Some(chunks.len()));
        let reassembled: Vec<Value> = serde_json::from_str(&chunks.concat()).unwrap();
        assert_eq!(reassembled.len(), 3, "thinking row must be filtered before transport");
        assert_eq!(reassembled[0]["images"], json!(["", ""]));
        assert_eq!(reassembled[1]["result"].as_str().unwrap().chars().count(), 10_000);
        assert_eq!(reassembled[1]["resultOmitted"], 10);
        assert!(reassembled[1].get("usage").is_none());
        assert!(reassembled[2]["text"].as_str().unwrap().starts_with("最终结论："));
    }

    #[tokio::test]
    async fn send_export_chunks_uses_single_gzip_frame_or_relay_safe_text_chunks() {
        use std::io::Read;

        // 1. Compressible snapshot under 7 MiB sends a single gzip binary frame <= 512 KiB.
        let compressible = json!([{"seq": 1, "role": "assistant", "text": "hello world ".repeat(40_000)}]).to_string();
        let (tx, mut rx) = mpsc::channel(16);
        let count = send_export_chunks(
            &tx,
            wire::Encoding::Gzip,
            &json!(7),
            "load_all_session_messages",
            &compressible,
        )
        .await
        .unwrap();
        assert_eq!(count, 1);
        let Message::Binary(bytes) = rx.recv().await.unwrap() else {
            panic!("expected single compressed binary exportChunk");
        };
        assert!(bytes.len() <= MAX_RELAY_BINARY_EXPORT_BYTES);
        let mut decoded = String::new();
        flate2::read::GzDecoder::new(bytes.as_ref())
            .read_to_string(&mut decoded)
            .unwrap();
        let frame: Value = serde_json::from_str(&decoded).unwrap();
        assert_eq!(frame["type"], "exportChunk");
        assert_eq!(frame["id"], 7);
        assert_eq!(frame["index"], 0);
        assert_eq!(frame["payload"].as_str().unwrap(), compressible);

        // 2. Oversized snapshot (>7 MiB) uses pure text 256 KiB chunks (no binary frames)
        // so clients stay on the synchronous text fast-path and every chunk stays under 1 MiB
        // even after relay base64 expansion.
        let quote_heavy = format!("[{}]", "\"\\\"x\\\"\"".repeat(1_200_000));
        assert!(quote_heavy.len() > SINGLE_GZIP_EXPORT_MAX_BYTES);
        let (tx2, mut rx2) = mpsc::channel(128);
        let count2 = send_export_chunks(
            &tx2,
            wire::Encoding::Gzip,
            &json!(8),
            "load_all_session_messages",
            &quote_heavy,
        )
        .await
        .unwrap();
        assert!(count2 > 20);
        let mut rebuilt = String::with_capacity(quote_heavy.len());
        for expected_index in 0..count2 {
            let Message::Text(raw) = rx2.recv().await.unwrap() else {
                panic!("large snapshot must fall back to pure text chunks");
            };
            // Base64 expands by 4/3; keep every relayed frame safely below Cloudflare Worker's 1 MiB cap.
            let relayed_estimate = raw.len().div_ceil(3) * 4 + 64;
            assert!(
                relayed_estimate < 1024 * 1024,
                "relayed chunk {} bytes reached 1 MiB limit",
                relayed_estimate
            );
            let parsed: Value = serde_json::from_str(raw.as_str()).unwrap();
            assert_eq!(parsed["index"].as_u64().unwrap() as usize, expected_index);
            rebuilt.push_str(parsed["payload"].as_str().unwrap());
        }
        assert_eq!(rebuilt, quote_heavy);
    }

    struct SettingsHome {
        dir: std::path::PathBuf,
        previous: Option<std::ffi::OsString>,
        _guard: parking_lot::MutexGuard<'static, ()>,
    }

    impl SettingsHome {
        fn new() -> Self {
            let guard = crate::paths::HOME_ENV_LOCK.lock();
            let dir = std::env::temp_dir().join(format!("ccgui-web-token-{}", Uuid::new_v4()));
            std::fs::create_dir_all(dir.join(".ccgui-next")).unwrap();
            let previous = std::env::var_os("HOME");
            std::env::set_var("HOME", &dir);
            Self { dir, previous, _guard: guard }
        }

        fn settings_path(&self) -> std::path::PathBuf {
            self.dir.join(".ccgui-next/settings.json")
        }
    }

    impl Drop for SettingsHome {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var("HOME", value),
                None => std::env::remove_var("HOME"),
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn token_initialization_leaves_unreadable_settings_untouched() {
        let home = SettingsHome::new();
        let damaged = r#"{"theme":"dark","webAccessToken":"#;
        std::fs::write(home.settings_path(), damaged).unwrap();

        assert!(web_access_settings(false).is_err());
        assert_eq!(std::fs::read_to_string(home.settings_path()).unwrap(), damaged);
    }

    #[test]
    fn token_initialization_and_rotation_preserve_other_settings() {
        let home = SettingsHome::new();
        std::fs::write(home.settings_path(), r#"{"theme":"dark","customExtra":{"keep":true}}"#).unwrap();

        let (first, changed) = web_access_settings(false).unwrap();
        assert!(changed);
        let first_token = first.web_access_token.unwrap();
        let persisted = std::fs::read_to_string(home.settings_path()).unwrap();
        let (reused, changed) = web_access_settings(false).unwrap();
        assert!(!changed);
        assert_eq!(reused.web_access_token.as_ref(), Some(&first_token));
        assert_eq!(std::fs::read_to_string(home.settings_path()).unwrap(), persisted);

        let (rotated, changed) = web_access_settings(true).unwrap();
        assert!(changed);
        assert_ne!(rotated.web_access_token.as_ref(), Some(&first_token));
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(home.settings_path()).unwrap()).unwrap();
        assert_eq!(saved["webAccessToken"].as_str(), rotated.web_access_token.as_deref());
        assert_eq!(saved["theme"], "dark");
        assert_eq!(saved["customExtra"]["keep"], true);
    }

    #[test]
    fn token_initialization_propagates_precommit_failure() {
        let home = SettingsHome::new();
        let invalid = r#"{"theme":"dark","ompOpenaiServiceTier":"invalid"}"#;
        std::fs::write(home.settings_path(), invalid).unwrap();

        assert!(web_access_settings(false).is_err());
        assert_eq!(std::fs::read_to_string(home.settings_path()).unwrap(), invalid);
    }

    #[cfg(windows)]
    #[test]
    fn token_initialization_propagates_file_write_failure() {
        use std::os::windows::fs::OpenOptionsExt;
        let home = SettingsHome::new();
        let original = r#"{"theme":"dark"}"#;
        std::fs::write(home.settings_path(), original).unwrap();
        // Permit reads but deny replacement of the destination file.
        let _file = std::fs::OpenOptions::new().read(true).share_mode(1)
            .open(home.settings_path()).unwrap();

        assert!(web_access_settings(false).is_err());
        assert_eq!(std::fs::read_to_string(home.settings_path()).unwrap(), original);
    }

    #[test]
    fn token_initialization_keeps_a_committed_token_despite_apply_warnings() {
        let home = SettingsHome::new();
        std::fs::write(home.settings_path(), r#"{"claudeBin":"/missing/ccgui-test-binary"}"#).unwrap();

        let (settings, changed) = web_access_settings(false).unwrap();
        assert!(changed);
        assert_eq!(crate::settings::read_settings().unwrap().web_access_token, settings.web_access_token);
    }

    fn device(approved_at: Option<i64>) -> WebDevice {
        WebDevice {
            id: "d".into(),
            user_agent: String::new(),
            created_at: 0,
            last_seen_at: 0,
            approved_at,
            name: None,
        }
    }

    #[test]
    fn conditional_bridge_take_never_removes_a_replacement() {
        let state = WebAccessState::default();
        let running = |token: &str| Running {
            info: WebAccessInfo {
                url: format!("http://127.0.0.1/?token={token}"),
                port: 1420,
                token: token.to_string(),
                lan_ip: "127.0.0.1".to_string(),
                available_ips: Vec::new(),
            },
            emit_id: 1,
            shutdown: None,
            stop_watch: watch::channel(false).0,
        };

        *state.inner.lock() = Some(running("new-owner"));
        assert!(state.take_if_token("old-owner").is_none());
        assert_eq!(state.bridge_port(), Some(1420));
        assert!(state.take_if_token("new-owner").is_some());
        assert!(state.bridge_port().is_none());
    }

    #[tokio::test]
    async fn bridge_candidate_cannot_be_adopted_before_its_owner_rolls_back() {
        let state = Arc::new(WebAccessState::default());
        *state.inner.lock() = Some(Running {
            info: WebAccessInfo {
                url: "http://127.0.0.1/?token=candidate".into(),
                port: 1420,
                token: "candidate".into(),
                lan_ip: "127.0.0.1".into(),
                available_ips: Vec::new(),
            },
            emit_id: 1,
            shutdown: None,
            stop_watch: watch::channel(false).0,
        });
        let owner = state.lock_transition().await;
        let contender_state = Arc::clone(&state);
        let contender = tokio::spawn(async move {
            let _transition = contender_state.lock_transition().await;
            contender_state.bridge_port()
        });

        tokio::task::yield_now().await;
        assert!(
            !contender.is_finished(),
            "the candidate is not adoptable yet"
        );
        assert!(state.take_if_token("candidate").is_some());
        drop(owner);

        assert_eq!(
            contender.await.unwrap(),
            None,
            "the later adopter sees the rolled-back state"
        );
    }

    /// The relay path answers to the device list, never to the switch: an
    /// approved device walks in with the switch off, and an unapproved one is
    /// asked to pair. The LAN keeps upstream's model (the token is the gate,
    /// so there is nothing to unlock there).
    #[test]
    fn gate_locks_the_relay_path_by_approval_not_by_the_switch() {
        assert!(
            !needs_unlock(false, None),
            "LAN keeps upstream's model: the token URL is enough"
        );
        assert!(
            !needs_unlock(false, Some(&device(None))),
            "a LAN browser is never asked to pair"
        );
        assert!(needs_unlock(true, None), "a relay device must pair first");
        assert!(
            needs_unlock(true, Some(&device(None))),
            "a relay device that never unlocked is still asked"
        );
        assert!(
            !needs_unlock(true, Some(&device(Some(42)))),
            "an approved device connects with the switch off as well"
        );
    }

    /// Through the relay the device approval is the credential and the phone
    /// URL carries no token, so the token is never asked for there — while a
    /// shipped URL must keep working on the LAN, switch or no switch.
    ///
    /// The peer address is half the test: only the desktop's own relay client
    /// dials the bridge on loopback, so a LAN browser writing the header
    /// itself must not be able to opt out of the token.
    #[test]
    fn token_is_waived_only_for_relayed_traffic() {
        let check = |headers: &axum::http::HeaderMap, peer: &str| {
            token_required(headers, format!("{peer}:1234").parse().unwrap())
        };
        // Relayed: no token, from the loopback peer the relay client dials from.
        assert!(!check(&relay_headers(), "127.0.0.1"));
        // Everything else still carries it — a LAN browser writing our own
        // header from a LAN address included.
        assert!(check(&axum::http::HeaderMap::new(), "127.0.0.1"));
        assert!(check(&axum::http::HeaderMap::new(), "192.168.1.6"));
        assert!(check(&relay_headers(), "192.168.1.6"));
    }

    fn relay_headers() -> axum::http::HeaderMap {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            crate::relay::VIA_HEADER,
            axum::http::HeaderValue::from_static("relay"),
        );
        headers
    }

    #[test]
    fn form_field_reads_the_posted_key() {
        assert_eq!(
            form_field("key=ABCD2345&other=1", "key").as_deref(),
            Some("ABCD2345")
        );
        assert_eq!(form_field("key=a+b%2C", "key").as_deref(), Some("a b,"));
        assert_eq!(form_field("other=1", "key"), None);
    }

    #[test]
    fn tailscale_detection_identifies_cgnat_and_named_interfaces() {
        let ts_ip: std::net::Ipv4Addr = "100.101.102.103".parse().unwrap();
        let normal_ip: std::net::Ipv4Addr = "192.168.1.10".parse().unwrap();
        let loopback_ip: std::net::Ipv4Addr = "127.0.0.1".parse().unwrap();

        assert!(is_tailscale(&ts_ip, None));
        assert!(is_tailscale(&normal_ip, Some("Tailscale")));
        assert!(is_tailscale(&normal_ip, Some("tailscale0")));
        assert!(!is_tailscale(&normal_ip, Some("Ethernet")));
        assert!(!is_tailscale(&normal_ip, None));

        assert_eq!(format_ip_label(&loopback_ip, None), "127.0.0.1 (Localhost)");
        // CGNAT-only match is labeled CGNAT (could be an ISP range); a
        // Tailscale-named adapter keeps its real name in the label.
        assert_eq!(format_ip_label(&ts_ip, None), "100.101.102.103 (CGNAT)");
        assert_eq!(format_ip_label(&ts_ip, Some("Tailscale")), "100.101.102.103 (Tailscale)");
        assert_eq!(format_ip_label(&normal_ip, Some("Wi-Fi")), "192.168.1.10 (Wi-Fi)");
    }

    #[test]
    fn available_lan_ips_always_includes_loopback() {
        let ips = available_lan_ips();
        assert!(!ips.is_empty());
        assert!(ips.iter().any(|entry| entry.ip == "127.0.0.1"));
    }

    #[test]
    fn token_format_is_valid() {
        let token = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
        assert_eq!(token.len(), 64);
        assert!(token.chars().all(|c| c.is_ascii_hexdigit()));
    }

    /// The maintainer's example: `$HOME` on C:, `D:\proj` added as a
    /// workspace, its README references `./pic.png`. The web `/file` route is
    /// the actual reader in web-access mode, so the test asserts the bytes and
    /// MIME it returns — a URL can be right while the request is refused, which
    /// is exactly how the earlier URL-only tests stayed green (#1502 review).
    #[test]
    fn file_route_serves_images_from_workspaces_outside_home() {
        let png = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        let home = SettingsHome::new();
        let scratch = std::env::temp_dir().join(format!("ccgui-scope-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&scratch).unwrap();
        let workspace = scratch.join("proj");
        let outsider = scratch.join("other");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&outsider).unwrap();
        std::fs::write(workspace.join("README.md"), "![示意图](./pic.png)\n").unwrap();
        std::fs::write(workspace.join("pic.png"), png).unwrap();
        std::fs::write(outsider.join("pic.png"), png).unwrap();

        let db = crate::db::Db::open_at(&scratch.join("app.db")).unwrap();
        db.0.lock()
            .execute(
                "INSERT INTO workspaces(id, path, name) VALUES('w1', ?1, 'proj')",
                rusqlite::params![workspace.to_string_lossy().to_string()],
            )
            .unwrap();

        let served = read_scoped_file(&workspace.join("pic.png"), &db)
            .expect("a registered workspace image outside $HOME must be served");
        assert_eq!(served.0, png);
        assert_eq!(served.1, "image/png");

        // The old boundary still holds: $HOME serves, credential dirs and
        // the app home never do, and an unauthorized sibling tree stays out.
        let home_png = home.dir.join("home-pic.png");
        std::fs::write(&home_png, png).unwrap();
        assert!(read_scoped_file(&home_png, &db).is_some());
        std::fs::create_dir_all(home.dir.join(".ssh")).unwrap();
        std::fs::write(home.dir.join(".ssh").join("key.png"), png).unwrap();
        assert!(read_scoped_file(&home.dir.join(".ssh").join("key.png"), &db).is_none());
        std::fs::create_dir_all(home.dir.join(".ccgui-next").join("attachments")).unwrap();
        let secret = home.dir.join(".ccgui-next").join("attachments").join("shot.png");
        std::fs::write(&secret, png).unwrap();
        assert!(read_scoped_file(&secret, &db).is_none());
        assert!(read_scoped_file(&outsider.join("pic.png"), &db).is_none());

        let _ = std::fs::remove_dir_all(&scratch);
    }

    const PNG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

    fn scratch_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("{tag}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Directory link for the alias cases (`$HOME` spelled one way, canonically
    /// another) and for the app-home-inside-a-grant case. Windows needs either
    /// Developer Mode or the symlink privilege; a host that refuses is reported
    /// instead of leaving a case that silently proves nothing.
    fn directory_link(target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_dir(target, link).is_ok()
        }
    }

    /// The `/file` route used to return whatever sat in an authorized tree, so a
    /// script-free `sample.html` next to a granted image came back as
    /// `text/html` on the web app's *own* origin: no script in the file needed
    /// to matter, the page was simply same-origin with CC GUI. The preview
    /// surface only ever asks for images, so everything else is refused.
    #[test]
    fn file_route_refuses_pages_from_granted_roots() {
        let _home = SettingsHome::new();
        let scratch = scratch_dir("ccgui-scope-pages");
        let grant = scratch.join("grant");
        std::fs::create_dir_all(&grant).unwrap();
        std::fs::write(grant.join("sample.html"), "<h1>no script here</h1>\n").unwrap();
        std::fs::write(grant.join("pic.png"), PNG).unwrap();
        let db = crate::db::Db::open_at(&scratch.join("app.db")).unwrap();
        db.add_granted_root(&grant.to_string_lossy()).unwrap();

        assert!(
            read_scoped_file(&grant.join("sample.html"), &db).is_none(),
            "a granted page must not be served from the web app's origin"
        );
        assert!(read_scoped_file(&grant.join("pic.png"), &db).is_some());

        let _ = std::fs::remove_dir_all(&scratch);
    }

    /// The web reader shares `files::read_scoped_image`, so the same hole the
    /// desktop protocol had shows up here: a `pic.png` symlink to a text file
    /// used to come back as 200 `image/png` with the text bytes. The target's
    /// own type decides now, and a link out of the granted tree stays out.
    #[test]
    fn file_route_judges_a_link_by_its_target() {
        let _home = SettingsHome::new();
        let scratch = scratch_dir("ccgui-scope-link");
        let grant = scratch.join("grant");
        let outsider = scratch.join("other");
        std::fs::create_dir_all(&grant).unwrap();
        std::fs::create_dir_all(&outsider).unwrap();
        std::fs::write(grant.join("pic.png"), PNG).unwrap();
        std::fs::write(grant.join("note.txt"), "plain text, not an image").unwrap();
        std::fs::write(outsider.join("secret.png"), PNG).unwrap();
        let db = crate::db::Db::open_at(&scratch.join("app.db")).unwrap();
        db.add_granted_root(&grant.to_string_lossy()).unwrap();

        if !file_link(&grant.join("pic.png"), &grant.join("alias.png"))
            || !file_link(&grant.join("note.txt"), &grant.join("text.png"))
            || !file_link(&outsider.join("secret.png"), &grant.join("away.png"))
        {
            eprintln!("skipped: this host does not allow file symlinks");
            let _ = std::fs::remove_dir_all(&scratch);
            return;
        }

        let alias = read_scoped_file(&grant.join("alias.png"), &db).expect("a linked image still serves");
        assert_eq!(alias.0, PNG);
        assert_eq!(alias.1, "image/png");
        assert!(
            read_scoped_file(&grant.join("text.png"), &db).is_none(),
            "a link to text must not be served as an image"
        );
        assert!(
            read_scoped_file(&grant.join("away.png"), &db).is_none(),
            "a link out of the granted tree must stay out"
        );

        let _ = std::fs::remove_dir_all(&scratch);
    }

    /// Windows needs Developer Mode or the symlink privilege; a host that
    /// refuses is reported by the caller instead of proving nothing.
    fn file_link(target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_file(target, link).is_ok()
        }
    }

    /// macOS hands out `/var/...` for `$HOME` while the canonical path is
    /// `/private/var/...`. The request path was canonicalized but `$HOME` was
    /// not, so an ordinary home image was refused — the failure the reviewer
    /// saw when `web.rs:1606` ran on its own. Both sides are canonical now.
    #[test]
    fn file_route_compares_the_canonical_home_not_its_configured_spelling() {
        let _home = SettingsHome::new();
        let scratch = scratch_dir("ccgui-scope-alias");
        let real_home = scratch.join("real-home");
        std::fs::create_dir_all(&real_home).unwrap();
        std::fs::write(real_home.join("pic.png"), PNG).unwrap();
        let link_home = scratch.join("home-link");
        assert!(
            directory_link(&real_home, &link_home),
            "this host cannot create a directory link, so the alias case cannot run"
        );
        // HOME still points at the link (the guard in `_home` is what restores it).
        std::env::set_var("HOME", &link_home);
        let db = crate::db::Db::open_at(&scratch.join("app.db")).unwrap();

        // The file commands canonicalize what the webview asks for, so the
        // request names the real directory while `$HOME` names the link.
        assert!(
            read_scoped_file(&real_home.join("pic.png"), &db).is_some(),
            "a home image reached through the canonical path must still be served"
        );

        let _ = std::fs::remove_dir_all(&scratch);
    }

    /// A workspace registered from another host (`meta.wsl`) names a directory
    /// on *that* host. The same spelling exists here, and the record used to
    /// authorize it, so `/file` served local images out of a folder the user
    /// never granted. Granting the local directory explicitly still works, and
    /// revoking it takes the access away again.
    #[test]
    fn file_route_ignores_remote_workspace_records() {
        let _home = SettingsHome::new();
        let scratch = scratch_dir("ccgui-scope-remote");
        let local = scratch.join("proj");
        std::fs::create_dir_all(&local).unwrap();
        std::fs::write(local.join("pic.png"), PNG).unwrap();
        let pic = local.join("pic.png");

        let db = crate::db::Db::open_at(&scratch.join("app.db")).unwrap();
        db.0.lock()
            .execute(
                "INSERT INTO workspaces(id, path, name, meta) VALUES('w1', ?1, 'proj', ?2)",
                rusqlite::params![
                    local.to_string_lossy().to_string(),
                    r#"{"wsl":{"hostId":"h1","distro":"Ubuntu"}}"#
                ],
            )
            .unwrap();

        assert!(
            read_scoped_file(&pic, &db).is_none(),
            "远程工作区记录不能授权本机同名目录"
        );
        db.add_granted_root(&local.to_string_lossy()).unwrap();
        assert!(
            read_scoped_file(&pic, &db).is_some(),
            "另行授予本地目录权限后应可读"
        );
        db.remove_granted_root(&local.to_string_lossy()).unwrap();
        assert!(
            read_scoped_file(&pic, &db).is_none(),
            "撤销本地权限后应再次拒绝"
        );

        let _ = std::fs::remove_dir_all(&scratch);
    }

    /// The app data dir can be a directory link into a granted tree (or a
    /// portable `appHome` can live under one). Comparing the configured
    /// spelling of the app home missed it entirely; deny roots are canonical and
    /// checked before any allow root, so the real directory stays refused.
    #[test]
    fn file_route_refuses_the_app_home_reached_through_a_link() {
        let home = SettingsHome::new();
        let scratch = scratch_dir("ccgui-scope-apphome");
        let grant = scratch.join("grant");
        let appdata = grant.join("ccgui-data");
        std::fs::create_dir_all(&appdata).unwrap();
        std::fs::write(appdata.join("banner.png"), PNG).unwrap();
        let db = crate::db::Db::open_at(&scratch.join("app.db")).unwrap();
        db.add_granted_root(&grant.to_string_lossy()).unwrap();

        std::fs::remove_dir_all(home.dir.join(".ccgui-next")).unwrap();
        assert!(
            directory_link(&appdata, &home.dir.join(".ccgui-next")),
            "this host cannot create a directory link, so the app-home case cannot run"
        );

        assert!(
            read_scoped_file(&appdata.join("banner.png"), &db).is_none(),
            "the app home stays denied even when its real directory is under a granted root"
        );

        let _ = std::fs::remove_dir_all(&scratch);
    }
}
