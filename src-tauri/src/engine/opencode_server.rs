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

use std::process::Stdio;
#[cfg(windows)]
use std::sync::Arc;
use std::sync::Mutex;

use serde_json::{json, Value};
use tokio::process::Child;
use tokio::time::{sleep, Duration, Instant};

use crate::engine::{command_for_binary, resolve};

pub(crate) const DEFAULT_PORT: u16 = 4096;
const SPAWN_POLL_INTERVAL: Duration = Duration::from_millis(250);
const SPAWN_READY_TIMEOUT: Duration = Duration::from_secs(20);
const HEALTH_TIMEOUT: Duration = Duration::from_secs(3);

/// Which HTTP surface the running server speaks. OpenCode 1.x exposed the
/// unscoped routes (`/global/health`, `/session`, `/event`) without auth.
/// OpenCode 2.x serves the v2 API under `/api/*` and, since 2.4, requires a
/// Basic-auth password supplied through `OPENCODE_PASSWORD`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ApiFlavor {
    V1,
    V2,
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
    /// Basic-auth password for v2 (`None` for v1 and adopted v1 servers).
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
        let client = reqwest::Client::builder()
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
        let client = reqwest::Client::builder()
            .build()
            .map_err(|e| e.to_string())?;
        let mut request = client.get(format!("{}{path}", self.origin));
        if let Some(auth) = self.auth.as_deref() {
            request = request.basic_auth("opencode", Some(auth));
        }
        Ok(request)
    }

    /// One request, returning the raw response. `directory` is routed as the
    /// v1 query parameter; v2 addresses sessions by id and only takes the
    /// location when creating a session.
    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        directory: Option<&str>,
        body: Option<Value>,
    ) -> Result<reqwest::Response, String> {
        let mut request = self.request(method, path, Duration::from_secs(10))?;
        if self.api == ApiFlavor::V1 {
            if let Some(directory) = directory {
                request = request.query(&[("directory", directory)]);
            }
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        request.send().await.map_err(|e| format!("{e}"))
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
    /// Resolved endpoint once ensure succeeded (adopted or spawned).
    origin: Mutex<Option<ServerHandle>>,
    /// The child we spawned; `None` when adopted.
    spawned: Mutex<Option<Child>>,
    /// Kill-on-close job owning the spawned tree. MUST live as long as the
    /// server itself: dropping it (e.g. as a local in `ensure_server`) makes
    /// the kernel sweep the freshly spawned tree the moment ensure returns,
    /// so the session POST that follows hits a dead port.
    #[cfg(windows)]
    job: Mutex<Option<Arc<crate::engine::job::KillOnCloseJob>>>,
    /// Serializes ensure so concurrent sends never spawn twice.
    ensure: tokio::sync::Mutex<()>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl OpencodeServerState {
    /// Kill only the server we spawned (app exit). Adopted servers survive.
    pub fn kill_spawned(&self) {
        let child = lock(&self.spawned).take();
        if let Some(mut child) = child {
            if let Some(pid) = child.id() {
                crate::engine::kill_process_group(pid);
            }
            let _ = child.start_kill();
        }
        // Release the job last: closing the last handle sweeps any survivor
        // of the tree, which is the same end state as the kills above.
        #[cfg(windows)]
        {
            *lock(&self.job) = None;
        }
        *lock(&self.origin) = None;
    }
}

/// OpenCode 1.x: `GET /global/health` with a JSON `{"healthy":true}` body.
async fn healthy_v1(origin: &str) -> bool {
    let Ok(client) = reqwest::Client::builder().timeout(HEALTH_TIMEOUT).build() else {
        return false;
    };
    let Ok(response) = client.get(format!("{origin}/global/health")).send().await else {
        return false;
    };
    response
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
    let Ok(client) = reqwest::Client::builder().timeout(HEALTH_TIMEOUT).build() else {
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
}

/// Probe both generations. v1 is preferred because its route is unambiguous;
/// v2 requires a known password (ours for a spawned server, or the user's
/// `OPENCODE_PASSWORD` for adoption).
async fn probe(origin: &str, auth: Option<&str>) -> Option<ApiFlavor> {
    if healthy_v1(origin).await {
        return Some(ApiFlavor::V1);
    }
    if let Some(auth) = auth {
        if healthy_v2(origin, auth).await {
            return Some(ApiFlavor::V2);
        }
    }
    None
}

fn env_password() -> Option<String> {
    ["OPENCODE_PASSWORD", "OPENCODE_SERVER_PASSWORD"]
        .into_iter()
        .find_map(|key| std::env::var(key).ok().filter(|value| !value.is_empty()))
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
    if let Some(origin) = lock(&state.origin).clone() {
        return Ok(origin);
    }
    let _serialize = state.ensure.lock().await;
    if let Some(origin) = lock(&state.origin).clone() {
        return Ok(origin);
    }

    let default_origin = format!("http://127.0.0.1:{probe_port}");
    let adopted_password = env_password();
    if let Some(api) = probe(&default_origin, adopted_password.as_deref()).await {
        let handle = ServerHandle {
            origin: default_origin,
            api,
            auth: if api == ApiFlavor::V2 {
                adopted_password
            } else {
                None
            },
        };
        *lock(&state.origin) = Some(handle.clone());
        return Ok(handle);
    }

    let resolved = resolve::resolve_launchable_cli_binary(bin);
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
    // v2 reads OPENCODE_PASSWORD (and its historical alias); v1 ignores both.
    command
        .env("OPENCODE_PASSWORD", &password)
        .env("OPENCODE_SERVER_PASSWORD", &password);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    crate::engine::hide_console(&mut command);
    let mut child = command.spawn().map_err(|e| {
        format!("无法启动 opencode serve（{resolved}）：{e}。请确认已安装 opencode。")
    })?;
    #[cfg(windows)]
    let tree_guard = crate::engine::job::assign_kill_on_close(&child);

    let deadline = Instant::now() + SPAWN_READY_TIMEOUT;
    loop {
        if let Some(api) = probe(&origin, Some(&password)).await {
            *lock(&state.spawned) = Some(child);
            // Hand the job guard to the server state: it must outlive this
            // function. Dropping it here would sweep the tree immediately.
            #[cfg(windows)]
            {
                *lock(&state.job) = tree_guard;
            }
            let handle = ServerHandle {
                origin,
                api,
                auth: if api == ApiFlavor::V2 {
                    Some(password)
                } else {
                    None
                },
            };
            *lock(&state.origin) = Some(handle.clone());
            return Ok(handle);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                return Err(format!(
                    "opencode serve 启动后立即退出（{status}）。请检查 opencode 安装。"
                ));
            }
            Ok(None) => {}
            Err(e) => return Err(format!("opencode serve 状态异常:{e}")),
        }
        if Instant::now() >= deadline {
            if let Some(pid) = child.id() {
                crate::engine::kill_process_group(pid);
            }
            let _ = child.start_kill();
            return Err("opencode serve 启动超时(20s 未通过健康检查)".to_string());
        }
        sleep(SPAWN_POLL_INTERVAL).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
