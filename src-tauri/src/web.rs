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

use axum::extract::ws::{Message, Utf8Bytes, WebSocket};
use axum::extract::{ConnectInfo, Query, State as AxumState, WebSocketUpgrade};
use axum::http::{header, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use tauri::Manager;
use tokio::sync::{broadcast, mpsc, watch};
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
mod export_flow;
mod history_revision;

use self::dispatch::dispatch;

type Permissions = std::collections::BTreeMap<&'static str, &'static str>;

/// Managed inside AppState; holds the running server, if any.
#[derive(Default)]
pub struct WebAccessState {
    inner: Mutex<Option<Running>>,
    transition: tokio::sync::Mutex<()>,
    permissions: watch::Sender<Permissions>,
}

fn composer_permissions(selected: &str) -> Result<Permissions, String> {
    if !matches!(selected, "auto" | "manual" | "plan" | "bypass") {
        return Err("Unknown permission".into());
    }
    Ok(crate::config::ENGINES
        .into_iter()
        .filter_map(|id| {
            let engine = crate::engine::engine_by_id(id)?;
            Some((id, engine.resolve_permission(Some(selected))))
        })
        .collect())
}

// Desktop IPC only. Never register this setter in web/dispatch.
#[tauri::command]
pub fn publish_composer_permission(
    webview: tauri::Webview,
    state: tauri::State<'_, crate::AppState>,
    permission: String,
) -> Result<(), String> {
    if webview.label() != "main" {
        return Err("Main desktop window required".into());
    }
    state
        .web
        .permissions
        .send_replace(composer_permissions(&permission)?);
    Ok(())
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

    pub(crate) async fn stop_if_token(&self, app: &tauri::AppHandle, token: &str) {
        let state = app.state::<crate::AppState>();
        if let Some(running) = state.web.take_if_token(token) {
            stop_running(&state, running).await;
        }
    }
}

struct Running {
    info: WebAccessInfo,
    emit_id: u64,
    shutdown: Option<BridgeServer>,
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

fn bridge_url(ip: &str, port: u16, token: &str) -> Result<String, String> {
    let mut url = tauri::Url::parse(&format!("http://{ip}:{port}/"))
        .map_err(|e| format!("invalid LAN address: {e}"))?;
    url.query_pairs_mut().append_pair("token", token);
    Ok(url.into())
}

struct BridgeServer {
    shutdown: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl BridgeServer {
    fn spawn(
        listener: tokio::net::TcpListener,
        router: Router,
        shutdown: watch::Sender<bool>,
    ) -> Self {
        let mut requested = shutdown.subscribe();
        // Axum drives each accepted connection separately. Stopping the
        // listener alone leaves pending body extractors (e.g. /unlock) live.
        let stop = requested.clone();
        let router = router.layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let mut stop = stop.clone();
                async move {
                    tokio::select! {
                        biased;
                        _ = stop.changed() => StatusCode::SERVICE_UNAVAILABLE.into_response(),
                        response = next.run(request) => response,
                    }
                }
            },
        ));
        let task = tokio::spawn(async move {
            // Connect info distinguishes a loopback relay hop from a LAN client.
            let result = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(async move {
                let _ = requested.changed().await;
            })
            .await;
            if let Err(error) = result {
                eprintln!("[web] bridge server failed: {error}");
            }
        });
        Self { shutdown, task }
    }

    async fn stop(mut self) {
        let _ = self.shutdown.send(true);
        // Sending the signal does not release the listening port. Join before
        // allowing a restart, but don't let an unfinished HTTP body block the
        // transition indefinitely. Axum drains connections in separate tasks.
        match tokio::time::timeout(std::time::Duration::from_secs(1), &mut self.task).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => eprintln!("[web] bridge task failed: {error}"),
            Err(_) => {
                self.task.abort();
                let _ = self.task.await;
            }
        }
    }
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

    let available_ips = available_lan_ips();
    let lan_ip = lan_ip().unwrap_or_else(|| {
        available_ips
            .first()
            .map(|e| e.ip.clone())
            .unwrap_or_else(|| "127.0.0.1".to_string())
    });
    let info = WebAccessInfo {
        url: bridge_url(&lan_ip, port, &token)?,
        port,
        token,
        lan_ip,
        available_ips,
    };
    // Clone a shared frame per receiver, not the whole event batch. Lagging
    // receivers still drop events rather than back-pressuring the app.
    let (events_tx, _) = broadcast::channel::<Utf8Bytes>(512);
    let emit_id = state.emitters.add(Arc::new(WsEmit {
        tx: events_tx.clone(),
    }));
    let (stop_watch, _) = watch::channel(false);
    let ctx = WebCtx {
        app: app.clone(),
        token: info.token.clone().into(),
        events: events_tx,
        stop: stop_watch.subscribe(),
    };
    let server = BridgeServer::spawn(listener, build_router(ctx), stop_watch);
    let mut candidate = Some(Running {
        info: info.clone(),
        emit_id,
        shutdown: Some(server),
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
        stop_running(&state, candidate.expect("unpublished bridge candidate")).await;
        Ok((existing, false))
    } else {
        Ok((info, true))
    }
}

async fn stop_running(state: &crate::AppState, running: Running) {
    state.emitters.remove(running.emit_id);
    if let Some(server) = running.shutdown {
        server.stop().await;
    }
}

#[tauri::command]
pub async fn web_access_stop(app: tauri::AppHandle) -> Result<(), String> {
    let state = app.state::<crate::AppState>();
    let _transition = state.web.lock_transition().await;
    let running = state.web.inner.lock().take();
    if let Some(running) = running {
        stop_running(&state, running).await;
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
    events: broadcast::Sender<Utf8Bytes>,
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
    tx: broadcast::Sender<Utf8Bytes>,
}

impl Emit for WsEmit {
    fn emit_json(&self, name: &str, raw_json: &str) {
        let Ok(name) = serde_json::to_string(name) else {
            return;
        };
        let frame = format!("{{\"type\":\"event\",\"name\":{name},\"payload\":{raw_json}}}");
        let _ = self.tx.send(frame.into());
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
    mut window: export_flow::Window,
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
        window.allow(index).await?;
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

async fn handle_socket(
    ctx: WebCtx,
    socket: WebSocket,
    device: String,
    remote: bool,
    wire: wire::Encoding,
) {
    // Counted for as long as this socket lives, however it ends.
    let _remote_session = RemoteSession::enter(&ctx.app, remote);
    let (mut ws_tx, ws_rx) = socket.split();
    let mut stop = ctx.stop.clone();
    if *stop.borrow() {
        return;
    }
    // Subscribe before taking the snapshot. Unlike a broadcast queue, watch
    // cannot lose the last revocation when a phone falls behind the stream.
    let mut permissions = ctx
        .app
        .state::<crate::AppState>()
        .web
        .permissions
        .subscribe();
    let hello = wire.hello(env!("CARGO_PKG_VERSION"), &permissions.borrow_and_update());
    // Preserve handshake ordering and let stop interrupt the first write too.
    tokio::select! {
        biased;
        _ = stop.changed() => return,
        sent = ws_tx.send(hello) => {
            if sent.is_err() {
                return;
            }
        }
    }
    let (out_tx, mut out_rx) = mpsc::channel::<Message>(256);
    let mut events_rx = ctx.events.subscribe();
    let writer = async move {
        loop {
            let message = tokio::select! {
                msg = out_rx.recv() => match msg {
                    Some(m) => m,
                    None => return,
                },
                changed = permissions.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    Message::Text(json!({
                        "type": "event", "name": "permissions://changed",
                        "payload": &*permissions.borrow_and_update()
                    }).to_string().into())
                },
                ev = events_rx.recv() => match ev {
                    Ok(m) => Message::Text(m),
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return,
                },
            };
            if ws_tx.send(message).await.is_err() {
                return;
            }
        }
    };
    let reader = read_socket(ctx, ws_rx, device, wire, out_tx);
    drive_socket(stop, reader, writer).await;
}

// Keep both halves scoped to one connection. A detached writer blocked in
// send() cannot observe stop or revocation until the peer reads again.
async fn drive_socket(
    mut stop: watch::Receiver<bool>,
    reader: impl std::future::Future<Output = ()>,
    writer: impl std::future::Future<Output = ()>,
) {
    if *stop.borrow() {
        return;
    }
    tokio::select! {
        _ = stop.changed() => {},
        _ = reader => {},
        _ = writer => {},
    }
}

async fn stream_export(
    app: tauri::AppHandle,
    req: InvokeReq,
    out: mpsc::Sender<Message>,
    wire: wire::Encoding,
    window: export_flow::Window,
) {
    let frame = match dispatch::dispatch_export_json(&app, req.args).await {
        Ok(snapshot) => {
            let Some(count) =
                send_export_chunks(&out, wire, &req.id, &req.cmd, &snapshot, window).await
            else {
                return;
            };
            Message::Text(
                json!({"type":"response","id":req.id,"ok":true,"chunked":true,"chunks":count})
                    .to_string()
                    .into(),
            )
        }
        Err(error) => wire.reply(&req.cmd, req.id, Err(error)).await,
    };
    let _ = out.send(frame).await;
}

async fn read_socket(
    ctx: WebCtx,
    mut ws_rx: futures_util::stream::SplitStream<WebSocket>,
    device: String,
    wire: wire::Encoding,
    out_tx: mpsc::Sender<Message>,
) {
    // Inbound: each invoke runs in its own task — long-running commands
    // (send_message) must not stall the read loop or other requests.
    // Re-checked slowly: revoking a device must drop the sockets it already
    // holds, not just its next request.
    let mut transfers = export_flow::Transfers::default();
    let mut approval = tokio::time::interval(std::time::Duration::from_secs(5));
    loop {
        tokio::select! {
            msg = ws_rx.next() => {
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        let Ok(req) = serde_json::from_str::<InvokeReq>(&text) else { continue };
                        if *ctx.stop.borrow() { break; }
                        if req.kind != "invoke" {
                            transfers.control(&req);
                            continue;
                        }
                        let app = ctx.app.clone();
                        let out = out_tx.clone();
                        if req.cmd == "load_all_session_messages" && req.args["chunked"] == true {
                            let window = transfers.begin(&req);
                            tokio::spawn(async move {
                                tokio::select! {
                                    biased;
                                    _ = window.clone().cancelled() => {},
                                    _ = stream_export(app, req, out, wire, window) => {},
                                }
                            });
                        } else {
                            tokio::spawn(async move {
                                let result = dispatch(&app, &req.cmd, req.args).await;
                                let frame = wire.reply(&req.cmd, req.id, result).await;
                                let _ = out.send(frame).await;
                            });
                        }
                    }
                    // Ping/pong handled by tungstenite; ignore the rest.
                    Some(Ok(_)) => {}
                    Some(Err(_)) | None => break,
                }
            }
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
                    // Returning cancels even a blocked outbound write.
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
