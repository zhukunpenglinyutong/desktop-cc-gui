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
use std::time::Duration;

use crate::terminal::InstallTab;
use serde::{Deserialize, Serialize};
use tauri::State;
use tokio::process::Command;

use crate::engine::{command_for_binary, resolve, resolve::paths_equal as same_path};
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
mod tests;
