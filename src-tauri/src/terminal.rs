//! A tab survives remounts, a PTY instance does not. One supervisor owns
//! each child, drains its reader, and only then queues its final event.
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use serde::{Deserialize, Serialize};
use tauri::State;
use tokio::sync::{mpsc, oneshot, watch, Mutex};

use crate::engine::resolve;
use crate::event_sink::EventSink;
use crate::settings::AppSettings;
use crate::AppState;

pub const TERMINAL_OUTPUT_EVENT: &str = "terminal://output";
const MAX_TERMINAL_SESSIONS: usize = 32;
const INSTALL_TIMEOUT: Duration = Duration::from_secs(420);
const EXITED: &str = "CLI_TERMINAL_EXITED";
const CANCELLED: &str = "CLI_INSTALL_CANCELLED";
const FAILED: &str = "CLI_INSTALL_FAILED";
const SPAWN_FAILED: &str = "TERMINAL_SPAWN_FAILED";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TerminalPurpose {
    #[default]
    Interactive,
    LegacyCmd,
    Installer,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallTab {
    pub id: String,
    pub instance_id: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalHostInfo {
    platform: &'static str,
    shell_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    auth_executable: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    auth_interpreter: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenedTerminal {
    pub instance_id: String,
    pub host: Option<TerminalHostInfo>,
}

type Child = Box<dyn portable_pty::Child + Send + Sync>;
type Reader = Box<dyn Read + Send>;
type Slave = Box<dyn portable_pty::SlavePty + Send>;
type InstallResult = Result<(), String>;

struct InstallRequest {
    argv: Vec<String>,
    reply: oneshot::Sender<InstallResult>,
}

pub struct TerminalSession {
    opened: OpenedTerminal,
    purpose: TerminalPurpose,
    master: Mutex<Option<Box<dyn portable_pty::MasterPty + Send>>>,
    writer: Mutex<Box<dyn Write + Send>>,
    bind: Mutex<Option<oneshot::Sender<InstallRequest>>>,
    cancel: watch::Sender<bool>,
    finished: watch::Sender<bool>,
}

pub type TerminalRegistry = Arc<Mutex<HashMap<String, Arc<TerminalSession>>>>;

fn shell_candidates(settings: &AppSettings, purpose: TerminalPurpose) -> Vec<PathBuf> {
    let configured = settings
        .terminal_shell_path
        .as_deref()
        .filter(|path| !path.trim().is_empty())
        .and_then(|path| crate::settings::validate_bin_override(path).ok());
    #[cfg(windows)]
    {
        // Explicit executables (e.g. Git Bash) are user choices. Never try
        // a script as a Windows shell. Automatic choices have stricter roots.
        // Windows PowerShell 5.1 exits during startup if the validated
        // executable still carries canonicalize's local verbatim prefix.
        let configured = configured
            .filter(|path| {
                path.extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
            })
            .map(resolve::strip_verbatim);
        let mut trusted = resolve::windows_shell_candidates();
        if purpose == TerminalPurpose::LegacyCmd {
            trusted.sort_by_key(|path| !path.ends_with("cmd.exe"));
        }
        configured.into_iter().chain(trusted).collect()
    }
    #[cfg(not(windows))]
    {
        let _ = purpose;
        configured
            .into_iter()
            .chain(
                std::env::var_os("SHELL")
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute()),
            )
            .chain([PathBuf::from("/bin/zsh"), PathBuf::from("/bin/sh")])
            .collect()
    }
}

fn shell_for_display(path: Result<PathBuf, String>) -> String {
    match path {
        Ok(path) => path.to_string_lossy().into_owned(),
        Err(error) => {
            eprintln!("[terminal] cannot determine shell for manual command: {error}");
            String::new()
        }
    }
}

fn default_shell() -> Result<PathBuf, String> {
    let settings = crate::settings::read_settings()?;
    shell_candidates(&settings, TerminalPurpose::Interactive)
        .into_iter()
        .next()
        .ok_or_else(|| SPAWN_FAILED.to_owned())
}

pub(crate) fn resolve_shell_path() -> String {
    shell_for_display(default_shell())
}

fn host_info(shell_path: String) -> TerminalHostInfo {
    TerminalHostInfo {
        platform: std::env::consts::OS,
        shell_path,
        auth_executable: None,
        auth_interpreter: None,
    }
}

#[tauri::command]
pub async fn terminal_host_info(
    id: Option<String>,
    auth_engine: Option<String>,
    instance_id: Option<String>,
    state: State<'_, AppState>,
) -> Result<TerminalHostInfo, String> {
    if let Some(id) = id {
        let session = session_by_id(&state.terminals, &id).await?;
        let mut host = session.opened.host.clone().ok_or(EXITED)?;
        if let Some(engine) = auth_engine {
            if instance_id.as_ref() != Some(&session.opened.instance_id)
                || !matches!(engine.as_str(), "pi" | "omp" | "codebuddy")
            {
                return Err(EXITED.into());
            }
            // Resolve only for an explicit login/logout. In particular cmd
            // searches the workspace before PATH, even for quoted bare names.
            host.auth_executable = Some(
                tokio::task::spawn_blocking(move || {
                    let settings = crate::settings::read_settings()?;
                    let bin = crate::engine::engine_bin(&settings, &engine);
                    Path::new(&bin)
                        .is_absolute()
                        .then_some(bin)
                        .ok_or_else(|| SPAWN_FAILED.to_owned())
                })
                .await
                .map_err(|e| e.to_string())??,
            );
            #[cfg(windows)]
            if host.auth_executable.as_deref().is_some_and(|bin| {
                Path::new(bin)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("ps1"))
                    || (resolve::is_windows_batch(bin)
                        && resolve::is_windows_posix_shell(Path::new(&host.shell_path)))
            }) {
                host.auth_interpreter = Some(
                    resolve::preferred_windows_powershell()?
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
        return Ok(host);
    }
    Ok(host_info(default_shell()?.to_string_lossy().into_owned()))
}

/// Force a UTF-8 locale so tools emitting non-ASCII (git, ls, CLIs) don't
/// fall back to garbled C-locale output.
fn resolve_locale() -> String {
    let candidate = std::env::var("LC_ALL")
        .or_else(|_| std::env::var("LANG"))
        .unwrap_or_else(|_| "en_US.UTF-8".to_string());
    let lower = candidate.to_lowercase();
    if lower.contains("utf-8") || lower.contains("utf8") {
        return candidate;
    }
    "en_US.UTF-8".to_string()
}

/// Windows list separator, used when a NUL-separated `REG_MULTI_SZ` value has
/// to be re-joined into one string.
const ENV_LIST_SEPARATOR: &str = ";";

/// portable-pty rebuilds the spawn environment from the process env merged with
/// the HKLM/HKCU `Environment` registry keys on every Windows spawn, and it
/// converts a `REG_MULTI_SZ` value by trimming only the *trailing* NULs, so the
/// NUL separators stay embedded in the value (`PSModulePath` is the usual one).
/// An embedded NUL truncates that `KEY=VALUE` entry inside the block handed to
/// CreateProcessW, which rejects the whole block with ERROR_INVALID_PARAMETER
/// (os error 87) and the terminal never starts (#1626). Re-join the list with
/// the Windows separator; every other value passes through unchanged.
pub(crate) fn normalize_env_value(value: &str) -> String {
    if !value.contains('\0') {
        return value.to_string();
    }
    value
        .split('\0')
        .filter(|entry| !entry.is_empty())
        .collect::<Vec<_>>()
        .join(ENV_LIST_SEPARATOR)
}

/// portable-pty's base environment is not enumerable as `OsStr` but it is as
/// `&str`, so rewrite the offending entries in place.
fn normalize_command_env(cmd: &mut CommandBuilder) {
    let nul_values: Vec<(String, String)> = cmd
        .iter_full_env_as_str()
        .filter(|(_, value)| value.contains('\0'))
        .map(|(key, value)| (key.to_string(), normalize_env_value(value)))
        .collect();
    for (key, value) in nul_values {
        cmd.env(key, value);
    }
}

fn build_command(
    program: &Path,
    cwd: &Path,
    settings: &AppSettings,
) -> Result<CommandBuilder, String> {
    let mut cmd = CommandBuilder::new(program);
    cmd.cwd(cwd);
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    let locale = resolve_locale();
    for key in ["LANG", "LC_ALL", "LC_CTYPE"] {
        cmd.env(key, &locale);
    }
    normalize_command_env(&mut cmd);
    let path = if cfg!(windows) {
        resolve::terminal_search_path_for_shell(
            settings,
            cmd.get_env("PATH"),
            program,
            cmd.get_env("PATHEXT"),
        )?
    } else {
        resolve::terminal_search_path(settings, cmd.get_env("PATH"))?
    };
    cmd.env("PATH", path);
    Ok(cmd)
}

fn spawn_shell(
    slave: &dyn portable_pty::SlavePty,
    candidates: Vec<PathBuf>,
    first: CommandBuilder,
    cwd: &Path,
    settings: &AppSettings,
) -> Result<(Child, TerminalHostInfo), String> {
    let mut first = Some(first);
    for path in candidates {
        // A fallback can change the shell's extension search order. Never
        // silently switch shells to get around a path conflict.
        let mut cmd = match first.take() {
            Some(cmd) => cmd,
            None => build_command(&path, cwd, settings)?,
        };
        #[cfg(unix)]
        cmd.arg("-i");
        #[cfg(windows)]
        if path
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("cmd.exe"))
        {
            cmd.arg("/D");
        }
        match slave.spawn_command(cmd) {
            Ok(child) => return Ok((child, host_info(path.to_string_lossy().into_owned()))),
            Err(error) => eprintln!(
                "[terminal] shell spawn failed for {}: {error}",
                path.display()
            ),
        }
    }
    Err(SPAWN_FAILED.to_owned())
}

fn spawn_installer(slave: &dyn portable_pty::SlavePty, argv: &[String]) -> Result<Child, String> {
    let (program, args) = argv.split_first().ok_or_else(|| FAILED.to_owned())?;
    let program = PathBuf::from(program);
    // Never use the renderer's workspace as an installer working directory.
    let home = dirs::home_dir().ok_or_else(|| SPAWN_FAILED.to_owned())?;
    let settings = crate::settings::read_settings().map_err(|err| {
        eprintln!("[terminal] installer settings failed: {err}");
        SPAWN_FAILED.to_owned()
    })?;
    #[cfg(windows)]
    let candidates = {
        let shells = resolve::windows_shell_candidates();
        let start = shells
            .iter()
            .position(|p| p.as_os_str().eq_ignore_ascii_case(program.as_os_str()))
            .ok_or_else(|| SPAWN_FAILED.to_owned())?;
        shells
            .into_iter()
            .skip(start)
            .take_while(|p| !p.ends_with("cmd.exe"))
            .collect::<Vec<_>>()
    };
    #[cfg(not(windows))]
    let candidates = [program];
    for path in candidates {
        let mut cmd = build_command(&path, &home, &settings).map_err(|err| {
            if err == resolve::CLI_PATH_CONFLICT {
                return err;
            }
            eprintln!("[terminal] installer environment failed: {err}");
            SPAWN_FAILED.to_owned()
        })?;
        cmd.args(args);
        match slave.spawn_command(cmd) {
            Ok(child) => return Ok(child),
            Err(_) => eprintln!(
                "[terminal] installer shell failed to start: {}",
                path.display()
            ),
        }
    }
    Err(SPAWN_FAILED.to_owned())
}

/// Keep an incomplete code point between reads. Invalid bytes must not
/// discard the rest of the chunk (including a following valid character).
fn emit_decoded(pending: &mut Vec<u8>, emit: &mut impl FnMut(String)) {
    loop {
        match std::str::from_utf8(&pending) {
            Ok(decoded) => {
                emit(decoded.to_string());
                pending.clear();
                break;
            }
            Err(error) => {
                let valid_up_to = error.valid_up_to();
                if valid_up_to > 0 {
                    emit(String::from_utf8_lossy(&pending[..valid_up_to]).into_owned());
                    pending.drain(..valid_up_to);
                }
                // Incomplete trailing sequence: wait for more bytes.
                if error.error_len().is_none() {
                    break;
                }
                // Invalid bytes: drop them and resync.
                let invalid_len = error.error_len().unwrap_or(1);
                pending.drain(..invalid_len.min(pending.len()));
            }
        }
    }
}

fn pump_output(reader: &mut dyn Read, mut emit: impl FnMut(String) -> bool) -> std::io::Result<()> {
    let mut buffer = [0u8; 8192];
    let mut pending = Vec::new();
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(count) => {
                pending.extend_from_slice(&buffer[..count]);
                let mut listening = true;
                emit_decoded(&mut pending, &mut |text| listening &= emit(text));
                if !listening {
                    return Ok(());
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

fn read_output(mut reader: Reader, tx: mpsc::Sender<String>) -> std::io::Result<()> {
    match pump_output(&mut reader, |text| tx.blocking_send(text).is_ok()) {
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        #[cfg(unix)]
        Err(e) if e.raw_os_error() == Some(libc::EIO) => Ok(()),
        result => result,
    }
}

fn output_event(sink: &Arc<EventSink>, id: &str, instance: &str, data: String, terminated: bool) {
    sink.push(serde_json::json!({
        "id": id, "instanceId": instance, "data": data, "terminated": terminated,
    }));
}

enum Launch {
    Shell(Child),
    Reserved(Slave, oneshot::Receiver<InstallRequest>),
}

// A separate job is needed for portable-pty children (the engine helper
// accepts tokio::process::Child). Use only the handle returned by our spawn.
#[cfg(windows)]
fn installer_job(
    child: &dyn portable_pty::Child,
) -> windows::core::Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::FromRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::*;
    let handle = child
        .as_raw_handle()
        .ok_or_else(windows::core::Error::from_win32)?;
    // SAFETY: owned job handle is closed exactly once, and the child lives
    // until after assignment. KILL_ON_JOB_CLOSE covers installer descendants.
    unsafe {
        let job = CreateJobObjectW(None, None)?;
        let owned = std::os::windows::io::OwnedHandle::from_raw_handle(job.0);
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of_val(&info) as u32,
        )?;
        AssignProcessToJobObject(job, HANDLE(handle))?;
        Ok(owned)
    }
}

// Bind the tree on the spawning thread, before returning the child to the
// async supervisor. A wrapper can exit with its descendants still alive.
struct InstallerTree {
    #[cfg(windows)]
    _job: std::os::windows::io::OwnedHandle,
    #[cfg(unix)]
    group: i32,
}

impl InstallerTree {
    fn attach(child: &dyn portable_pty::Child) -> Result<Self, String> {
        #[cfg(windows)]
        {
            installer_job(child)
                .map(|job| Self { _job: job })
                .map_err(|e| format!("installer job assignment failed: {e}"))
        }
        #[cfg(unix)]
        {
            // portable-pty uses setsid. Never signal group 0 or -1.
            let group = child
                .process_id()
                .and_then(|id| i32::try_from(id).ok())
                .filter(|id| *id > 1)
                .ok_or("missing installer process group")?;
            Ok(Self { group })
        }
    }
}

#[cfg(unix)]
impl Drop for InstallerTree {
    fn drop(&mut self) {
        // Sweep even after a successful/failed direct child exit. Inherited
        // slave descriptors otherwise keep the PTY reader waiting forever.
        if unsafe { libc::kill(-self.group, libc::SIGKILL) } != 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                eprintln!("[terminal] installer process group cleanup failed: {error}");
            }
        }
    }
}

async fn monitor_child(
    mut child: Child,
    tree: Option<InstallerTree>,
    cancel: &mut watch::Receiver<bool>,
    reader: &tauri::async_runtime::JoinHandle<std::io::Result<()>>,
    reply: Option<&oneshot::Sender<InstallResult>>,
    timeout: Duration,
) -> InstallResult {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut eof = None;
    let reason = loop {
        if *cancel.borrow() || reply.is_some_and(|tx| tx.is_closed()) {
            break CANCELLED;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                return if status.success() {
                    Ok(())
                } else {
                    Err(FAILED.to_owned())
                }
            }
            Ok(None) => {}
            Err(error) => {
                eprintln!("[terminal] wait for child failed: {error}");
                break EXITED;
            }
        }
        if reply.is_some() && tokio::time::Instant::now() >= deadline {
            break "CLI_INSTALL_TIMEOUT";
        }
        if reader.inner().is_finished() {
            // On Unix the last slave can close just before waitpid reports
            // exit. Allow that race, but EOF alone can never mean success.
            if eof.get_or_insert_with(std::time::Instant::now).elapsed()
                > Duration::from_millis(150)
            {
                break EXITED;
            }
        }
        tokio::select! {
            _ = cancel.changed() => {},
            _ = tokio::time::sleep(Duration::from_millis(50)) => {},
        }
    };
    if let Some(tree) = tree {
        drop(tree);
    } else if let Err(error) = child.kill() {
        eprintln!("[terminal] failed to stop PTY child: {error}");
    }
    let reap = tauri::async_runtime::spawn_blocking(move || child.wait());
    if !matches!(
        tokio::time::timeout(Duration::from_secs(2), reap).await,
        Ok(Ok(Ok(_)))
    ) {
        eprintln!("[terminal] PTY child reap failed or timed out");
    }
    Err(reason.to_owned())
}

async fn supervise(
    registry: TerminalRegistry,
    sink: Arc<EventSink>,
    id: String,
    session: Arc<TerminalSession>,
    launch: Launch,
    reader: Reader,
    timeout: Duration,
) {
    let mut cancel = session.cancel.subscribe();
    let mut reply = None;
    let child = match launch {
        Launch::Shell(child) => Ok((child, None)),
        Launch::Reserved(slave, request) => {
            let request = tokio::select! {
                req = request => req.ok(),
                _ = cancel.wait_for(|v| *v) => None,
                // The renderer can disappear before cli_update submits its
                // plan. Do not pin a PTY slot indefinitely in that case.
                _ = tokio::time::sleep(timeout) => None,
            };
            match request {
                Some(req) if !*cancel.borrow() && !req.reply.is_closed() => {
                    reply = Some(req.reply);
                    tauri::async_runtime::spawn_blocking(move || {
                        let mut child = spawn_installer(slave.as_ref(), &req.argv)?;
                        match InstallerTree::attach(child.as_ref()) {
                            Ok(tree) => Ok((child, Some(tree))),
                            Err(error) => {
                                eprintln!("[terminal] {error}");
                                if let Err(error) = child.kill() {
                                    eprintln!(
                                        "[terminal] failed to stop unguarded installer: {error}"
                                    );
                                }
                                // Never block the supervisor on a failed kill.
                                tauri::async_runtime::spawn_blocking(move || child.wait());
                                Err(SPAWN_FAILED.to_owned())
                            }
                        }
                    })
                    .await
                    .unwrap_or_else(|e| {
                        eprintln!("[terminal] installer spawn task failed: {e}");
                        Err(SPAWN_FAILED.to_owned())
                    })
                }
                _ => Err(CANCELLED.to_owned()),
            }
        }
    };
    let (tx, mut rx) = mpsc::channel(32);
    let read_task = tauri::async_runtime::spawn_blocking(move || read_output(reader, tx));
    let output = Arc::clone(&sink);
    let tab_id = id.clone();
    let instance = session.opened.instance_id.clone();
    let mut forward = tokio::spawn(async move {
        while let Some(data) = rx.recv().await {
            output_event(&output, &tab_id, &instance, data, false);
        }
    });
    let mut result = match child {
        Ok((child, tree)) => {
            monitor_child(
                child,
                tree,
                &mut cancel,
                &read_task,
                reply.as_ref(),
                timeout,
            )
            .await
        }
        Err(error) => Err(error),
    };
    // A retained ConPTY master can prevent EOF forever. Drop it off the
    // async executor while the reader continues to drain its final bytes.
    let master = session.master.lock().await.take();
    let close = tauri::async_runtime::spawn_blocking(move || drop(master));
    let drain = async {
        // A reader error still leaves legitimate chunks in the channel.
        // Join the forwarder even on failure before publishing termination.
        let (closed, read, forwarded) = tokio::join!(close, read_task, &mut forward);
        closed.map_err(|e| e.to_string())?;
        forwarded.map_err(|e| e.to_string())?;
        read.map_err(|e| e.to_string())?.map_err(|e| e.to_string())
    };
    match tokio::time::timeout(Duration::from_secs(3), drain).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            eprintln!("[terminal] PTY output drain failed: {error}");
            result = result.and(Err(EXITED.to_owned()));
        }
        Err(_) => {
            // join! may already have consumed the completed forwarder.
            if !forward.is_finished() {
                forward.abort();
                let _ = forward.await;
            }
            eprintln!("[terminal] PTY output drain timed out");
            result = result.and(Err(EXITED.to_owned()));
        }
    }
    {
        let mut sessions = registry.lock().await;
        if sessions
            .get(&id)
            .is_some_and(|active| Arc::ptr_eq(active, &session))
        {
            sessions.remove(&id);
        }
    }
    output_event(&sink, &id, &session.opened.instance_id, String::new(), true);
    // Deliver the final batch before the update IPC resolves. The caller
    // releases reservations that still appear unbound in the frontend.
    sink.flush();
    session.finished.send_replace(true);
    if let Some(reply) = reply {
        let _ = reply.send(result);
    }
}

async fn session_by_id(
    registry: &TerminalRegistry,
    id: &str,
) -> Result<Arc<TerminalSession>, String> {
    registry
        .lock()
        .await
        .get(id)
        .cloned()
        .ok_or_else(|| "Terminal session not found".to_owned())
}

async fn stop(session: &TerminalSession) {
    session.cancel.send_replace(true);
    let mut finished = session.finished.subscribe();
    let _ = finished.wait_for(|v| *v).await;
}

pub async fn kill_all(registry: &TerminalRegistry) {
    let sessions: Vec<_> = registry
        .lock()
        .await
        .drain()
        .map(|(_, session)| session)
        .collect();
    for session in &sessions {
        session.cancel.send_replace(true);
    }
    for session in sessions {
        stop(&session).await;
    }
}

fn pty_size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        rows: rows.max(2),
        cols: cols.max(2),
        pixel_width: 0,
        pixel_height: 0,
    }
}

fn existing_session(
    session: &TerminalSession,
    purpose: TerminalPurpose,
) -> Result<OpenedTerminal, String> {
    if session.purpose != purpose || *session.cancel.borrow() {
        return Err(EXITED.to_owned());
    }
    Ok(session.opened.clone())
}

#[tauri::command]
pub async fn terminal_open(
    id: String,
    cwd: String,
    cols: u16,
    rows: u16,
    purpose: Option<TerminalPurpose>,
    state: State<'_, AppState>,
) -> Result<OpenedTerminal, String> {
    open(
        &state.terminals,
        &state.terminal_sink,
        id,
        PathBuf::from(cwd),
        pty_size(cols, rows),
        purpose.unwrap_or_default(),
        INSTALL_TIMEOUT,
    )
    .await
}

async fn open(
    registry: &TerminalRegistry,
    sink: &Arc<EventSink>,
    id: String,
    cwd: PathBuf,
    size: PtySize,
    purpose: TerminalPurpose,
    timeout: Duration,
) -> Result<OpenedTerminal, String> {
    if id.is_empty() {
        return Err("terminal id is required".to_owned());
    }
    if let Some(session) = registry.lock().await.get(&id) {
        return existing_session(session, purpose);
    }
    let registry = Arc::clone(registry);
    let sink = Arc::clone(sink);
    // Filesystem, registry, npm and ConPTY operations can all block. Do not
    // occupy the async executor which also drains and reaps existing PTYs.
    tokio::task::spawn_blocking(move || {
        if !cwd.is_dir() {
            return Err(format!("terminal cwd does not exist: {}", cwd.display()));
        }

        let shell = if purpose == TerminalPurpose::Installer {
            None
        } else {
            let settings = crate::settings::read_settings()?;
            let candidates = shell_candidates(&settings, purpose);
            let first = candidates.first().ok_or_else(|| SPAWN_FAILED.to_owned())?;
            let command = build_command(first, &cwd, &settings)?;
            Some((candidates, command, settings))
        };
        let mut sessions = registry.blocking_lock();
        if let Some(session) = sessions.get(&id) {
            return existing_session(session, purpose);
        }
        if sessions.len() >= MAX_TERMINAL_SESSIONS {
            return Err(format!(
                "terminal session limit ({MAX_TERMINAL_SESSIONS}) reached; close one first"
            ));
        }
        let pair = native_pty_system()
            .openpty(size)
            .map_err(|e| format!("failed to open pty: {e}"))?;
        let reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| format!("failed to open pty reader: {e}"))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| format!("failed to open pty writer: {e}"))?;
        let (launch, host, bind) = if let Some((candidates, command, settings)) = shell {
            let (child, host) =
                spawn_shell(pair.slave.as_ref(), candidates, command, &cwd, &settings)?;
            (Launch::Shell(child), Some(host), None)
        } else {
            let (tx, rx) = oneshot::channel();
            (Launch::Reserved(pair.slave, rx), None, Some(tx))
        };
        let opened = OpenedTerminal {
            instance_id: uuid::Uuid::new_v4().to_string(),
            host,
        };
        let session = Arc::new(TerminalSession {
            opened: opened.clone(),
            purpose,
            master: Mutex::new(Some(pair.master)),
            writer: Mutex::new(writer),
            bind: Mutex::new(bind),
            cancel: watch::channel(false).0,
            finished: watch::channel(false).0,
        });
        sessions.insert(id.clone(), Arc::clone(&session));
        drop(sessions);
        tokio::spawn(supervise(
            registry, sink, id, session, launch, reader, timeout,
        ));
        Ok(opened)
    })
    .await
    .map_err(|err| format!("terminal open task failed: {err}"))?
}

/// Desktop CLI update only. No command registration and no renderer argv.
pub(crate) async fn run_visible_installer(
    state: &AppState,
    tab: &InstallTab,
    argv: &[String],
) -> Result<(), String> {
    bind_installer(&state.terminals, tab, argv).await
}

async fn bind_installer(
    registry: &TerminalRegistry,
    tab: &InstallTab,
    argv: &[String],
) -> InstallResult {
    let session = session_by_id(registry, &tab.id)
        .await
        .map_err(|_| EXITED.to_owned())?;
    if session.purpose != TerminalPurpose::Installer
        || session.opened.instance_id != tab.instance_id
    {
        return Err(EXITED.to_owned());
    }
    if *session.cancel.borrow() {
        return Err(CANCELLED.to_owned());
    }
    let bind = session
        .bind
        .lock()
        .await
        .take()
        .ok_or_else(|| EXITED.to_owned())?;
    let (reply, result) = oneshot::channel();
    bind.send(InstallRequest {
        argv: argv.to_owned(),
        reply,
    })
    .map_err(|_| CANCELLED.to_owned())?;
    result.await.map_err(|_| {
        if *session.cancel.borrow() {
            CANCELLED
        } else {
            EXITED
        }
        .to_owned()
    })?
}

#[tauri::command]
pub async fn terminal_write(
    id: String,
    data: String,
    instance_id: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let session = session_by_id(&state.terminals, &id).await?;
    if instance_id.is_some_and(|expected| expected != session.opened.instance_id) {
        return Err(EXITED.into());
    }
    if session.purpose == TerminalPurpose::Installer {
        // Renderer input must never turn a reserved installer into a shell.
        if data.contains('\x03') {
            stop(&session).await;
        }
        return Ok(());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let mut writer = session.writer.blocking_lock();
        writer
            .write_all(data.as_bytes())
            .and_then(|()| writer.flush())
            .map_err(|e| format!("failed to write to pty: {e}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn terminal_resize(
    id: String,
    cols: u16,
    rows: u16,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let session = session_by_id(&state.terminals, &id).await?;
    let master = session.master.lock().await;
    master
        .as_ref()
        .ok_or_else(|| EXITED.to_owned())?
        .resize(pty_size(cols, rows))
        .map_err(|e| format!("failed to resize pty: {e}"))
}

#[tauri::command]
pub async fn terminal_close(id: String, state: State<'_, AppState>) -> Result<(), String> {
    let session = state.terminals.lock().await.remove(&id);
    if let Some(session) = session {
        stop(&session).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_read_boundaries_preserve_utf8_and_escape_sequences() {
        let bytes = "A中华🙂\x1b[1m回车\r\n".as_bytes();
        for width in 1..=bytes.len() {
            let mut pending = Vec::new();
            let mut output = String::new();
            for chunk in bytes.chunks(width) {
                pending.extend_from_slice(chunk);
                emit_decoded(&mut pending, &mut |value| output.push_str(&value));
            }
            assert!(pending.is_empty());
            assert_eq!(output.as_bytes(), bytes);
        }
    }

    #[test]
    fn interrupted_read_can_resume_before_a_real_failure() {
        struct Reader(u8);
        impl Read for Reader {
            fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
                self.0 += 1;
                match self.0 {
                    1 => Err(std::io::ErrorKind::Interrupted.into()),
                    2 => {
                        bytes[..3].copy_from_slice(b"x\xffy");
                        Ok(3)
                    }
                    _ => Err(std::io::ErrorKind::BrokenPipe.into()),
                }
            }
        }
        let mut output = String::new();
        let result = pump_output(&mut Reader(0), |s| { output.push_str(&s); true });
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::BrokenPipe);
        assert_eq!(output, "xy");
    }


    #[cfg(windows)]
    #[test]
    fn broken_pwsh_falls_back_to_the_actual_host_and_scripts_are_never_candidates() {
        let cwd = std::env::temp_dir().join(format!("ccgui shell {}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&cwd).unwrap();
        let mut settings = AppSettings::default();
        let defaults = resolve::windows_shell_candidates();
        for ext in ["cmd", "bat", "ps1"] {
            let script = cwd.join(format!("pwsh.{ext}"));
            std::fs::write(&script, "exit 1").unwrap();
            settings.terminal_shell_path = Some(script.to_string_lossy().into_owned());
            assert_eq!(
                shell_candidates(&settings, TerminalPurpose::Interactive),
                defaults
            );
        }
        let legacy = shell_candidates(&settings, TerminalPurpose::LegacyCmd);
        assert!(legacy[0].ends_with("cmd.exe"));
        let broken = cwd.join("pwsh.exe");
        std::fs::write(&broken, b"invalid image").unwrap();
        settings.terminal_shell_path = Some(broken.to_string_lossy().into_owned());
        let candidates = shell_candidates(&settings, TerminalPurpose::LegacyCmd);
        assert_eq!(candidates[0], resolve::strip_verbatim(broken.canonicalize().unwrap()));
        let pair = native_pty_system().openpty(pty_size(80, 24)).unwrap();
        let template = build_command(&broken, &cwd, &settings).unwrap();
        let (mut child, host) =
            spawn_shell(pair.slave.as_ref(), candidates, template, &cwd, &settings).unwrap();
        assert_eq!(Path::new(&host.shell_path), legacy[0]);
        child.kill().unwrap();
        child.wait().unwrap();
        drop(pair);
        std::fs::remove_dir_all(cwd).unwrap();
    }

    #[derive(Default)]
    struct Output(std::sync::Mutex<Vec<serde_json::Value>>);

    impl crate::event_sink::Emit for Output {
        fn emit_json(&self, name: &str, raw: &str) {
            assert_eq!(name, TERMINAL_OUTPUT_EVENT);
            self.0
                .lock()
                .unwrap()
                .extend(serde_json::from_str::<Vec<serde_json::Value>>(raw).unwrap());
        }
    }

    async fn reserve(
        registry: &TerminalRegistry,
        sink: &Arc<EventSink>,
        timeout: Duration,
    ) -> InstallTab {
        let id = "install".to_owned();
        let opened = open(
            registry,
            sink,
            id.clone(),
            std::env::temp_dir(),
            pty_size(80, 24),
            TerminalPurpose::Installer,
            timeout,
        )
        .await
        .unwrap();
        assert!(opened.host.is_none());
        InstallTab {
            id,
            instance_id: opened.instance_id,
        }
    }

    fn fixture_argv(command: &str) -> Vec<String> {
        #[cfg(windows)]
        let mut argv = vec![
            resolve::preferred_windows_powershell()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            "-NoLogo".to_owned(),
            "-NonInteractive".to_owned(),
            "-NoProfile".to_owned(),
            "-Command".to_owned(),
        ];
        #[cfg(not(windows))]
        let mut argv = vec!["/bin/sh".to_owned(), "-c".to_owned()];
        argv.push(command.to_owned());
        argv
    }

    #[tokio::test]
    async fn installer_status_follows_child_exit_and_output_precedes_one_termination() {
        let registry = TerminalRegistry::default();
        let output = Arc::new(Output::default());
        let sink = EventSink::with_name(output.clone(), TERMINAL_OUTPUT_EVENT);
        for (code, expected) in [(0, Ok(())), (7, Err(FAILED.to_owned()))] {
            let tab = reserve(&registry, &sink, Duration::from_secs(20)).await;
            let stale = InstallTab {
                id: tab.id.clone(),
                instance_id: "old".into(),
            };
            let argv = fixture_argv(&format!("echo final-output; exit {code}"));
            assert_eq!(
                bind_installer(&registry, &stale, &argv).await,
                Err(EXITED.to_owned())
            );
            assert_eq!(bind_installer(&registry, &tab, &argv).await, expected);
            assert!(registry.lock().await.is_empty());
            sink.flush();
            let captured = output.0.lock().unwrap();
            let events: Vec<_> = captured
                .iter()
                .filter(|e| e["instanceId"] == tab.instance_id)
                .collect();
            assert_eq!(events.iter().filter(|e| e["terminated"] == true).count(), 1);
            assert_eq!(events.last().unwrap()["terminated"], true);
            let text: String = events.iter().map(|e| e["data"].as_str().unwrap()).collect();
            assert!(text.contains("final-output"), "{text:?}");
        }
    }

    #[tokio::test]
    async fn failed_installer_does_not_leave_a_descendant_holding_the_pty() {
        let registry = TerminalRegistry::default();
        let sink = EventSink::with_name(Arc::new(Output::default()), TERMINAL_OUTPUT_EVENT);
        let tab = reserve(&registry, &sink, INSTALL_TIMEOUT).await;
        let marker = std::env::temp_dir().join(format!("ccgui-survivor-{}", uuid::Uuid::new_v4()));
        let ready = marker.with_extension("ready");
        #[cfg(windows)]
        let command = {
            let script = marker.with_extension("cjs");
            std::fs::write(&script, r#"
const fs = require('fs');
const marker = __filename.slice(0, -4);
if (process.argv[2]) {
  fs.writeFileSync(marker + '.ready', '');
  setTimeout(() => fs.writeFileSync(marker, ''), 1500);
} else {
  require('child_process').spawn(process.execPath, [__filename, 'child'], {stdio:'inherit'}).unref();
  const wait = setInterval(() => { if (fs.existsSync(marker + '.ready')) clearInterval(wait); }, 10);
  setTimeout(() => process.exit(8), 5000).unref();
}
"#).unwrap();
            format!(
                "node '{}'; exit 7",
                script.display().to_string().replace('\'', "''")
            )
        };
        #[cfg(unix)]
        let command = format!("file='{}'; (touch \"$file.ready\"; sleep 1; touch \"$file\") & while [ ! -f \"$file.ready\" ]; do sleep .01; done; exit 7", marker.display().to_string().replace('\'', "'\\''"));
        assert_eq!(
            bind_installer(&registry, &tab, &fixture_argv(&command)).await,
            Err(FAILED.into())
        );
        assert!(ready.exists(), "descendant never started");
        std::fs::remove_file(ready).unwrap();
        #[cfg(windows)]
        std::fs::remove_file(marker.with_extension("cjs")).unwrap();
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(!marker.exists(), "installer descendant survived its parent");
    }

    #[tokio::test]
    async fn abandoned_installer_reservation_expires_without_a_bind() {
        let registry = TerminalRegistry::default();
        let sink = EventSink::with_name(Arc::new(Output::default()), TERMINAL_OUTPUT_EVENT);
        let tab = reserve(&registry, &sink, Duration::from_millis(100)).await;
        let session = session_by_id(&registry, &tab.id).await.unwrap();
        let mut finished = session.finished.subscribe();
        tokio::time::timeout(Duration::from_secs(5), finished.wait_for(|v| *v))
            .await
            .unwrap()
            .unwrap();
        assert!(registry.lock().await.is_empty());
        assert_eq!(
            bind_installer(&registry, &tab, &fixture_argv("exit 0")).await,
            Err(EXITED.into())
        );
    }

    #[tokio::test]
    async fn installer_timeout_close_and_duplicate_binding_settle_once() {
        let registry = TerminalRegistry::default();
        let output = Arc::new(Output::default());
        let sink = EventSink::with_name(output.clone(), TERMINAL_OUTPUT_EVENT);
        #[cfg(windows)]
        let argv = fixture_argv("Start-Sleep -Seconds 30");
        #[cfg(not(windows))]
        let argv = fixture_argv("sleep 30");
        let tab = reserve(&registry, &sink, Duration::from_millis(100)).await;
        assert_eq!(
            bind_installer(&registry, &tab, &argv).await,
            Err("CLI_INSTALL_TIMEOUT".into())
        );
        let tab = reserve(&registry, &sink, INSTALL_TIMEOUT).await;
        let session = session_by_id(&registry, &tab.id).await.unwrap();
        let install = bind_installer(&registry, &tab, &argv);
        let cancel = async {
            while session.bind.lock().await.is_some() {
                tokio::task::yield_now().await;
            }
            assert_eq!(
                bind_installer(&registry, &tab, &argv).await,
                Err(EXITED.into())
            );
            stop(&session).await;
        };
        let (result, ()) = tokio::join!(install, cancel);
        assert_eq!(result, Err(CANCELLED.into()));
        assert!(registry.lock().await.is_empty());
        sink.flush();
        assert_eq!(
            output
                .0
                .lock()
                .unwrap()
                .iter()
                .filter(|e| e["terminated"] == true)
                .count(),
            2
        );
    }

    /// A `REG_MULTI_SZ` variable handed over by portable-pty keeps its NUL
    /// separators; they must not reach CreateProcessW (#1626).
    #[test]
    fn normalize_env_value_rejoins_reg_multi_sz() {
        let raw = "C:\\a\0C:\\b\0";
        let normalized = normalize_env_value(raw);
        assert!(
            !normalized.contains('\0'),
            "NUL survived normalization: {normalized:?}"
        );
        assert_eq!(normalized, "C:\\a;C:\\b");
    }

    #[test]
    fn normalize_env_value_leaves_ordinary_values_alone() {
        assert_eq!(normalize_env_value("C:\\a;C:\\b"), "C:\\a;C:\\b");
        assert_eq!(normalize_env_value(""), "");
        assert_eq!(
            normalize_env_value("%USERPROFILE%\\bin"),
            "%USERPROFILE%\\bin"
        );
    }

    /// The real spawn path: a command carrying a NUL-separated value must
    /// still start a shell. Before the fix this failed with
    /// `CreateProcessW ... failed: 参数错误 (os error 87)`.
    #[cfg(windows)]
    #[test]
    fn spawn_shell_with_nul_env_value() {
        let cwd = std::env::current_dir().expect("cwd");
        let mut cmd = build_command(
            Path::new(&resolve_shell_path()),
            &cwd,
            &AppSettings::default(),
        )
        .unwrap();
        // Stand-in for the `PSModulePath` that portable-pty copies out of the
        // registry: REG_MULTI_SZ, embedded NULs intact.
        cmd.env("PSModulePath", "C:\\a\0C:\\b\0");
        normalize_command_env(&mut cmd);
        let value = cmd
            .get_env("PSModulePath")
            .expect("PSModulePath present")
            .to_string_lossy()
            .into_owned();

        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: 10,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("openpty");
        let mut child = pair
            .slave
            .spawn_command(cmd)
            .expect("spawn shell with normalized env");
        let _ = child.kill();

        assert!(!value.contains('\0'), "NUL survived: {value:?}");
    }

    #[test]
    fn build_shell_command_merges_cli_search_path() {
        let cwd = std::env::current_dir().expect("cwd");
        let cmd = build_command(
            Path::new(&resolve_shell_path()),
            &cwd,
            &AppSettings::default(),
        )
        .unwrap();
        let path = cmd
            .iter_full_env_as_str()
            .find(|(key, _)| key.eq_ignore_ascii_case("PATH"))
            .map(|(_, value)| value.to_string())
            .expect("PATH present on shell command");
        let actual_dirs: Vec<std::path::PathBuf> = std::env::split_paths(&path).collect();
        let expected_path = crate::engine::resolve::cli_search_path();
        for dir in std::env::split_paths(&expected_path) {
            assert!(
                actual_dirs.iter().any(|existing| {
                    #[cfg(windows)]
                    {
                        existing
                            .to_string_lossy()
                            .eq_ignore_ascii_case(&dir.to_string_lossy())
                    }
                    #[cfg(not(windows))]
                    {
                        existing == &dir
                    }
                }),
                "missing CLI search dir {:?} in shell PATH {:?}",
                dir,
                actual_dirs
            );
        }
    }
}
