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

use std::future::Future;
use std::path::Path;
use std::process::Stdio;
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
    // The last job handle owns the entire process tree, including npm shims.
    #[cfg(windows)]
    job: Option<Arc<crate::engine::job::KillOnCloseJob>>,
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

    fn requires_stop(&self, selected: &Path) -> bool {
        let cached = lock(&self.cached);
        let Some(managed) = cached.as_ref().and_then(|s| s.managed.as_ref()) else {
            return false;
        };
        let bin = Path::new(&managed.bin);
        resolve::paths_equal(bin, selected)
            || crate::cli_lifecycle::same_npm_installation("opencode", bin, selected)
            || matches!(
                (dunce::canonicalize(bin), dunce::canonicalize(selected)),
                (Ok(a), Ok(b)) if a == b
            )
    }

    pub(crate) fn update_requires_stop(&self, selected: &Path) -> Result<bool, String> {
        let _exclusive = self.try_update()?;
        Ok(self.requires_stop(selected))
    }

    pub(crate) async fn with_idle_update<T, F>(
        &self,
        selected: &Path,
        allow_stop: bool,
        update: F,
    ) -> Result<T, String>
    where
        F: Future<Output = Result<T, String>>,
    {
        let _exclusive = self.try_update()?;
        // A turn may have started a server since the confirmation was shown.
        if !self.requires_stop(selected) {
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
        managed.terminate();
        let stopped = managed.wait_for_exit().await;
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
    if let Some(server) = lock(&state.cached).as_ref() {
        return Ok(server.handle.clone());
    }
    let _serialize = state.ensure.lock().await;
    if let Some(server) = lock(&state.cached).as_ref() {
        return Ok(server.handle.clone());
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
        spawn_managed(resolve::resolve_launchable_cli_binary(bin)).await?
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
mod tests {
    use super::*;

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
    async fn managed_server_requires_matching_consent_and_recovers_after_failed_install() {
        let dir = std::env::temp_dir().join(format!("ccgui-oc-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let bin = dir.join("opencode.cmd");
        std::fs::write(&bin, "@echo off\r\nnode \"%~dp0server.cjs\" %*\r\n").unwrap();
        std::fs::write(
            dir.join("server.cjs"),
            r#"
const port = Number(process.argv[process.argv.indexOf('--port') + 1]);
require('http').createServer((req, res) => {
  res.setHeader('Content-Type', 'application/json');
  res.end(JSON.stringify({healthy: true}));
}).listen(port, '127.0.0.1');
"#,
        )
        .unwrap();
        let state = OpencodeServerState::default();
        let running = spawn_managed(bin.to_string_lossy().into_owned())
            .await
            .unwrap();
        let original_port = running.managed.as_ref().unwrap().port;
        *lock(&state.cached) = Some(running);
        let other = dir.join("other.cmd");
        assert_eq!(state.update_requires_stop(&other), Ok(false));
        assert_eq!(
            state.with_idle_update(&other, true, async { Ok(()) }).await,
            Ok(())
        );
        assert_eq!(state.update_requires_stop(&bin), Ok(true));
        assert_eq!(
            state
                .with_idle_update(&bin, false, async { Ok(()) })
                .await
                .unwrap_err(),
            "CLI_PLAN_CHANGED"
        );
        assert!(tokio::net::TcpStream::connect(("127.0.0.1", original_port))
            .await
            .is_ok());
        let result = state
            .with_idle_update(&bin, true, async {
                assert_eq!(state.try_begin_turn().unwrap_err(), "OPENCODE_UPDATING");
                assert!(tokio::net::TcpStream::connect(("127.0.0.1", original_port))
                    .await
                    .is_err());
                Err::<(), _>("CLI_VERIFY_FAILED".into())
            })
            .await;
        assert_eq!(result.unwrap_err(), "CLI_VERIFY_FAILED");
        assert_eq!(state.update_requires_stop(&bin), Ok(true));
        let restored = ensure_server(&state, "unused", 0).await.unwrap();
        assert!(healthy_v1(&restored.origin, restored.auth.as_deref()).await);

        let result = state
            .with_idle_update(&bin, true, async {
                std::fs::write(&bin, "@exit /b 1\r\n").unwrap();
                Err::<(), _>("CLI_INSTALL_FAILED".into())
            })
            .await;
        assert_eq!(
            result.unwrap_err(),
            "CLI_INSTALL_FAILED\nOPENCODE_RESTORE_FAILED"
        );
        assert_eq!(state.update_requires_stop(&bin), Ok(false));
        assert!(lock(&state.cached).is_none());
        std::fs::remove_dir_all(dir).unwrap();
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
