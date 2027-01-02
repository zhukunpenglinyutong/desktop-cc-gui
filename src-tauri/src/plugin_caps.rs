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
use std::time::Duration;
use tauri::Manager;

use crate::engine::resolve::{command_for_binary, merge_cli_search_path};

mod children;
mod grants;
mod http;

#[cfg(test)]
pub(crate) use children::spawn_test_sleeper;
pub(crate) use children::{
    kill_all_tracked_children, kill_tracked_children, register_tracked_child,
};
use children::{parse_lifecycle, Lifecycle};
pub(crate) use grants::{is_valid_exec_grant, is_valid_network_grant, network_grant_allows};
use grants::{load_grants, require_agent_grant, require_workspace_grants, resolve_granted_bin};
pub(crate) use http::PluginHttpResponse;

/// Per-stream capture cap for plugin_exec_run.
const MAX_OUTPUT_BYTES: usize = 64 * 1024;
const DEFAULT_EXEC_TIMEOUT_MS: u64 = 30_000;
const MAX_EXEC_TIMEOUT_MS: u64 = 300_000;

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

// ── commands ────────────────────────────────────────────────────────────────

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
    http::request(plugin_id, method, url, headers, body, &grants).await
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
    crate::engine::detach_from_terminal(&mut command);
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
mod tests;
