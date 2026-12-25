//! Integrated terminal: one PTY session per frontend terminal tab.
//!
//! Output is pushed through the terminal `EventSink` (32ms / 64KB batching)
//! as `terminal://output` arrays of `{ id, data }` so output floods (e.g.
//! `cat` of a large file) never swamp the IPC channel with one event per
//! 8KB read.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::Arc;

use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use serde::Serialize;
use tauri::State;
use tokio::sync::Mutex;

use crate::event_sink::EventSink;
use crate::AppState;

pub const TERMINAL_OUTPUT_EVENT: &str = "terminal://output";

pub struct TerminalSession {
    pub master: Mutex<Box<dyn portable_pty::MasterPty + Send>>,
    pub writer: Mutex<Box<dyn Write + Send>>,
    pub child: Mutex<Box<dyn portable_pty::Child + Send>>,
}

/// Sessions keyed by frontend-generated terminal id (globally unique).
pub type TerminalRegistry = Arc<Mutex<HashMap<String, Arc<TerminalSession>>>>;

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct TerminalOutput {
    id: String,
    data: String,
}

#[cfg(any(windows, test))]
fn select_windows_powershell_from(
    candidates: &[std::path::PathBuf],
    fallback_system_root: &str,
) -> String {
    if let Some(found) = candidates
        .iter()
        .find(|candidate| candidate.is_absolute() && candidate.is_file())
    {
        return found.to_string_lossy().into_owned();
    }
    let root = if fallback_system_root.trim().is_empty() {
        "C:\\Windows"
    } else {
        fallback_system_root.trim().trim_end_matches('\\')
    };
    format!("{root}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe")
}

/// Preferred PowerShell executable on Windows, always as an absolute path:
/// PowerShell 7 (`pwsh.exe`) when installed, otherwise Windows PowerShell 5.1.
#[cfg(windows)]
pub(crate) fn preferred_windows_powershell() -> String {
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    if let Some(pf) = std::env::var_os("ProgramFiles").filter(|v| !v.is_empty()) {
        candidates.push(std::path::PathBuf::from(pf).join(r"PowerShell\7\pwsh.exe"));
    }
    if let Some(pf86) = std::env::var_os("ProgramFiles(x86)").filter(|v| !v.is_empty()) {
        candidates.push(std::path::PathBuf::from(pf86).join(r"PowerShell\7\pwsh.exe"));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        candidates.push(std::path::PathBuf::from(local).join(r"Microsoft\WindowsApps\pwsh.exe"));
    }
    if let Some(found) = crate::engine::resolve::find_cli_binary("pwsh", None) {
        if found.is_absolute() {
            candidates.push(found);
        }
    }
    let system_root = std::env::var("SystemRoot")
        .ok()
        .filter(|root| !root.trim().is_empty())
        .unwrap_or_else(|| "C:\\Windows".to_string());
    candidates.push(
        std::path::PathBuf::from(system_root.trim_end_matches('\\'))
            .join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
    );
    select_windows_powershell_from(&candidates, &system_root)
}

fn default_shell_path() -> String {
    #[cfg(windows)]
    {
        let ps = preferred_windows_powershell();
        if std::path::Path::new(&ps).is_file() {
            ps
        } else {
            std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_string())
        }
    }
    #[cfg(not(windows))]
    {
        std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".to_string())
    }
}
/// Settings "terminalShellPath" wins when set and valid; anything else (unset,
/// blank, hand-edited junk) falls back to the auto-detected shell so a bad
/// value can never wedge every terminal spawn.
pub(crate) fn resolve_shell_path() -> String {
    let configured = crate::settings::read_settings()
        .ok()
        .and_then(|s| s.terminal_shell_path)
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty());
    match configured {
        Some(path) => match crate::settings::validate_bin_override(&path) {
            Ok(canonical) => canonical.to_string_lossy().into_owned(),
            Err(_) => default_shell_path(),
        },
        None => default_shell_path(),
    }
}

/// Host facts needed to quote input for the shell that actually owns the PTY.
/// This deliberately comes from the native host: web-access renderers may run
/// on a different OS from the terminal.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalHostInfo {
    platform: &'static str,
    shell_path: String,
}

#[tauri::command]
pub fn terminal_host_info() -> TerminalHostInfo {
    TerminalHostInfo {
        platform: std::env::consts::OS,
        shell_path: resolve_shell_path(),
    }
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

/// Everything `terminal_open` puts on the shell command line, aside from the
/// PTY itself. Split out so the spawn path can be exercised without an app.
fn build_shell_command(shell: &str, cwd: &std::path::Path) -> CommandBuilder {
    let mut cmd = CommandBuilder::new(shell);
    cmd.cwd(cwd);
    // `-i` for an interactive shell (aliases, prompt). N/A for cmd.exe.
    #[cfg(not(windows))]
    cmd.arg("-i");
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    let locale = resolve_locale();
    cmd.env("LANG", &locale);
    cmd.env("LC_ALL", &locale);
    cmd.env("LC_CTYPE", &locale);
    // Merge the live CLI search PATH (including Windows registry User/Machine
    // PATH) so newly installed or upgraded CLIs are visible immediately
    // without restarting the app.
    let existing_path = cmd
        .iter_full_env_as_str()
        .find(|(key, _)| key.eq_ignore_ascii_case("PATH"))
        .map(|(_, value)| std::ffi::OsString::from(normalize_env_value(value)));
    cmd.env(
        "PATH",
        crate::engine::resolve::merge_cli_search_path(existing_path.as_deref()),
    );
    normalize_command_env(&mut cmd);
    cmd
}

/// Blocking PTY reads run on their own thread; decoded chunks go to the
/// batching sink. Splits only on UTF-8 boundaries so multibyte characters
/// straddling two reads survive intact.
fn spawn_reader(
    sink: Arc<EventSink>,
    registry: TerminalRegistry,
    id: String,
    session: Arc<TerminalSession>,
    mut reader: Box<dyn Read + Send>,
) {
    std::thread::spawn(move || {
        // sink.push schedules its flush via tokio::spawn; this std thread has
        // no runtime of its own, so enter the app runtime for the thread's
        // lifetime (plain Handle::enter, no block_on: reads must not block
        // the runtime).
        let runtime = tauri::async_runtime::handle();
        let _runtime_guard = match &runtime {
            tauri::async_runtime::RuntimeHandle::Tokio(handle) => Some(handle.enter()),
            // tauri's RuntimeHandle is effectively Tokio-only today; keep a
            // catch-all so a future second variant compiles unchanged.
            #[allow(unreachable_patterns)]
            _ => None,
        };
        let emit = |data: String| {
            if data.is_empty() {
                return;
            }
            let payload = serde_json::to_value(TerminalOutput {
                id: id.clone(),
                data,
            })
            .unwrap_or(serde_json::Value::Null);
            sink.push(payload);
        };
        let mut buffer = [0u8; 8192];
        let mut pending: Vec<u8> = Vec::new();
        let mut read_failed = false;
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => {
                    pending.extend_from_slice(&buffer[..count]);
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
                                    emit(
                                        String::from_utf8_lossy(&pending[..valid_up_to])
                                            .into_owned(),
                                    );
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
                Err(_) => {
                    read_failed = true;
                    break;
                }
            }
        }
        // Shell exited (or read failed): drop the session so a later write
        // fails with "not found" and the frontend respawns on demand. A read
        // FAILURE with the shell still alive is different from a clean EOF:
        // kill the shell too, or it leaks as an ownerless process.
        tauri::async_runtime::block_on(async move {
            if read_failed {
                kill_session(Arc::clone(&session)).await;
            }
            let mut sessions = registry.lock().await;
            if sessions
                .get(&id)
                .is_some_and(|current| Arc::ptr_eq(current, &session))
            {
                sessions.remove(&id);
            }
        });
    });
}

async fn kill_session(session: Arc<TerminalSession>) {
    let mut child = session.child.lock().await;
    let _ = child.kill();
}

/// Kill every session; called when the window is destroyed.
pub async fn kill_all(registry: &TerminalRegistry) {
    let sessions: Vec<Arc<TerminalSession>> = {
        let mut sessions = registry.lock().await;
        sessions.drain().map(|(_, session)| session).collect()
    };
    for session in sessions {
        kill_session(session).await;
    }
}

/// Global cap on live PTY sessions — each one owns a shell process and a
/// reader thread, so unbounded tabs would leak real resources.
const MAX_TERMINAL_SESSIONS: usize = 32;

#[tauri::command]
pub async fn terminal_open(
    id: String,
    cwd: String,
    cols: u16,
    rows: u16,
    state: State<'_, AppState>,
) -> Result<(), String> {
    if id.is_empty() {
        return Err("terminal id is required".to_string());
    }
    {
        let sessions = state.terminals.lock().await;
        if sessions.contains_key(&id) {
            return Ok(());
        }
        if sessions.len() >= MAX_TERMINAL_SESSIONS {
            return Err(format!(
                "terminal session limit ({MAX_TERMINAL_SESSIONS}) reached; close one first"
            ));
        }
    }
    let cwd_path = std::path::Path::new(&cwd);
    if !cwd_path.is_dir() {
        return Err(format!("terminal cwd does not exist: {cwd}"));
    }

    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(PtySize {
            rows: rows.max(2),
            cols: cols.max(2),
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| format!("failed to open pty: {e}"))?;

    let cmd = build_shell_command(&resolve_shell_path(), cwd_path);

    let child = pair
        .slave
        .spawn_command(cmd)
        .map_err(|e| format!("failed to spawn shell: {e}"))?;
    let reader = pair
        .master
        .try_clone_reader()
        .map_err(|e| format!("failed to open pty reader: {e}"))?;
    let writer = pair
        .master
        .take_writer()
        .map_err(|e| format!("failed to open pty writer: {e}"))?;

    let session = Arc::new(TerminalSession {
        master: Mutex::new(pair.master),
        writer: Mutex::new(writer),
        child: Mutex::new(child),
    });

    {
        let mut sessions = state.terminals.lock().await;
        // Lost a concurrent open race: keep the existing session.
        if sessions.contains_key(&id) {
            drop(sessions);
            kill_session(session).await;
            return Ok(());
        }
        sessions.insert(id.clone(), Arc::clone(&session));
    }
    spawn_reader(
        Arc::clone(&state.terminal_sink),
        Arc::clone(&state.terminals),
        id,
        session,
        reader,
    );
    Ok(())
}

#[tauri::command]
pub async fn terminal_write(
    id: String,
    data: String,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let session = {
        let sessions = state.terminals.lock().await;
        sessions
            .get(&id)
            .cloned()
            .ok_or_else(|| "Terminal session not found".to_string())?
    };
    // A large paste can exceed the PTY buffer and block mid-write; keep that
    // off the async worker threads.
    tauri::async_runtime::spawn_blocking(move || {
        tauri::async_runtime::block_on(async move {
            let mut writer = session.writer.lock().await;
            writer
                .write_all(data.as_bytes())
                .and_then(|()| writer.flush())
                .map_err(|e| format!("failed to write to pty: {e}"))
        })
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
    let session = {
        let sessions = state.terminals.lock().await;
        sessions
            .get(&id)
            .cloned()
            .ok_or_else(|| "Terminal session not found".to_string())?
    };
    let master = session.master.lock().await;
    master
        .resize(PtySize {
            rows: rows.max(2),
            cols: cols.max(2),
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| format!("failed to resize pty: {e}"))?;
    Ok(())
}

#[tauri::command]
pub async fn terminal_close(id: String, state: State<'_, AppState>) -> Result<(), String> {
    let session = {
        let mut sessions = state.terminals.lock().await;
        sessions.remove(&id)
    };
    // Closing an already-dead session is a no-op, not an error.
    if let Some(session) = session {
        kill_session(session).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(normalize_env_value("%USERPROFILE%\\bin"), "%USERPROFILE%\\bin");
    }

    /// The real spawn path: a command carrying a NUL-separated value must
    /// still start a shell. Before the fix this failed with
    /// `CreateProcessW ... failed: 参数错误 (os error 87)`.
    #[cfg(windows)]
    #[test]
    fn spawn_shell_with_nul_env_value() {
        let cwd = std::env::current_dir().expect("cwd");
        let mut cmd = build_shell_command(&default_shell_path(), &cwd);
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
    fn select_windows_powershell_prefers_pwsh_over_windows_powershell() {
        let root = std::env::temp_dir().join(format!("ccgui-ps-select-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("create temp dir");
        let pwsh = root.join("pwsh.exe");
        let winps = root.join("powershell.exe");
        std::fs::write(&pwsh, b"").expect("create pwsh");
        std::fs::write(&winps, b"").expect("create powershell");

        assert_eq!(
            select_windows_powershell_from(&[pwsh.clone(), winps.clone()], r"C:\Windows"),
            pwsh.to_string_lossy()
        );
        std::fs::remove_file(&pwsh).expect("remove pwsh");
        assert_eq!(
            select_windows_powershell_from(&[pwsh.clone(), winps.clone()], r"C:\Windows"),
            winps.to_string_lossy()
        );
        std::fs::remove_file(&winps).expect("remove powershell");
        assert_eq!(
            select_windows_powershell_from(&[pwsh, winps], r"C:\Windows"),
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn build_shell_command_merges_cli_search_path() {
        let cwd = std::env::current_dir().expect("cwd");
        let cmd = build_shell_command(&default_shell_path(), &cwd);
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
