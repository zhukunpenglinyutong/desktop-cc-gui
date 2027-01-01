use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::process::Child;
use tokio::time::{sleep, Instant};

use super::logs::{spawn_ring_drain, startup_output, HostLog};
use super::trust::{TokenCapture, TOKEN_REEXCHANGE_INTERVAL};
use super::{dsh_bin, lock, probe_describe, AppSettings, HostConfig, OkResult, ProbeOutcome};
use crate::engine::command_for_binary;

const SPAWN_POLL_INTERVAL: Duration = Duration::from_millis(250);
/// Windows npm shims chain through cmd → node and cold-start noticeably
/// slower; give the spawn readiness poll extra headroom there.
#[cfg(windows)]
const SPAWN_READY_TIMEOUT: Duration = Duration::from_secs(45);
#[cfg(not(windows))]
const SPAWN_READY_TIMEOUT: Duration = Duration::from_secs(20);
/// Managed inside AppState; holds the spawned host child, if any.
#[derive(Default)]
pub struct DshHostState {
    spawned: Mutex<Option<Spawned>>,
    /// Serializes ensure (adopt-or-spawn) so autostart and a manual start
    /// never race each other into two spawns of the same port.
    ensure: tokio::sync::Mutex<()>,
}

struct Spawned {
    child: Child,
    origin: String,
    capture: Arc<TokenCapture>,
    /// Kill-on-close job guard (Windows): conversation shells (pwsh.exe)
    /// spawned by host sessions can orphan before the taskkill /T walk ever
    /// sees them; dropping this guard closes the job and the kernel sweeps
    /// every surviving member. Field order matters: the guard is declared
    /// last so it drops after `Drop::drop` kills the host, sweeping any
    /// grandchild that escaped the tree walk.
    #[cfg(windows)]
    _tree_guard: Option<std::sync::Arc<crate::engine::job::KillOnCloseJob>>,
}

impl Drop for Spawned {
    fn drop(&mut self) {
        self.capture.withdraw();
        if let Some(pid) = self.child.id() {
            crate::engine::kill_process_group(pid);
        }
        let _ = self.child.start_kill();
    }
}

impl DshHostState {
    /// Kill only the host child we spawned (window Destroyed, stop, restart).
    /// Adopted hosts are never tracked, so they survive us by construction.
    /// Returns whether there was a child to kill.
    pub fn kill_spawned(&self) -> bool {
        let mut guard = lock(&self.spawned);
        // Drop of Spawned kills the process group.
        guard.take().is_some()
    }

    /// Forget a tracked child that has already exited, so a dead child is
    /// neither treated as ours nor keeps the cookie trusted.
    pub(super) fn reap_exited(&self) {
        let mut guard = lock(&self.spawned);
        let exited = guard
            .as_mut()
            .is_some_and(|spawned| !matches!(spawned.child.try_wait(), Ok(None)));
        if exited {
            guard.take();
        }
    }

    pub(super) fn spawned_origin(&self) -> Option<String> {
        lock(&self.spawned)
            .as_ref()
            .map(|spawned| spawned.origin.clone())
    }
}

/// What ensure does with the port, given the probe and whether the answering
/// side can be our own tracked child. Only our child is ever restarted:
/// anything else that answers is reported as occupied and left running.
#[derive(Debug, PartialEq)]
enum EnsureAction {
    Adopt,
    Spawn,
    RestartOwn,
    Occupied(String),
}

fn ensure_action(probe: &ProbeOutcome, ours: bool) -> EnsureAction {
    match probe {
        ProbeOutcome::Live(_) => EnsureAction::Adopt,
        _ if ours => EnsureAction::RestartOwn,
        ProbeOutcome::Down(_) => EnsureAction::Spawn,
        ProbeOutcome::Unauthorized => EnsureAction::Occupied("HTTP 401".to_string()),
        ProbeOutcome::Answered(detail) => EnsureAction::Occupied(detail.clone()),
    }
}

pub(super) fn occupied_message(port: u16, detail: &str) -> String {
    format!(
        "端口 {port} 已被其他程序占用（{detail}）。CC GUI 只会结束自己启动的 dsh web，不会关闭其他程序；请先关闭占用该端口的程序，或在设置里改用其他端口。"
    )
}

/// Adopt a host that already answers, restart our own child when it stopped
/// answering, otherwise spawn `dsh web` and wait for readiness. Anything else
/// holding the port is reported, never killed. Used by dsh_host_start, chat
/// turns and the gated setup autostart.
pub(crate) async fn ensure_host(
    host_state: &DshHostState,
    settings: &AppSettings,
) -> Result<(), String> {
    let _serialize = host_state.ensure.lock().await;
    let cfg = HostConfig::from(settings);

    host_state.reap_exited();
    let ours = host_state.spawned_origin().as_deref() == Some(cfg.origin.as_str());
    match ensure_action(&probe_describe(&cfg.origin).await, ours) {
        EnsureAction::Adopt => return Ok(()),
        EnsureAction::Occupied(detail) => return Err(occupied_message(cfg.port, &detail)),
        EnsureAction::RestartOwn => {
            host_state.kill_spawned();
            sleep(Duration::from_millis(600)).await;
        }
        EnsureAction::Spawn => {}
    }

    let bin = dsh_bin(settings);
    let mut command = command_for_binary(&bin);
    command
        .arg("web")
        .arg("--host")
        .arg(&cfg.host)
        .arg("--port")
        .arg(cfg.port.to_string())
        // The GUI talks to the host over HTTP itself; opening a browser tab
        // on every app launch is pure noise.
        .arg("--no-open");

    start_host(host_state, &cfg, &bin, command, SPAWN_READY_TIMEOUT).await
}
async fn start_host(
    host_state: &DshHostState,
    cfg: &HostConfig,
    bin: &str,
    mut command: tokio::process::Command,
    ready_timeout: Duration,
) -> Result<(), String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    crate::engine::detach_from_terminal(&mut command);
    #[cfg(windows)]
    crate::engine::hide_console(&mut command);
    let child = command.spawn().map_err(|e| {
        format!("无法启动 dsh web（{bin}）：{e}。请确认已安装 @deepseek-ai/dsh，或检查自定义路径。")
    })?;
    // Kill-on-close job (Windows): same orphan class as engine runs — host
    // sessions' grandchildren escape every tree walk once their parent exits.
    #[cfg(windows)]
    let tree_guard = crate::engine::job::assign_kill_on_close(&child);

    // Own the child before the first await: a cancelled readiness future
    // drops the exact same guard as a normal host stop.
    let mut spawned = Spawned {
        child,
        origin: cfg.origin.clone(),
        capture: TokenCapture::grant(&cfg.origin),
        #[cfg(windows)]
        _tree_guard: tree_guard,
    };
    let diagnostics = StartupDiagnostics::attach(&mut spawned, bin);
    match wait_until_ready(&mut spawned, ready_timeout).await? {
        None => {
            *lock(&host_state.spawned) = Some(spawned);
            Ok(())
        }
        Some(failure) => {
            // Another host may have won the bind race. Probe without our
            // cookie, only after killing our child and revoking its trust.
            drop(spawned);
            if probe_describe(&cfg.origin).await.is_live() {
                return Ok(());
            }
            Err(diagnostics.error(failure, &cfg.origin, ready_timeout))
        }
    }
}

struct StartupDiagnostics {
    output: Arc<Mutex<String>>,
    log_path: Option<PathBuf>,
}

impl StartupDiagnostics {
    fn attach(spawned: &mut Spawned, bin: &str) -> Self {
        let child = &mut spawned.child;
        let capture = &spawned.capture;
        let output = Arc::new(Mutex::new(String::new()));
        // One log file per spawned process: a host killed mid-turn leaves the
        // in-memory ring empty, so the reason has to be on disk before it dies.
        let log = HostLog::for_new_run();
        if let Some(log) = &log {
            log.line(&format!(
                "=== dsh web spawn: origin={} bin={} pid={} ===\n",
                spawned.origin,
                bin,
                child.id().unwrap_or(0)
            ));
        }
        if let Some(stdout) = child.stdout.take() {
            spawn_ring_drain(
                stdout,
                Arc::clone(&output),
                Some(Arc::clone(capture)),
                log.clone(),
            );
        }
        if let Some(stderr) = child.stderr.take() {
            spawn_ring_drain(
                stderr,
                Arc::clone(&output),
                Some(Arc::clone(capture)),
                log.clone(),
            );
        }
        // Reported on spawn failure so the log can be found without guessing.
        let log_path = log.as_ref().map(|log| log.path.clone());

        Self { output, log_path }
    }
    fn error(&self, failure: StartupFailure, origin: &str, timeout: Duration) -> String {
        let tail = startup_output(&self.output);
        match failure {
            StartupFailure::Exited(status) => format!(
                "dsh web 启动后立即退出（{status}）。{}{}",
                if tail.is_empty() {
                    "无输出。".to_string()
                } else {
                    format!("输出：{tail}")
                },
                match &self.log_path {
                    Some(path) => format!("（完整输出见 {}）", path.display()),
                    None => String::new(),
                }
            ),
            StartupFailure::TimedOut { unauthorized: true } => format!(
                "dsh host 已在 {} 应答但凭据未被接受（401），等待 {} 秒未就绪。{}",
                origin,
                timeout.as_secs(),
                if tail.is_empty() {
                    "输出里未见 launch token。".to_string()
                } else {
                    format!("输出：{tail}")
                }
            ),
            StartupFailure::TimedOut {
                unauthorized: false,
            } => format!(
                "等待 dsh host 就绪超时（{} 秒，{}）。{}",
                timeout.as_secs(),
                origin,
                if tail.is_empty() {
                    String::new()
                } else {
                    format!("输出：{tail}")
                }
            ),
        }
    }
}

enum StartupFailure {
    Exited(std::process::ExitStatus),
    TimedOut { unauthorized: bool },
}

async fn wait_until_ready(
    spawned: &mut Spawned,
    timeout: Duration,
) -> Result<Option<StartupFailure>, String> {
    let deadline = Instant::now() + timeout;
    let mut last_unauthorized = false;
    let mut next_reexchange = Instant::now();
    loop {
        if let Some(status) = child_status(&mut spawned.child)? {
            return Ok(Some(StartupFailure::Exited(status)));
        }
        let probe = probe_describe(&spawned.origin).await;
        if let Some(status) = child_status(&mut spawned.child)? {
            return Ok(Some(StartupFailure::Exited(status)));
        }
        if probe.is_live() {
            return Ok(None);
        }
        // 401 with the token already seen: the one-shot capture may have
        // raced the listener — keep re-exchanging until the deadline.
        if matches!(probe, ProbeOutcome::Unauthorized) {
            last_unauthorized = true;
            if Instant::now() >= next_reexchange {
                next_reexchange = Instant::now() + TOKEN_REEXCHANGE_INTERVAL;
                spawned.capture.reexchange_stored().await;
            }
        }

        if Instant::now() >= deadline {
            return Ok(Some(StartupFailure::TimedOut {
                unauthorized: last_unauthorized,
            }));
        }
        sleep(SPAWN_POLL_INTERVAL).await;
    }
}

fn child_status(child: &mut Child) -> Result<Option<std::process::ExitStatus>, String> {
    child
        .try_wait()
        .map_err(|error| format!("dsh web 状态检查失败：{error}"))
}

pub(super) async fn stop_host(
    host_state: &DshHostState,
    cfg: &HostConfig,
) -> Result<OkResult, String> {
    // Startup owns its child locally until readiness. Wait for that handoff
    // before stopping it, and prevent a new spawn until the port has settled.
    let _serialize = host_state.ensure.lock().await;
    // Only our own child is ever stopped. Whatever else answers on the port
    // (a host the user started, another app) is reported, never killed.
    let had_child = host_state.kill_spawned();
    crate::engine::models::invalidate_local_catalog("dsh");
    for _ in 0..STOP_SETTLE_ATTEMPTS {
        if matches!(probe_describe(&cfg.origin).await, ProbeOutcome::Down(_)) {
            return Ok(OkResult { ok: true });
        }
        sleep(STOP_SETTLE_INTERVAL).await;
    }
    Err(if had_child {
        format!(
            "已结束 CC GUI 启动的 dsh web，但端口 {} 仍有程序在应答。CC GUI 不会结束不是它启动的进程，请手动关闭占用该端口的程序。",
            cfg.port
        )
    } else {
        format!(
            "端口 {} 上的 DSH host 不是由 CC GUI 启动的，CC GUI 不会结束它。请在启动它的终端或程序里关闭。",
            cfg.port
        )
    })
}

/// After killing our child, how long stop waits for its port to go quiet
/// before reporting that something else still answers there.
const STOP_SETTLE_ATTEMPTS: usize = 8;
const STOP_SETTLE_INTERVAL: Duration = Duration::from_millis(250);

#[cfg(test)]
mod tests;
