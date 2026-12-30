//! Managed-CLI lifecycle behind the CLI 管理 settings header: local version
//! probe (`<bin> --version`), source-specific release lookup, and one-click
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

use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::terminal::InstallTab;
use semver::Version;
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

/// Allowlisted npm channels. Other engines support local probes only,
/// irrespective of how the user obtained the executable.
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
const NATIVE_UNAVAILABLE: &str = "CLI_NATIVE_VERSION_UNAVAILABLE";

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
    let posix_shim = cfg!(windows) && selected.file_name()?.eq_ignore_ascii_case(engine);
    let (prefix, modules) = if is_shim || posix_shim {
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
    // A linked dependency (e.g. a pnpm store entry or npm link) isn't a
    // package npm may replace in place. Permit symlinks in the prefix itself.
    let package_root = dunce::canonicalize(&root).ok()?;
    if !same_path(
        &package_root,
        &dunce::canonicalize(&modules).ok()?.join(package),
    ) {
        return None;
    }
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("package.json")).ok()?).ok()?;
    if manifest["name"].as_str()? != package {
        return None;
    }
    let bin = &manifest["bin"];
    // A string-valued bin implicitly names the unscoped package, which
    // may differ from the CLI (e.g. opencode-ai vs opencode).
    let relative = bin[engine]
        .as_str()
        .or_else(|| {
            bin.as_str()
                .filter(|_| package.rsplit('/').next() == Some(engine))
        })?
        .trim_start_matches("./");
    let entry = root.join(relative);
    let resolved = dunce::canonicalize(&entry).ok()?;
    if !resolved.is_file() || !resolved.starts_with(package_root) {
        return None;
    }
    if is_shim || posix_shim {
        let shim = std::fs::read_to_string(selected).ok()?.replace('\\', "/");
        let target = format!("node_modules/{package}/{relative}");
        // A comment, echo or unrelated string literal is not a dispatch.
        // Match the actual cmd-shim launcher and forwarding of the CLI args.
        let dispatches = shim.lines().any(|line| {
            let line = line.trim();
            if posix_shim {
                let Some((launcher, rest)) = line.split_once(&format!("\"$basedir/{target}\""))
                else {
                    return false;
                };
                matches!(
                    launcher.trim(),
                    "exec" | "exec node" | "exec \"$basedir/node\""
                ) && rest.trim() == "\"$@\""
            } else if selected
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

/// Windows npm emits distinct cmd, PowerShell and POSIX launchers.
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
        let npm = if matches!(source, Source::Npm(_)) {
            resolve::find_cli_binary("npm", None)
                .filter(|p| p.is_absolute())
                .and_then(|p| p.into_os_string().into_string().ok())
        } else {
            None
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

/// Resolve wrappers and the PATH used by engine launches off the async
/// executor. Even an absolute script can need a separately installed runtime.
async fn cli_command(bin: &str) -> Result<Command, String> {
    let bin = bin.to_owned();
    tauri::async_runtime::spawn_blocking(move || {
        let mut command = command_for_binary(&bin);
        command.env("PATH", resolve::cli_search_path());
        command
    })
    .await
    .map_err(|_| VERIFY_FAILED.into())
}

/// Allow a single line terminator from a CLI, never a second value or notice.
fn single_line(text: &str) -> Option<&str> {
    let line = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text);
    (!line.is_empty() && !line.contains(['\r', '\n'])).then_some(line)
}

/// Remove only SGR styling. Cursor movement, unfinished escapes, and
/// multiple values must never turn into an authoritative version.
fn version_line(text: &str) -> Option<String> {
    static SGR: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"\x1b\[[0-9;:]*m").expect("static SGR pattern")
    });
    let plain = SGR.replace_all(single_line(text)?, "");
    let line = plain.trim_matches([' ', '\t']);
    (!line.is_empty()
        && !line.chars().any(char::is_control)
        && !line.contains(['\u{2028}', '\u{2029}']))
    .then(|| line.to_owned())
}

/// A launched CLI with ambiguous output still counts as installed.
pub(crate) async fn probe_local_version(engine: &str, bin: &str) -> CliProbe {
    let Ok(mut command) = cli_command(bin).await else {
        return CliProbe {
            installed: false,
            version: None,
            error: Some("launchFailed"),
        };
    };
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
    // A nonzero exit can still print a plausible version. Discard it at
    // the source so even direct consumers (the DSH host card) see no value.
    let version = if output.timed_out || !output.status.is_some_and(|s| s.success()) {
        None
    } else {
        // Keep display-only CLIs' own stdout format. A stderr-only version
        // must be unambiguous even when no update channel is available.
        let stderr_only = output.stdout.is_empty();
        let text = if stderr_only {
            &output.stderr
        } else {
            &output.stdout
        };
        version_line(text).filter(|line| {
            (!stderr_only && npm_package(engine).is_none()) || parse_version(engine, line).is_some()
        })
    };
    CliProbe {
        installed: true,
        error: version.is_none().then_some("versionFailed"),
        version,
    }
}

/// Do not let a workspace's .npmrc select the registry or install prefix.
async fn npm_command(npm: &str) -> Result<Command, String> {
    let mut command = cli_command(npm).await?;
    command.current_dir(dirs::home_dir().ok_or(VERIFY_FAILED)?);
    Ok(command)
}

/// Only a successful, single-valued npm response is authoritative. In
/// particular a warning or an error with digits is not a version.
async fn npm_value(npm: &str, args: &[&str]) -> Option<String> {
    let mut command = npm_command(npm).await.ok()?;
    command.args(args);
    let output = run_capture(&mut command, NPM_VIEW_TIMEOUT).await.ok()?;
    if output.timed_out || !output.status.is_some_and(|s| s.success()) {
        return None;
    }
    if args.first() == Some(&"view") {
        version_line(&output.stdout)
    } else {
        single_line(&output.stdout).map(str::to_owned)
    }
}

// These are the official native installers' latest release channels. Read
// only data at fixed origins, never an installer body or a URL from a manifest.
const CLAUDE_RELEASES: &str = "https://storage.googleapis.com/claude-code-dist-86c565f3-f756-42ad-8dfa-d59b1c096819/claude-code-releases";
const CODEX_LATEST: &str = "https://api.github.com/repos/openai/codex/releases/latest";
const METADATA_LIMIT: usize = 1024 * 1024;

async fn read_metadata(url: String) -> Option<Vec<u8>> {
    // An explicit installer override does not follow releases/latest.
    if url == CODEX_LATEST
        && std::env::var_os("CODEX_RELEASE").is_some_and(|s| !s.is_empty() && s != "latest")
    {
        return None;
    }
    let client = reqwest::Client::builder()
        .user_agent(concat!("ccgui/", env!("CARGO_PKG_VERSION")))
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .ok()?;
    let mut response = client.get(url).send().await.ok()?;
    if response.status() != reqwest::StatusCode::OK
        || response
            .content_length()
            .is_some_and(|n| n > METADATA_LIMIT as u64)
    {
        return None;
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > METADATA_LIMIT - body.len() {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    Some(body)
}

fn native_artifact(engine: &str) -> Option<String> {
    use std::env::consts::{ARCH, OS};
    let arch = match ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        _ => return None,
    };
    match (engine, OS) {
        ("claude", "windows") => Some(format!("win32-{arch}")),
        ("claude", "macos") => Some(format!("darwin-{arch}")),
        ("claude", "linux") if cfg!(target_env = "musl") => Some(format!("linux-{arch}-musl")),
        ("claude", "linux") => Some(format!("linux-{arch}")),
        // Both official installers select the standalone package, including
        // its runtime companions, for the platform's vendor target.
        ("codex", "windows") => Some(format!("codex-package-{ARCH}-pc-windows-msvc.tar.gz")),
        ("codex", "macos") => Some(format!("codex-package-{ARCH}-apple-darwin.tar.gz")),
        ("codex", "linux") => Some(format!("codex-package-{ARCH}-unknown-linux-musl.tar.gz")),
        _ => None,
    }
}

async fn native_version<F: Future<Output = Option<Vec<u8>>>>(
    engine: &str,
    read: impl Fn(String) -> F,
) -> Option<String> {
    let artifact = native_artifact(engine)?;
    match engine {
        "claude" => {
            let latest = read(format!("{CLAUDE_RELEASES}/latest")).await?;
            let version = single_line(std::str::from_utf8(&latest).ok()?)?;
            if !registry_version(version)?.pre.is_empty() {
                return None;
            }
            let manifest = read(format!("{CLAUDE_RELEASES}/{version}/manifest.json")).await?;
            let manifest: serde_json::Value = serde_json::from_slice(&manifest).ok()?;
            let file = &manifest["platforms"][&artifact];
            let checksum = file["checksum"].as_str()?;
            (manifest["version"] == version
                && file["binary"] == format!("claude{}", std::env::consts::EXE_SUFFIX)
                && file["size"].as_u64()? > 0
                && checksum.len() == 64
                && checksum.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| version.to_owned())
        }
        "codex" => {
            let release = read(CODEX_LATEST.to_owned()).await?;
            let release: serde_json::Value = serde_json::from_slice(&release).ok()?;
            let tag = release["tag_name"].as_str()?;
            let version = tag.strip_prefix("rust-v")?;
            if release["draft"] != false
                || release["prerelease"] != false
                || !registry_version(version)?.pre.is_empty()
            {
                return None;
            }
            let url = format!("https://github.com/openai/codex/releases/download/{tag}/{artifact}");
            release["assets"]
                .as_array()?
                .iter()
                .any(|asset| {
                    asset["name"] == artifact
                        && asset["browser_download_url"] == url
                        && asset["size"].as_u64().is_some_and(|n| n > 0)
                })
                .then(|| version.to_owned())
        }
        _ => None,
    }
}

async fn latest_version<F: Future<Output = Option<Vec<u8>>>>(
    engine: &str,
    selected: &Selection,
    read: impl Fn(String) -> F,
) -> Option<String> {
    match selected.source {
        Source::Npm(_) => {
            let version = npm_value(
                selected.npm.as_deref()?,
                &["view", npm_package(engine)?, "version"],
            )
            .await?;
            registry_version(&version)?;
            Some(version)
        }
        Source::Native(_) => native_version(engine, read).await,
        Source::Manual | Source::None => None,
    }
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
    Ok(status_for_selection(engine, selected, read_metadata).await)
}

async fn status_for_selection<F: Future<Output = Option<Vec<u8>>>>(
    engine: String,
    selected: Selection,
    read: impl Fn(String) -> F,
) -> CliVersionStatus {
    let bundled = engine == "codex"
        && selected
            .path
            .as_deref()
            .is_some_and(resolve::is_desktop_codex);
    let (local, latest) = tokio::join!(
        async {
            match &selected.path {
                Some(path) => probe_local_version(&engine, path).await,
                None => CliProbe {
                    installed: false,
                    version: None,
                    error: Some("notFound"),
                },
            }
        },
        latest_version(&engine, &selected, read)
    );
    let probe_error = local.error;
    let local_version = local.version;
    let update_available = match (
        local_version
            .as_deref()
            .and_then(|s| parse_version(&engine, s)),
        latest.as_deref().and_then(registry_version),
    ) {
        (Some(local), Some(target)) => local.cmp_precedence(&target).is_lt(),
        _ => false,
    };
    CliVersionStatus {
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
    }
}

/// Pin both the package and the global prefix. The npm executable on PATH
/// may normally write to a different installation than the selected shim.
fn npm_install_argv(
    npm: &str,
    prefix: &Path,
    package: &str,
    target: &str,
) -> Result<Vec<String>, String> {
    registry_version(target).ok_or(VERIFY_FAILED)?;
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
    build_plan(engine, &state, None).await
}

async fn build_plan(
    engine: String,
    state: &AppState,
    confirmed: Option<&ExpectedUpdate>,
) -> Result<CliUpdatePlan, String> {
    let selected = selection(&engine, true).await?;
    if confirmed.is_some_and(|expected| {
        expected.selected_path != selected.path
            || selected.source.kind() != Some(expected.kind.as_str())
    }) {
        return Err(CHANGED.into());
    }
    let plan = plan_for_selection(engine, &selected, &state.opencode_server, read_metadata).await?;
    if plan.can_run {
        // Release and prefix queries may take seconds. Check ownership again
        // after those awaits. Native identity never depends on finding npm.
        let current = selection(&plan.engine, true).await?;
        if current.path != selected.path
            || current.source != selected.source
            || (matches!(selected.source, Source::Npm(_)) && current.npm != selected.npm)
        {
            return Err(CHANGED.into());
        }
    }
    Ok(plan)
}

async fn plan_for_selection<F: Future<Output = Option<Vec<u8>>>>(
    engine: String,
    selected: &Selection,
    server: &crate::engine::opencode_server::OpencodeServerState,
    read: impl Fn(String) -> F,
) -> Result<CliUpdatePlan, String> {
    let Selection { path, source, npm } = selected;
    let mut expected = ExpectedUpdate {
        action: if path.is_some() { "update" } else { "install" }.into(),
        kind: source.kind().unwrap_or("none").into(),
        selected_path: path.clone(),
        target_version: None,
        will_stop_idle: false,
        command: Vec::new(),
    };
    let mut blockers = Vec::new();
    let mut manual_command = String::new();
    let mut terminal_command = None;
    let mut destination = source.clone();
    match &mut destination {
        Source::Npm(prefix) => {
            if engine == "opencode" {
                expected.will_stop_idle = server
                    .update_requires_stop(Path::new(path.as_deref().unwrap_or("opencode")))?;
            }
            let target = latest_version(&engine, selected, read)
                .await
                .ok_or(VERIFY_FAILED)?;
            let npm = npm.as_deref().ok_or(VERIFY_FAILED)?;
            if prefix.is_none() {
                *prefix = Some(PathBuf::from(
                    npm_value(npm, &["prefix", "-g"])
                        .await
                        .ok_or(VERIFY_FAILED)?,
                ));
            }
            let prefix = prefix.clone().ok_or(VERIFY_FAILED)?;
            let package = npm_package(&engine).ok_or(MANUAL)?;
            let npm = npm.to_owned();
            let version = target.clone();
            (expected.command, manual_command) =
                installer_commands(move || npm_install_argv(&npm, &prefix, package, &version))
                    .await?;
            expected.target_version = Some(target);
        }
        Source::Native(_) => {
            // A failed release query must never take the copyable route away.
            let name = engine.clone();
            let (argv, manual) = installer_commands(move || native_argv(&name)).await?;
            manual_command = manual;
            if let Some(target) = latest_version(&engine, selected, read).await {
                expected.command = argv;
                expected.target_version = Some(target);
                terminal_command = Some(manual_command.clone());
            } else {
                expected.kind = "manual".into();
                blockers.push(NATIVE_UNAVAILABLE.to_owned());
            }
        }
        Source::Manual | Source::None => blockers.push(MANUAL.to_owned()),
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

// Shell selection reads settings and discovers interpreters. Prefix
// validation also touches the filesystem, so keep both off the executor.
async fn installer_commands(
    make: impl FnOnce() -> Result<Vec<String>, String> + Send + 'static,
) -> Result<(Vec<String>, String), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let argv = make()?;
        let manual = manual_invocation(&argv, shell_kind(&crate::terminal::resolve_shell_path()))?;
        Ok((argv, manual))
    })
    .await
    .map_err(|_| VERIFY_FAILED)?
}

enum Installer {
    Native(InstallTab),
    Npm(Command),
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

    async fn require_pending(&self) -> Result<(), String> {
        let Some(path) = &self.expected.selected_path else {
            // The resolver may still miss a newly created, non-launchable
            // entry. Never overwrite it on a first-install confirmation.
            let entries = match &self.destination {
                Source::Native(entry) => vec![entry.clone()],
                Source::Npm(Some(prefix)) => {
                    let name = crate::engine::cli_binary_name(&self.engine);
                    if cfg!(windows) {
                        // npm writes three launchers. Other executable
                        // variants can also shadow them in cmd or PowerShell.
                        ["", ".cmd", ".ps1", ".exe", ".bat", ".com"]
                            .map(|suffix| prefix.join(format!("{name}{suffix}")))
                            .to_vec()
                    } else {
                        vec![prefix.join("bin").join(name)]
                    }
                }
                _ => return Err(CHANGED.into()),
            };
            for entry in entries {
                match tokio::fs::symlink_metadata(entry).await {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return Err(VERIFY_FAILED.into()),
                    Ok(_) => return Err(CHANGED.into()),
                }
            }
            return Ok(());
        };
        let probe = probe_local_version(&self.engine, path).await;
        let (_, order) =
            compare_probe(&self.engine, probe, self.expected.target_version.as_deref())?;
        if !order.is_lt() {
            return Err(CHANGED.into());
        }
        Ok(())
    }

    async fn execute(
        &self,
        state: &AppState,
        run_id: String,
        installer: Installer,
    ) -> Result<UpdateResult, String> {
        match installer {
            Installer::Native(tab) => {
                crate::terminal::run_visible_installer(state, &tab, &self.expected.command).await?;
            }
            Installer::Npm(mut command) => {
                // Windows may have waited for the managed service to exit after
                // the first check. Do not write through a changed selection.
                if self.expected.will_stop_idle {
                    let fresh = selection(&self.engine, true).await?;
                    self.verify_identity(&fresh).map_err(|_| CHANGED)?;
                    self.require_pending().await?;
                }
                let reporter =
                    ProgressReporter::new(state.emitters.clone(), run_id, self.engine.clone());
                run_npm_install(&mut command, &reporter).await?;
            }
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
        let probe = probe_local_version(&self.engine, &executable_path).await;
        let version = verify_version(&self.engine, probe, self.expected.target_version.as_deref())?;
        Ok(UpdateResult {
            ok: true,
            version,
            executable_path,
        })
    }
}

fn compare_probe(
    engine: &str,
    probe: CliProbe,
    target: Option<&str>,
) -> Result<(String, std::cmp::Ordering), String> {
    let target = target.and_then(registry_version).ok_or(VERIFY_FAILED)?;
    let version = probe
        .version
        .filter(|_| probe.installed && probe.error.is_none())
        .ok_or(VERIFY_FAILED)?;
    let installed = parse_version(engine, &version).ok_or(VERIFY_FAILED)?;
    Ok((version, installed.cmp_precedence(&target)))
}

fn verify_version(engine: &str, probe: CliProbe, target: Option<&str>) -> Result<String, String> {
    let (version, order) = compare_probe(engine, probe, target)?;
    if order.is_lt() {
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
    let state = state.inner();
    run_confirmed(
        &engine,
        &expected,
        terminal,
        build_plan(engine.clone(), state, Some(&expected)),
        |plan, installer| async move {
            let update = plan.execute(state, run_id, installer);
            if plan.engine == "opencode" {
                let selected =
                    Path::new(plan.expected.selected_path.as_deref().unwrap_or("opencode"));
                state
                    .opencode_server
                    .with_idle_update(selected, plan.expected.will_stop_idle, update)
                    .await
            } else {
                update.await
            }
        },
    )
    .await
}

/// Serialize by engine so first installs, aliases and npm shim variants
/// cannot bypass one another. Hold the guard through post-exit verification.
/// Rebuild is a lazy future: waiters see the previous installer's result.
async fn run_confirmed<T, F: Future<Output = Result<T, String>>>(
    engine: &str,
    expected: &ExpectedUpdate,
    terminal: Option<InstallTab>,
    rebuild: impl Future<Output = Result<CliUpdatePlan, String>>,
    execute: impl FnOnce(CliUpdatePlan, Installer) -> F,
) -> Result<T, String> {
    static GATES: [tokio::sync::Mutex<()>; crate::config::ENGINES.len()] =
        [const { tokio::sync::Mutex::const_new(()) }; crate::config::ENGINES.len()];
    let index = crate::config::ENGINES
        .iter()
        .position(|&id| id == engine)
        .ok_or(CHANGED)?;
    let _guard = GATES[index].lock().await;
    if terminal.is_some() != (expected.kind == "native") {
        return Err(CHANGED.into());
    }
    // Only preflight errors can release an unused tab. Verification errors
    // after binding must keep the installer output available for inspection.
    let reserved = terminal.is_some();
    let preflight_error = |error: String| if reserved { CHANGED.into() } else { error };
    let plan = rebuild.await.map_err(preflight_error)?;
    plan.validate(expected, terminal.is_some())?;
    // Finish all blocking wrapper/PATH discovery before the last local probe.
    let installer = match terminal {
        Some(tab) => Installer::Native(tab),
        None => Installer::Npm(npm_install_command(&plan.expected.command).await?),
    };
    // Reject before polling with_idle_update (which may stop a service), a
    // PTY bind, or an npm spawn. The caller releases its exact unused tab on
    // this error; closing by id here could instead close a reused terminal.
    plan.require_pending().await.map_err(preflight_error)?;
    execute(plan, installer).await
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
    let argv = if matches!(shell, ShellKind::Posix | ShellKind::Fish)
        && argv
            .first()
            .is_some_and(|bin| resolve::is_windows_batch(bin))
    {
        // MSYS drops the outer quotes when dispatching spaced batch paths.
        // Pass a single literal PowerShell command, including its exit code.
        let invocation = manual_invocation(argv, ShellKind::PowerShell)?;
        wrapped = vec![
            resolve::preferred_windows_powershell()?
                .to_string_lossy()
                .into_owned(),
            "-NoProfile".into(),
            "-Command".into(),
            format!("{invocation}; exit $LASTEXITCODE"),
        ];
        &wrapped[..]
    } else if shell != ShellKind::PowerShell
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

async fn npm_install_command(argv: &[String]) -> Result<Command, String> {
    let (npm, args) = argv.split_first().ok_or(VERIFY_FAILED)?;
    let mut command = npm_command(npm).await?;
    command.args(args);
    Ok(command)
}

async fn run_npm_install(command: &mut Command, reporter: &ProgressReporter) -> Result<(), String> {
    let output = run_streaming(command, INSTALL_TIMEOUT, reporter)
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

/// Only a complete, exact version may be appended to a package name.
fn registry_version(text: &str) -> Option<Version> {
    Version::parse(text).ok()
}

fn parse_version(engine: &str, text: &str) -> Option<Version> {
    static VERSION: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        // Strip only known banners and normalize the local major.minor
        // shorthand. Leave all numeric and identifier validation to SemVer.
        regex::Regex::new(concat!(
            r"(?i)^(?:([a-z][a-z-]*(?: [a-z]+)*?)",
            r"(?: version)?[ /:]+)?v?([0-9]+\.[0-9]+)(\.[0-9]+)?",
            r"([-+][a-z0-9.+-]+)?(?: +\(([^()\r\n]+)\))?$"
        ))
        .expect("static CLI version pattern")
    });
    let v = VERSION.captures(text)?;
    for label in [v.get(1), v.get(5)].into_iter().flatten() {
        let name = label.as_str().to_ascii_lowercase();
        if name != crate::engine::cli_binary_name(engine)
            && !matches!(
                (engine, name.as_str()),
                ("codex", "codex-cli")
                    | ("claude", "claude code")
                    | (
                        "kimi",
                        "kimi code" | "kimi code cli" | "kimi cli" | "kimi-cli"
                    )
                    | ("codebuddy", "codebuddy code")
                    | ("minimax", "minimax code")
                    | ("agy", "antigravity cli")
                    | ("grok", "grok cli")
                    | ("qoder" | "qoder-cn", "qoder cli")
            )
        {
            return None;
        }
    }
    let patch = v.get(3).map_or(".0", |m| m.as_str());
    let suffix = v.get(4).map_or("", |m| m.as_str());
    registry_version(&format!("{}{patch}{suffix}", &v[2]))
}

#[cfg(test)]
mod tests;
