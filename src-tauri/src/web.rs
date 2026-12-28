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

mod assets;
mod device_gate;
mod interfaces;
pub(crate) use assets::content_type;
use assets::{file_handler, plugin_asset_handler, static_handler};
use device_gate::{gate, now_ms, relayed, token_required, unlock_handler, Gate};
pub use interfaces::available_lan_ips;
use interfaces::lan_ip;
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
        && settings
            .web_access_token
            .as_ref()
            .is_some_and(|token| !token.trim().is_empty())
    {
        return Ok((settings, false));
    }
    settings.web_access_token = Some(format!(
        "{}{}",
        Uuid::new_v4().simple(),
        Uuid::new_v4().simple()
    ));
    if let Some(warning) = crate::settings::persist_settings_committed(&mut settings)? {
        eprintln!("[web] token committed with warning: {warning}");
    }
    Ok((settings, true))
}

async fn bind_web_listener(
    address: std::net::Ipv4Addr,
    bind_port: u16,
) -> Result<(tokio::net::TcpListener, u16), String> {
    let listener = tokio::net::TcpListener::bind((address, bind_port))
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
    Ok((listener, port))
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
    let token = settings
        .web_access_token
        .take()
        .expect("persisted web access token");

    // Do not register an emitter until binding has succeeded. A cancelled
    // start or a port conflict must leave no subscription behind.
    let (listener, port) = bind_web_listener(
        std::net::Ipv4Addr::UNSPECIFIED,
        settings.web_access_port.unwrap_or(0),
    )
    .await?;

    // Lagging receivers drop events rather than back-pressuring the app.
    let (events_tx, _) = broadcast::channel::<String>(512);
    let emit_id = state.emitters.add(Arc::new(WsEmit {
        tx: events_tx.clone(),
    }));
    let (stop_watch, _) = watch::channel(false);
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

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
    Ok(settings
        .web_access_token
        .expect("persisted web access token"))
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
        .route(
            "/plugin-asset/{*asset_path}",
            get(plugin_asset_handler).options(plugin_asset_handler),
        )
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
            ws.on_upgrade(move |socket| {
                handle_socket(ctx, socket, device, relayed(&headers, peer), wire)
            })
        }
    }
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

async fn handle_socket(
    ctx: WebCtx,
    socket: WebSocket,
    device: String,
    remote: bool,
    wire: wire::Encoding,
) {
    // Counted for as long as this socket lives, however it ends.
    let _remote_session = RemoteSession::enter(&ctx.app, remote);
    let (mut ws_tx, mut ws_rx) = socket.split();
    if ws_tx
        .send(wire.hello(env!("CARGO_PKG_VERSION")))
        .await
        .is_err()
    {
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
                            let frame = match dispatch(&app, &req.cmd, req.args).await {
                                Ok(payload) => {
                                    let text = json!({"type": "response", "id": req.id, "ok": true, "payload": payload}).to_string();
                                    wire.response(&req.cmd, text).await
                                }
                                Err(error) => Message::Text(json!({"type": "response", "id": req.id, "ok": false, "error": error}).to_string().into()),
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

#[cfg(test)]
mod tests;
