//! Managed-CLI lifecycle behind the CLI 管理 settings header: local version
//! probe (`<bin> --version`), npm registry latest probe, and one-click
//! install/update. Generalizes the retired dsh-only dsh_cli_version /
//! dsh_cli_update pair to every engine.
//!
//! npm installs run inside the app with streamed output. Official installer
//! scripts run in dedicated, interruptible PTYs. Only a successful process
//! exit followed by verification of the selected CLI can complete an update.
//!
//! Probes run on explicit request only (settings page open, refresh button)
//! — never on a timer: `npm view` is a network call and every probe spawns
//! processes, so polling would keep the machine awake for nothing.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use crate::terminal::InstallTab;
use serde::{Deserialize, Serialize};
use tauri::State;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::engine::{command_for_binary, resolve, resolve::paths_equal as same_path};
use crate::event_sink::{BroadcastEmit, EventSink, CLI_UPDATE_PROGRESS_EVENT};
use crate::AppState;

const CLI_VERSION_TIMEOUT: Duration = Duration::from_secs(10);
const NPM_VIEW_TIMEOUT: Duration = Duration::from_secs(15);
const INSTALL_TIMEOUT: Duration = Duration::from_secs(420);
/// Bytes of installer output quoted back in a failure error.
const ERROR_TAIL_CAP: usize = 2048;
/// Chars per streamed output line; minified progress-bar lines would
/// otherwise flood the IPC channel in one event.
const PROGRESS_LINE_CAP: usize = 1000;
/// Per-stream capture cap for run_capture/run_streaming. Callers need the
/// first line (version probes) or a failure tail — both fit in a few KB,
/// and normal npm output stays well under this. Without a cap a chatty or
/// stuck installer buffered unboundedly for up to INSTALL_TIMEOUT.
const CAPTURE_CAP_BYTES: usize = 1024 * 1024;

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
    pub platform: &'static str,
    pub installed: bool,
    pub local_version: Option<String>,
    /// Desktop settings only. Never return the command arguments or environment.
    pub executable_path: Option<String>,
    pub bundled: bool,
    pub probe_error: Option<&'static str>,
    pub latest_version: Option<String>,
    pub update_available: bool,
    /// npm, native or manual. Absent for unmanaged and bundled CLIs.
    pub update_kind: Option<&'static str>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateResult {
    pub ok: bool,
    pub version: String,
    pub executable_path: String,
}

/// The only fields echoed by the renderer. Never pass this argv to a process.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpectedUpdate {
    kind: String,
    action: String,
    selected_path: Option<String>,
    target_version: Option<String>,
    will_stop_idle: bool,
    command: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CliUpdatePlan {
    pub engine: String,
    #[serde(flatten)]
    expected: ExpectedUpdate,
    #[serde(skip)]
    destination: Source,
    pub manual_command: String,
    /// Display only. A native installer is bound to a reserved PTY by Rust.
    pub terminal_command: Option<String>,
    pub can_run: bool,
    pub blockers: Vec<String>,
    pub platform: &'static str,
}

const MANUAL: &str = "CLI_MANUAL_UPDATE";
const CHANGED: &str = "CLI_PLAN_CHANGED";
const VERIFY_FAILED: &str = "CLI_VERIFY_FAILED";
const PATH_MISMATCH: &str = "CLI_PATH_MISMATCH";
const VERSION_MISMATCH: &str = "CLI_VERSION_MISMATCH";

fn platform_name() -> &'static str {
    std::env::consts::OS
}

#[derive(Clone, Debug)]
enum Source {
    /// The prefix is absent only for a new installation.
    Npm(Option<PathBuf>),
    Native(PathBuf),
    Manual,
    None,
}

impl Source {
    fn kind(&self) -> Option<&'static str> {
        match self {
            Self::Npm(_) => Some("npm"),
            Self::Native(_) => Some("native"),
            Self::Manual => Some("manual"),
            Self::None => None,
        }
    }
}

impl PartialEq for Source {
    // Compare the selected entry, not its current symlink target. Native
    // launchers can point at a new versioned file after installation.
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Npm(Some(a)), Self::Npm(Some(b))) | (Self::Native(a), Self::Native(b)) => {
                same_path(a, b)
            }
            (Self::Npm(None), Self::Npm(None))
            | (Self::Manual, Self::Manual)
            | (Self::None, Self::None) => true,
            _ => false,
        }
    }
}

fn native_entry(engine: &str) -> Option<PathBuf> {
    let dir = match engine {
        "codex" => {
            if let Some(dir) = std::env::var_os("CODEX_INSTALL_DIR").filter(|s| !s.is_empty()) {
                PathBuf::from(dir)
            } else if cfg!(windows) {
                PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Programs/OpenAI/Codex/bin")
            } else {
                dirs::home_dir()?.join(".local/bin")
            }
        }
        "claude" => dirs::home_dir()?.join(".local/bin"),
        _ => return None,
    };
    dir.is_absolute()
        .then(|| dir.join(format!("{engine}{}", std::env::consts::EXE_SUFFIX)))
}

/// An adjacent node_modules directory alone says nothing about the selected
/// executable. Check the package name and its declared entry, then prove that
/// the selected shim/symlink actually dispatches to that entry.
fn npm_prefix(engine: &str, selected: &Path) -> Option<PathBuf> {
    let package = npm_package(engine)?;
    if !selected.is_absolute() || !selected.is_file() {
        return None;
    }
    let dir = selected.parent()?;
    let is_shim = selected
        .extension()
        .is_some_and(|ext| ["cmd", "ps1"].iter().any(|s| ext.eq_ignore_ascii_case(*s)));
    let (prefix, modules) = if is_shim {
        if !selected.file_stem()?.eq_ignore_ascii_case(engine) {
            return None;
        }
        (dir, dir.join("node_modules"))
    } else {
        if cfg!(windows) {
            return None; // In particular, never infer ownership of an .exe from siblings.
        }
        // An explicit bin override may already have been canonicalized.
        let modules = selected
            .ancestors()
            .find(|p| p.ends_with("lib/node_modules"));
        if let Some(modules) = modules {
            (modules.parent()?.parent()?, modules.to_owned())
        } else if dir.ends_with("bin") && selected.file_name()? == engine {
            let prefix = dir.parent()?;
            (prefix, prefix.join("lib/node_modules"))
        } else {
            return None;
        }
    };
    let root = modules.join(package);
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("package.json")).ok()?).ok()?;
    if manifest["name"].as_str()? != package {
        return None;
    }
    let bin = &manifest["bin"];
    let relative = bin[engine]
        .as_str()
        .or_else(|| bin.as_str())?
        .trim_start_matches("./");
    let entry = root.join(relative);
    let resolved = dunce::canonicalize(&entry).ok()?;
    if !resolved.is_file() || !resolved.starts_with(dunce::canonicalize(&root).ok()?) {
        return None;
    }
    if is_shim {
        let shim = std::fs::read_to_string(selected).ok()?.replace('\\', "/");
        let target = format!("node_modules/{package}/{relative}");
        // A comment, echo or unrelated string literal is not a dispatch.
        // Match the actual cmd-shim launcher and forwarding of the CLI args.
        let dispatches = shim.lines().any(|line| {
            let line = line.trim();
            if selected
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("ps1"))
            {
                let Some((launcher, rest)) = line.split_once(&format!("\"$basedir/{target}\""))
                else {
                    return false;
                };
                matches!(
                    launcher.trim(),
                    "&" | "& \"node$exe\"" | "& \"$basedir/node$exe\"" | "& node"
                ) && rest.trim() == "$args"
            } else {
                let invocation = line
                    .rsplit(" & ")
                    .next()
                    .unwrap_or(line)
                    .trim_start_matches('@');
                ["%dp0%/", "%~dp0"].iter().any(|base| {
                    let Some((launcher, rest)) =
                        invocation.split_once(&format!("\"{base}{target}\""))
                    else {
                        return false;
                    };
                    matches!(
                        launcher.trim(),
                        "" | "node"
                            | "\"node\""
                            | "\"%_prog%\""
                            | "\"%dp0%/node.exe\""
                            | "\"%~dp0node.exe\""
                    ) && rest.trim() == "%*"
                })
            }
        });
        if !dispatches {
            return None;
        }
    } else if dunce::canonicalize(selected).ok()? != resolved {
        return None;
    }
    Some(prefix.to_owned())
}

/// Windows npm emits distinct .cmd and .ps1 launchers for the same package.
pub(crate) fn same_npm_installation(engine: &str, first: &Path, second: &Path) -> bool {
    matches!((npm_prefix(engine, first), npm_prefix(engine, second)),
        (Some(a), Some(b)) if same_path(&a, &b))
}

fn source(engine: &str, selected: Option<&str>) -> Source {
    if npm_package(engine).is_none()
        || (engine == "codex" && selected.is_some_and(resolve::is_desktop_codex))
    {
        return Source::None;
    }
    if let Some(path) = selected {
        if let Some(prefix) = npm_prefix(engine, Path::new(path)) {
            return Source::Npm(Some(prefix));
        }
    }
    if matches!(engine, "claude" | "codex") {
        if let Some(entry) = native_entry(engine) {
            if selected.is_none_or(|path| same_path(Path::new(path), &entry)) {
                return Source::Native(entry);
            }
        }
    } else if selected.is_none() {
        return Source::Npm(None);
    }
    Source::Manual
}

struct Selection {
    path: Option<String>,
    source: Source,
    npm: Option<String>,
}

async fn selection(engine: &str, refresh_paths: bool) -> Result<Selection, String> {
    let engine = engine.to_owned();
    tauri::async_runtime::spawn_blocking(move || {
        if refresh_paths {
            resolve::clear_search_paths_cache();
        }
        let settings = crate::settings::read_settings()?;
        let bin = crate::engine::engine_bin(&settings, &engine);
        // engine_bin returns the bare command name when resolution misses.
        let path = Path::new(&bin).is_absolute().then_some(bin);
        let source = source(&engine, path.as_deref());
        let npm = if source == Source::None {
            None
        } else {
            resolve::find_cli_binary("npm", None)
                .filter(|p| p.is_absolute())
                .and_then(|p| p.into_os_string().into_string().ok())
        };
        Ok(Selection { path, source, npm })
    })
    .await
    .map_err(|error| format!("CLI lookup failed: {error}"))?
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

/// Do not let a workspace's .npmrc select the registry or install prefix.
fn npm_command(npm: &str) -> Result<Command, String> {
    let mut command = command_for_binary(npm);
    command.current_dir(dirs::home_dir().ok_or(VERIFY_FAILED)?);
    Ok(command)
}

/// Only a successful, single-valued npm response is authoritative. In
/// particular a warning or an error with digits is not a version.
async fn npm_value(npm: &str, args: &[&str]) -> Option<String> {
    let mut command = npm_command(npm).ok()?;
    command.args(args);
    let output = run_capture(&mut command, NPM_VIEW_TIMEOUT).await.ok()?;
    let value = output.stdout.trim();
    (!output.timed_out
        && output.status.is_some_and(|s| s.success())
        && !value.is_empty()
        && !value.contains(['\r', '\n']))
    .then(|| value.to_owned())
}

async fn latest_version(engine: &str, npm: Option<&str>) -> Option<String> {
    let version = npm_value(npm?, &["view", npm_package(engine)?, "version"]).await?;
    registry_version(&version)?;
    Some(version)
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
    let selected = selection(&engine, refresh_paths.unwrap_or(true)).await?;
    let bundled = engine == "codex"
        && selected
            .path
            .as_deref()
            .is_some_and(resolve::is_desktop_codex);
    let (local, latest) = tokio::join!(
        async {
            match &selected.path {
                Some(path) => probe_local_version(path).await,
                None => CliProbe {
                    installed: false,
                    version: None,
                    error: Some("notFound"),
                },
            }
        },
        latest_version(&engine, selected.npm.as_deref())
    );
    let mut probe_error = local.error;
    if selected.source.kind().is_some()
        && local
            .version
            .as_deref()
            .is_some_and(|s| parse_version(s).is_none())
    {
        probe_error = Some("versionFailed");
    }
    let local_version = local.version.filter(|_| probe_error.is_none());
    let update_available = match (
        local_version.as_deref().and_then(parse_version),
        latest.as_deref().and_then(registry_version),
    ) {
        (Some(local), Some(target)) => local < target,
        _ => false,
    };
    Ok(CliVersionStatus {
        platform: platform_name(),
        update_kind: selected.source.kind(),
        executable_path: selected.path,
        bundled,
        probe_error,
        engine,
        installed: local.installed,
        local_version,
        latest_version: latest,
        update_available,
    })
}

/// Pin both the package and the global prefix. The npm executable on PATH
/// may normally write to a different installation than the selected shim.
fn npm_install_argv(
    npm: &str,
    prefix: &Path,
    package: &str,
    target: &str,
) -> Result<Vec<String>, String> {
    let prefix_text = prefix.to_str().ok_or(MANUAL)?;
    if !resolve::valid_npm_prefix(prefix)
        || (cfg!(windows) && prefix_text.contains(['%', '!', '&', '^']))
    {
        return Err("CLI_INVALID_NPM_PREFIX".into());
    }
    Ok(vec![
        npm.into(),
        "install".into(),
        "-g".into(),
        "--prefix".into(),
        prefix_text.into(),
        "--maxsockets=1".into(),
        "--fetch-retries=5".into(),
        "--no-audit".into(),
        "--no-fund".into(),
        format!("{package}@{target}"),
    ])
}

#[tauri::command]
pub async fn cli_update_plan(
    engine: String,
    state: State<'_, AppState>,
) -> Result<CliUpdatePlan, String> {
    let engine = checked_engine(&engine)?;
    build_plan(engine, &state).await
}

async fn build_plan(engine: String, state: &AppState) -> Result<CliUpdatePlan, String> {
    let Selection { path, source, npm } = selection(&engine, true).await?;
    let mut expected = ExpectedUpdate {
        action: if path.is_some() { "update" } else { "install" }.into(),
        kind: source.kind().unwrap_or("none").into(),
        selected_path: path,
        target_version: None,
        will_stop_idle: false,
        command: Vec::new(),
    };
    let mut blockers = Vec::new();
    let mut manual_command = String::new();
    let mut terminal_command = None;
    let mut destination = source.clone();
    if matches!(destination, Source::Manual | Source::None) {
        blockers.push(MANUAL.to_owned());
    } else {
        if engine == "opencode" {
            expected.will_stop_idle = state.opencode_server.update_requires_stop(Path::new(
                expected.selected_path.as_deref().unwrap_or("opencode"),
            ))?;
        }
        let target = latest_version(&engine, npm.as_deref())
            .await
            .ok_or(VERIFY_FAILED)?;
        expected.command = match &mut destination {
            Source::Npm(prefix) => {
                let npm = npm.as_deref().ok_or(VERIFY_FAILED)?;
                if prefix.is_none() {
                    *prefix = Some(PathBuf::from(
                        npm_value(npm, &["prefix", "-g"])
                            .await
                            .ok_or(VERIFY_FAILED)?,
                    ));
                }
                npm_install_argv(
                    npm,
                    prefix.as_deref().ok_or(VERIFY_FAILED)?,
                    npm_package(&engine).ok_or(MANUAL)?,
                    &target,
                )?
            }
            Source::Native(_) => native_argv(&engine)?,
            _ => return Err(MANUAL.into()),
        };
        // npm view/prefix may take seconds. Re-read the effective executable
        // and ownership after those awaits, before retiring a service or
        // writing to what may no longer be the user's selected prefix.
        let current = selection(&engine, true).await?;
        if current.path != expected.selected_path || current.source != source || current.npm != npm
        {
            return Err(CHANGED.into());
        }
        expected.target_version = Some(target);
        let shell = shell_kind(&crate::terminal::resolve_shell_path());
        manual_command = manual_invocation(&expected.command, shell)?;
        if matches!(destination, Source::Native(_)) {
            terminal_command = Some(manual_command.clone());
        }
    }
    Ok(CliUpdatePlan {
        engine,
        expected,
        destination,
        manual_command,
        terminal_command,
        can_run: blockers.is_empty(),
        blockers,
        platform: platform_name(),
    })
}

impl CliUpdatePlan {
    fn validate(&self, expected: &ExpectedUpdate, terminal: bool) -> Result<(), String> {
        if &self.expected != expected {
            return Err(CHANGED.into());
        }
        if !self.can_run {
            return Err(MANUAL.into());
        }
        if self.terminal_command.is_some() != terminal {
            return Err(CHANGED.into());
        }
        Ok(())
    }

    fn verify_identity(&self, fresh: &Selection) -> Result<(), String> {
        let path = Path::new(fresh.path.as_deref().ok_or(PATH_MISMATCH)?);
        if self.destination != fresh.source
            || self
                .expected
                .selected_path
                .as_deref()
                .is_some_and(|old| !same_path(path, Path::new(old)))
        {
            return Err(PATH_MISMATCH.into());
        }
        Ok(())
    }

    async fn execute(
        &self,
        state: &AppState,
        run_id: String,
        terminal: Option<InstallTab>,
    ) -> Result<UpdateResult, String> {
        // Use only the newly computed backend argv, even after equality checks.
        let argv = &self.expected.command;
        if let Some(tab) = terminal {
            crate::terminal::run_visible_installer(state, &tab, argv).await?;
        } else {
            let reporter =
                ProgressReporter::new(state.emitters.clone(), run_id, self.engine.clone());
            run_npm_install(argv, &reporter).await?;
        }
        // The files have been replaced even if the subsequent probe fails.
        if self.engine == "omp" {
            state.omp_daemon.retire_after_update().await;
        }
        let fresh = selection(&self.engine, true)
            .await
            .map_err(|_| VERIFY_FAILED)?;
        self.verify_identity(&fresh)?;
        let executable_path = fresh.path.ok_or(PATH_MISMATCH)?;
        let probe = probe_local_version(&executable_path).await;
        let version = verify_version(probe, self.expected.target_version.as_deref())?;
        Ok(UpdateResult {
            ok: true,
            version,
            executable_path,
        })
    }
}

fn verify_version(probe: CliProbe, target: Option<&str>) -> Result<String, String> {
    let target = target.and_then(registry_version).ok_or(VERIFY_FAILED)?;
    let version = probe
        .version
        .filter(|_| probe.installed && probe.error.is_none())
        .ok_or(VERIFY_FAILED)?;
    if parse_version(&version).ok_or(VERIFY_FAILED)? < target {
        return Err(VERSION_MISMATCH.into());
    }
    Ok(version)
}

#[tauri::command]
pub async fn cli_update(
    engine: String,
    run_id: String,
    expected: ExpectedUpdate,
    terminal: Option<InstallTab>,
    state: State<'_, AppState>,
) -> Result<UpdateResult, String> {
    let engine = checked_engine(&engine)?;
    let plan = build_plan(engine, &state).await?;
    plan.validate(&expected, terminal.is_some())?;
    let update = plan.execute(&state, run_id, terminal);
    if plan.engine == "opencode" {
        let selected = Path::new(plan.expected.selected_path.as_deref().unwrap_or("opencode"));
        state
            .opencode_server
            .with_idle_update(selected, plan.expected.will_stop_idle, update)
            .await
    } else {
        update.await
    }
}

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

fn native_argv(engine: &str) -> Result<Vec<String>, String> {
    #[cfg(windows)]
    {
        let exe = resolve::preferred_windows_powershell()?;
        Ok(powershell_installer(
            engine,
            exe.to_str().ok_or("TERMINAL_SPAWN_FAILED")?,
        ))
    }
    #[cfg(not(windows))]
    {
        Ok(bash_installer(engine))
    }
}

#[cfg(any(windows, test))]
fn powershell_installer(engine: &str, exe: &str) -> Vec<String> {
    let (_, url) = installer_urls(engine);
    // Only the short-lived Windows PowerShell process needs TLS compatibility.
    // The interactive shell never runs this script in its own session.
    let script = format!(
        "$ErrorActionPreference = 'Stop'; \
         if ($PSVersionTable.PSVersion.Major -lt 6) {{ \
         [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor 3072 }}; \
         Invoke-RestMethod '{url}' | Invoke-Expression; \
         if (-not $?) {{ exit 1 }}; if ($LASTEXITCODE) {{ exit $LASTEXITCODE }}"
    );
    vec![exe.into(), "-NoProfile".into(), "-Command".into(), script]
}

#[cfg(any(not(windows), test))]
fn bash_installer(engine: &str) -> Vec<String> {
    let (url, _) = installer_urls(engine);
    vec![
        "/bin/bash".into(),
        "-o".into(),
        "pipefail".into(),
        "-c".into(),
        format!("curl -fsSL {url} | /bin/bash"),
    ]
}

/// Manual copy-paste only. Git Bash treats a backslash inside single quotes
/// literally. Fish uses it to escape both a quote and another backslash.
fn manual_invocation(argv: &[String], shell: ShellKind) -> Result<String, String> {
    let shell = match shell {
        ShellKind::Other if cfg!(windows) => ShellKind::PowerShell,
        ShellKind::Other => ShellKind::Posix,
        known => known,
    };
    #[cfg(windows)]
    let wrapped;
    #[cfg(windows)]
    let argv = if shell != ShellKind::PowerShell
        && argv
            .first()
            .is_some_and(|bin| bin.to_ascii_lowercase().ends_with(".ps1"))
    {
        wrapped = [
            resolve::preferred_windows_powershell()?
                .to_string_lossy()
                .into_owned(),
            "-NoProfile".to_owned(),
            "-File".to_owned(),
        ]
        .into_iter()
        .chain(argv.iter().cloned())
        .collect::<Vec<_>>();
        &wrapped[..]
    } else {
        argv
    };
    let mut words = Vec::new();
    if shell == ShellKind::PowerShell {
        words.push("&".to_owned());
    }
    for arg in argv {
        if arg.chars().any(char::is_control) || arg.contains(['\u{2028}', '\u{2029}']) {
            return Err(MANUAL.into());
        }
        words.push(match shell {
            ShellKind::PowerShell => {
                let mut escaped = String::new();
                for c in arg.chars() {
                    if matches!(c, '\'' | '\u{2018}'..='\u{201b}') {
                        escaped.push(c);
                    }
                    escaped.push(c);
                }
                format!("'{escaped}'")
            }
            ShellKind::Cmd => {
                if arg.contains(['"', '%', '!']) {
                    return Err(MANUAL.into());
                }
                format!("\"{arg}\"")
            }
            ShellKind::Posix | ShellKind::Fish => {
                let word = if cfg!(windows) {
                    arg.replace('\\', "/")
                } else {
                    arg.clone()
                };
                let escaped = if shell == ShellKind::Fish {
                    word.replace('\\', "\\\\").replace('\'', "\\'")
                } else {
                    word.replace('\'', "'\\''")
                };
                format!("'{escaped}'")
            }
            ShellKind::Other => unreachable!(),
        });
    }
    Ok(words.join(" "))
}

async fn run_npm_install(argv: &[String], reporter: &ProgressReporter) -> Result<(), String> {
    let (npm, args) = argv.split_first().ok_or(VERIFY_FAILED)?;
    let mut command = npm_command(npm)?;
    command.args(args);
    let output = run_streaming(&mut command, INSTALL_TIMEOUT, reporter)
        .await
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::TimedOut {
                "CLI_INSTALL_TIMEOUT".to_owned()
            } else {
                format!("CLI_INSTALL_FAILED\n{e}")
            }
        })?;
    if output.timed_out {
        return Err("CLI_INSTALL_TIMEOUT".to_string());
    }
    if !output.status.is_some_and(|s| s.success()) {
        let combined = format!("{}\n{}", output.stdout, output.stderr);
        let detail = tail(&combined, ERROR_TAIL_CAP);
        return Err(if detail.is_empty() {
            "CLI_INSTALL_FAILED".into()
        } else {
            format!("CLI_INSTALL_FAILED\n{detail}")
        });
    }
    Ok(())
}

// ==================== Progress streaming ====================

/// Per-run reporter: streams installer output lines to the frontend as
/// batched `cli://update-progress` events (32ms/64KB, same as terminal
/// output), so the dialog renders the install as it happens. The `run_id`
/// scopes events to one confirmed run; the frontend ignores anything else.
#[derive(Clone)]
struct ProgressReporter {
    sink: Arc<EventSink>,
    run_id: Arc<str>,
    engine: Arc<str>,
}

impl ProgressReporter {
    fn new(emitters: Arc<BroadcastEmit>, run_id: String, engine: String) -> Self {
        Self {
            sink: EventSink::with_name(emitters, CLI_UPDATE_PROGRESS_EVENT),
            run_id: run_id.into(),
            engine: engine.into(),
        }
    }

    /// phase: "started" | "stdout" | "stderr" | "finished"
    fn emit(&self, phase: &'static str, line: Option<String>, exit_ok: Option<bool>) {
        self.sink.push(serde_json::json!({
            "runId": self.run_id,
            "engine": self.engine,
            "phase": phase,
            "line": line,
            "exitOk": exit_ok,
        }));
    }

    fn flush(&self) {
        self.sink.flush();
    }
}

// ==================== Shared process helpers ====================

/// Run a short-lived command to completion with a timeout, capturing all of
/// stdout/stderr. The child gets its own process group (unix) so a timeout
/// kill takes grandchildren (npm's cmd/node chain) down too.
struct ProcOutput {
    status: Option<std::process::ExitStatus>,
    stdout: String,
    stderr: String,
    timed_out: bool,
}

async fn run_capture(command: &mut Command, limit: Duration) -> std::io::Result<ProcOutput> {
    run_process(command, limit, None).await
}

#[cfg(unix)]
struct ProbeGroup(u32);

#[cfg(unix)]
impl Drop for ProbeGroup {
    fn drop(&mut self) {
        crate::engine::kill_process_group(self.0);
    }
}

/// Probes and streamed installs must settle their entire tree before waiting
/// for EOF, even if the parent exits first or the caller drops the future.
async fn run_process(
    command: &mut Command,
    limit: Duration,
    reporter: Option<&ProgressReporter>,
) -> std::io::Result<ProcOutput> {
    command
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    crate::engine::hide_console(command);
    let mut child = command.spawn()?;
    #[cfg(windows)]
    let tree_guard = crate::engine::job::assign_kill_on_close(&child);
    #[cfg(unix)]
    let tree_guard = child.id().filter(|pid| *pid > 1).map(ProbeGroup);
    if let Some(reporter) = reporter {
        reporter.emit("started", None, None);
    }
    let stdout = child.stdout.take().map(|pipe| match reporter {
        Some(r) => spawn_read_lines(pipe, r.clone(), "stdout"),
        None => spawn_read_all(pipe),
    });
    let stderr = child.stderr.take().map(|pipe| match reporter {
        Some(r) => spawn_read_lines(pipe, r.clone(), "stderr"),
        None => spawn_read_all(pipe),
    });
    let waited = timeout(limit, child.wait()).await;
    let timed_out = waited.is_err();
    let completed = matches!(waited, Ok(Ok(_)));
    #[cfg(windows)]
    if !completed && tree_guard.is_none() {
        if let Some(pid) = child.id() {
            crate::engine::kill_process_group(pid);
        }
    }
    drop(tree_guard);
    if !completed {
        // A failure to terminate must not turn the deadline into another
        // unlimited wait. kill_on_drop remains armed until the child exits.
        if let Err(error) = child.start_kill() {
            eprintln!("[cli] direct child termination failed: {error}");
        }
        if !matches!(
            timeout(Duration::from_secs(3), child.wait()).await,
            Ok(Ok(_))
        ) {
            eprintln!("[cli] child reap failed or exceeded its deadline");
        }
    }
    let (stdout, stderr) = tokio::join!(finish_pipe(stdout), finish_pipe(stderr));
    if let Some(reporter) = reporter {
        let success = matches!(&waited, Ok(Ok(status)) if status.success())
            && stdout.is_ok()
            && stderr.is_ok();
        reporter.emit("finished", None, Some(success));
        reporter.flush();
    }
    let status = waited.ok().transpose()?;
    // A pipe held open by a detached descendant is a failure even after a
    // zero exit. Preserve a preceding process timeout as the primary cause.
    let capture = |result: std::io::Result<String>| {
        result.map_err(|error| {
            if timed_out {
                std::io::Error::new(std::io::ErrorKind::TimedOut, error)
            } else {
                error
            }
        })
    };
    Ok(ProcOutput {
        status,
        stdout: capture(stdout)?,
        stderr: capture(stderr)?,
        timed_out,
    })
}

type PipeReader = JoinHandle<std::io::Result<String>>;

// Never wait indefinitely for an inherited handle, even if tree assignment
// failed or a descendant left the original process group.
async fn finish_pipe(reader: Option<PipeReader>) -> std::io::Result<String> {
    let mut reader = reader.ok_or_else(|| std::io::Error::other("missing child pipe"))?;
    match timeout(Duration::from_secs(3), &mut reader).await {
        Ok(joined) => joined.map_err(std::io::Error::other)?,
        Err(_) => {
            reader.abort();
            Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "child output did not close",
            ))
        }
    }
}

fn spawn_read_all<R: AsyncRead + Unpin + Send + 'static>(pipe: R) -> PipeReader {
    tokio::spawn(async move {
        // Keep the first CAPTURE_CAP_BYTES + 1 bytes, then drain the rest
        // to a sink so the child never blocks on a full pipe (same
        // pattern as plugin_caps::read_stream_capped).
        let mut taken = pipe.take((CAPTURE_CAP_BYTES + 1) as u64);
        let mut bytes = Vec::new();
        taken.read_to_end(&mut bytes).await?;
        tokio::io::copy(&mut taken.into_inner(), &mut tokio::io::sink()).await?;
        if bytes.len() > CAPTURE_CAP_BYTES {
            return Err(std::io::Error::other("CLI probe output exceeded its limit"));
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    })
}
async fn run_streaming(
    command: &mut Command,
    limit: Duration,
    reporter: &ProgressReporter,
) -> std::io::Result<ProcOutput> {
    run_process(command, limit, Some(reporter)).await
}

/// Bound even a newline-free line and keep draining past invalid UTF-8.
/// npm can mix Windows code-page diagnostics with UTF-8 progress output.
fn spawn_read_lines<R: AsyncRead + Unpin + Send + 'static>(
    mut pipe: R,
    reporter: ProgressReporter,
    stream: &'static str,
) -> PipeReader {
    tokio::spawn(async move {
        let mut captured = Vec::new();
        let mut line = Vec::new();
        let mut chunk = [0; 8192];
        loop {
            let n = pipe.read(&mut chunk).await?;
            if n == 0 && line.is_empty() {
                break;
            }
            // Retain the tail, where npm writes the failure reason.
            if captured.len() + n > CAPTURE_CAP_BYTES {
                captured.drain(..CAPTURE_CAP_BYTES / 2);
            }
            captured.extend_from_slice(&chunk[..n]);
            for &byte in if n == 0 { &b"\n"[..] } else { &chunk[..n] } {
                if byte == b'\n' {
                    let text = String::from_utf8_lossy(&line);
                    let clipped = text
                        .trim_end_matches('\r')
                        .chars()
                        .take(PROGRESS_LINE_CAP)
                        .collect();
                    reporter.emit(stream, Some(clipped), None);
                    line.clear();
                } else if line.len() < 4 * PROGRESS_LINE_CAP {
                    line.push(byte);
                }
            }
            if n == 0 {
                break;
            }
        }
        Ok(String::from_utf8_lossy(&captured).into_owned())
    })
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

/// Registry targets must be exact stable releases, never arbitrary npm
/// selectors. Local prereleases sort below the corresponding stable build.
type Version = (u64, u64, u64, bool);

fn registry_version(text: &str) -> Option<Version> {
    let mut parts = text.split('.');
    let mut next = || {
        let part = parts.next()?;
        if !part.bytes().all(|c| c.is_ascii_digit()) || (part.len() > 1 && part.starts_with('0')) {
            return None;
        }
        part.parse::<u64>().ok()
    };
    let version = (next()?, next()?, next()?, true);
    parts.next().is_none().then_some(version)
}

fn parse_version(text: &str) -> Option<Version> {
    static VERSION: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        // Never treat an update notice or a runtime requirement as the
        // installed version just because it contains a larger number.
        regex::Regex::new(concat!(
            r"(?i)^(?:(?:codex(?:-cli)?|claude(?: code)?|kimi(?: code)?|pi|omp|dsh|opencode)",
            r"(?: version)?[ /:]+)?v?([0-9]+)\.([0-9]+)(?:\.([0-9]+))?",
            r"(-[a-z0-9.-]+)?(?:\+[a-z0-9.-]+)?(?:\s+\([^()\r\n]+\))?$"
        ))
        .expect("static CLI version pattern")
    });
    let v = VERSION.captures(text)?;
    Some((
        v[1].parse().ok()?,
        v[2].parse().ok()?,
        v.get(3).map_or("0", |part| part.as_str()).parse().ok()?,
        v.get(4).is_none(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn npm_progress_survives_invalid_bytes_and_a_long_line() {
        struct Ignore;
        impl crate::event_sink::Emit for Ignore {
            fn emit_json(&self, _: &str, _: &str) {}
        }
        let reporter = ProgressReporter::new(
            BroadcastEmit::new(Arc::new(Ignore)),
            "test".into(),
            "pi".into(),
        );
        let mut bytes = vec![0xff; CAPTURE_CAP_BYTES + 1];
        bytes.extend_from_slice(b"\nfinal failure");
        let pipe = spawn_read_lines(std::io::Cursor::new(bytes), reporter, "stderr");
        let text = finish_pipe(Some(pipe)).await.unwrap();
        assert!(text.ends_with("final failure"));
    }

    #[tokio::test(start_paused = true)]
    async fn inherited_pipe_cannot_hold_a_completed_probe_open() {
        let (pipe, _writer) = tokio::io::duplex(64);
        let error = finish_pipe(Some(spawn_read_all(pipe))).await.unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn version_probe_distinguishes_missing_failed_and_healthy_programs() {
        let absent = format!("no-codex-{}", uuid::Uuid::new_v4());
        assert_eq!(probe_local_version(&absent).await.error, Some("notFound"));
        let dir = std::env::temp_dir().join(&absent);
        std::fs::create_dir(&dir).unwrap();
        let bin = dir.join("codex");
        let path = bin.to_str().unwrap();
        std::fs::write(&bin, "#!/bin/sh\necho broken\nexit 1\n").unwrap();
        assert_eq!(probe_local_version(path).await.error, Some("launchFailed"));
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(probe_local_version(path).await.error, Some("versionFailed"));
        std::fs::write(&bin, "#!/bin/sh\necho codex-cli 0.180.0-alpha.5.1\n").unwrap();
        let valid = probe_local_version(path).await;
        assert_eq!(valid.error, None);
        assert_eq!(
            valid.version.as_deref(),
            Some("codex-cli 0.180.0-alpha.5.1")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn desktop_codex_is_not_updated_as_a_standalone_install() {
        let local = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap());
        let bundled = local.join("OpenAI/Codex/bin/d4f3af0af09861c7/codex.exe");
        assert_eq!(source("codex", bundled.to_str()).kind(), None);
    }

    #[test]
    fn parse_version_extracts_first_digit_run() {
        assert_eq!(
            parse_version("2.1.228 (Claude Code)"),
            Some((2, 1, 228, true))
        );
        assert_eq!(parse_version("v1.2.3"), Some((1, 2, 3, true)));
        assert_eq!(parse_version("1.2"), Some((1, 2, 0, true)));
        assert_eq!(parse_version("no digits"), None);
    }

    #[test]
    fn npm_package_covers_every_npm_engine() {
        for engine in ["claude", "kimi", "codex", "pi", "omp", "dsh", "opencode"] {
            assert!(npm_package(engine).is_some(), "{engine} missing package");
        }
        assert_eq!(npm_package("grok"), None);
        assert_eq!(npm_package("agy"), None);
        // qodercli/qoderclicn ship via their own installer (like grok/agy):
        // no npm lifecycle.
        assert_eq!(npm_package("qoder"), None);
        assert_eq!(npm_package("qoder-cn"), None);
    }

    #[tokio::test]
    async fn run_streaming_emits_scoped_lines_then_finished() {
        use std::sync::Mutex as StdMutex;

        use crate::event_sink::Emit;

        struct Collector {
            raws: StdMutex<Vec<String>>,
        }
        impl Emit for Collector {
            fn emit_json(&self, _name: &str, raw_json: &str) {
                self.raws
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(raw_json.to_string());
            }
        }

        let collector = Arc::new(Collector {
            raws: StdMutex::new(Vec::new()),
        });
        let emitters = crate::event_sink::BroadcastEmit::new(collector.clone());
        let reporter = ProgressReporter::new(emitters, "run-test".to_string(), "kimi".to_string());
        let mut command = Command::new("node");
        command.args([
            "-e",
            r"process.stdout.write('out1\nout2\n'); process.stderr.write('err1\n')",
        ]);

        let output = run_streaming(&mut command, Duration::from_secs(10), &reporter)
            .await
            .unwrap();

        // Captured text is unchanged from run_capture semantics.
        assert_eq!(output.stdout, "out1\nout2\n");
        assert_eq!(output.stderr, "err1\n");
        assert_eq!(output.status.map(|s| s.success()), Some(true));
        assert!(!output.timed_out);

        // The sink flushes events as JSON arrays; flatten them.
        let events: Vec<serde_json::Value> = collector
            .raws
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .flat_map(|raw| serde_json::from_str::<Vec<serde_json::Value>>(raw).unwrap())
            .collect();
        // Every event carries the run scope.
        assert!(events.iter().all(|e| e["runId"] == "run-test"));
        assert_eq!(events.first().unwrap()["phase"], "started");
        assert_eq!(events.last().unwrap()["phase"], "finished");
        assert_eq!(events.last().unwrap()["exitOk"], true);
        let lines: Vec<(&str, &str)> = events
            .iter()
            .filter(|e| e["phase"] == "stdout" || e["phase"] == "stderr")
            .map(|e| (e["phase"].as_str().unwrap(), e["line"].as_str().unwrap()))
            .collect();
        assert_eq!(
            lines,
            vec![("stdout", "out1"), ("stdout", "out2"), ("stderr", "err1")]
        );
    }

    fn fixture() -> PathBuf {
        let root = std::env::temp_dir().join(format!("ccgui-lifecycle-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[tokio::test]
    async fn probe_drains_oversized_output_and_cleans_up_inherited_pipes() {
        let mut huge = Command::new("node");
        huge.args(["-e", "process.stdout.write(Buffer.alloc(2 * 1024 * 1024))"]);
        let err = run_capture(&mut huge, CLI_VERSION_TIMEOUT)
            .await
            .err()
            .unwrap();
        assert!(err.to_string().contains("exceeded its limit"));

        let dir = fixture();
        let script = dir.join("wrapper.cjs");
        std::fs::write(&script, r#"
const fs = require('fs');
if (process.argv[2] === 'child') {
  fs.writeFileSync('ready', '');
  setTimeout(() => fs.writeFileSync('survived', ''), 1800);
} else {
  require('child_process').spawn(process.execPath, [__filename, 'child'], {stdio:'inherit'}).unref();
  const poll = setInterval(() => { if (fs.existsSync('ready')) clearInterval(poll); }, 10);
  setTimeout(() => process.exit(3), 6000).unref();
}
"#).unwrap();
        let mut command = Command::new("node");
        command.arg(&script).current_dir(&dir);
        let result = run_capture(&mut command, CLI_VERSION_TIMEOUT)
            .await
            .unwrap();
        assert!(result.status.unwrap().success());
        assert!(dir.join("ready").is_file());
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(!dir.join("survived").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn process_timeout_cannot_report_a_successful_exit() {
        let mut command = Command::new("node");
        command.args(["-e", "setTimeout(() => {}, 60000)"]);
        let output = timeout(
            Duration::from_secs(8),
            run_capture(&mut command, Duration::from_millis(250)),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(output.timed_out);
        assert!(output.status.is_none());
    }

    #[cfg(windows)]
    #[test]
    fn copied_powershell_installer_preserves_parent_tls_and_propagates_script_errors() {
        let mut tested = 0;
        for shell in resolve::windows_shell_candidates()
            .iter()
            .filter(|p| !p.ends_with("cmd.exe"))
        {
            let mut argv = powershell_installer("codex", shell.to_str().unwrap());
            // Exercise the actual child command with an offline script body.
            let fetch = format!("Invoke-RestMethod '{}'", installer_urls("codex").1);
            assert!(argv[3].contains(&fetch));
            let original = argv[3].clone();
            for (fixture, succeeds) in [("'Write-Output 42'", true), ("'throw 7'", false)] {
                argv[3] = original.replace(&fetch, fixture);
                assert!(!argv[3].contains("https://"));
                let line = manual_invocation(&argv, ShellKind::PowerShell).unwrap();
                let script = format!(
                    "$before=[Net.ServicePointManager]::SecurityProtocol; {line}; \
                     $result=$LASTEXITCODE; if ([Net.ServicePointManager]::SecurityProtocol -ne $before) {{exit 9}}; exit $result"
                );
                let output = std::process::Command::new(shell)
                    .args(["-NoProfile", "-NonInteractive", "-Command", &script])
                    .output()
                    .unwrap();
                assert_eq!(
                    output.status.code(),
                    Some(if succeeds { 0 } else { 1 }),
                    "{shell:?}"
                );
                if succeeds {
                    assert!(String::from_utf8_lossy(&output.stdout).contains("42"));
                }
            }
            tested += 1;
        }
        assert!(tested > 0);
    }

    fn npm_fixture(root: &Path, engine: &str) -> PathBuf {
        let package = npm_package(engine).unwrap();
        let module = root.join("node_modules").join(package);
        std::fs::create_dir_all(&module).unwrap();
        std::fs::write(
            module.join("package.json"),
            serde_json::json!({
                "name": package, "bin": { (engine): "./cli.js" }
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(module.join("cli.js"), "").unwrap();
        let shim = root.join(format!("{engine}.cmd"));
        std::fs::write(
            &shim,
            format!(
                r#"node "%dp0%\node_modules\{}\cli.js" %*"#,
                package.replace('/', "\\")
            ),
        )
        .unwrap();
        shim
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn npm_shim_and_pinned_prefix_can_both_contain_spaces() {
        let root = fixture();
        let folder = root.join("Node Tools");
        std::fs::create_dir(&folder).unwrap();
        let npm = folder.join("npm.cmd");
        std::fs::write(&npm, "@echo [%~4]\r\n").unwrap();
        let prefix = Path::new(r"C:\O'Neil Apps\npm");
        let argv = npm_install_argv(npm.to_str().unwrap(), prefix, "opencode-ai", "1.2.3").unwrap();
        let mut command = npm_command(&argv[0]).unwrap();
        command.args(&argv[1..]);
        let output = run_capture(&mut command, CLI_VERSION_TIMEOUT)
            .await
            .unwrap();
        std::fs::remove_dir_all(root).unwrap();
        assert!(output.status.unwrap().success(), "{}", output.stderr);
        assert_eq!(output.stdout.trim(), format!("[{}]", prefix.display()));
    }

    #[cfg(windows)]
    #[test]
    fn invalid_npm_prefix_never_becomes_an_install_command() {
        for bad in [
            r"C:\bad*name",
            r"C:\a;D:\b",
            r"C:\bad:dir",
            r"C:\broken�",
            r"C:\nul\bin",
        ] {
            assert!(
                npm_install_argv("npm", Path::new(bad), "opencode-ai", "1.2.3").is_err(),
                "{bad}"
            );
        }
        let file = std::env::current_exe().unwrap();
        assert!(npm_install_argv("npm", &file, "opencode-ai", "1.2.3").is_err());
    }

    #[cfg(windows)]
    #[test]
    fn windows_entry_identity_ignores_both_case_and_separator_spelling() {
        assert!(same_path(
            Path::new(r"C:\Tools\bin\omp.cmd"),
            Path::new("c:/tools/BIN/omp.cmd")
        ));
        assert!(!same_path(
            Path::new(r"C:\Tools\bin\omp.cmd"),
            Path::new("c:/tools/BIN/omp.exe")
        ));
    }

    #[test]
    fn npm_updates_pin_only_the_package_that_owns_the_actual_entry() {
        let root = fixture();
        for engine in ["omp", "claude", "codex", "pi", "opencode", "kimi", "dsh"] {
            let shim = npm_fixture(&root, engine);
            let native = root.join(format!("{engine}.exe"));
            std::fs::write(&native, b"native").unwrap();
            assert_eq!(
                source(engine, shim.to_str()),
                Source::Npm(Some(root.clone()))
            );
            assert_eq!(source(engine, native.to_str()), Source::Manual);
            std::fs::write(&shim, "@echo off\r\n").unwrap();
            assert_eq!(source(engine, shim.to_str()), Source::Manual);
            assert_eq!(npm_prefix(engine, shim.file_name().unwrap().as_ref()), None);
        }
        let argv = npm_install_argv("npm", &root, "opencode-ai", "1.2.3").unwrap();
        assert_eq!(&argv[3..5], ["--prefix", root.to_str().unwrap()]);
        assert_eq!(argv.last().unwrap(), "opencode-ai@1.2.3");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mentioning_a_package_in_a_comment_or_message_does_not_prove_ownership() {
        let root = fixture();
        let shim = npm_fixture(&root, "opencode");
        for prefix in ["rem ", ":: ", "echo "] {
            let text = format!(
                r#"{prefix}node "%dp0%\node_modules\opencode-ai\cli.js" %*
node "%dp0%\other.js" %*"#
            );
            std::fs::write(&shim, text).unwrap();
            assert_eq!(source("opencode", shim.to_str()), Source::Manual);
        }
        std::fs::write(&shim, r#"endLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & "%_prog%" "%dp0%\node_modules\opencode-ai\cli.js" %*"#).unwrap();
        assert_eq!(npm_prefix("opencode", &shim), Some(root.clone()));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn unix_global_bin_must_link_to_the_declared_package_entry() {
        let prefix = fixture();
        let package = prefix.join("lib/node_modules/opencode-ai");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::create_dir_all(prefix.join("bin")).unwrap();
        std::fs::write(
            package.join("package.json"),
            r#"{"name":"opencode-ai","bin":{"opencode":"bin.js"}}"#,
        )
        .unwrap();
        let link = prefix.join("bin/opencode");
        std::fs::write(package.join("bin.js"), "").unwrap();
        std::os::unix::fs::symlink(package.join("bin.js"), &link).unwrap();
        assert_eq!(npm_prefix("opencode", &link), Some(prefix.clone()));
        assert_eq!(
            npm_prefix("opencode", &package.join("bin.js")),
            Some(prefix.clone())
        );
        std::fs::write(
            package.join("package.json"),
            r#"{"name":"other","bin":"bin.js"}"#,
        )
        .unwrap();
        assert_eq!(npm_prefix("opencode", &link), None);
        std::fs::remove_dir_all(prefix).unwrap();
    }

    #[test]
    fn missing_cli_and_known_native_installations_are_distinct_from_unknown_ones() {
        assert_eq!(source("omp", None), Source::Npm(None));
        assert_eq!(source("omp", Some("omp.exe")), Source::Manual);
        assert_eq!(source("grok", None), Source::None);
        for engine in ["claude", "codex"] {
            let entry = native_entry(engine).unwrap();
            assert_eq!(source(engine, None), Source::Native(entry.clone()));
            assert_eq!(
                source(engine, entry.to_str()),
                Source::Native(entry.clone())
            );
        }
    }

    #[test]
    fn manual_commands_quote_the_actual_shell_and_isolate_tls() {
        let path = "C:/张三/O’Neil $tools/cli.exe".to_owned();
        assert_eq!(
            manual_invocation(&[path], ShellKind::PowerShell).unwrap(),
            "& 'C:/张三/O’’Neil $tools/cli.exe'"
        );
        assert!(manual_invocation(&["a\u{2028}b".into()], ShellKind::PowerShell).is_err());
        let argv = powershell_installer("codex", "C:/O'Neil Apps/pwsh.exe");
        let bash = manual_invocation(&argv, ShellKind::Posix).unwrap();
        let fish = manual_invocation(&argv, ShellKind::Fish).unwrap();
        let cmd = manual_invocation(&argv, ShellKind::Cmd).unwrap();
        let ps = manual_invocation(&argv, ShellKind::PowerShell).unwrap();
        assert!(bash.starts_with(r#"'C:/O'\''Neil Apps/pwsh.exe'"#));
        assert!(fish.starts_with(r#"'C:/O\'Neil Apps/pwsh.exe'"#));
        assert!(cmd.starts_with(r#""C:/O'Neil Apps/pwsh.exe" "-NoProfile" "-Command" "#));
        assert!(ps.starts_with("& 'C:/O''Neil Apps/pwsh.exe' '-NoProfile' '-Command' '"));
        assert!(argv[3].contains("SecurityProtocol"));
        assert!(argv[3].contains("$ErrorActionPreference = 'Stop'"));
        for engine in ["claude", "codex"] {
            for argv in [
                powershell_installer(engine, "pwsh.exe"),
                bash_installer(engine),
            ] {
                let text = argv.join(" ");
                assert!(!text.contains("ExecutionPolicy") && !text.contains("Bypass"));
                assert!(!text.contains("__CCGUI_CLI_DONE__"));
                assert!(text.contains(if engine == "claude" {
                    "claude.ai/"
                } else {
                    "chatgpt.com/codex/"
                }));
            }
        }
        assert_eq!(
            &bash_installer("claude")[..4],
            ["/bin/bash", "-o", "pipefail", "-c"]
        );
        assert_eq!(
            shell_kind("C:\\Program Files\\Git\\bin\\bash.exe"),
            ShellKind::Posix
        );
        assert_eq!(shell_kind("/usr/bin/fish"), ShellKind::Fish);
        assert!(manual_invocation(&["a%b".into()], ShellKind::Cmd).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn manual_ps1_shims_have_an_absolute_interpreter_outside_powershell() {
        let argv = [r"C:\O'Neil Tools\npm.ps1".to_owned(), "install".to_owned()];
        let interpreter = resolve::preferred_windows_powershell().unwrap();
        let cmd = manual_invocation(&argv, ShellKind::Cmd).unwrap();
        assert!(cmd.starts_with(&format!(
            r#""{}" "-NoProfile" "-File" "#,
            interpreter.display()
        )));
        let bash = manual_invocation(&argv, ShellKind::Posix).unwrap();
        assert!(bash.ends_with(r#"'-NoProfile' '-File' 'C:/O'\''Neil Tools/npm.ps1' 'install'"#));
        let ps = manual_invocation(&argv, ShellKind::PowerShell).unwrap();
        assert_eq!(ps, r#"& 'C:\O''Neil Tools\npm.ps1' 'install'"#);
    }

    #[test]
    fn confirmation_covers_every_execution_field_and_cannot_supply_argv() {
        let mut plan = CliUpdatePlan {
            engine: "opencode".into(),
            expected: ExpectedUpdate {
                action: "update".into(),
                kind: "npm".into(),
                selected_path: Some("/selected".into()),
                target_version: Some("1.2.3".into()),
                will_stop_idle: true,
                command: vec!["npm".into()],
            },
            destination: Source::Npm(Some(PathBuf::from("/prefix"))),
            manual_command: String::new(),
            terminal_command: None,
            can_run: true,
            blockers: Vec::new(),
            platform: platform_name(),
        };
        let json = serde_json::to_value(&plan).unwrap();
        assert_eq!(json["willStopIdle"], true);
        assert_eq!(json["selectedPath"], "/selected");
        assert!(plan.validate(&plan.expected, false).is_ok());
        assert_eq!(plan.validate(&plan.expected, true).unwrap_err(), CHANGED);
        for key in [
            "kind",
            "action",
            "selectedPath",
            "targetVersion",
            "willStopIdle",
            "command",
        ] {
            let mut changed = json.clone();
            changed[key] = match key {
                "command" => serde_json::json!(["unapproved"]),
                "willStopIdle" => false.into(),
                _ => "changed".into(),
            };
            let input = serde_json::from_value(changed).unwrap();
            assert_eq!(plan.validate(&input, false).unwrap_err(), CHANGED);
        }
        let mut fresh = Selection {
            path: Some("/other".into()),
            source: Source::Npm(Some("/prefix".into())),
            npm: None,
        };
        assert_eq!(plan.verify_identity(&fresh).unwrap_err(), PATH_MISMATCH);
        fresh.path = Some("/selected".into());
        assert_eq!(plan.verify_identity(&fresh), Ok(()));
        #[cfg(windows)]
        {
            plan.destination = Source::Npm(Some(r"C:\Tools\npm".into()));
            fresh.source = Source::Npm(Some("c:/tools/NPM".into()));
            assert_eq!(plan.verify_identity(&fresh), Ok(()));
        }
        plan.expected.selected_path = None; // first install still requires a verified prefix
        fresh.source = Source::Npm(Some("/other".into()));
        assert_eq!(plan.verify_identity(&fresh).unwrap_err(), PATH_MISMATCH);
        fresh.source = Source::Manual;
        assert_eq!(plan.verify_identity(&fresh).unwrap_err(), PATH_MISMATCH);
        plan.can_run = false;
        assert_eq!(plan.validate(&plan.expected, false).unwrap_err(), MANUAL);
    }

    #[test]
    fn exit_zero_alone_cannot_verify_an_update() {
        let probe = |line: &str| CliProbe {
            installed: true,
            version: Some(line.into()),
            error: None,
        };
        let target = Some("1.2.3");
        for line in [
            "requires Node v22.13.0",
            "update available 9.0.0",
            "error 2.0.0",
            "1.2.3.4",
        ] {
            assert_eq!(
                verify_version(probe(line), target).unwrap_err(),
                VERIFY_FAILED
            );
        }
        assert!(registry_version("01.2.3").is_none());
        for line in ["v1.2.2", "codex-cli 1.2.3-alpha.5"] {
            assert_eq!(
                verify_version(probe(line), target).unwrap_err(),
                VERSION_MISMATCH
            );
        }
        for line in ["v1.2.3", "1.2.4 (Claude Code)"] {
            assert_eq!(verify_version(probe(line), target).unwrap(), line);
        }
        let failed = CliProbe {
            error: Some("versionFailed"),
            ..probe("1.2.3")
        };
        assert_eq!(verify_version(failed, target).unwrap_err(), VERIFY_FAILED);
        assert_eq!(
            verify_version(probe("error 404"), target).unwrap_err(),
            VERIFY_FAILED
        );
        assert_eq!(
            verify_version(probe("1.2.3"), None).unwrap_err(),
            VERIFY_FAILED
        );
        assert_eq!(
            verify_version(probe("1.2.3"), Some("latest")).unwrap_err(),
            VERIFY_FAILED
        );
    }
}
