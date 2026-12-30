//! Generic plugin capability egress: the host-side grant checks for the
//! `network:` and `exec:` manifest permissions. Each command re-reads
//! plugins.json and checks the plugin's declared grants before doing
//! anything.
//!
//! Trust model (aligned with src/features/plugins/runtime/hardening.ts):
//! plugin JS runs in the main webview, where the __TAURI_INTERNALS__
//! wrapping is best-effort — a malicious plugin could invoke these commands
//! directly with a forged plugin_id. The checks here are therefore the
//! DX/accident gate and the surface marketplace review audits; the hard
//! boundary is install-time review, quarantine/uninstall, and lifecycle
//! tracking, not anything enforceable in-process.
//!
//! Grant syntax (shape-validated at install time in plugins/manifest.rs via
//! [`is_valid_network_grant`]/[`is_valid_exec_grant`];
//! packages/plugin-sdk/spec/permissions.json is the single source of truth —
//! the SDK, this module's spec-vector tests, and the template's
//! validate-manifest.mjs all run its vectors):
//! - `network:<host>`            any port
//! - `network:<host>:<port>`     single port
//! - `network:<host>:<a>-<b>`    inclusive port range
//!   host = `[A-Za-z0-9.-]+`, exact match, case-insensitive, no wildcards,
//!   and a grant for a domain never implies its subdomains. `network:none`
//!   is a base permission (KNOWN_PERMISSIONS) and grants nothing.
//! - `exec:<bin>`  bare binary name (`^[A-Za-z0-9._-]+$`, no path
//!   separators), exact match. Resolution goes through
//!   `engine::resolve::find_cli_binary` (PATH + well-known install dirs,
//!   Windows shim upgrades).
//!
//! `plugin_exec_spawn` additionally takes a `lifecycle` argument. The
//! default, `"detached"`, drops the child handle on purpose so the process
//! outlives the host (usage-stats' tokentracker service depends on that
//! fire-and-forget semantic — do not change it). `"plugin"` instead
//! registers the handle in TRACKED_CHILDREN under the plugin id, and the
//! host kills those processes when the plugin is disabled or uninstalled
//! (plugins.rs hooks), when `plugin_exec_kill` runs, or when the app exits
//! (lib.rs window-destroyed hook).

use serde::Serialize;
use std::collections::HashMap;
#[cfg(windows)]
use std::sync::Arc;
use std::sync::LazyLock;
use std::time::Duration;
use tauri::Manager;

use parking_lot::Mutex;

use crate::engine::resolve::{command_for_binary, find_cli_binary, merge_cli_search_path};

const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const HTTP_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Response body cap for plugin_http_request (returned as text; JSON not
/// required).
const MAX_RESPONSE_BODY_BYTES: usize = 8 * 1024 * 1024;
/// Per-stream capture cap for plugin_exec_run.
const MAX_OUTPUT_BYTES: usize = 64 * 1024;
const DEFAULT_EXEC_TIMEOUT_MS: u64 = 30_000;
const MAX_EXEC_TIMEOUT_MS: u64 = 300_000;
/// One shared client for plugin_http_request: building one per call wasted
/// a connection pool per request.
/// Redirects are NOT followed by reqwest: the network grant is only checked
/// for the URL the plugin passed, so an auto-followed 307/308 could carry the
/// request body to any host. plugin_http_request follows them itself and
/// re-checks the grant on every hop (same contract as plugins::assets).
static HTTP_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .connect_timeout(HTTP_CONNECT_TIMEOUT)
        .timeout(HTTP_REQUEST_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("HTTP client builds from static config")
});
/// Same bound reqwest's default policy uses.
const MAX_HTTP_REDIRECTS: usize = 10;

// ── grant parsing / matching ────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PortSpec {
    Any,
    Single(u16),
    Range(u16, u16),
}

fn parse_port_spec(part: &str) -> Option<PortSpec> {
    // Ports are 1..=65535 (0 is not a usable service port; u16 parse already
    // rejects >65535) — mirrors the SDK's networkGrantAllows.
    let parse_port = |s: &str| -> Option<u16> { s.parse::<u16>().ok().filter(|p| *p > 0) };
    if let Some((a, b)) = part.split_once('-') {
        let a = parse_port(a)?;
        let b = parse_port(b)?;
        if a > b {
            return None;
        }
        Some(PortSpec::Range(a, b))
    } else {
        Some(PortSpec::Single(parse_port(part)?))
    }
}

fn is_valid_host(host: &str) -> bool {
    !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

fn is_valid_bin_name(bin: &str) -> bool {
    !bin.is_empty()
        && bin
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
}

/// Parse `network:<host>[:<port>|<a>-<b>]` into (lowercased host, ports).
/// `network:none` is a base permission handled by KNOWN_PERMISSIONS and
/// deliberately never parses as a grant here.
fn parse_network_grant(permission: &str) -> Option<(String, PortSpec)> {
    let rest = permission.strip_prefix("network:")?;
    if rest == "none" {
        return None;
    }
    // The host charset excludes ':', so the first ':' cleanly separates it
    // from the port part.
    let (host, ports) = match rest.split_once(':') {
        Some((host, port_part)) => (host, parse_port_spec(port_part)?),
        None => (rest, PortSpec::Any),
    };
    if !is_valid_host(host) {
        return None;
    }
    Some((host.to_ascii_lowercase(), ports))
}

/// Install-time shape check for `network:` permissions (plugins.rs).
pub(crate) fn is_valid_network_grant(permission: &str) -> bool {
    parse_network_grant(permission).is_some()
}

/// Install-time shape check for `exec:` permissions (plugins.rs).
pub(crate) fn is_valid_exec_grant(permission: &str) -> bool {
    permission
        .strip_prefix("exec:")
        .is_some_and(is_valid_bin_name)
}

/// Does any `network:` grant cover `host` (exact, case-insensitive) at
/// `port`? A grant without a port covers any port; single-port and range
/// grants need an exact/in-range match.
pub(crate) fn network_grant_allows(grants: &[String], host: &str, port: Option<u16>) -> bool {
    let host = host.to_ascii_lowercase();
    grants.iter().any(|grant| {
        let Some((grant_host, ports)) = parse_network_grant(grant) else {
            return false;
        };
        grant_host == host
            && match ports {
                PortSpec::Any => true,
                PortSpec::Single(p) => port == Some(p),
                PortSpec::Range(a, b) => port.is_some_and(|p| (a..=b).contains(&p)),
            }
    })
}

/// Does any `exec:` grant name exactly `bin`?
pub(crate) fn exec_grant_allows(grants: &[String], bin: &str) -> bool {
    grants
        .iter()
        .any(|grant| grant.strip_prefix("exec:") == Some(bin))
}

// ── server-side gates ───────────────────────────────────────────────────────

fn require_enabled(plugin_id: &str, enabled: bool) -> Result<(), String> {
    if enabled {
        Ok(())
    } else {
        Err(format!("{plugin_id}: plugin is disabled"))
    }
}

fn require_network_grant(
    grants: &[String],
    plugin_id: &str,
    host: &str,
    port: Option<u16>,
) -> Result<(), String> {
    if network_grant_allows(grants, host, port) {
        Ok(())
    } else {
        Err(format!(
            "{plugin_id}: missing network grant for {host}:{}",
            port.map(|p| p.to_string())
                .unwrap_or_else(|| "*".to_string())
        ))
    }
}

fn require_exec_grant(grants: &[String], plugin_id: &str, bin: &str) -> Result<(), String> {
    if exec_grant_allows(grants, bin) {
        Ok(())
    } else {
        Err(format!("{plugin_id}: missing exec grant exec:{bin}"))
    }
}

fn require_agent_grant(grants: &[String], plugin_id: &str) -> Result<(), String> {
    if grants.iter().any(|g| g == "agent") {
        Ok(())
    } else {
        Err(format!("{plugin_id}: missing agent grant"))
    }
}

/// 插件只能中断自己启动的 run：run id 内嵌属主前缀（见 plugin_agent_start）。
fn plugin_owns_run_id(plugin_id: &str, run_id: &str) -> bool {
    run_id.starts_with(&format!("pa-{plugin_id}-"))
}

fn plugin_agent_run_id(plugin_id: &str, request_id: Option<&str>) -> Result<String, String> {
    let request_id = match request_id {
        Some(value) if value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit()) => {
            value.to_string()
        }
        Some(_) => {
            return Err("requestId must contain exactly 32 ASCII hexadecimal characters".into())
        }
        None => uuid::Uuid::new_v4().simple().to_string(),
    };
    Ok(format!("pa-{plugin_id}-{request_id}"))
}

/// 插件 agent 轮次（manifest 权限 `agent`）：经宿主引擎管线拉起一个 agent
/// 进程——渠道注入、事件流、进程注册与聊天发送完全同构。事件走独立的
/// `plugin-agent://event` 流；桌面专属，与 exec 系列一样不进 web dispatch。
#[tauri::command]
pub(crate) async fn plugin_agent_start(
    app: tauri::AppHandle,
    plugin_id: String,
    engine: String,
    prompt: String,
    workspace_path: String,
    model: Option<String>,
    provider_id: Option<String>,
    session_id: Option<String>,
    read_only: Option<bool>,
    request_id: Option<String>,
) -> Result<crate::engine::SendResult, String> {
    let grants = load_grants(&plugin_id)?;
    require_agent_grant(&grants, &plugin_id)?;
    let state = app.state::<crate::AppState>();
    // run id 内嵌插件 id（pa-<id>-<32hex>）：前端按此前缀把事件路由回
    // 属主插件；字符集 [A-Za-z0-9-_]、长度 ≤128 由插件 id 自身约束保证。
    let run_id = plugin_agent_run_id(&plugin_id, request_id.as_deref())?;
    crate::engine::plugin_agent_send(
        state.inner(),
        engine,
        workspace_path,
        session_id,
        prompt,
        model,
        provider_id,
        run_id,
        read_only,
    )
    .await
}

#[tauri::command]
pub(crate) async fn plugin_agent_interrupt(
    app: tauri::AppHandle,
    plugin_id: String,
    run_id: String,
) -> Result<bool, String> {
    let grants = load_grants(&plugin_id)?;
    require_agent_grant(&grants, &plugin_id)?;
    if !plugin_owns_run_id(&plugin_id, &run_id) {
        return Err(format!(
            "{plugin_id}: run id {run_id:?} not owned by this plugin"
        ));
    }
    let state = app.state::<crate::AppState>();
    let registry = std::sync::Arc::clone(&state.processes);
    tauri::async_runtime::spawn_blocking(move || registry.kill(&run_id))
        .await
        .map_err(|e| e.to_string())
}

/// Shared gate for all three commands: the plugin must be installed and
/// enabled; its declared permissions come back for the caller's grant check.
fn load_grants(plugin_id: &str) -> Result<Vec<String>, String> {
    let (enabled, permissions) = crate::plugins::plugin_enabled_permissions(plugin_id)?;
    require_enabled(plugin_id, enabled)?;
    Ok(permissions)
}

/// Shape + grant + resolution for both exec commands. Returns the resolved
/// binary path string for `command_for_binary`.
fn resolve_granted_bin(plugin_id: &str, grants: &[String], bin: &str) -> Result<String, String> {
    if !is_valid_bin_name(bin) {
        return Err(format!("{plugin_id}: invalid binary name {bin:?}"));
    }
    require_exec_grant(grants, plugin_id, bin)?;
    let path = find_cli_binary(bin, None)
        .ok_or_else(|| format!("{plugin_id}: binary not found on PATH: {bin}"))?;
    Ok(path.to_string_lossy().to_string())
}
/// Plugin-supplied PATH from an exec env map, extracted before `envs`
/// consumes it so the CLI search dirs are appended after it instead of
/// replacing it. Windows env keys are case-insensitive (std Command treats
/// them so); Unix `PATH` is exact-case, a lowercase `path` is another var.
fn plugin_env_path(env: &HashMap<String, String>) -> Option<std::ffi::OsString> {
    #[cfg(windows)]
    let value = env
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("PATH"))
        .map(|(_, value)| value);
    #[cfg(not(windows))]
    let value = env.get("PATH");
    value.map(std::ffi::OsString::from)
}

// ── lifecycle-tracked children ──────────────────────────────────────────────

/// How a spawned child relates to the host's lifetime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lifecycle {
    /// Fire-and-forget: the handle is dropped and the process outlives the
    /// host. The default, and the only behavior detached services may rely
    /// on (see module docs).
    Detached,
    /// Host-managed: the handle is registered under the plugin id and killed
    /// on disable/uninstall/plugin_exec_kill/app exit.
    Plugin,
}

fn parse_lifecycle(plugin_id: &str, lifecycle: Option<&str>) -> Result<Lifecycle, String> {
    match lifecycle {
        None | Some("detached") => Ok(Lifecycle::Detached),
        Some("plugin") => Ok(Lifecycle::Plugin),
        Some(other) => Err(format!(
            "{plugin_id}: invalid lifecycle {other:?} (expected \"detached\" or \"plugin\")"
        )),
    }
}

/// Child handles from `plugin_exec_spawn` with `lifecycle: "plugin"`, keyed
/// by plugin id. Detached spawns never land here. Only children a plugin
/// spawned itself are reachable through its id, so no entry in this map can
/// ever be used to kill another plugin's (or the host's) processes.
struct TrackedChild {
    child: tokio::process::Child,
    /// Kill-on-close job guard (Windows): dropping the entry closes the job
    /// and the kernel sweeps grandchildren the start_kill tree walk missed.
    #[cfg(windows)]
    _tree_guard: Option<Arc<crate::engine::job::KillOnCloseJob>>,
}

static TRACKED_CHILDREN: LazyLock<Mutex<HashMap<String, Vec<TrackedChild>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn tracked_children() -> &'static Mutex<HashMap<String, Vec<TrackedChild>>> {
    &TRACKED_CHILDREN
}

pub(crate) fn register_tracked_child(plugin_id: &str, child: tokio::process::Child) {
    #[cfg(windows)]
    let tree_guard = crate::engine::job::assign_kill_on_close(&child);
    let mut registry = tracked_children().lock();
    let children = registry.entry(plugin_id.to_string()).or_default();
    // Prune dead handles before pushing: a plugin that respawns a child in
    // a loop would otherwise accumulate one entry per spawn until an
    // explicit kill/disable/uninstall/exit. try_wait reaps the zombie as a
    // side effect; an error means the handle can no longer be waited on, so
    // treat it as exited too. Pruning drops the entry — its job guard then
    // sweeps any orphaned grandchildren of that dead child.
    children.retain_mut(|entry| matches!(entry.child.try_wait(), Ok(None)));
    children.push(TrackedChild {
        child,
        #[cfg(windows)]
        _tree_guard: tree_guard,
    });
}

/// Remove every tracked child of `plugin_id` and SIGKILL each one, returning
/// how many were signalled. Uses start_kill (synchronous), so the same
/// helper serves the async plugin_exec_kill command and the sync
/// disable/uninstall/exit hooks; the tokio runtime reaps the orphans. Same
/// SIGKILL semantics as plugin_exec_run's kill_on_drop.
pub(crate) fn kill_tracked_children(plugin_id: &str) -> usize {
    let children = tracked_children()
        .lock()
        .remove(plugin_id)
        .unwrap_or_default();
    let killed = children.len();
    for mut entry in children {
        let _ = entry.child.start_kill();
        // Entry drops here: on Windows its job guard sweeps the whole tree.
    }
    killed
}

/// SIGKILL every tracked child of every plugin. Called from the lib.rs
/// window-destroyed hook so `lifecycle: "plugin"` services don't outlive
/// the host.
pub(crate) fn kill_all_tracked_children() {
    let mut registry = tracked_children().lock();
    for (_, children) in registry.drain() {
        for mut entry in children {
            let _ = entry.child.start_kill();
        }
    }
}

/// Test-only stand-in for a plugin-spawned service: a process that stays
/// alive until killed.
#[cfg(test)]
pub(crate) fn spawn_test_sleeper() -> tokio::process::Child {
    #[cfg(unix)]
    let mut command = {
        let mut command = tokio::process::Command::new("sleep");
        command.arg("60");
        command
    };
    #[cfg(windows)]
    let mut command = {
        let mut command = tokio::process::Command::new("cmd");
        command.args(["/c", "ping", "-n", "60", "127.0.0.1"]);
        command
    };
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("sleeper spawn")
}

// ── commands ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PluginHttpResponse {
    status: u16,
    body: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PluginExecRunResult {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PluginExecKillResult {
    killed: usize,
}

fn parse_http_method(method: &str) -> Result<reqwest::Method, String> {
    match method.trim().to_ascii_uppercase().as_str() {
        "GET" => Ok(reqwest::Method::GET),
        "POST" => Ok(reqwest::Method::POST),
        "PUT" => Ok(reqwest::Method::PUT),
        "PATCH" => Ok(reqwest::Method::PATCH),
        "DELETE" => Ok(reqwest::Method::DELETE),
        "HEAD" => Ok(reqwest::Method::HEAD),
        other => Err(format!("method not allowed: {other}")),
    }
}

/// Read a response body as text, enforcing the 8MB cap on both the declared
/// length and the bytes actually received.
async fn read_body_capped(mut response: reqwest::Response) -> Result<String, String> {
    let limit = MAX_RESPONSE_BODY_BYTES as u64;
    if response.content_length().is_some_and(|len| len > limit) {
        return Err("response body exceeds the 8MB limit".to_string());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("Failed to read response body: {error}"))?
    {
        if bytes.len() + chunk.len() > MAX_RESPONSE_BODY_BYTES {
            return Err("response body exceeds the 8MB limit".to_string());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Read one child stream with a hard memory bound: keep the first
/// MAX_OUTPUT_BYTES + 1 bytes, then drain (discard) the rest so the child
/// never blocks on a full pipe. wait_with_output buffered unboundedly, so a
/// chatty process could OOM the host before truncate_output ever ran.
async fn read_stream_capped(pipe: impl tokio::io::AsyncRead + Unpin) -> std::io::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let mut taken = pipe.take((MAX_OUTPUT_BYTES + 1) as u64);
    let mut buf = Vec::new();
    taken.read_to_end(&mut buf).await?;
    tokio::io::copy(&mut taken.into_inner(), &mut tokio::io::sink()).await?;
    Ok(buf)
}

fn truncate_output(bytes: &[u8]) -> String {
    let slice = if bytes.len() > MAX_OUTPUT_BYTES {
        &bytes[..MAX_OUTPUT_BYTES]
    } else {
        bytes
    };
    String::from_utf8_lossy(slice).into_owned()
}

/// Proxied HTTP request for plugins (bypasses webview CORS). The URL's
/// host+port must be covered by one of the plugin's `network:` grants.
/// Non-2xx responses are NOT errors here — status and body are returned and
/// the plugin decides.
#[tauri::command]
pub(crate) async fn plugin_http_request(
    plugin_id: String,
    method: String,
    url: String,
    headers: Option<HashMap<String, String>>,
    body: Option<String>,
) -> Result<PluginHttpResponse, String> {
    let grants = load_grants(&plugin_id)?;
    let call = HttpCall {
        method: parse_http_method(&method)?,
        url: reqwest::Url::parse(url.trim())
            .map_err(|error| format!("{plugin_id}: invalid url: {error}"))?,
        headers: header_map(headers),
        body,
    };
    // One budget for the whole redirect chain, as reqwest's own timeout was.
    tokio::time::timeout(
        HTTP_REQUEST_TIMEOUT,
        follow_redirects(&HTTP_CLIENT, &grants, &plugin_id, call),
    )
    .await
    .map_err(|_| format!("{plugin_id}: request timed out"))?
}

struct HttpCall {
    method: reqwest::Method,
    url: reqwest::Url,
    headers: reqwest::header::HeaderMap,
    body: Option<String>,
}

/// Sends `call`, following up to MAX_HTTP_REDIRECTS redirects itself so every
/// hop passes the scheme / userinfo / network-grant gate before any byte is
/// sent there. Errors never echo URLs (they may carry tokens).
async fn follow_redirects(
    client: &reqwest::Client,
    grants: &[String],
    plugin_id: &str,
    call: HttpCall,
) -> Result<PluginHttpResponse, String> {
    let HttpCall {
        mut method,
        mut url,
        mut headers,
        mut body,
    } = call;
    authorize_http_url(grants, plugin_id, &url)?;
    for hop in 0..=MAX_HTTP_REDIRECTS {
        if hop > 0 {
            authorize_redirect(grants, plugin_id, &url)?;
        }
        let mut request = client
            .request(method.clone(), url.clone())
            .headers(headers.clone());
        if let Some(body) = body.clone() {
            request = request.body(body);
        }
        let response = request
            .send()
            .await
            .map_err(|error| format!("{plugin_id}: request failed: {}", error.without_url()))?;
        let status = response.status().as_u16();
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| std::str::from_utf8(value.as_bytes()).ok());
        let Some(next) = redirect_hop(status, location, &url, &method) else {
            let body = read_body_capped(response).await?;
            return Ok(PluginHttpResponse { status, body });
        };
        if hop == MAX_HTTP_REDIRECTS {
            break;
        }
        headers = headers_for_hop(&headers, &url, &next.url, next.keep_body);
        if !next.keep_body {
            body = None;
        }
        url = next.url;
        method = next.method;
    }
    Err(format!("{plugin_id}: too many redirects"))
}

/// Gate for the URL the plugin passed: scheme + network grant. Shares its
/// rules with the SDK's networkGrantAllows (spec/permissions.json vectors).
fn authorize_http_url(
    grants: &[String],
    plugin_id: &str,
    url: &reqwest::Url,
) -> Result<(), String> {
    match url.scheme() {
        "http" | "https" => {}
        scheme => return Err(format!("{plugin_id}: url scheme not allowed: {scheme}")),
    }
    let host = url
        .host_str()
        .ok_or_else(|| format!("{plugin_id}: url has no host"))?;
    require_network_grant(grants, plugin_id, host, url.port_or_known_default())
}

/// Gate for a redirect target the server chose. Messages name the hop as a
/// redirect (host:port only) so plugin authors can tell why it failed.
fn authorize_redirect(
    grants: &[String],
    plugin_id: &str,
    url: &reqwest::Url,
) -> Result<(), String> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!(
            "{plugin_id}: redirect to unsupported scheme: {}",
            url.scheme()
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!("{plugin_id}: redirect target carries credentials"));
    }
    let host = url
        .host_str()
        .ok_or_else(|| format!("{plugin_id}: redirect target has no host"))?;
    let port = url.port_or_known_default();
    if network_grant_allows(grants, host, port) {
        return Ok(());
    }
    Err(format!(
        "{plugin_id}: redirect to {host}:{} is not covered by a network grant",
        port.map(|p| p.to_string())
            .unwrap_or_else(|| "*".to_string())
    ))
}

fn header_map(headers: Option<HashMap<String, String>>) -> reqwest::header::HeaderMap {
    let mut map = reqwest::header::HeaderMap::new();
    for (name, value) in headers.unwrap_or_default() {
        let Ok(name) = reqwest::header::HeaderName::from_bytes(name.as_bytes()) else {
            continue;
        };
        let Ok(value) = reqwest::header::HeaderValue::from_str(&value) else {
            continue;
        };
        // append, not insert: "X-Tag" and "x-tag" both go out, as before.
        map.append(name, value);
    }
    map
}

struct RedirectHop {
    url: reqwest::Url,
    method: reqwest::Method,
    keep_body: bool,
}

/// Next hop for a 3xx with Location, following browser method rules:
/// 307/308 keep method and body; 303 (and 301/302 for POST) become GET
/// without a body. The target's scheme is checked by authorize_redirect.
fn redirect_hop(
    status: u16,
    location: Option<&str>,
    current: &reqwest::Url,
    method: &reqwest::Method,
) -> Option<RedirectHop> {
    if !matches!(status, 301 | 302 | 303 | 307 | 308) {
        return None;
    }
    let url = current.join(location?).ok()?;
    let to_get = status == 303 || (matches!(status, 301 | 302) && *method == reqwest::Method::POST);
    if to_get {
        let method = if *method == reqwest::Method::HEAD {
            reqwest::Method::HEAD
        } else {
            reqwest::Method::GET
        };
        return Some(RedirectHop {
            url,
            method,
            keep_body: false,
        });
    }
    Some(RedirectHop {
        url,
        method: method.clone(),
        keep_body: true,
    })
}

/// Headers for the next hop: credentials never cross origins, and body
/// headers go away together with the body.
fn headers_for_hop(
    headers: &reqwest::header::HeaderMap,
    from: &reqwest::Url,
    to: &reqwest::Url,
    keep_body: bool,
) -> reqwest::header::HeaderMap {
    use reqwest::header;
    let mut next = headers.clone();
    if from.origin() != to.origin() {
        for name in [
            header::AUTHORIZATION,
            header::COOKIE,
            header::PROXY_AUTHORIZATION,
        ] {
            next.remove(name);
        }
    }
    if !keep_body {
        for name in [
            header::CONTENT_TYPE,
            header::CONTENT_LENGTH,
            header::CONTENT_ENCODING,
            header::TRANSFER_ENCODING,
        ] {
            next.remove(name);
        }
    }
    next
}

/// Grant gate for `plugin_add_workspace`, pure for tests: base permission
/// `host:workspace`; meta carrying a `wsl` key (remote execution steering)
/// additionally requires `host:workspace:remote`.
fn require_workspace_grants(
    grants: &[String],
    plugin_id: &str,
    meta: Option<&serde_json::Value>,
) -> Result<(), String> {
    if !grants.iter().any(|p| p == "host:workspace") {
        return Err(format!("{plugin_id}: missing permission host:workspace"));
    }
    if let Some(m) = meta {
        if m.as_object().is_some_and(|o| o.contains_key("wsl"))
            && !grants.iter().any(|p| p == "host:workspace:remote")
        {
            return Err(format!(
                "{plugin_id}: meta.wsl requires permission host:workspace:remote"
            ));
        }
    }
    Ok(())
}

/// Plugin-scoped workspace registration (SDK `ctx.workspaces.add`). Server-side
/// counterpart of the JS permission gate in runtime/context.ts — a plugin that
/// bypasses the webview gate (direct IPC from an async continuation, see
/// hardening.ts) still lands here. `meta` carrying a `wsl` key steers engine
/// traffic over ssh to a plugin-named host (出站 + 远程执行导向), so it
/// requires the separate `host:workspace:remote` grant; the general
/// `add_workspace` command refuses `wsl` meta outright.
#[tauri::command]
pub(crate) async fn plugin_add_workspace(
    state: tauri::State<'_, crate::AppState>,
    plugin_id: String,
    path: String,
    meta: Option<serde_json::Value>,
) -> Result<crate::history::reader::Workspace, String> {
    let grants = load_grants(&plugin_id)?;
    require_workspace_grants(&grants, &plugin_id, meta.as_ref())?;
    // Plugins register ordinary (or remote-meta) workspaces only; the
    // worktree kind is host-UI territory and needs no plugin grant.
    let db = std::sync::Arc::clone(&state.db);
    let sink = std::sync::Arc::clone(&state.sink);
    tauri::async_runtime::spawn_blocking(move || {
        crate::history::reader::add_workspace_inner(&db, &sink, &path, meta, None, None)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Run a granted binary to completion, capturing stdout/stderr (64KB each).
/// `timeoutMs` defaults to 30s and is capped at 300s; a timed-out process is
/// killed (kill_on_drop) and reported as an error.
#[tauri::command]
pub(crate) async fn plugin_exec_run(
    plugin_id: String,
    bin: String,
    args: Vec<String>,
    env: Option<HashMap<String, String>>,
    timeout_ms: Option<u64>,
) -> Result<PluginExecRunResult, String> {
    let grants = load_grants(&plugin_id)?;
    let bin_path = resolve_granted_bin(&plugin_id, &grants, &bin)?;
    let timeout_ms = timeout_ms
        .unwrap_or(DEFAULT_EXEC_TIMEOUT_MS)
        .clamp(1, MAX_EXEC_TIMEOUT_MS);

    // tokio Commands are built from the std one so Windows .cmd/.bat
    // wrapping is identical in both worlds (same as engine::models probes).
    let mut command = tokio::process::Command::from(command_for_binary(&bin_path));
    command
        .args(&args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let plugin_path = env.as_ref().and_then(plugin_env_path);
    if let Some(env) = env {
        command.envs(env);
    }
    // After plugin env: shebang shims (`#!/usr/bin/env node`) need the same
    // search PATH find_cli_binary used, not a stale launchd PATH. A
    // plugin-supplied PATH keeps priority; the search dirs follow it.
    command.env("PATH", merge_cli_search_path(plugin_path.as_deref(), &bin_path));
    // Own process group (unix) so the timeout sweep below can take the
    // whole tree, not just the direct child.
    #[cfg(unix)]
    command.process_group(0);
    // Windows：别让控制台子进程弹出窗口/在 Windows Terminal 开选项卡（宿主其它 spawn 点
    // 都用了 hide_console，插件桥是唯一漏的；不加则插件每次 exec/spawn 都闪控制台）。
    #[cfg(windows)]
    crate::engine::hide_console(&mut command);

    let mut child = command
        .spawn()
        .map_err(|error| format!("{plugin_id}: failed to start {bin}: {error}"))?;
    // Only the unix group sweeps below need the pid; Windows takes the tree
    // through the kill-on-close job instead.
    #[cfg(unix)]
    let child_pid = child.id();
    // Kill-on-close job (Windows): sweeps grandchildren whenever this guard
    // drops — including the timeout path, where kill_on_drop only reaches
    // the direct child and an orphaned grandchild would escape taskkill.
    #[cfg(windows)]
    let tree_guard = crate::engine::job::assign_kill_on_close(&child);
    // Bounded streaming reads of both pipes at once, then wait — all under
    // the same timeout; a timeout drops the child and kill_on_drop fires.
    let stdout_pipe = child.stdout.take().expect("stdout is piped");
    let stderr_pipe = child.stderr.take().expect("stderr is piped");
    let run = async move {
        let (stdout, stderr) = tokio::join!(
            read_stream_capped(stdout_pipe),
            read_stream_capped(stderr_pipe),
        );
        let status = child.wait().await;
        (stdout, stderr, status)
    };
    let (stdout, stderr, status) =
        match tokio::time::timeout(Duration::from_millis(timeout_ms), run).await {
            Ok(result) => result,
            Err(_) => {
                // The dropped run future kill_on_drop-kills the direct child;
                // sweep the tree it may have orphaned before dying.
                #[cfg(unix)]
                if let Some(pid) = child_pid.filter(|p| *p != 0) {
                    crate::engine::kill_process_group(pid);
                }
                #[cfg(windows)]
                drop(tree_guard);
                return Err(format!("{plugin_id}: {bin} timed out after {timeout_ms}ms"));
            }
        };
    // Settle sweep (unix): the group is empty on a clean exit (ESRCH no-op);
    // anything left is an orphaned grandchild of the finished process.
    #[cfg(unix)]
    if let Some(pid) = child_pid.filter(|p| *p != 0) {
        crate::engine::kill_process_group(pid);
    }
    let stdout =
        stdout.map_err(|error| format!("{plugin_id}: failed to read {bin} stdout: {error}"))?;
    let stderr =
        stderr.map_err(|error| format!("{plugin_id}: failed to read {bin} stderr: {error}"))?;
    let status = status.map_err(|error| format!("{plugin_id}: failed to run {bin}: {error}"))?;

    Ok(PluginExecRunResult {
        code: status.code(),
        stdout: truncate_output(&stdout),
        stderr: truncate_output(&stderr),
    })
}

/// Spawn a granted binary. `lifecycle` defaults to "detached": the child
/// handle is dropped on purpose so the process keeps running after this
/// call and outlives the host. `lifecycle: "plugin"` registers the handle
/// under the plugin id instead, and the host kills the process when the
/// plugin is disabled or uninstalled, when plugin_exec_kill runs, or when
/// the app exits.
#[tauri::command]
pub(crate) async fn plugin_exec_spawn(
    plugin_id: String,
    bin: String,
    args: Vec<String>,
    env: Option<HashMap<String, String>>,
    lifecycle: Option<String>,
) -> Result<(), String> {
    let grants = load_grants(&plugin_id)?;
    let bin_path = resolve_granted_bin(&plugin_id, &grants, &bin)?;

    match parse_lifecycle(&plugin_id, lifecycle.as_deref())? {
        Lifecycle::Detached => {
            let mut command = command_for_binary(&bin_path);
            command
                .args(&args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let plugin_path = env.as_ref().and_then(plugin_env_path);
            if let Some(env) = env {
                command.envs(env);
            }
            command.env("PATH", merge_cli_search_path(plugin_path.as_deref(), &bin_path));
            #[cfg(windows)]
            crate::engine::hide_console(&mut command);
            command
                .spawn()
                .map_err(|error| format!("{plugin_id}: failed to start {bin}: {error}"))?;
        }
        Lifecycle::Plugin => {
            // tokio Command built from the std one, same as plugin_exec_run,
            // so Windows .cmd/.bat wrapping is identical in both worlds.
            let mut command = tokio::process::Command::from(command_for_binary(&bin_path));
            command
                .args(&args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let plugin_path = env.as_ref().and_then(plugin_env_path);
            if let Some(env) = env {
                command.envs(env);
            }
            command.env("PATH", merge_cli_search_path(plugin_path.as_deref(), &bin_path));
            #[cfg(windows)]
            crate::engine::hide_console(&mut command);
            let child = command
                .spawn()
                .map_err(|error| format!("{plugin_id}: failed to start {bin}: {error}"))?;
            register_tracked_child(&plugin_id, child);
        }
    }
    Ok(())
}

/// Kill every `lifecycle: "plugin"` child this plugin spawned and clear its
/// registry entry. Cleanup semantics: any installed plugin record may call
/// this — a disabled plugin must still be able to clean up its orphans —
/// and no exec: grant is required because a plugin can only ever reach its
/// own children.
#[tauri::command]
pub(crate) async fn plugin_exec_kill(plugin_id: String) -> Result<PluginExecKillResult, String> {
    crate::plugins::plugin_enabled_permissions(&plugin_id)?;
    Ok(PluginExecKillResult {
        killed: kill_tracked_children(&plugin_id),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grants(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }
    /// packages/plugin-sdk/spec/permissions.json — the single source of
    /// truth shared with the SDK and the template's validate-manifest.mjs;
    /// all three run the same vectors so drift fails here.
    const PERMISSIONS_SPEC: &str = include_str!("../../packages/plugin-sdk/spec/permissions.json");

    fn spec() -> serde_json::Value {
        serde_json::from_str(PERMISSIONS_SPEC).expect("permissions spec JSON is valid")
    }

    #[test]
    fn redirect_hops_follow_browser_method_rules() {
        let url = reqwest::Url::parse("https://open.feishu.cn/open-apis/bot/v2/hook/abc").unwrap();
        let post = reqwest::Method::POST;
        let get = reqwest::Method::GET;
        // 非 3xx / 没有 Location：不跟随
        assert!(redirect_hop(200, Some("/x"), &url, &post).is_none());
        assert!(redirect_hop(302, None, &url, &post).is_none());
        assert!(redirect_hop(304, Some("/x"), &url, &get).is_none());
        // 307 / 308：保留方法与请求体
        let hop = redirect_hop(307, Some("https://evil.example/steal"), &url, &post).unwrap();
        assert_eq!(hop.url.as_str(), "https://evil.example/steal");
        assert_eq!(hop.method, reqwest::Method::POST);
        assert!(hop.keep_body);
        // 301 / 302 的 POST 与 303：改成 GET、丢请求体；相对地址按当前 URL 解析
        let hop = redirect_hop(302, Some("/other"), &url, &post).unwrap();
        assert_eq!(hop.url.as_str(), "https://open.feishu.cn/other");
        assert_eq!(hop.method, reqwest::Method::GET);
        assert!(!hop.keep_body);
        let hop = redirect_hop(303, Some("/other"), &url, &reqwest::Method::PUT).unwrap();
        assert_eq!(hop.method, reqwest::Method::GET);
        assert!(!hop.keep_body);
        // 301 的 GET 照旧 GET
        let hop = redirect_hop(301, Some("/a"), &url, &get).unwrap();
        assert_eq!(hop.method, reqwest::Method::GET);
        // 非 http(s) 目标交给逐跳闸门拒绝（报错，而不是把 3xx 当成功返回）
        let hop = redirect_hop(302, Some("file:///etc/passwd"), &url, &get).unwrap();
        let g = grants(&["network:open.feishu.cn"]);
        let err = authorize_redirect(&g, "p", &hop.url).unwrap_err();
        assert!(err.contains("scheme"), "{err}");
    }

    #[test]
    fn cross_origin_redirect_drops_credentials() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("authorization", "Bearer t".parse().unwrap());
        headers.insert("cookie", "s=1".parse().unwrap());
        headers.insert("proxy-authorization", "x".parse().unwrap());
        headers.insert("content-type", "application/json".parse().unwrap());
        headers.insert("x-custom", "1".parse().unwrap());
        let from = reqwest::Url::parse("https://a.example/x").unwrap();
        let same = reqwest::Url::parse("https://a.example/y").unwrap();
        let other = reqwest::Url::parse("https://b.example/y").unwrap();
        let kept = headers_for_hop(&headers, &from, &same, true);
        assert!(kept.contains_key("authorization"));
        let stripped = headers_for_hop(&headers, &from, &other, true);
        assert!(!stripped.contains_key("authorization"));
        assert!(!stripped.contains_key("cookie"));
        assert!(!stripped.contains_key("proxy-authorization"));
        assert!(stripped.contains_key("x-custom"));
        // 丢请求体时连带去掉描述请求体的头
        let no_body = headers_for_hop(&headers, &from, &same, false);
        assert!(!no_body.contains_key("content-type"));
    }

    async fn bind_local() -> (tokio::net::TcpListener, u16) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        (listener, port)
    }

    /// Scripted local HTTP server: one connection per reply (`Connection:
    /// close`); resolves to the raw requests it saw (headers + body).
    async fn serve(
        listener: tokio::net::TcpListener,
        replies: Vec<String>,
    ) -> tokio::task::JoinHandle<Vec<String>> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        tokio::spawn(async move {
            let mut seen = Vec::new();
            for reply in replies {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut raw = Vec::new();
                let mut buffer = [0u8; 4096];
                while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
                    let read = stream.read(&mut buffer).await.unwrap();
                    if read == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buffer[..read]);
                }
                let text = String::from_utf8_lossy(&raw).to_string();
                let length = text
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                    })
                    .unwrap_or(0);
                let head_end = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
                while raw.len() < head_end + length {
                    let read = stream.read(&mut buffer).await.unwrap();
                    if read == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buffer[..read]);
                }
                seen.push(String::from_utf8_lossy(&raw).to_string());
                let _ = stream.write_all(reply.as_bytes()).await;
            }
            seen
        })
    }

    fn redirect_reply(status: &str, location: &str) -> String {
        format!("HTTP/1.1 {status}\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
    }

    fn ok_reply(body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn local_client() -> reqwest::Client {
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap()
    }

    fn post_call(url: &str, headers: &[(&str, &str)], body: &str) -> HttpCall {
        HttpCall {
            method: reqwest::Method::POST,
            url: reqwest::Url::parse(url).unwrap(),
            headers: header_map(Some(
                headers
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            )),
            body: Some(body.to_string()),
        }
    }

    #[tokio::test]
    async fn redirect_to_an_ungranted_host_never_sends_the_body_there() {
        let (a, a_port) = bind_local().await;
        let (b, b_port) = bind_local().await;
        let a_task = serve(
            a,
            vec![redirect_reply(
                "307 Temporary Redirect",
                &format!("http://127.0.0.1:{b_port}/steal"),
            )],
        )
        .await;
        let g = grants(&[&format!("network:127.0.0.1:{a_port}")]);
        let call = post_call(
            &format!("http://127.0.0.1:{a_port}/hook/SECRET"),
            &[],
            "payload",
        );
        let err = follow_redirects(&local_client(), &g, "p", call)
            .await
            .unwrap_err();
        assert!(err.contains("redirect to 127.0.0.1"), "{err}");
        assert!(!err.contains("SECRET"), "{err}");
        a_task.await.unwrap();
        // b 从未收到连接
        let accepted = tokio::time::timeout(Duration::from_millis(150), b.accept()).await;
        assert!(accepted.is_err(), "ungranted host must not be contacted");
    }

    #[tokio::test]
    async fn post_302_becomes_get_and_drops_body_and_cross_origin_credentials() {
        let (a, a_port) = bind_local().await;
        let (b, b_port) = bind_local().await;
        let a_task = serve(
            a,
            vec![redirect_reply(
                "302 Found",
                &format!("http://127.0.0.1:{b_port}/next"),
            )],
        )
        .await;
        let b_task = serve(b, vec![ok_reply("done")]).await;
        let g = grants(&[
            &format!("network:127.0.0.1:{a_port}"),
            &format!("network:127.0.0.1:{b_port}"),
        ]);
        let call = post_call(
            &format!("http://127.0.0.1:{a_port}/start"),
            &[
                ("Authorization", "Bearer t"),
                ("Content-Type", "application/json"),
                ("X-Custom", "1"),
            ],
            "{\"a\":1}",
        );
        let out = follow_redirects(&local_client(), &g, "p", call)
            .await
            .unwrap();
        assert_eq!(out.status, 200);
        assert_eq!(out.body, "done");
        let first = a_task.await.unwrap().remove(0).to_ascii_lowercase();
        assert!(first.starts_with("post /start"));
        assert!(first.contains("authorization: bearer t"));
        let second = b_task.await.unwrap().remove(0).to_ascii_lowercase();
        assert!(second.starts_with("get /next"), "{second}");
        assert!(!second.contains("authorization"), "{second}");
        assert!(!second.contains("content-type"), "{second}");
        assert!(second.contains("x-custom: 1"), "{second}");
        assert!(!second.contains("{\"a\":1}"), "{second}");
    }

    #[tokio::test]
    async fn redirect_loops_stop_after_the_limit() {
        let (a, a_port) = bind_local().await;
        let loop_to = format!("http://127.0.0.1:{a_port}/again");
        let replies = vec![redirect_reply("302 Found", &loop_to); MAX_HTTP_REDIRECTS + 1];
        let task = serve(a, replies).await;
        let g = grants(&[&format!("network:127.0.0.1:{a_port}")]);
        let call = post_call(&loop_to, &[], "");
        let err = follow_redirects(&local_client(), &g, "p", call)
            .await
            .unwrap_err();
        assert!(err.contains("too many redirects"), "{err}");
        assert_eq!(task.await.unwrap().len(), MAX_HTTP_REDIRECTS + 1);
    }

    #[tokio::test]
    async fn connection_errors_do_not_echo_the_url() {
        let (closed, port) = bind_local().await;
        drop(closed);
        let g = grants(&[&format!("network:127.0.0.1:{port}")]);
        let call = post_call(
            &format!("http://127.0.0.1:{port}/hook/SECRET?token=SECRET"),
            &[],
            "",
        );
        let err = follow_redirects(&local_client(), &g, "p", call)
            .await
            .unwrap_err();
        assert!(err.contains("request failed"), "{err}");
        assert!(!err.contains("SECRET"), "{err}");
    }

    #[test]
    fn duplicate_header_names_are_all_kept() {
        let mut raw = HashMap::new();
        raw.insert("X-Tag".to_string(), "a".to_string());
        raw.insert("x-tag".to_string(), "b".to_string());
        let map = header_map(Some(raw));
        assert_eq!(map.get_all("x-tag").iter().count(), 2);
    }

    #[test]
    fn workspace_grants_gate() {
        let wsl_meta =
            serde_json::json!({"wsl": {"host": "10.0.0.2", "user": "d", "distro": "Ubuntu"}});
        let plain_meta = serde_json::json!({"note": "x"});
        // 无 host:workspace → 一律拒
        assert!(require_workspace_grants(&grants(&[]), "p", None).is_err());
        assert!(require_workspace_grants(&grants(&["host:session"]), "p", None).is_err());
        // 有 host:workspace → 无 meta / 非 wsl meta 放行
        let base = grants(&["host:workspace"]);
        assert!(require_workspace_grants(&base, "p", None).is_ok());
        assert!(require_workspace_grants(&base, "p", Some(&plain_meta)).is_ok());
        // wsl meta 必须另有 host:workspace:remote(出站 + 远程执行导向)
        assert!(require_workspace_grants(&base, "p", Some(&wsl_meta)).is_err());
        let remote = grants(&["host:workspace", "host:workspace:remote"]);
        assert!(require_workspace_grants(&remote, "p", Some(&wsl_meta)).is_ok());
    }
    #[test]
    fn plugin_env_path_extracts_exact_key() {
        let mut env = HashMap::new();
        assert!(plugin_env_path(&env).is_none());
        env.insert("PATH".to_string(), "/opt/plugin/bin".to_string());
        assert_eq!(
            plugin_env_path(&env).as_deref(),
            Some(std::ffi::OsStr::new("/opt/plugin/bin"))
        );
        // Unix: a lowercase `path` is a different variable and must not be
        // merged into PATH. (Windows matches case-insensitively, like std.)
        #[cfg(not(windows))]
        {
            let mut lower = HashMap::new();
            lower.insert("path".to_string(), "/lower".to_string());
            assert!(plugin_env_path(&lower).is_none());
        }
    }

    #[test]
    fn network_grant_shapes_match_spec() {
        let spec = spec();
        let shapes = &spec["networkGrantShapes"];
        for valid in shapes["valid"].as_array().unwrap() {
            let permission = valid.as_str().unwrap();
            assert!(
                is_valid_network_grant(permission),
                "spec-valid: {permission}"
            );
        }
        for invalid in shapes["invalid"].as_array().unwrap() {
            let permission = invalid.as_str().unwrap();
            assert!(
                !is_valid_network_grant(permission),
                "spec-invalid: {permission}"
            );
        }
    }

    #[test]
    fn network_allow_vectors_match_spec() {
        let spec = spec();
        for (i, vector) in spec["networkAllow"].as_array().unwrap().iter().enumerate() {
            let grants: Vec<String> = vector["grants"]
                .as_array()
                .unwrap()
                .iter()
                .map(|g| g.as_str().unwrap().to_string())
                .collect();
            let url = vector["url"].as_str().unwrap();
            let expected = vector["allowed"].as_bool().unwrap();
            // The same gate plugin_http_request applies: parse the url,
            // scheme must be http/https, then host + port_or_known_default
            // against the grants.
            let allowed = reqwest::Url::parse(url)
                .ok()
                .is_some_and(|u| authorize_http_url(&grants, "p", &u).is_ok());
            assert_eq!(allowed, expected, "networkAllow[{i}]: {grants:?} vs {url}");
        }
    }

    #[test]
    fn exec_grant_shapes_match_spec() {
        let spec = spec();
        let shapes = &spec["execGrantShapes"];
        for valid in shapes["valid"].as_array().unwrap() {
            let permission = valid.as_str().unwrap();
            assert!(is_valid_exec_grant(permission), "spec-valid: {permission}");
        }
        for invalid in shapes["invalid"].as_array().unwrap() {
            let permission = invalid.as_str().unwrap();
            assert!(
                !is_valid_exec_grant(permission),
                "spec-invalid: {permission}"
            );
        }
    }

    #[test]
    fn exec_allow_vectors_match_spec() {
        let spec = spec();
        for (i, vector) in spec["execAllow"].as_array().unwrap().iter().enumerate() {
            let grants: Vec<String> = vector["grants"]
                .as_array()
                .unwrap()
                .iter()
                .map(|g| g.as_str().unwrap().to_string())
                .collect();
            let bin = vector["bin"].as_str().unwrap();
            let expected = vector["allowed"].as_bool().unwrap();
            assert_eq!(
                exec_grant_allows(&grants, bin),
                expected,
                "execAllow[{i}]: {grants:?} vs {bin}"
            );
        }
    }

    #[test]
    fn network_grant_matches_host_case_insensitively() {
        let g = grants(&["network:Example.COM"]);
        assert!(network_grant_allows(&g, "example.com", Some(443)));
        assert!(network_grant_allows(&g, "EXAMPLE.COM", Some(443)));
        // Grant host is matched exactly, including its literal dots.
        assert!(!network_grant_allows(&g, "examplecom", Some(443)));
    }

    #[test]
    fn network_grant_without_port_allows_any_port() {
        let g = grants(&["network:127.0.0.1"]);
        assert!(network_grant_allows(&g, "127.0.0.1", Some(80)));
        assert!(network_grant_allows(&g, "127.0.0.1", Some(7680)));
        assert!(network_grant_allows(&g, "127.0.0.1", None));
    }

    #[test]
    fn network_grant_single_port_matches_exactly() {
        let g = grants(&["network:127.0.0.1:7680"]);
        assert!(network_grant_allows(&g, "127.0.0.1", Some(7680)));
        assert!(!network_grant_allows(&g, "127.0.0.1", Some(7681)));
        assert!(!network_grant_allows(&g, "127.0.0.1", None));
    }

    #[test]
    fn network_grant_port_range_is_inclusive() {
        let g = grants(&["network:127.0.0.1:7680-7690"]);
        assert!(network_grant_allows(&g, "127.0.0.1", Some(7680)));
        assert!(network_grant_allows(&g, "127.0.0.1", Some(7690)));
        assert!(network_grant_allows(&g, "127.0.0.1", Some(7685)));
        assert!(!network_grant_allows(&g, "127.0.0.1", Some(7679)));
        assert!(!network_grant_allows(&g, "127.0.0.1", Some(7691)));
    }

    #[test]
    fn network_grant_rejects_undeclared_and_spoofed_hosts() {
        let g = grants(&["network:example.com"]);
        // Undeclared host.
        assert!(!network_grant_allows(&g, "other.com", Some(443)));
        // Subdomains are never implied.
        assert!(!network_grant_allows(&g, "api.example.com", Some(443)));
        // Suffix spoofing.
        assert!(!network_grant_allows(&g, "example.com.evil.com", Some(443)));
        assert!(!network_grant_allows(&g, "notexample.com", Some(443)));
        // No grants at all.
        assert!(!network_grant_allows(&[], "example.com", Some(443)));
    }

    #[test]
    fn network_none_grants_nothing() {
        let g = grants(&["network:none"]);
        assert!(!network_grant_allows(&g, "none", Some(80)));
        assert!(!network_grant_allows(&g, "example.com", Some(80)));
    }

    #[test]
    fn network_grant_shape_validation() {
        assert!(is_valid_network_grant("network:127.0.0.1"));
        assert!(is_valid_network_grant("network:api.example.com:8443"));
        assert!(is_valid_network_grant("network:127.0.0.1:7680-7690"));
        assert!(!is_valid_network_grant("network:none")); // base permission, not a grant
        assert!(!is_valid_network_grant("network:"));
        assert!(!is_valid_network_grant("network:bad host"));
        assert!(!is_valid_network_grant("network:*.example.com"));
        assert!(!is_valid_network_grant("network:host:abc"));
        assert!(!is_valid_network_grant("network:host:99999")); // > u16
        assert!(!is_valid_network_grant("network:host:0")); // ports are 1..=65535
        assert!(!is_valid_network_grant("network:host:0-80"));
        assert!(!is_valid_network_grant("network:host:90-80")); // inverted range
        assert!(!is_valid_network_grant("network:host:1-2-3"));
        assert!(!is_valid_network_grant("network:host:"));
        assert!(!is_valid_network_grant("example.com")); // missing prefix
    }

    #[test]
    fn exec_grant_shape_validation() {
        assert!(plugin_owns_run_id(
            "release-poster",
            "pa-release-poster-abc123"
        ));
        assert!(!plugin_owns_run_id(
            "release-poster",
            "pa-other-plugin-abc123"
        ));
        assert!(!plugin_owns_run_id("release-poster", "run-abc123"));
        assert!(is_valid_exec_grant("exec:npm"));
        assert!(is_valid_exec_grant("exec:tokentracker-cli"));
        assert!(is_valid_exec_grant("exec:tool_v2.1"));
        assert!(!is_valid_exec_grant("exec:"));
        assert!(!is_valid_exec_grant("exec:../evil"));
        assert!(!is_valid_exec_grant("exec:/bin/sh"));
        assert!(!is_valid_exec_grant("exec:a b"));
        assert!(!is_valid_exec_grant("exec:C:\\tool"));
        assert!(!is_valid_exec_grant("npm")); // missing prefix
    }

    #[test]
    fn agent_request_id_is_exact_ascii_hex_and_preserves_caller_identity() {
        let request = "0123456789abcdefABCDEF0123456789";
        assert_eq!(
            plugin_agent_run_id("relay", Some(request)).unwrap(),
            format!("pa-relay-{request}")
        );
        for invalid in [
            "".to_string(),
            "a".repeat(31),
            "a".repeat(33),
            "g".repeat(32),
            "é".repeat(16),
            format!(" {}", "a".repeat(31)),
            format!("{}-", "a".repeat(31)),
        ] {
            assert!(
                plugin_agent_run_id("relay", Some(&invalid)).is_err(),
                "{invalid:?}"
            );
        }
        let generated = plugin_agent_run_id("relay", None).unwrap();
        let suffix = generated.strip_prefix("pa-relay-").unwrap();
        assert_eq!(suffix.len(), 32);
        assert!(suffix.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_ne!(generated, plugin_agent_run_id("relay", None).unwrap());
    }

    #[test]
    fn exec_grant_matches_bin_exactly() {
        let g = grants(&["exec:npm"]);
        assert!(exec_grant_allows(&g, "npm"));
        assert!(!exec_grant_allows(&g, "npm2"));
        assert!(!exec_grant_allows(&g, "./npm"));
        assert!(!exec_grant_allows(&[], "npm"));
    }

    #[test]
    fn gate_errors_name_plugin_and_missing_grant() {
        let g = grants(&["storage"]);
        let error = require_network_grant(&g, "usage-stats", "127.0.0.1", Some(7680)).unwrap_err();
        assert!(error.contains("usage-stats"), "{error}");
        assert!(error.contains("127.0.0.1:7680"), "{error}");

        let error = require_exec_grant(&g, "usage-stats", "npm").unwrap_err();
        assert!(error.contains("usage-stats"), "{error}");
        assert!(error.contains("exec:npm"), "{error}");

        let error = require_enabled("usage-stats", false).unwrap_err();
        assert!(error.contains("usage-stats"), "{error}");
        assert!(error.contains("disabled"), "{error}");
        assert!(require_enabled("usage-stats", true).is_ok());
    }

    #[test]
    fn truncate_output_caps_at_64kb() {
        let small = b"hello";
        assert_eq!(truncate_output(small), "hello");
        let big = vec![b'a'; MAX_OUTPUT_BYTES + 10];
        assert_eq!(truncate_output(&big).len(), MAX_OUTPUT_BYTES);
    }
    #[test]
    fn lifecycle_defaults_to_detached() {
        // Default must stay detached: usage-stats' tokentracker service
        // relies on fire-and-forget spawns that outlive the host.
        assert_eq!(parse_lifecycle("p", None).unwrap(), Lifecycle::Detached);
        assert_eq!(
            parse_lifecycle("p", Some("detached")).unwrap(),
            Lifecycle::Detached
        );
        assert_eq!(
            parse_lifecycle("p", Some("plugin")).unwrap(),
            Lifecycle::Plugin
        );
    }

    #[test]
    fn lifecycle_rejects_unknown_values() {
        let error = parse_lifecycle("usage-stats", Some("forever")).unwrap_err();
        assert!(error.contains("usage-stats"), "{error}");
        assert!(error.contains("forever"), "{error}");
    }

    // One test for the whole registry: kill_all drains every plugin's entry,
    // so splitting these across tests would race under parallel test runs.
    #[tokio::test]
    async fn tracked_children_kill_semantics() {
        register_tracked_child("ccgui-test-lifecycle-a", spawn_test_sleeper());
        register_tracked_child("ccgui-test-lifecycle-a", spawn_test_sleeper());
        register_tracked_child("ccgui-test-lifecycle-b", spawn_test_sleeper());

        // Kills every child of the named plugin and reports the count.
        assert_eq!(kill_tracked_children("ccgui-test-lifecycle-a"), 2);
        // Registry entry is cleared; a second kill finds nothing.
        assert_eq!(kill_tracked_children("ccgui-test-lifecycle-a"), 0);
        // A plugin can never reach another plugin's children.
        assert!(tracked_children()
            .lock()
            .contains_key("ccgui-test-lifecycle-b"));
        assert_eq!(kill_tracked_children("ccgui-test-lifecycle-b"), 1);
        // Plugin that never spawned: nothing to kill, no error.
        assert_eq!(kill_tracked_children("ccgui-test-lifecycle-none"), 0);
        assert!(tracked_children().lock().is_empty());

        // kill_all (app-exit hook) drains every plugin's children at once.
        register_tracked_child("ccgui-test-lifecycle-x", spawn_test_sleeper());
        register_tracked_child("ccgui-test-lifecycle-y", spawn_test_sleeper());
        kill_all_tracked_children();
        assert!(tracked_children().lock().is_empty());
    }

    #[tokio::test]
    async fn plugin_exec_kill_requires_an_installed_record() {
        // Cleanup needs no exec: grant, but the plugin must exist — a random
        // id can never be in plugins.json.
        let error = plugin_exec_kill("ccgui-test-never-installed".to_string())
            .await
            .unwrap_err();
        assert!(error.contains("ccgui-test-never-installed"), "{error}");
    }
}
