//! Managed `opencode serve` lifecycle: probe the default port, adopt a
//! healthy server, else spawn our own on a free port and wait for health.
//!
//! The server is what makes the built-in `question` tool answerable: `run`
//! clients attach to it (`opencode run --attach`), question/permission asks
//! park server-side, and the GUI answers them over HTTP
//! (`POST /question/:requestID/reply`).
//!
//! Ownership rule mirrors dsh_host: only servers we spawned are tracked in
//! [`OpencodeServerState`] and killed on app exit; an adopted server (the
//! user's own `opencode serve`) is never touched.

use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tokio::process::Child;
use tokio::sync::RwLock;
use tokio::time::{sleep, Duration, Instant};

use crate::engine::{command_for_binary, resolve};

pub(crate) const DEFAULT_PORT: u16 = 4096;
const SPAWN_POLL_INTERVAL: Duration = Duration::from_millis(250);
const SPAWN_READY_TIMEOUT: Duration = Duration::from_secs(20);
const HEALTH_TIMEOUT: Duration = Duration::from_secs(3);
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) type TurnLease = tokio::sync::OwnedRwLockReadGuard<()>;

/// Which HTTP surface the running server speaks. OpenCode 1.x exposed the
/// unscoped routes (`/global/health`, `/session`, `/event`) without auth.
/// OpenCode 2.x serves the v2 API under `/api/*` and, since 2.4, requires a
/// Basic-auth password supplied through `OPENCODE_PASSWORD`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ApiFlavor {
    V1,
    V2,
}

/// All endpoints are loopback services. Keep requests (including Basic auth)
/// on that connection even if a proxy is configured or a peer redirects.
fn local_client() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
}

impl ApiFlavor {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::V1 => "v1",
            Self::V2 => "v2",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "v1" => Some(Self::V1),
            "v2" => Some(Self::V2),
            _ => None,
        }
    }
}

/// A resolved server endpoint plus the credentials and API generation needed
/// to talk to it. Cloned into turn drivers and parked question contexts.
#[derive(Clone, Debug)]
pub(crate) struct ServerHandle {
    pub origin: String,
    pub api: ApiFlavor,
    /// Basic-auth password. v2 always sets one; v1 uses it when the server
    /// was started with `OPENCODE_SERVER_PASSWORD`.
    auth: Option<String>,
}

impl ServerHandle {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "origin": self.origin,
            "api": self.api.as_str(),
            "auth": self.auth,
        })
    }

    pub(crate) fn from_json(value: &Value) -> Option<Self> {
        let origin = value.get("origin")?.as_str()?.to_string();
        let api = ApiFlavor::parse(value.get("api")?.as_str()?)?;
        let auth = value
            .get("auth")
            .and_then(Value::as_str)
            .map(str::to_string);
        Some(Self { origin, api, auth })
    }

    pub(crate) fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        timeout: Duration,
    ) -> Result<reqwest::RequestBuilder, String> {
        let client = local_client()
            .timeout(timeout)
            .build()
            .map_err(|e| e.to_string())?;
        let mut request = client.request(method, format!("{}{path}", self.origin));
        if let Some(auth) = self.auth.as_deref() {
            // opencode 2.x accepts the server password as HTTP Basic with the
            // fixed user name `opencode` (verified against 2.4.x).
            request = request.basic_auth("opencode", Some(auth));
        }
        Ok(request)
    }

    /// Request builder for a long-lived stream: no overall timeout, because
    /// an SSE turn legitimately idles between events.
    pub(crate) fn stream_request(&self, path: &str) -> Result<reqwest::RequestBuilder, String> {
        let client = local_client().build().map_err(|e| e.to_string())?;
        let mut request = client.get(format!("{}{path}", self.origin));
        if let Some(auth) = self.auth.as_deref() {
            request = request.basic_auth("opencode", Some(auth));
        }
        Ok(request)
    }

    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        directory: Option<&str>,
        body: Option<Value>,
    ) -> Result<reqwest::Response, String> {
        self.prepare_request(method, path, directory, body)?
            .send()
            .await
            .map_err(|e| e.to_string())
    }

    /// Build a request before tracking a possibly delivered prompt. `directory` is routed as the
    /// v1 query parameter; v2 addresses sessions by id and only takes the
    /// location when creating a session.
    pub(super) fn prepare_request(
        &self,
        method: reqwest::Method,
        path: &str,
        directory: Option<&str>,
        body: Option<Value>,
    ) -> Result<reqwest::RequestBuilder, String> {
        let mut request = self.request(method, path, Duration::from_secs(10))?;
        if self.api == ApiFlavor::V1 {
            if let Some(directory) = directory {
                request = request.query(&[("directory", directory)]);
            }
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        Ok(request)
    }

    pub(crate) async fn get_json(
        &self,
        path: &str,
        query: &[(&str, &str)],
        timeout: Duration,
    ) -> Result<Value, String> {
        let response = self
            .request(reqwest::Method::GET, path, timeout)?
            .query(query)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = response.status();
        if !status.is_success() {
            let detail = response.text().await.unwrap_or_default();
            return Err(format!("opencode {path} 失败（{status}）: {detail}"));
        }
        response
            .json::<Value>()
            .await
            .map_err(|e| format!("opencode {path} 响应无法解析:{e}"))
    }

    /// One POST against the server; errors carry the server's message.
    /// `directory` is only routed by v1.
    pub(crate) async fn post(
        &self,
        path: &str,
        directory: &str,
        body: Option<Value>,
    ) -> Result<(), String> {
        let response = self
            .send(reqwest::Method::POST, path, Some(directory), body)
            .await?;
        Self::check_post_response(path, response).await
    }

    pub(super) async fn check_post_response(
        path: &str,
        response: reqwest::Response,
    ) -> Result<(), String> {
        if response.status().is_success() {
            return Ok(());
        }
        let status = response.status();
        let detail = response
            .text()
            .await
            .unwrap_or_default()
            .trim()
            .chars()
            .take(200)
            .collect::<String>();
        Err(format!("opencode {path} 失败（{status}）: {detail}"))
    }

    pub(crate) async fn post_json(
        &self,
        path: &str,
        directory: &str,
        body: Option<Value>,
    ) -> Result<Value, String> {
        let response = self
            .send(reqwest::Method::POST, path, Some(directory), body)
            .await?;
        let status = response.status();
        if !status.is_success() {
            let detail = response.text().await.unwrap_or_default();
            return Err(format!("opencode {path} 失败（{status}）: {detail}"));
        }
        response
            .json::<Value>()
            .await
            .map_err(|e| format!("opencode {path} 响应无法解析:{e}"))
    }

    pub(crate) async fn delete(&self, path: &str, directory: &str) -> Result<(), String> {
        let response = self
            .send(reqwest::Method::DELETE, path, Some(directory), None)
            .await?;
        if response.status().is_success() {
            return Ok(());
        }
        let status = response.status();
        let detail = response.text().await.unwrap_or_default();
        Err(format!("opencode {path} 失败（{status}）: {detail}"))
    }
}

#[derive(Default)]
pub struct OpencodeServerState {
    /// Readers span complete turns. Writers never queue behind readers.
    lifecycle: Arc<RwLock<()>>,
    /// Publish the endpoint and ownership in one operation.
    cached: Mutex<Option<CachedServer>>,
    /// Serializes ensure so concurrent sends never spawn twice.
    ensure: tokio::sync::Mutex<()>,
    /// A failed or cancelled wait must not make an unconfirmed retirement
    /// look like an empty cache to the next installer or conversation.
    retirement_unconfirmed: AtomicBool,
}

struct CachedServer {
    handle: ServerHandle,
    /// Adopted endpoints never have a child or an executable to replace.
    managed: Option<ManagedServer>,
}

struct ManagedServer {
    bin: String,
    port: u16,
    child: Child,
    work: RemoteWork,
    // The last job handle owns the entire process tree, including npm shims.
    #[cfg(windows)]
    job: Option<Arc<crate::engine::job::KillOnCloseJob>>,
}

/// Each managed child owns one generation. A late status response can mark
/// only the exact submissions captured before the request, never a later
/// turn using the same session (or a replacement server on the same port).
#[derive(Default)]
struct RemoteWork {
    pending: HashMap<(String, String, String), Arc<RemoteRun>>,
    recovery: Option<tokio::task::JoinHandle<()>>,
}

#[derive(Default)]
pub(super) struct RemoteRun {
    settled: AtomicBool,
}

impl RemoteRun {
    pub(super) fn confirm(&self) {
        self.settled.store(true, Ordering::Release);
    }
}

impl Drop for RemoteWork {
    fn drop(&mut self) {
        if let Some(task) = self.recovery.take() {
            task.abort();
        }
    }
}

impl RemoteWork {
    fn prune(&mut self) {
        self.pending
            .retain(|_, run| !run.settled.load(Ordering::Acquire));
    }

    // The plan API is synchronous. Start at most one bounded pass per
    // generation and report busy until a subsequent attempt observes idle.
    // Never transfer a turn lease to recovery or interrupt a successor.
    fn busy(&mut self, server: &ServerHandle) -> bool {
        self.prune();
        if self.pending.is_empty() {
            return false;
        }
        if self
            .recovery
            .as_ref()
            .is_some_and(|task| !task.is_finished())
        {
            return true;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return true;
        };
        let mut groups = HashMap::<String, Vec<_>>::new();
        for ((directory, session, _), run) in &self.pending {
            // V1 status is directory-scoped. V2 reports all active sessions.
            let scope = if server.api == ApiFlavor::V1 {
                directory.clone()
            } else {
                String::new()
            };
            groups
                .entry(scope)
                .or_default()
                .push((session.clone(), run.clone()));
        }
        let server = server.clone();
        self.recovery = Some(runtime.spawn(async move {
            for (directory, runs) in groups {
                let result = match server.api {
                    ApiFlavor::V1 => {
                        server
                            .get_json(
                                "/session/status",
                                &[("directory", &directory)],
                                HEALTH_TIMEOUT,
                            )
                            .await
                    }
                    ApiFlavor::V2 => {
                        server
                            .get_json("/api/session/active", &[], HEALTH_TIMEOUT)
                            .await
                    }
                };
                let Ok(body) = result else { continue };
                let Some(statuses) = session_statuses(server.api, &body) else {
                    continue;
                };
                for (session, run) in runs {
                    // Idle sessions disappear from both maps. Retry is active.
                    if statuses.get(&session).is_none_or(|s| s["type"] == "idle") {
                        run.confirm();
                    }
                }
            }
        }));
        true
    }
}

fn session_statuses(api: ApiFlavor, body: &Value) -> Option<&serde_json::Map<String, Value>> {
    let statuses = match api {
        ApiFlavor::V1 => body.as_object()?,
        ApiFlavor::V2 => body.get("data")?.as_object()?,
    };
    // A JSON error / unexpected envelope is not an empty status map.
    statuses
        .values()
        .all(|s| match api {
            ApiFlavor::V1 => matches!(s["type"].as_str(), Some("busy" | "retry" | "idle")),
            ApiFlavor::V2 => s["type"] == "running",
        })
        .then_some(statuses)
}

impl ManagedServer {
    fn terminate(&mut self) {
        #[cfg(windows)]
        if self.job.take().is_some() {
            return;
        }
        if let Some(pid) = self.child.id() {
            crate::engine::kill_process_group(pid);
        }
        let _ = self.child.start_kill();
    }

    async fn wait_for_exit(&mut self) -> Result<(), String> {
        // A wrapper can exit before the actual server. Confirm both the
        // direct child's exit and the disappearance of its loopback listener.
        let wait = async {
            self.child.wait().await?;
            loop {
                match tokio::net::TcpStream::connect(("127.0.0.1", self.port)).await {
                    Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => return Ok(()),
                    Err(e) => return Err(e),
                    Ok(_) => sleep(SPAWN_POLL_INTERVAL).await,
                }
            }
        };
        match tokio::time::timeout(STOP_TIMEOUT, wait).await {
            Ok(Ok(())) => Ok(()),
            _ => Err("OPENCODE_STOP_FAILED".into()),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl OpencodeServerState {
    pub(crate) fn try_begin_turn(&self) -> Result<TurnLease, String> {
        self.lifecycle
            .clone()
            .try_read_owned()
            .map_err(|_| "OPENCODE_UPDATING".into())
    }

    fn try_update(&self) -> Result<tokio::sync::RwLockWriteGuard<'_, ()>, String> {
        self.lifecycle.try_write().map_err(|_| {
            if self.lifecycle.try_read().is_ok() {
                "OPENCODE_BUSY".into()
            } else {
                "OPENCODE_UPDATING".into()
            }
        })
    }

    /// Called with the turn lease held, immediately before polling the POST.
    /// Dropping the caller without a confirmed outcome leaves this record live.
    pub(super) fn begin_submission(
        &self,
        directory: &str,
        session: &str,
        run_id: &str,
    ) -> Result<Option<Arc<RemoteRun>>, String> {
        let mut cached = lock(&self.cached);
        let Some(managed) = cached.as_mut().and_then(|s| s.managed.as_mut()) else {
            return Ok(None);
        };
        managed.work.prune();
        let key = (directory.to_owned(), session.to_owned(), run_id.to_owned());
        let std::collections::hash_map::Entry::Vacant(slot) = managed.work.pending.entry(key)
        else {
            return Err("CCGUI_OPENCODE_SESSION_BUSY".into());
        };
        Ok(Some(slot.insert(Arc::default()).clone()))
    }

    fn requires_stop(&self) -> Result<bool, String> {
        if self.retirement_unconfirmed.load(Ordering::Acquire) {
            return Err("OPENCODE_RESTART_REQUIRED".into());
        }
        let mut cached = lock(&self.cached);
        let Some(CachedServer {
            handle,
            managed: Some(managed),
        }) = cached.as_mut()
        else {
            return Ok(false);
        };
        if managed.work.busy(handle) {
            return Err("OPENCODE_BUSY".into());
        }
        // Replacing the selected installation and switching from another
        // installation both require consent to retire the idle child.
        Ok(true)
    }

    pub(crate) fn update_requires_stop(&self, _selected: &Path) -> Result<bool, String> {
        let _exclusive = self.try_update()?;
        self.requires_stop()
    }

    pub(crate) async fn with_idle_update<T, F>(
        &self,
        _selected: &Path,
        allow_stop: bool,
        update: F,
    ) -> Result<T, String>
    where
        F: Future<Output = Result<T, String>>,
    {
        let _exclusive = self.try_update()?;
        // A turn may have started a server since the confirmation was shown.
        if !self.requires_stop()? {
            return update.await;
        }
        if !allow_stop {
            return Err("CLI_PLAN_CHANGED".into());
        }
        // Unix can replace files in use. Preserve the connection on failure,
        // but never serve the next turn from the old in-memory version.
        #[cfg(not(windows))]
        let installed = update.await?;
        let mut managed = lock(&self.cached)
            .take()
            .and_then(|s| s.managed)
            .ok_or("CLI_PLAN_CHANGED")?;
        self.retirement_unconfirmed.store(true, Ordering::Release);
        managed.terminate();
        let stopped = managed.wait_for_exit().await;
        if stopped.is_ok() {
            self.retirement_unconfirmed.store(false, Ordering::Release);
        }
        #[cfg(not(windows))]
        // The files are already installed and verified. Never tell the user
        // that installation was cancelled or that another install is needed.
        return stopped
            .map(|()| installed)
            .map_err(|_| "OPENCODE_RETIRE_FAILED".into());
        #[cfg(windows)]
        stopped?;
        #[cfg(windows)]
        match update.await {
            Ok(value) => Ok(value),
            Err(primary) => {
                // Still under the writer. Restart the exact managed binary,
                // without re-entering the reader gate or adopting a stranger.
                match spawn_managed(managed.bin).await {
                    Ok(server) => {
                        *lock(&self.cached) = Some(server);
                        Err(primary)
                    }
                    Err(_) => Err(format!("{primary}\nOPENCODE_RESTORE_FAILED")),
                }
            }
        }
    }

    /// Kill only the server we spawned (app exit). Adopted servers survive.
    pub fn kill_spawned(&self) {
        let cached = lock(&self.cached).take();
        if let Some(mut managed) = cached.and_then(|s| s.managed) {
            managed.terminate();
        }
    }
}

/// OpenCode 1.x: `GET /global/health` with a JSON `{"healthy":true}` body.
async fn healthy_v1(origin: &str, auth: Option<&str>) -> bool {
    let Ok(client) = local_client().timeout(HEALTH_TIMEOUT).build() else {
        return false;
    };
    let mut request = client.get(format!("{origin}/global/health"));
    if let Some(auth) = auth {
        request = request.basic_auth("opencode", Some(auth));
    }
    let Ok(response) = request.send().await else {
        return false;
    };
    response.status().is_success()
        && response
            .json::<Value>()
            .await
            .map(|body| body.get("healthy").and_then(Value::as_bool) == Some(true))
            .unwrap_or(false)
}

/// OpenCode 2.x: the v2 health route is gone; the authenticated session list
/// is the cheapest endpoint that proves both the API and the password work.
/// A 401 means the server is alive but we cannot talk to it, so it is not a
/// server we may adopt.
async fn healthy_v2(origin: &str, auth: &str) -> bool {
    let Ok(client) = local_client().timeout(HEALTH_TIMEOUT).build() else {
        return false;
    };
    let Ok(response) = client
        .get(format!("{origin}/api/session"))
        .query(&[("limit", "1")])
        .basic_auth("opencode", Some(auth))
        .send()
        .await
    else {
        return false;
    };
    response.status().is_success()
        && response
            .json::<Value>()
            .await
            .map(|body| body.get("data").is_some_and(Value::is_array))
            .unwrap_or(false)
}

/// Probe the managed server with its per-process password. Prefer v1 since
/// some 1.x releases also implement the v2 session list.
async fn probe(origin: &str, password: &str) -> Option<ApiFlavor> {
    if healthy_v1(origin, Some(password)).await {
        return Some(ApiFlavor::V1);
    }
    if healthy_v2(origin, password).await {
        return Some(ApiFlavor::V2);
    }
    None
}

fn new_password() -> String {
    // The v2 server prints a random password when none is supplied; we supply
    // our own so the managed server is never unauthenticated (audit M12).
    format!("{}", uuid::Uuid::new_v4().simple())
}

/// A free loopback port for our own server (standard bind-drop race).
fn free_port() -> Result<u16, String> {
    std::net::TcpListener::bind("127.0.0.1:0")
        .map(|listener| listener.local_addr().map(|addr| addr.port()))
        .and_then(|r| r)
        .map_err(|e| format!("no free port for opencode serve: {e}"))
}

fn same_installation(bin: &Path, selected: &Path) -> bool {
    resolve::paths_equal(bin, selected)
        || crate::cli_lifecycle::same_npm_installation("opencode", bin, selected)
        || matches!(
            (dunce::canonicalize(bin), dunce::canonicalize(selected)),
            (Ok(a), Ok(b)) if resolve::paths_equal(&a, &b)
        )
}

fn cached_handle(
    state: &OpencodeServerState,
    resolved: &str,
) -> Result<Option<ServerHandle>, String> {
    if state.retirement_unconfirmed.load(Ordering::Acquire) {
        return Err("OPENCODE_RESTART_REQUIRED".into());
    }
    let cached = lock(&state.cached);
    let Some(server) = cached.as_ref() else {
        return Ok(None);
    };
    if let Some(managed) = &server.managed {
        if !same_installation(Path::new(&managed.bin), Path::new(resolved)) {
            // The caller holds a read lease. Only the consented updater may retire A.
            return Err("OPENCODE_RESTART_REQUIRED".into());
        }
    }
    Ok(Some(server.handle.clone()))
}

/// Ensure an opencode server answers and return its endpoint. Adopt a healthy
/// server on `probe_port` (the user's own, never killed by us); otherwise
/// spawn `opencode serve` on a free port and wait for health. The port is a
/// parameter so tests can adopt a mock server without fighting a real one.
pub(crate) async fn ensure_server(
    state: &OpencodeServerState,
    bin: &str,
    probe_port: u16,
) -> Result<ServerHandle, String> {
    let _access = state.try_begin_turn()?;
    let resolved = resolve::resolve_launchable_cli_binary(bin);
    if let Some(handle) = cached_handle(state, &resolved)? {
        return Ok(handle);
    }
    let _serialize = state.ensure.lock().await;
    if let Some(handle) = cached_handle(state, &resolved)? {
        return Ok(handle);
    }

    let default_origin = format!("http://127.0.0.1:{probe_port}");
    // Discovery cannot establish who owns this port. Only adopt an already
    // anonymous v1 endpoint; credentials belong to our own child below.
    let server = if healthy_v1(&default_origin, None).await {
        CachedServer {
            handle: ServerHandle {
                origin: default_origin,
                api: ApiFlavor::V1,
                auth: None,
            },
            managed: None,
        }
    } else {
        spawn_managed(resolved).await?
    };
    let handle = server.handle.clone();
    *lock(&state.cached) = Some(server);
    Ok(handle)
}

async fn spawn_managed(resolved: String) -> Result<CachedServer, String> {
    let port = free_port()?;
    let origin = format!("http://127.0.0.1:{port}");
    let password = new_password();
    let mut command = command_for_binary(&resolved);
    command
        .arg("serve")
        .arg("--hostname")
        .arg("127.0.0.1")
        .arg("--port")
        .arg(port.to_string());
    // v2 reads OPENCODE_PASSWORD; newer 1.x versions also honor the historical
    // OPENCODE_SERVER_PASSWORD alias. Supplying both keeps every managed server
    // authenticated without changing how the matching probe authenticates.
    command
        .env("OPENCODE_SERVER_USERNAME", "opencode")
        .env("OPENCODE_PASSWORD", &password)
        .env("OPENCODE_SERVER_PASSWORD", &password);
    command
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    crate::engine::hide_console(&mut command);
    let child = command.spawn().map_err(|e| {
        format!("无法启动 opencode serve（{resolved}）：{e}。请确认已安装 opencode。")
    })?;
    let mut managed = ManagedServer {
        bin: resolved,
        port,
        work: RemoteWork::default(),
        #[cfg(windows)]
        job: crate::engine::job::assign_kill_on_close(&child),
        child,
    };

    let deadline = Instant::now() + SPAWN_READY_TIMEOUT;
    loop {
        if let Some(api) = probe(&origin, &password).await {
            return Ok(CachedServer {
                handle: ServerHandle {
                    origin,
                    api,
                    auth: Some(password),
                },
                managed: Some(managed),
            });
        }
        match managed.child.try_wait() {
            Ok(Some(status)) => {
                return Err(format!(
                    "opencode serve 启动后立即退出（{status}）。请检查 opencode 安装。"
                ));
            }
            Ok(None) => {}
            Err(e) => return Err(format!("opencode serve 状态异常:{e}")),
        }
        if Instant::now() >= deadline {
            managed.terminate();
            return Err("opencode serve 启动超时(20s 未通过健康检查)".to_string());
        }
        sleep(SPAWN_POLL_INTERVAL).await;
    }
}

#[cfg(test)]
pub(super) mod managed_stub {
    use super::*;
    use std::path::PathBuf;

    // Exercise real launch, process-tree retirement and HTTP discovery on both platforms.
    pub(crate) struct Binary {
        root: PathBuf,
        pub(crate) path: String,
    }

    impl Binary {
        pub(crate) fn new(version: &str, api: ApiFlavor) -> Self {
            let root = std::env::temp_dir().join(format!("ccgui-oc-{}", uuid::Uuid::new_v4()));
            let package = root.join("node_modules/opencode-ai");
            std::fs::create_dir_all(&package).unwrap();
            std::fs::write(
                package.join("package.json"),
                r#"{"name":"opencode-ai","bin":{"opencode":"server.cjs"}}"#,
            )
            .unwrap();
            std::fs::write(package.join("version"), version).unwrap();
            std::fs::write(package.join("api"), api.as_str()).unwrap();
            std::fs::write(package.join("server.cjs"), r#"
const read = name => require('fs').readFileSync(__dirname + '/' + name, 'utf8')
const v2 = read('api') === 'v2'
const stats = { version: read('version'), pid: process.pid, busy: false, prompts: 0, aborts: 0, checks: 0 }
let stream, delayed
require('http').createServer(async (req, res) => {
  const url = new URL(req.url, 'http://localhost')
  const path = url.pathname
  const json = value => {
    res.setHeader('Content-Type', 'application/json')
    res.end(JSON.stringify(value))
  }
  if (path === '/global/health') return json({healthy: !v2})
  if (path === '/api/session') return json({data: []})
  if (path === '/test') {
    let text = ''
    for await (const chunk of req) text += chunk
    if (text) Object.assign(stats, JSON.parse(text))
    if (delayed && !stats.delay) { delayed({}); delayed = undefined }
    return json(stats)
  }
  if (path === '/event' || path === '/api/event') {
    stream = res
    res.writeHead(200, {'Content-Type':'text/event-stream'})
    return res.flushHeaders()
  }
  if (path === '/session/ses_mock1/prompt_async' || path === '/api/session/ses_mock1/prompt') {
    stats.prompts++
    if (stats.mode === 'reject') { res.writeHead(409); return res.end() }
    stats.busy = true
    if (stats.mode === 'pending') return
    if (stats.mode === 'lost') return res.destroy()
    if (v2) json({data:{sessionID:'ses_mock1'}})
    else { res.writeHead(204); res.end() }
    if (stats.mode === 'eof') stream.end()
    if (stats.mode === 'idle') {
      stats.busy = false
      stream.end('data: {"type":"session.status","properties":{"sessionID":"ses_mock1","status":{"type":"idle"}}}\n\n')
    }
    return
  }
  if (path === '/session/ses_mock1/abort' || path === '/api/session/ses_mock1/interrupt') {
    stats.aborts++
    if (stats.abort === 'timeout') return
    if (stats.abort === 'disconnect') return res.destroy()
    if (stats.abort === 'refuse') return json(false)
    stats.busy = false
    if (v2) { res.writeHead(204); return res.end() }
    return json(true)
  }
  if (path === '/session/status' || path === '/api/session/active') {
    stats.checks++
    if (stats.fail) { res.writeHead(503); return res.end() }
    if (stats.delay) { delayed = json; return }
    if (v2) return json({data: stats.busy ? {ses_mock1:{type:'running'}} : {}})
    if (url.searchParams.get('directory') !== '/tmp') { res.writeHead(400); return res.end() }
    return json(stats.busy ? {ses_mock1:{type:'busy'}} : {})
  }
  json({})
}).listen(Number(process.argv[process.argv.indexOf('--port') + 1]), '127.0.0.1')
"#).unwrap();
            #[cfg(windows)]
            let path = {
                let path = root.join("opencode.cmd");
                std::fs::write(
                    &path,
                    "@echo off\r\nnode \"%~dp0node_modules/opencode-ai/server.cjs\" %*\r\n",
                )
                .unwrap();
                path
            };
            #[cfg(unix)]
            let path = {
                use std::os::unix::fs::PermissionsExt;
                let path = root.join("opencode");
                std::fs::write(&path, "#!/bin/sh\nexec node \"$(dirname \"$0\")/node_modules/opencode-ai/server.cjs\" \"$@\"\n").unwrap();
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
                path
            };
            Self {
                root,
                path: path.to_string_lossy().into_owned(),
            }
        }

        pub(crate) fn selected(&self) -> &Path {
            Path::new(&self.path)
        }
    }

    impl Drop for Binary {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    pub(crate) async fn stats(server: &ServerHandle) -> Value {
        server.get_json("/test", &[], HEALTH_TIMEOUT).await.unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use managed_stub::{stats, Binary};

    #[test]
    fn status_recovery_rejects_negative_and_unknown_envelopes() {
        for body in [
            json!(false),
            json!({"busy":true}),
            json!({"error":"unavailable"}),
            json!([]),
        ] {
            for api in [ApiFlavor::V1, ApiFlavor::V2] {
                assert!(session_statuses(api, &body).is_none());
            }
        }
        assert!(session_statuses(ApiFlavor::V2, &json!({})).is_none());
        assert!(session_statuses(ApiFlavor::V1, &json!({"ses_mock1":{"type":"retry"}})).is_some());
    }

    #[tokio::test]
    async fn same_installation_alias_reuses_the_managed_process() {
        let bin = Binary::new("1.0", ApiFlavor::V1);
        let state = OpencodeServerState::default();
        let first = ensure_server(&state, &bin.path, 0).await.unwrap();
        let dir = bin.selected().parent().unwrap();
        let alias = dir
            .join("node_modules")
            .join("..")
            .join(bin.selected().file_name().unwrap());
        let reused = ensure_server(&state, alias.to_str().unwrap(), 0)
            .await
            .unwrap();
        assert_eq!(stats(&reused).await["pid"], stats(&first).await["pid"]);
        #[cfg(windows)]
        {
            let ps1 = dir.join("opencode.ps1");
            std::fs::write(
                &ps1,
                r#"& node "$basedir/node_modules/opencode-ai/server.cjs" $args"#,
            )
            .unwrap();
            assert!(same_installation(bin.selected(), &ps1));
            let reused = ensure_server(&state, ps1.to_str().unwrap(), 0)
                .await
                .unwrap();
            assert_eq!(stats(&reused).await["pid"], stats(&first).await["pid"]);
        }
        state.kill_spawned();
    }

    #[tokio::test(start_paused = true)]
    async fn unconfirmed_stop_never_permits_a_second_install_or_restart() {
        let state = OpencodeServerState::default();
        // Simulate a wrapper exiting while its listener remains reachable.
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut child = tokio::process::Command::new("node")
            .args(["-e", ""])
            .spawn()
            .unwrap();
        child.wait().await.unwrap();
        *lock(&state.cached) = Some(CachedServer {
            handle: ServerHandle {
                origin: format!("http://127.0.0.1:{port}"),
                api: ApiFlavor::V1,
                auth: None,
            },
            managed: Some(ManagedServer {
                bin: "a".into(),
                port,
                child,
                work: RemoteWork::default(),
                #[cfg(windows)]
                job: None,
            }),
        });
        let selected = Path::new("b");
        let mut ran = false;
        let result = state
            .with_idle_update(selected, true, async {
                ran = true;
                Ok(())
            })
            .await;
        assert_eq!(ran, cfg!(not(windows)));
        assert_eq!(
            result.unwrap_err(),
            if cfg!(windows) {
                "OPENCODE_STOP_FAILED"
            } else {
                "OPENCODE_RETIRE_FAILED"
            }
        );
        assert_eq!(
            state.update_requires_stop(selected).unwrap_err(),
            "OPENCODE_RESTART_REQUIRED"
        );
        assert_eq!(
            ensure_server(&state, "b", 0).await.unwrap_err(),
            "OPENCODE_RESTART_REQUIRED"
        );
        assert_eq!(
            state
                .with_idle_update(selected, true, async {
                    panic!("installer ran after an unconfirmed stop")
                })
                .await,
            Err::<(), _>("OPENCODE_RESTART_REQUIRED".into())
        );
    }

    #[tokio::test]
    async fn managed_a_to_b_never_reuses_a() {
        let a = Binary::new("1.0", ApiFlavor::V1);
        let b = Binary::new("2.0", ApiFlavor::V1);
        let state = OpencodeServerState::default();
        let first = ensure_server(&state, &a.path, 0).await.unwrap();
        let original = stats(&first).await;
        assert_eq!(original["version"], "1.0");
        assert_eq!(state.update_requires_stop(b.selected()), Ok(true));
        assert_eq!(
            state
                .with_idle_update(b.selected(), false, async {
                    panic!("unconfirmed installer was polled")
                })
                .await,
            Err::<(), _>("CLI_PLAN_CHANGED".into())
        );
        let turn = state.try_begin_turn().unwrap();
        let error = ensure_server(&state, &b.path, 0).await.unwrap_err();
        assert!(error.contains("OPENCODE_RESTART_REQUIRED"));
        assert!(!error.contains(&first.origin));
        assert_eq!(
            state
                .with_idle_update(b.selected(), true, async {
                    panic!("installer ran during a turn")
                })
                .await,
            Err::<(), _>("OPENCODE_BUSY".into())
        );
        drop(turn);

        // Force the second cache lookup after another initializer publishes A.
        let serial = state.ensure.lock().await;
        let cached = lock(&state.cached).take();
        let pending = ensure_server(&state, &b.path, 0);
        tokio::pin!(pending);
        tokio::select! {
            biased;
            _ = &mut pending => panic!("initialization bypassed serialization"),
            _ = std::future::ready(()) => {}
        }
        *lock(&state.cached) = cached;
        drop(serial);
        assert!(pending
            .await
            .unwrap_err()
            .contains("OPENCODE_RESTART_REQUIRED"));
        let same = ensure_server(&state, &a.path, 0).await.unwrap();
        assert_eq!(stats(&same).await["pid"], original["pid"]);
        state
            .with_idle_update(b.selected(), true, async {
                assert_eq!(state.try_begin_turn().unwrap_err(), "OPENCODE_UPDATING");
                Ok(())
            })
            .await
            .unwrap();
        assert!(first.get_json("/test", &[], HEALTH_TIMEOUT).await.is_err());
        let next = ensure_server(&state, &b.path, 0).await.unwrap();
        let current = stats(&next).await;
        assert_ne!(current["pid"], original["pid"]);
        assert_eq!(current["version"], "2.0");
        state.kill_spawned();
    }

    #[tokio::test]
    async fn concurrent_turns_block_updates_until_the_last_lease_drops() {
        let state = OpencodeServerState::default();
        let bin = Path::new("opencode");
        let first = state.try_begin_turn().unwrap();
        let second = state.try_begin_turn().unwrap();
        assert_eq!(state.update_requires_stop(bin), Err("OPENCODE_BUSY".into()));
        drop(first);
        assert_eq!(
            state.with_idle_update(bin, true, async { Ok(()) }).await,
            Err("OPENCODE_BUSY".into())
        );
        drop(second);
        assert_eq!(
            state.with_idle_update(bin, false, async { Ok(7) }).await,
            Ok(7)
        );
    }

    #[tokio::test]
    async fn initializing_server_blocks_updates_even_before_publishing_an_endpoint() {
        let state = OpencodeServerState::default();
        let _initializing = state.ensure.lock().await;
        let bin = Path::new("opencode");
        {
            let pending = ensure_server(&state, "unused", 0);
            tokio::pin!(pending);
            tokio::select! {
                biased;
                _ = &mut pending => panic!("initialization bypassed serialization"),
                _ = std::future::ready(()) => {}
            }
            assert_eq!(state.update_requires_stop(bin), Err("OPENCODE_BUSY".into()));
            assert_eq!(
                state.with_idle_update(bin, true, async { Ok(()) }).await,
                Err("OPENCODE_BUSY".into())
            );
        }
        assert_eq!(state.update_requires_stop(bin), Ok(false));
    }

    #[tokio::test]
    async fn writer_excludes_cached_access_and_never_retires_adopted_endpoints() {
        let state = OpencodeServerState::default();
        let bin = Path::new("opencode");
        *lock(&state.cached) = Some(CachedServer {
            handle: ServerHandle {
                origin: "http://127.0.0.1:4096".into(),
                api: ApiFlavor::V1,
                auth: None,
            },
            managed: None,
        });
        assert_eq!(state.update_requires_stop(bin), Ok(false));
        let result = state
            .with_idle_update(bin, true, async {
                assert_eq!(state.try_begin_turn().unwrap_err(), "OPENCODE_UPDATING");
                assert_eq!(
                    state.update_requires_stop(bin).unwrap_err(),
                    "OPENCODE_UPDATING"
                );
                assert_eq!(
                    state
                        .with_idle_update(bin, true, async { Ok(()) })
                        .await
                        .unwrap_err(),
                    "OPENCODE_UPDATING"
                );
                assert_eq!(
                    ensure_server(&state, "unused", 0).await.unwrap_err(),
                    "OPENCODE_UPDATING"
                );
                Err::<(), _>("CLI_INSTALL_CANCELLED".into())
            })
            .await;
        assert_eq!(result.unwrap_err(), "CLI_INSTALL_CANCELLED");
        assert_eq!(
            ensure_server(&state, "unused", 0).await.unwrap().origin,
            "http://127.0.0.1:4096"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_is_bounded_if_the_child_does_not_exit() {
        let child = tokio::process::Command::new("node")
            .args(["-e", "setInterval(() => {}, 1000)"])
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut managed = ManagedServer {
            bin: "node".into(),
            port: 0,
            work: RemoteWork::default(),
            child,
            #[cfg(windows)]
            job: None,
        };
        let start = Instant::now();
        assert_eq!(
            managed.wait_for_exit().await.unwrap_err(),
            "OPENCODE_STOP_FAILED"
        );
        assert!(start.elapsed() >= STOP_TIMEOUT);
        managed.child.kill().await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unix_keeps_the_idle_server_on_failure_but_retires_it_after_success() {
        let state = OpencodeServerState::default();
        let child = tokio::process::Command::new("/bin/sh")
            .args(["-c", "exec sleep 30"])
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let port = free_port().unwrap();
        *lock(&state.cached) = Some(CachedServer {
            handle: ServerHandle {
                origin: format!("http://127.0.0.1:{port}"),
                api: ApiFlavor::V1,
                auth: None,
            },
            managed: Some(ManagedServer {
                bin: "/usr/bin/opencode".into(),
                port,
                work: RemoteWork::default(),
                child,
            }),
        });
        let bin = Path::new("/usr/bin/opencode");
        assert_eq!(state.update_requires_stop(bin), Ok(true));
        assert_eq!(
            state
                .with_idle_update(bin, true, async { Err::<(), _>("failed".into()) })
                .await,
            Err("failed".into())
        );
        assert_eq!(state.update_requires_stop(bin), Ok(true));
        state
            .with_idle_update(bin, true, async { Ok(()) })
            .await
            .unwrap();
        assert!(lock(&state.cached).is_none());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn managed_server_requires_consent_and_recovers_after_failed_install() {
        let a = Binary::new("1.0", ApiFlavor::V1);
        let b = Binary::new("2.0", ApiFlavor::V1);
        let bin = a.selected();
        let state = OpencodeServerState::default();
        let running = spawn_managed(a.path.clone()).await.unwrap();
        let original_port = running.managed.as_ref().unwrap().port;
        *lock(&state.cached) = Some(running);
        assert_eq!(state.update_requires_stop(b.selected()), Ok(true));
        assert_eq!(state.update_requires_stop(bin), Ok(true));
        assert_eq!(
            state
                .with_idle_update(bin, false, async { Ok(()) })
                .await
                .unwrap_err(),
            "CLI_PLAN_CHANGED"
        );
        assert!(tokio::net::TcpStream::connect(("127.0.0.1", original_port))
            .await
            .is_ok());
        let result = state
            .with_idle_update(b.selected(), true, async {
                assert_eq!(state.try_begin_turn().unwrap_err(), "OPENCODE_UPDATING");
                assert!(tokio::net::TcpStream::connect(("127.0.0.1", original_port))
                    .await
                    .is_err());
                Err::<(), _>("CLI_VERIFY_FAILED".into())
            })
            .await;
        assert_eq!(result.unwrap_err(), "CLI_VERIFY_FAILED");
        assert_eq!(state.update_requires_stop(bin), Ok(true));
        let restored = ensure_server(&state, &a.path, 0).await.unwrap();
        assert!(healthy_v1(&restored.origin, restored.auth.as_deref()).await);
        assert_eq!(stats(&restored).await["version"], "1.0");

        let result = state
            .with_idle_update(bin, true, async {
                std::fs::write(bin, "@exit /b 1\r\n").unwrap();
                Err::<(), _>("CLI_INSTALL_FAILED".into())
            })
            .await;
        assert_eq!(
            result.unwrap_err(),
            "CLI_INSTALL_FAILED\nOPENCODE_RESTORE_FAILED"
        );
        assert_eq!(state.update_requires_stop(bin), Ok(false));
        assert!(lock(&state.cached).is_none());
    }

    #[test]
    fn server_handle_json_round_trips() {
        let handle = ServerHandle {
            origin: "http://127.0.0.1:4096".to_string(),
            api: ApiFlavor::V2,
            auth: Some("secret".to_string()),
        };
        let parsed = ServerHandle::from_json(&handle.to_json()).expect("round trip");
        assert_eq!(parsed.origin, handle.origin);
        assert_eq!(parsed.api, ApiFlavor::V2);
        assert_eq!(parsed.auth.as_deref(), Some("secret"));
    }

    #[test]
    fn server_handle_rejects_unknown_flavor() {
        let value = json!({ "origin": "http://127.0.0.1:4096", "api": "v3" });
        assert!(ServerHandle::from_json(&value).is_none());
        assert!(ServerHandle::from_json(&json!({ "origin": "x" })).is_none());
    }

    async fn read_head(socket: &mut tokio::net::TcpStream) -> String {
        use tokio::io::AsyncReadExt;

        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") && head.len() < 16_384 {
            if socket.read(&mut byte).await.unwrap_or(0) == 0 {
                break;
            }
            head.push(byte[0]);
        }
        String::from_utf8_lossy(&head).to_string()
    }

    async fn respond(
        socket: &mut tokio::net::TcpStream,
        status: &str,
        content_type: &str,
        body: &str,
    ) {
        use tokio::io::AsyncWriteExt;

        let response = format!(
            "HTTP/1.1 {status}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = socket.write_all(response.as_bytes()).await;
    }

    #[tokio::test]
    async fn password_protected_v1_probe_stays_v1() {
        use tokio::net::TcpListener;

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let (seen_tx, mut seen_rx) = tokio::sync::mpsc::channel::<String>(2);
        let server = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let head = read_head(&mut socket).await;
                let _ = seen_tx.send(head.clone()).await;
                if head.starts_with("GET /global/health") {
                    if head.to_ascii_lowercase().contains("authorization: basic ") {
                        respond(
                            &mut socket,
                            "200 OK",
                            "application/json",
                            r#"{"healthy":true}"#,
                        )
                        .await;
                    } else {
                        respond(
                            &mut socket,
                            "401 Unauthorized",
                            "text/plain",
                            "unauthorized",
                        )
                        .await;
                    }
                } else {
                    // 1.17+ serves a v2-looking session list on /api/session.
                    respond(
                        &mut socket,
                        "200 OK",
                        "application/json",
                        r#"{"data":[],"cursor":null}"#,
                    )
                    .await;
                }
            }
        });

        assert_eq!(probe(&origin, "pw").await, Some(ApiFlavor::V1));
        let first = seen_rx.try_recv().expect("probe request");
        assert!(first.starts_with("GET /global/health"), "{first}");
        assert!(
            first.to_ascii_lowercase().contains("authorization: basic "),
            "{first}"
        );
        server.abort();
    }

    #[tokio::test]
    async fn discovery_adopts_an_anonymous_v1_without_sending_auth() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let head = read_head(&mut socket).await;
            respond(
                &mut socket,
                "200 OK",
                "application/json",
                r#"{"healthy":true}"#,
            )
            .await;
            head
        });
        let handle = ensure_server(&OpencodeServerState::default(), "unused", port)
            .await
            .unwrap();
        assert_eq!(handle.api, ApiFlavor::V1);
        assert!(handle.auth.is_none());
        assert!(!server
            .await
            .unwrap()
            .to_ascii_lowercase()
            .contains("authorization:"));
    }

    #[tokio::test]
    async fn v2_probe_rejects_an_html_session_response() {
        use tokio::net::TcpListener;

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = read_head(&mut socket).await;
            respond(&mut socket, "200 OK", "text/html", "<html></html>").await;
        });

        assert!(!healthy_v2(&origin, "pw").await);
        server.await.unwrap();
    }
}
