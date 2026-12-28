//! Managed-CLI lifecycle behind the CLI 管理 settings header: local version
//! probe (`<bin> --version`), npm registry latest probe, and one-click
//! install/update. Generalizes the retired dsh-only dsh_cli_version /
//! dsh_cli_update pair to every engine.
//!
//! npm installs run inside the app with streamed output. Official installer
//! scripts (claude / codex native channel) are never run as a hidden child:
//! the plan carries the exact line the dialog types into the built-in
//! terminal, where the user watches it and can interrupt it.
//!
//! Probes run on explicit request only (settings page open, refresh button)
//! — never on a timer: `npm view` is a network call and every probe spawns
//! processes, so polling would keep the machine awake for nothing.

use std::time::Duration;

use serde::Serialize;
use tauri::State;

use crate::engine::{command_for_binary, resolve};
use crate::AppState;

mod process;
use process::{run_capture, run_streaming, ProgressReporter};

const CLI_VERSION_TIMEOUT: Duration = Duration::from_secs(10);
const NPM_VIEW_TIMEOUT: Duration = Duration::from_secs(15);
const INSTALL_TIMEOUT: Duration = Duration::from_secs(420);
/// Bytes of installer output quoted back in a failure error.
const ERROR_TAIL_CAP: usize = 2048;

/// npm-distributed engines → registry package. Grok / agy ship via their own
/// installer scripts (no npm distribution), so they get a local-version probe
/// only — no latest probe and no install/update action.
fn npm_package(engine: &str) -> Option<&'static str> {
    match engine {
        "claude" => Some("@anthropic-ai/claude-code"),
        "kimi" => Some("@moonshot-ai/kimi-code"),
        "codex" => Some("@openai/codex"),
        "pi" => Some("@earendil-works/pi-coding-agent"),
        "omp" => Some("@oh-my-pi/pi-coding-agent"),
        "dsh" => Some("@deepseek-ai/dsh"),
        "opencode" => Some("opencode-ai"),
        _ => None,
    }
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct CliVersionStatus {
    pub engine: String,
    pub installed: bool,
    pub local_version: Option<String>,
    /// Desktop settings only. Never return the command arguments or environment.
    pub executable_path: Option<String>,
    pub bundled: bool,
    pub probe_error: Option<&'static str>,
    pub latest_version: Option<String>,
    pub update_available: bool,
    /// How the install/update button acts: "npm" | "native"; null when the
    /// engine has no lifecycle action (grok).
    pub update_kind: Option<&'static str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateResult {
    pub ok: bool,
    pub version: Option<String>,
}
/// What the one-click install dialog shows before the user confirms:
/// the exact command plus a copy-paste fallback for manual runs.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CliUpdatePlan {
    pub engine: String,
    /// "install" | "update"
    pub action: &'static str,
    /// "npm" | "native" | "none"
    pub kind: &'static str,
    pub command: Vec<String>,
    pub manual_command: String,
    /// Set when the run happens in the built-in terminal (official installer
    /// scripts): the exact line the app types there, completion marker
    /// included. npm runs stay in the app (`cli_update`) and leave this null.
    pub terminal_command: Option<String>,
    pub can_run: bool,
    pub blockers: Vec<String>,
    pub platform: &'static str,
}

fn platform_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        "unknown"
    }
}

/// Claude Code / Codex ship both as npm packages and as native installer
/// builds; pushing an npm global install onto a native install would shadow
/// it with a second binary. The npm copy is either inside a node_modules tree
/// (unix: the bin symlink resolves into it) or an npm global shim sitting next
/// to one (Windows: `%APPDATA%\npm\<cli>.cmd` beside
/// `%APPDATA%\npm\node_modules\<package>`). Not installed → "native" (the
/// official installer is the default path).
fn native_or_npm_kind(engine: &str, bin: &str) -> &'static str {
    let resolved = std::fs::canonicalize(bin)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| bin.to_string());
    if resolved.contains("node_modules") || beside_npm_package(engine, bin) {
        "npm"
    } else {
        "native"
    }
}

/// `bin` is an npm global shim: its directory holds `node_modules/<package>`.
fn beside_npm_package(engine: &str, bin: &str) -> bool {
    let Some(package) = npm_package(engine) else {
        return false;
    };
    // Only an absolute shim path has a real install directory; a bare name
    // would resolve `node_modules` against the app's working directory.
    let path = std::path::Path::new(bin);
    path.is_absolute()
        && path
            .parent()
            .is_some_and(|dir| dir.join("node_modules").join(package).is_dir())
}

fn update_kind(engine: &str, bin: &str) -> Option<&'static str> {
    // The desktop app owns its private copy. Its installer and the npm
    // registry cannot update this binary.
    if engine == "codex" && resolve::is_desktop_codex(bin) {
        return None;
    }
    if engine == "claude" || engine == "codex" {
        return Some(native_or_npm_kind(engine, bin));
    }
    npm_package(engine).map(|_| "npm")
}

/// Where a planned install runs: npm installs stream inside the app's
/// dialog; the official installer scripts are typed into the built-in
/// terminal, where the user sees the command and its output and can Ctrl+C.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunLocation {
    App,
    Terminal,
}

fn run_location(kind: &str) -> Option<RunLocation> {
    match kind {
        "npm" => Some(RunLocation::App),
        "native" => Some(RunLocation::Terminal),
        _ => None,
    }
}

pub(crate) struct CliProbe {
    pub(crate) installed: bool,
    pub(crate) version: Option<String>,
    error: Option<&'static str>,
}

/// `<bin> --version`: first non-empty stdout line, 10s cap. A spawn failure
/// means not installed; a successful run with no version line still counts
/// as installed (we just have nothing to display).
pub(crate) async fn probe_local_version(bin: &str) -> CliProbe {
    let mut command = command_for_binary(bin);
    command.arg("--version");
    let output = match run_capture(&mut command, CLI_VERSION_TIMEOUT).await {
        Ok(output) => output,
        Err(error) => {
            let missing = error.kind() == std::io::ErrorKind::NotFound
                && !std::path::Path::new(bin).is_absolute();
            return CliProbe {
                installed: false,
                version: None,
                error: Some(if missing { "notFound" } else { "launchFailed" }),
            };
        }
    };
    let version = output
        .stdout
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string);
    let failed =
        output.timed_out || !output.status.is_some_and(|s| s.success()) || version.is_none();
    CliProbe {
        installed: true,
        version,
        error: failed.then_some("versionFailed"),
    }
}

/// Latest published version: `npm view <package> version`.
async fn probe_latest_version(package: &str) -> Option<String> {
    let npm = resolve::resolve_launchable_cli_binary("npm");
    let mut command = command_for_binary(&npm);
    command.args(["view", package, "version"]);
    let output = run_capture(&mut command, NPM_VIEW_TIMEOUT).await.ok()?;
    output
        .stdout
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string)
}

fn checked_engine(engine: &str) -> Result<String, String> {
    let trimmed = engine.trim();
    if crate::config::ENGINES.contains(&trimmed) {
        Ok(trimmed.to_string())
    } else {
        Err(format!("未知引擎：{engine}"))
    }
}

#[tauri::command]
pub async fn cli_version_status(
    engine: String,
    refresh_paths: Option<bool>,
) -> Result<CliVersionStatus, String> {
    let engine = checked_engine(&engine)?;
    let id = engine.clone();
    let bin = tauri::async_runtime::spawn_blocking(move || {
        if refresh_paths.unwrap_or(false) {
            resolve::clear_search_paths_cache();
        }
        let settings = crate::settings::read_settings().unwrap_or_default();
        crate::engine::engine_bin(&settings, &id)
    })
    .await
    .map_err(|error| format!("CLI lookup failed: {error}"))?;
    let bundled = engine == "codex" && resolve::is_desktop_codex(&bin);
    let package = if bundled { None } else { npm_package(&engine) };
    // Local probe and registry probe are independent — run them concurrently
    // so the header waits on the slower of the two, not the sum.
    let (local, latest) = tokio::join!(probe_local_version(&bin), async move {
        match package {
            Some(package) => probe_latest_version(package).await,
            None => None,
        }
    });
    let probe_error = if engine == "codex" { local.error } else { None };
    let local_version = local.version.filter(|_| probe_error.is_none());
    let update_available = match (
        local_version.as_deref().and_then(parse_version),
        latest.as_deref().and_then(parse_version),
    ) {
        (Some(local), Some(latest)) => latest > local,
        _ => false,
    };
    Ok(CliVersionStatus {
        update_kind: update_kind(&engine, &bin),
        executable_path: (engine == "codex" && std::path::Path::new(&bin).is_absolute())
            .then_some(bin),
        bundled,
        probe_error,
        engine,
        installed: local.installed,
        local_version,
        latest_version: latest,
        update_available,
    })
}

/// Execution plan for the confirm dialog: same argv the run uses, so the
/// preview can never drift from what actually executes.
#[tauri::command]
pub async fn cli_update_plan(engine: String) -> Result<CliUpdatePlan, String> {
    let engine = checked_engine(&engine)?;
    let settings = crate::settings::read_settings().unwrap_or_default();
    let bin = crate::engine::engine_bin(&settings, &engine);
    let installed = probe_local_version(&bin).await.installed;
    let kind = update_kind(&engine, &bin);
    let (command, manual_command, terminal_command, blockers) = match kind {
        Some("npm") => {
            let package = npm_package(&engine).expect("npm kind implies package");
            let (program, args) = npm_install_argv(package);
            let command: Vec<String> = std::iter::once(program).chain(args).collect();
            let manual = command.join(" ");
            (command, manual, None, Vec::new())
        }
        Some("native") => {
            let shell = shell_kind(&crate::terminal::resolve_shell_path());
            let line = native_terminal_line(&engine, shell, cfg!(windows));
            (
                vec![line.clone()],
                native_manual_command(&engine, cfg!(windows)),
                Some(line),
                Vec::new(),
            )
        }
        _ => (
            Vec::new(),
            String::new(),
            None,
            vec![format!("{engine} 不支持一键安装/更新。")],
        ),
    };
    Ok(CliUpdatePlan {
        action: if installed { "update" } else { "install" },
        kind: kind.unwrap_or("none"),
        can_run: blockers.is_empty(),
        manual_command,
        command,
        terminal_command,
        blockers,
        engine,
        platform: platform_name(),
    })
}

#[tauri::command]
pub async fn cli_update(
    engine: String,
    run_id: String,
    state: State<'_, AppState>,
) -> Result<UpdateResult, String> {
    let engine = checked_engine(&engine)?;
    let settings = crate::settings::read_settings().unwrap_or_default();
    let bin = crate::engine::engine_bin(&settings, &engine);
    let reporter = ProgressReporter::new(state.emitters.clone(), run_id, engine.clone());
    let kind = update_kind(&engine, &bin).unwrap_or("none");
    match run_location(kind) {
        Some(RunLocation::App) => {
            let package = npm_package(&engine).expect("npm kind implies package");
            run_npm_install(package, &reporter).await?;
        }
        // Never run the official installer as a hidden child of the app:
        // the dialog types its terminal_command into the built-in terminal.
        Some(RunLocation::Terminal) => {
            return Err(format!(
                "{engine} 的官方安装脚本会在内置终端中运行，请在安装对话框里点「在终端中运行」。"
            ))
        }
        None => return Err(format!("{engine} 不支持一键安装/更新。")),
    }
    // Fresh local version after the install.
    let probe = probe_local_version(&bin).await;
    Ok(UpdateResult {
        ok: true,
        version: probe.version,
    })
}

/// npm global install argv, shared by the plan preview and the run so the
/// dialog always shows exactly what will execute.
fn npm_install_argv(package: &str) -> (String, Vec<String>) {
    let npm = resolve::resolve_launchable_cli_binary("npm");
    let args = vec![
        "install".to_string(),
        "-g".to_string(),
        "--maxsockets=1".to_string(),
        "--fetch-retries=5".to_string(),
        "--no-audit".to_string(),
        "--no-fund".to_string(),
        format!("{package}@latest"),
    ];
    (npm, args)
}

/// Printed after a terminal install finishes, followed by its exit code
/// (`0` = success). Mirrored in src/features/settings/cliInstallTerminal.ts;
/// the typed line itself never contains this marker followed by a digit, so
/// the echo of the command cannot be mistaken for completion.
const CLI_DONE_MARKER: &str = "__CCGUI_CLI_DONE__";

/// The shell that owns the built-in terminal, for typing a line it accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShellKind {
    Posix,
    Fish,
    PowerShell,
    Cmd,
    Other,
}

fn shell_kind(shell_path: &str) -> ShellKind {
    let name = shell_path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    match name.strip_suffix(".exe").unwrap_or(&name) {
        "sh" | "bash" | "zsh" | "ksh" | "dash" | "ash" => ShellKind::Posix,
        "fish" => ShellKind::Fish,
        "pwsh" | "powershell" => ShellKind::PowerShell,
        "cmd" => ShellKind::Cmd,
        _ => ShellKind::Other,
    }
}

/// Official installer script URLs: (POSIX `.sh`, Windows `.ps1`). Both
/// handle fresh installs and in-place updates; Codex's updates
/// `~/.local/bin/codex` (or `$CODEX_INSTALL_DIR`) instead of an npm copy.
fn installer_urls(engine: &str) -> (&'static str, &'static str) {
    if engine == "codex" {
        (
            "https://chatgpt.com/codex/install.sh",
            "https://chatgpt.com/codex/install.ps1",
        )
    } else {
        (
            "https://claude.ai/install.sh",
            "https://claude.ai/install.ps1",
        )
    }
}

/// The official one-liner for copy-paste (no completion marker).
fn native_manual_command(engine: &str, windows: bool) -> String {
    let (sh, ps1) = installer_urls(engine);
    if windows {
        format!("irm {ps1} | iex")
    } else {
        format!("curl -fsSL {sh} | bash")
    }
}

/// `%SystemRoot%\\System32\\WindowsPowerShell\\v1.0\\powershell.exe`, resolved
/// here so the typed line never depends on command lookup.
fn windows_powershell_path() -> String {
    let root = std::env::var("SystemRoot")
        .ok()
        .filter(|root| !root.trim().is_empty())
        .unwrap_or_else(|| "C:\\Windows".to_string());
    format!(
        "{}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe",
        root.trim_end_matches('\\')
    )
}

/// The exact line typed into the built-in terminal: the official installer
/// for this platform, in the terminal shell's syntax, followed by a marker
/// carrying the exit code. Visible and interruptible on purpose — the old
/// hidden `powershell -ExecutionPolicy Bypass -Command "irm … | iex"` child
/// of the GUI is a download-and-execute pattern endpoint security flags.
fn native_terminal_line(engine: &str, shell: ShellKind, windows: bool) -> String {
    let (sh, ps1) = installer_urls(engine);
    let marker = CLI_DONE_MARKER;
    let ps_status = format!("\"{marker}$(if ($?) {{ 0 }} else {{ 1 }})\"");
    if windows {
        // The terminal opens in the workspace, and cmd resolves a bare name
        // from the current directory before PATH: `powershell` could run a
        // repo-planted powershell.bat. Always spell out the system binary.
        let exe = windows_powershell_path();
        let args = format!("-NoProfile -Command \"irm {ps1} | iex\"");
        let quoted_backslash = format!("\"{exe}\" {args}");
        let quoted_slash = format!("'{}' {args}", exe.replace('\\', "/"));
        // cmd expands %errorlevel% before the line runs, so branch on the
        // result instead; `^_` keeps the typed text from matching the marker.
        let cmd_marker = &marker[..marker.len() - 1];
        match shell {
            ShellKind::PowerShell => format!("irm {ps1} | iex; {ps_status}"),
            ShellKind::Cmd => {
                format!("{quoted_backslash} && echo {cmd_marker}^_0 || echo {cmd_marker}^_1")
            }
            ShellKind::Posix => format!("{quoted_slash}; echo \"{marker}$?\""),
            ShellKind::Fish => format!("{quoted_slash}; echo \"{marker}$status\""),
            ShellKind::Other => quoted_backslash,
        }
    } else {
        let official = format!("curl -fsSL {sh} | bash");
        // pipefail in an explicit bash: a failed download must not read as
        // success (a pipe reports its last command), and the user's own
        // interactive shell options stay untouched.
        let checked = format!("bash -c 'set -o pipefail; {official}'");
        match shell {
            ShellKind::Posix => format!("{checked}; echo \"{marker}$?\""),
            ShellKind::Fish => format!("{checked}; echo \"{marker}$status\""),
            ShellKind::PowerShell => format!("{checked}; {ps_status}"),
            ShellKind::Cmd | ShellKind::Other => official,
        }
    }
}

async fn run_npm_install(package: &str, reporter: &ProgressReporter) -> Result<(), String> {
    let (npm, args) = npm_install_argv(package);
    let mut command = command_for_binary(&npm);
    command.args(&args);
    let output = run_streaming(&mut command, INSTALL_TIMEOUT, reporter)
        .await
        .map_err(|e| format!("无法运行 npm（{npm}）：{e}"))?;
    if output.timed_out {
        return Err("npm 安装超时（420 秒），请检查网络后重试。".to_string());
    }
    if !output.status.map(|s| s.success()).unwrap_or(false) {
        let combined = format!("{}\n{}", output.stdout, output.stderr);
        let tail = tail(&combined, ERROR_TAIL_CAP);
        return Err(format!(
            "npm 安装失败。{}",
            if tail.is_empty() {
                "无输出。".to_string()
            } else {
                format!("输出末尾：{tail}")
            }
        ));
    }
    Ok(())
}

/// Last `cap` bytes of `text`, on a char boundary.
fn tail(text: &str, cap: usize) -> &str {
    if text.len() <= cap {
        return text.trim();
    }
    let mut start = text.len() - cap;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].trim()
}

// ==================== Version compare ====================

/// Semver-ish tuple from the first digit-run in the text: "v1.2.3",
/// "2.1.228 (Claude Code)", "1.2" all parse; anything without digits → None.
fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let text = text.trim();
    let start = text.find(|c: char| c.is_ascii_digit())?;
    let mut parts = text[start..].split('.');
    let major = leading_number(parts.next()?)?;
    let minor = parts.next().and_then(leading_number).unwrap_or(0);
    let patch = parts.next().and_then(leading_number).unwrap_or(0);
    Some((major, minor, patch))
}

fn leading_number(text: &str) -> Option<u64> {
    let digits: String = text.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

#[cfg(test)]
mod tests;
