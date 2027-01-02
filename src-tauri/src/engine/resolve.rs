//! CLI binary resolution and spawnable-command construction.
//!
//! Ported from the reference desktop-cc-gui's `backend/app_server_cli.rs`,
//! trimmed to the engine-spawn use case. Three Windows realities drive the
//! design:
//!
//! - A GUI process inherits the registry PATH snapshot, which often predates
//!   the user's Node/npm install (or misses nvm/fnm/scoop shims entirely), so
//!   `which` alone can't find npm-global CLIs. We probe the registry's live
//!   User/Machine PATH, a list of well-known install dirs, plus
//!   `npm config get prefix`.
//! - npm global bins ship three files: an extensionless POSIX shim, a `.cmd`
//!   wrapper, and a `.ps1` wrapper. CreateProcess matches the exact filename
//!   before PATHEXT and cannot run batch files, so `Command::new("claude")`
//!   or a path to the shim fails with os error 193. We prefer the `.cmd`
//!   variant and wrap batch files in `cmd /c` (`.ps1` in `powershell -File`).
//! - macOS shims are real shebang scripts (`#!/usr/bin/env node`).
//!   `adopt_login_shell_path` usually fixes the process PATH, but discovery
//!   can still succeed via well-known dirs when adopt fails/times out. Any
//!   spawn of a shebang shim must therefore inject [`cli_search_path`] into
//!   the child env — otherwise `/usr/bin/env` cannot see `node` even though
//!   `find_cli_binary("npx")` returned an absolute path.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};

use tokio::process::Command;

#[cfg(any(windows, test))]
mod fnm;
#[cfg(any(windows, test))]
mod windows_codex;

/// `npm config get prefix` probing is a blocking spawn; a process-level cache
/// (30s TTL) keeps repeated detection rounds from re-probing. Worst-case
/// staleness after a fresh CLI install is one TTL.
const RESOLUTION_CACHE_TTL: Duration = Duration::from_secs(30);
const NPM_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const NPM_REAP_TIMEOUT: Duration = Duration::from_millis(250);
const NPM_PREFIX_MAX_BYTES: u64 = 16 * 1024;

type SearchPathsCache = StdMutex<Option<(Vec<PathBuf>, Instant)>>;
static EXTRA_SEARCH_PATHS_CACHE: SearchPathsCache = StdMutex::new(None);

/// The caller stopped the send this lookup was for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cancelled;

impl From<Cancelled> for String {
    fn from(_: Cancelled) -> Self {
        super::SEND_CANCELLED.into()
    }
}

/// Equal for two spellings of the same path: trailing and doubled separators
/// are ignored, and so is case on Windows.
fn path_key(path: &Path) -> std::ffi::OsString {
    let key = path.components().collect::<PathBuf>().into_os_string();
    #[cfg(windows)]
    let key = key.to_ascii_lowercase();
    key
}

/// Insertion-ordered paths without duplicates (case-insensitive on Windows).
#[derive(Default)]
struct UniquePaths {
    seen: HashSet<std::ffi::OsString>,
    paths: Vec<PathBuf>,
}

impl UniquePaths {
    fn push(&mut self, path: PathBuf) {
        if self.seen.insert(path_key(&path)) {
            self.paths.push(path);
        }
    }

    fn into_vec(self) -> Vec<PathBuf> {
        self.paths
    }
}

impl Extend<PathBuf> for UniquePaths {
    fn extend<T: IntoIterator<Item = PathBuf>>(&mut self, paths: T) {
        for path in paths {
            self.push(path);
        }
    }
}

// ── npm global prefix discovery ─────────────────────────────────────────────

/// npm's global bin dir from a `npm config get prefix` value: the prefix
/// itself on Windows, `<prefix>/bin` on Unix.
fn resolve_npm_global_bin_dir_from_prefix(prefix: &str) -> Option<PathBuf> {
    let trimmed = prefix.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("undefined")
        || trimmed.eq_ignore_ascii_case("null")
    {
        return None;
    }
    let prefix_path = PathBuf::from(trimmed);

    #[cfg(windows)]
    {
        Some(prefix_path)
    }
    #[cfg(not(windows))]
    {
        let normalized = if prefix_path.file_name() == Some(std::ffi::OsStr::new("bin")) {
            prefix_path
        } else {
            prefix_path.join("bin")
        };
        Some(normalized)
    }
}

fn reap_npm_probe(child: &mut tokio::process::Child, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => return false,
        }
    }
}

fn find_npm(seed_paths: &[PathBuf]) -> Option<PathBuf> {
    let joined_paths = std::env::join_paths(seed_paths.iter()).ok()?;
    let cwd = std::env::current_dir().ok()?;
    let npm_bin = which::which_in("npm", Some(&joined_paths), &cwd)
        .ok()
        .or_else(|| which::which("npm").ok())?;
    Some(strip_verbatim(upgrade_executable_variant(npm_bin)))
}

fn discover_npm_global_bin_dir(seed_paths: &[PathBuf]) -> Option<PathBuf> {
    npm_global_bin_dir_of(&find_npm(seed_paths)?, seed_paths)
}

/// Ask one npm for its global bin dir.
fn npm_global_bin_dir_of(npm_bin: &Path, seed_paths: &[PathBuf]) -> Option<PathBuf> {
    let joined_paths = std::env::join_paths(seed_paths.iter()).ok()?;
    let mut command = command_for_binary(&npm_bin.to_string_lossy());
    command.env("PATH", &joined_paths);
    command.args(["config", "get", "prefix"]);
    command.stdin(std::process::Stdio::null());
    command.stderr(std::process::Stdio::null());
    command.kill_on_drop(true);
    #[cfg(unix)]
    crate::engine::detach_from_terminal(&mut command);
    #[cfg(windows)]
    super::hide_console(&mut command);

    let output_path =
        std::env::temp_dir().join(format!("ccgui-npm-{}.stdout", uuid::Uuid::new_v4()));
    let mut output_file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&output_path)
        .ok()?;
    let result = (|| {
        use std::io::{Read, Seek, SeekFrom};

        command.stdout(output_file.try_clone().ok()?);
        let deadline = Instant::now() + NPM_PROBE_TIMEOUT;
        let mut child = {
            let runtime = tauri::async_runtime::handle();
            let _entered = runtime.inner().enter();
            command.spawn().ok()?
        };
        let pid = child.id()?;
        #[cfg(windows)]
        let tree_guard = super::job::assign_kill_on_close(&child);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None)
                    if Instant::now() < deadline
                        && output_file
                            .metadata()
                            .map(|metadata| metadata.len() <= NPM_PREFIX_MAX_BYTES)
                            .unwrap_or(false) =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => break None,
            }
        };
        #[cfg(unix)]
        super::kill_process_group(pid);
        #[cfg(windows)]
        {
            if status.is_none() && tree_guard.is_none() {
                super::kill_process_group(pid);
            }
            drop(tree_guard);
        }
        if status.is_none() {
            let _ = child.start_kill();
            if !reap_npm_probe(&mut child, NPM_REAP_TIMEOUT) {
                eprintln!("[engine] npm probe reap deadline exceeded; cleanup is incomplete");
            }
            return None;
        }
        if !status?.success() {
            return None;
        }
        output_file.seek(SeekFrom::Start(0)).ok()?;
        let mut stdout = Vec::new();
        (&mut output_file)
            .take(NPM_PREFIX_MAX_BYTES + 1)
            .read_to_end(&mut stdout)
            .ok()?;
        if stdout.len() as u64 > NPM_PREFIX_MAX_BYTES {
            return None;
        }
        resolve_npm_global_bin_dir_from_prefix(&String::from_utf8_lossy(&stdout))
    })();
    drop(command);
    drop(output_file);
    if let Err(error) = std::fs::remove_file(output_path) {
        eprintln!("[engine] npm probe output cleanup failed: {error}");
    }
    result
}

// ── extra search paths ──────────────────────────────────────────────────────

#[cfg(any(windows, test))]
fn append_windows_profile_paths(paths: &mut Vec<PathBuf>, user_profile: &Path) {
    // Fallback: npm global install path via USERPROFILE.
    paths.push(user_profile.join("AppData\\Roaming\\npm"));
    paths.push(user_profile.join(".local\\bin"));
    paths.push(user_profile.join(".codex-cli\\bin"));
    paths.push(user_profile.join(".local\\share\\mise\\shims"));
    // Hermes ships dsh as a Node-global bin, same layout as ~/.hermes/node/bin.
    paths.push(user_profile.join(".hermes\\node"));
    paths.push(user_profile.join(".hermes\\node\\bin"));
    paths.push(user_profile.join(".omp\\bin"));
    paths.push(user_profile.join(".cargo\\bin"));
    paths.push(user_profile.join(".bun\\bin"));
    // Legacy codemoss builds bundled the Claude Agent SDK under the app
    // home; users whose only claude is that copy have nothing on PATH.
    // Scan for the arch-specific package dir instead of hardcoding x64.
    let codemoss_sdk_root =
        user_profile.join(".codemoss\\dependencies\\claude-sdk\\node_modules\\@anthropic-ai");
    if let Ok(entries) = std::fs::read_dir(&codemoss_sdk_root) {
        for entry in entries.flatten() {
            let candidate = entry.path();
            if candidate.is_dir()
                && entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("claude-agent-sdk-win32-")
            {
                paths.push(candidate);
            }
        }
    }
    // Scoop shims + the active Node prefix (npm -g often lands here).
    paths.push(user_profile.join("scoop\\shims"));
    paths.push(user_profile.join("scoop\\apps\\nodejs\\current"));
    paths.push(user_profile.join("scoop\\apps\\nodejs-lts\\current"));
    paths.push(user_profile.join("scoop\\persist\\nodejs"));
    paths.push(user_profile.join("scoop\\persist\\nodejs\\bin"));
}

#[cfg(any(windows, test))]
fn append_nvm_windows_paths(paths: &mut Vec<PathBuf>, user_profile: &Path) {
    let nvm_root = user_profile.join("AppData\\Roaming\\nvm");
    if let Ok(entries) = std::fs::read_dir(&nvm_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir()
                && path
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with('v'))
            {
                paths.push(path);
            }
        }
    }
}

#[cfg(any(windows, test))]
fn append_local_program_paths(paths: &mut Vec<PathBuf>, local_app_data: &Path) {
    // Official OMP CLI Windows installer layout: %LOCALAPPDATA%\omp\omp.exe.
    paths.push(local_app_data.join("omp"));
    // Hermes prefixes also live under %LOCALAPPDATA% (per-shell layout);
    // dsh ships as a Node-global bin there.
    paths.push(local_app_data.join("hermes\\node"));
    paths.push(local_app_data.join("hermes\\node\\bin"));
    paths.push(local_app_data.join("Volta\\bin"));
    paths.push(local_app_data.join("pnpm"));
    paths.push(local_app_data.join("mise\\shims"));
    // User-scoped Node.js installs (common when not installed to Program Files).
    let programs_root = local_app_data.join("Programs");
    // Keep the stable installer path even if Programs is created during
    // this cache interval. The actual file is checked at resolution time.
    paths.push(programs_root.join("OpenAI").join("Codex").join("bin"));
    if programs_root.is_dir() {
        paths.push(programs_root.join("nodejs"));
        if let Ok(entries) = std::fs::read_dir(&programs_root) {
            for entry in entries.flatten() {
                let candidate = entry.path();
                if !candidate.is_dir() {
                    continue;
                }
                let folder_name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                if folder_name == "nodejs"
                    || folder_name.starts_with("node-v")
                    || folder_name.starts_with("nodejs-v")
                {
                    paths.push(candidate);
                }
            }
        }
    }
}

/// Well-known CLI install locations on Windows. GUI processes frequently hold
/// a stale PATH, so these are checked directly instead of trusting the env.
#[cfg(any(windows, test))]
fn build_windows_extra_search_paths(
    appdata: Option<&Path>,
    user_profile: Option<&Path>,
    local_app_data: Option<&Path>,
    program_files: Option<&Path>,
    program_files_x86: Option<&Path>,
    fnm_dirs: &[PathBuf],
) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = Vec::new();

    if let Some(appdata) = appdata {
        // npm -g default prefix on Windows (%APPDATA%\npm).
        paths.push(appdata.join("npm"));
    }
    if let Some(user_profile) = user_profile {
        append_windows_profile_paths(&mut paths, user_profile);
    }
    paths.extend_from_slice(fnm_dirs);
    if let Some(user_profile) = user_profile {
        append_nvm_windows_paths(&mut paths, user_profile);
    }
    if let Some(local_app_data) = local_app_data {
        append_local_program_paths(&mut paths, local_app_data);
    }
    if let Some(program_files) = program_files {
        paths.push(program_files.join("nodejs"));
    }
    if let Some(program_files_x86) = program_files_x86 {
        paths.push(program_files_x86.join("nodejs"));
    }

    paths
}

/// Well-known CLI install locations on Unix. `adopt_login_shell_path` already
/// imports the login shell's PATH; these are the static fallbacks for
/// detection paths that run before/independent of it.
#[cfg(not(windows))]
fn build_unix_extra_search_paths() -> Vec<PathBuf> {
    let mut paths = vec![
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/usr/bin"),
        PathBuf::from("/bin"),
    ];
    if let Some(home) = dirs::home_dir() {
        paths.push(home.join(".local/bin"));
        paths.push(home.join(".codex-cli/bin"));
        paths.push(home.join(".local/share/mise/shims"));
        paths.push(home.join(".cargo/bin"));
        paths.push(home.join(".bun/bin"));
        paths.push(home.join(".volta/bin"));
        paths.push(home.join(".omp/bin"));
        // nvm: globally installed CLIs land in the active version's bin.
        let nvm_root = home.join(".nvm/versions/node");
        if let Ok(entries) = std::fs::read_dir(nvm_root) {
            for entry in entries.flatten() {
                let bin_path = entry.path().join("bin");
                if bin_path.is_dir() {
                    paths.push(bin_path);
                }
            }
        }
    }
    paths
}

/// Expand `%VAR%` references from the process environment (registry PATH
/// values are REG_EXPAND_SZ and winreg returns them raw). Unknown vars stay
/// literal so a partially resolvable value still yields usable entries.
#[cfg(any(windows, test))]
fn expand_windows_env_vars(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) if end > 0 => {
                let name = &after[..end];
                match std::env::var(name) {
                    Ok(resolved) => out.push_str(&resolved),
                    Err(_) => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = &after[end + 1..];
            }
            _ => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Split a registry PATH value into individual dirs (empty segments out).
#[cfg(any(windows, test))]
fn parse_registry_path_value(value: &str) -> Vec<PathBuf> {
    expand_windows_env_vars(value)
        .split(';')
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .map(PathBuf::from)
        .collect()
}

/// Live PATH from the registry: `HKCU\Environment` (User) and the system
/// Environment key (Machine). A GUI process inherits the PATH snapshot of
/// its launcher, which predates any CLI installed while the app is running;
/// the registry always holds what a freshly opened terminal would see.
#[cfg(windows)]
fn registry_environment_paths() -> Vec<PathBuf> {
    // Tests that launch a fake CLI must not reach the real one installed here.
    #[cfg(test)]
    if std::env::var_os("CCGUI_TEST_NO_REGISTRY_PATH").is_some() {
        return Vec::new();
    }
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    use winreg::RegKey;

    let mut paths = UniquePaths::default();
    for (root, subkey) in [
        (HKEY_CURRENT_USER, "Environment"),
        (
            HKEY_LOCAL_MACHINE,
            r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
        ),
    ] {
        if let Ok(key) = RegKey::predef(root).open_subkey(subkey) {
            if let Ok(value) = key.get_value::<String, _>("Path") {
                paths.extend(parse_registry_path_value(&value));
            }
        }
    }
    paths.into_vec()
}

#[cfg(any(windows, test))]
fn absolute_dir(value: Option<std::ffi::OsString>) -> Option<PathBuf> {
    value.map(PathBuf::from).filter(|path| path.is_absolute())
}

/// Node installs managed by fnm. Its root is `FNM_DIR` or `%APPDATA%\fnm`;
/// the other two are locations older versions used.
///
/// A relative value would resolve against whatever dir the app runs in, which
/// can be an untrusted workspace, so only absolute ones count.
#[cfg(windows)]
fn fnm_installation_dirs() -> Vec<PathBuf> {
    let dir = |key: &str| absolute_dir(std::env::var_os(key));
    let roots: Vec<PathBuf> = [
        dir("FNM_DIR"),
        dir("APPDATA").map(|dir| dir.join("fnm")),
        dir("LOCALAPPDATA").map(|dir| dir.join("fnm")),
        dir("USERPROFILE").map(|dir| dir.join(".fnm")),
    ]
    .into_iter()
    .flatten()
    .collect();
    fnm::installation_dirs(dir("FNM_MULTISHELL_PATH").as_deref(), &roots)
}

fn get_extra_search_paths() -> Vec<PathBuf> {
    let mut paths = UniquePaths::default();

    #[cfg(windows)]
    {
        let appdata = std::env::var("APPDATA").ok();
        let user_profile = std::env::var("USERPROFILE").ok();
        let local_app_data = std::env::var("LOCALAPPDATA").ok();
        let program_files = std::env::var("ProgramFiles").ok();
        let program_files_x86 = std::env::var("ProgramFiles(x86)").ok();
        paths.extend(build_windows_extra_search_paths(
            appdata.as_deref().map(Path::new),
            user_profile.as_deref().map(Path::new),
            local_app_data.as_deref().map(Path::new),
            program_files.as_deref().map(Path::new),
            program_files_x86.as_deref().map(Path::new),
            &fnm_installation_dirs(),
        ));
        // Live User/Machine PATH: it reflects installs made while the
        // app was running, which the inherited process PATH snapshot misses.
        paths.extend(registry_environment_paths());
    }
    #[cfg(not(windows))]
    {
        paths.extend(build_unix_extra_search_paths());
    }

    if let Ok(codex_home) = std::env::var("CODEX_HOME") {
        if !codex_home.trim().is_empty() {
            paths.push(PathBuf::from(codex_home.trim()).join("bin"));
        }
    }

    for prefix_key in ["NPM_CONFIG_PREFIX", "npm_config_prefix"] {
        if let Some(env_prefix) = std::env::var_os(prefix_key)
            .and_then(|value| value.into_string().ok())
            .and_then(|value| resolve_npm_global_bin_dir_from_prefix(&value))
        {
            paths.push(env_prefix);
        }
    }

    let seed_paths = build_seed_search_paths(None, &paths.paths);
    if let Some(npm_global_bin) = discover_npm_global_bin_dir(&seed_paths) {
        paths.push(npm_global_bin);
    }

    paths.into_vec()
}

pub fn clear_search_paths_cache() {
    *EXTRA_SEARCH_PATHS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
    #[cfg(windows)]
    {
        *MULTISHELL_SCANNER.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// The cached paths, or the result of `compute`. The lock is held meanwhile so
/// concurrent callers wait for one computation instead of repeating it.
fn cached_or_compute(
    cache: &SearchPathsCache,
    compute: impl FnOnce() -> Vec<PathBuf>,
) -> Vec<PathBuf> {
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((paths, cached_at)) = guard.as_ref() {
        if cached_at.elapsed() <= RESOLUTION_CACHE_TTL {
            return paths.clone();
        }
    }
    let paths = compute();
    *guard = Some((paths.clone(), Instant::now()));
    paths
}

fn cached_extra_search_paths() -> Vec<PathBuf> {
    cached_or_compute(&EXTRA_SEARCH_PATHS_CACHE, get_extra_search_paths)
}

// ── fnm multishell links ────────────────────────────────────────────────────

/// How long a finished multishell scan serves callers that already found what
/// they need. A failed lookup asks for a scan within [`RESOLUTION_CACHE_TTL`].
#[cfg(any(windows, test))]
const MULTISHELL_RESCAN_INTERVAL: Duration = Duration::from_secs(10 * 60);
/// A link dir of ordinary size is scanned well within this, so listing CLIs
/// waits that long before it reports "still searching".
#[cfg(any(windows, test))]
const MULTISHELL_SETTLE: Duration = Duration::from_millis(300);

#[cfg(windows)]
static MULTISHELL_SCANNER: StdMutex<Option<std::sync::Arc<fnm::MultishellScanner>>> =
    StdMutex::new(None);

static ON_SEARCH_PATHS_CHANGED: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// Register the callback for "a background scan changed what lookups find":
/// dirs appeared or disappeared, or a CLI reported as still being searched for
/// can now be answered. Views that listed CLIs should list them again.
pub(crate) fn on_search_paths_changed(callback: impl Fn() + Send + Sync + 'static) {
    let _ = ON_SEARCH_PATHS_CHANGED.set(Box::new(callback));
}

#[cfg(windows)]
fn announce_scan_change(change: &fnm::ScanChange) {
    let Some(callback) = ON_SEARCH_PATHS_CHANGED.get() else {
        return;
    };
    let relevant = change.conclusion || {
        // Most links lead to installs that lookups search anyway.
        let mut searched = UniquePaths::default();
        searched.extend(cached_extra_search_paths());
        let before = searched.paths.len();
        searched.extend(change.dirs.iter().cloned());
        searched.paths.len() > before
    };
    if relevant {
        callback();
    }
}

/// When no known dir has npm, ask one that a link leads to for its global dir:
/// a custom npm prefix is recorded nowhere else. The npm must sit next to the
/// Node it runs on, as in every Node install.
#[cfg(any(windows, test))]
fn npm_from_links(seed_paths: &[PathBuf], link_dirs: &[PathBuf]) -> Option<fnm::LinkedNpm> {
    if find_npm(seed_paths).is_some() {
        return None;
    }
    let (install, npm_bin) = link_dirs.iter().find_map(|dir| {
        let npm_bin = dir.join("npm.cmd");
        (dir.is_absolute() && dir.join("node.exe").is_file() && npm_bin.is_file())
            .then(|| (dir.clone(), npm_bin))
    })?;
    let mut paths = vec![install.clone()];
    paths.extend_from_slice(seed_paths);
    let global_dir =
        npm_global_bin_dir_of(&npm_bin, &paths).filter(|global_dir| global_dir.is_absolute())?;
    Some(fnm::LinkedNpm {
        install,
        global_dir,
    })
}

#[cfg(windows)]
fn multishell_scanner() -> Option<std::sync::Arc<fnm::MultishellScanner>> {
    let root = absolute_dir(std::env::var_os("LOCALAPPDATA"))?.join("fnm_multishells");
    let mut slot = MULTISHELL_SCANNER.lock().unwrap_or_else(|e| e.into_inner());
    if slot.as_ref().is_none_or(|scanner| scanner.root() != root) {
        *slot = Some(fnm::MultishellScanner::new(
            root,
            |dirs| {
                let seeds = build_seed_search_paths(None, &cached_extra_search_paths());
                npm_from_links(&seeds, dirs)
            },
            announce_scan_change,
        ));
    }
    slot.clone()
}

/// Run a long wait without taking an async worker away from other sessions:
/// several async commands resolve binaries inline.
#[cfg(any(windows, test))]
fn run_blocking<T>(wait: impl FnOnce() -> T) -> T {
    use tokio::runtime::{Handle, RuntimeFlavor};
    match Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(wait)
        }
        _ => wait(),
    }
}

// ── search path assembly ────────────────────────────────────────────────────

fn build_seed_search_paths(custom_bin: Option<&str>, extra_paths: &[PathBuf]) -> Vec<PathBuf> {
    seed_search_paths(custom_bin, std::env::var_os("PATH").as_deref(), extra_paths)
}

fn seed_search_paths(
    custom_bin: Option<&str>,
    system_path: Option<&std::ffi::OsStr>,
    extra_paths: &[PathBuf],
) -> Vec<PathBuf> {
    let mut all_paths = UniquePaths::default();

    if let Some(bin_path) = custom_bin.filter(|v| !v.trim().is_empty()) {
        if let Some(parent) = Path::new(bin_path)
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            all_paths.push(parent.to_path_buf());
        }
    }
    if let Some(system_path) = system_path {
        all_paths.extend(std::env::split_paths(system_path));
    }
    all_paths.extend(extra_paths.iter().filter(|extra| extra.is_dir()).cloned());
    all_paths.into_vec()
}

/// PATH for a child process that runs `bin`. Same dirs [`find_cli_binary`]
/// searches: process PATH + well-known install locations. Plugin exec must set
/// this on the child — resolving an absolute shim path is not enough for
/// `/usr/bin/env` (or an npm `.cmd`) to find the interpreter.
pub(crate) fn cli_search_path(bin: &str) -> std::ffi::OsString {
    let paths = Lookup::system().child_paths(bin, None).unwrap_or_default();
    std::env::join_paths(paths).unwrap_or_default()
}

/// [`cli_search_path`] for a send: `cancel` ends a wait for the interpreter.
pub(crate) fn cli_search_path_or_cancel(
    bin: &str,
    cancel: Option<&AtomicBool>,
) -> Result<std::ffi::OsString, Cancelled> {
    let paths = Lookup::system().child_paths(bin, cancel)?;
    Ok(std::env::join_paths(paths).unwrap_or_default())
}

/// [`cli_search_path`] merged after a caller-supplied PATH: caller entries
/// keep priority (its intent wins on conflicts), the CLI search dirs are
/// appended so shebang shims still find their interpreter. Order-preserving,
/// deduped.
pub(crate) fn merge_cli_search_path(
    base: Option<&std::ffi::OsStr>,
    bin: &str,
) -> std::ffi::OsString {
    let mut all_paths = UniquePaths::default();
    if let Some(base) = base {
        all_paths.extend(std::env::split_paths(base));
    }
    all_paths.extend(std::env::split_paths(&cli_search_path(bin)));
    std::env::join_paths(all_paths.into_vec()).unwrap_or_default()
}

/// Whether `bin` is a script that looks for Node on the PATH. npm writes such
/// wrappers for JavaScript CLIs; a wrapper around a native program, and any
/// `.exe`, starts without Node.
#[cfg(any(windows, test))]
fn script_needs_node_on_path(bin: &Path) -> bool {
    let is_script = bin
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ["cmd", "bat", "ps1"]
                .iter()
                .any(|s| ext.eq_ignore_ascii_case(s))
        });
    if !is_script
        || bin
            .parent()
            .is_some_and(|dir| dir.join("node.exe").is_file())
    {
        return false;
    }
    use std::io::Read;
    let mut text = Vec::new();
    let read =
        std::fs::File::open(bin).and_then(|file| file.take(64 * 1024).read_to_end(&mut text));
    // Waiting for Node is the safe answer for a script that cannot be read.
    read.is_err()
        || String::from_utf8_lossy(&text)
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
            .any(|word| {
                ["node", "npm", "npx"]
                    .iter()
                    .any(|s| word.eq_ignore_ascii_case(s))
            })
}

// ── shim upgrade + batch wrapper ────────────────────────────────────────────

/// Prefer an executable variant (`.cmd`/`.exe`/…) over a same-named
/// extensionless POSIX shim in the same directory.
#[cfg(any(windows, test))]
fn prefer_windows_executable_variant(path: PathBuf) -> PathBuf {
    let ext = path
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| value.to_ascii_lowercase());
    if matches!(
        ext.as_deref(),
        Some("cmd") | Some("exe") | Some("bat") | Some("com") | Some("ps1")
    ) {
        return path;
    }
    let Some(file_name) = path.file_name().and_then(|value| value.to_str()) else {
        return path;
    };
    let Some(parent) = path.parent() else {
        return path;
    };
    for preferred_ext in ["cmd", "exe", "bat", "com", "ps1"] {
        let candidate = parent.join(format!("{file_name}.{preferred_ext}"));
        if candidate.is_file() {
            return candidate;
        }
    }
    path
}

pub(super) fn upgrade_executable_variant(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        prefer_windows_executable_variant(path)
    }
    #[cfg(not(windows))]
    {
        path
    }
}

/// The (program, leading args) a batch wrapper needs, or None for binaries
/// CreateProcess can launch directly. Test-gated so the mapping is exercised
/// on every platform.
#[cfg(any(windows, test))]
fn windows_wrapper(bin: &str) -> Option<(&'static str, Vec<String>)> {
    let trimmed = bin.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with(".cmd") || lower.ends_with(".bat") {
        Some(("cmd", vec!["/c".to_string(), trimmed.to_string()]))
    } else if lower.ends_with(".ps1") {
        Some((
            "powershell",
            vec![
                "-NoProfile".to_string(),
                "-ExecutionPolicy".to_string(),
                "Bypass".to_string(),
                "-File".to_string(),
                trimmed.to_string(),
            ],
        ))
    } else {
        None
    }
}

/// A spawnable command for `bin`. On Windows, `.cmd`/`.bat` wrappers run via
/// `cmd /c` and `.ps1` via `powershell -File`; everything else (and all of
/// Unix) spawns directly. Args are appended by the caller afterwards.
pub(crate) fn command_for_binary(bin: &str) -> Command {
    #[cfg(windows)]
    if let Some((program, leading)) = windows_wrapper(bin) {
        let mut cmd = Command::new(program);
        cmd.args(leading);
        return cmd;
    }
    Command::new(bin)
}

// ── public resolution entry points ──────────────────────────────────────────

/// Strip the `\\?\` verbatim prefix Windows `canonicalize` produces (the
/// settings validator canonicalizes bin overrides) — cmd.exe cannot parse
/// verbatim paths, so a wrapped spawn would fail on them. UNC shares keep
/// their prefix (stripping would change the path's meaning).
fn strip_verbatim(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(stripped) = s.strip_prefix(r"\\?\") {
        if !stripped.starts_with(r"UNC\") {
            return PathBuf::from(stripped);
        }
    }
    path
}

#[cfg(windows)]
pub(crate) fn is_desktop_codex(bin: &str) -> bool {
    windows_codex::is_bundled(Path::new(bin))
}

#[cfg(not(windows))]
pub(crate) fn is_desktop_codex(_bin: &str) -> bool {
    false
}

/// Whether a CLI is installed, as far as can be told right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CliDetection {
    Found,
    /// Not found yet; [`on_search_paths_changed`] reports the outcome.
    Searching,
    Missing,
    /// Not found, but some locations could not be read.
    Failed,
}

/// One lookup's inputs. The order is fixed, so a scan that ends in between
/// never changes which of two same-named programs is picked:
///
/// 1. the path the user configured,
/// 2. the well-known install dirs (Windows only: they are more current than
///    the PATH a GUI process inherited),
/// 3. the process PATH, then the well-known dirs,
/// 4. for Codex, the copy inside its Windows desktop app,
/// 5. dirs that only an fnm link leads to, then the global dir of an npm found
///    there.
struct Lookup {
    known: Vec<PathBuf>,
    path: Option<std::ffi::OsString>,
    /// Look for `<name>.<ext>` in dirs directly, the way Windows installs CLIs.
    #[cfg(any(windows, test))]
    windows: bool,
    /// `%LOCALAPPDATA%`, where the Codex desktop app keeps its copy.
    #[cfg(any(windows, test))]
    local_app_data: Option<PathBuf>,
    #[cfg(any(windows, test))]
    links: Option<std::sync::Arc<fnm::MultishellScanner>>,
}

/// `<dir>/<name>.<ext>` for the first dir that has one.
#[cfg(any(windows, test))]
fn find_windows_program(name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter().find_map(|dir| {
        ["cmd", "exe", "bat", "com", "ps1"]
            .iter()
            .map(|ext| dir.join(format!("{name}.{ext}")))
            .find(|candidate| candidate.exists())
    })
}

impl Lookup {
    fn system() -> Self {
        Self {
            known: cached_extra_search_paths(),
            path: std::env::var_os("PATH"),
            #[cfg(any(windows, test))]
            windows: cfg!(windows),
            #[cfg(any(windows, test))]
            local_app_data: std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
            #[cfg(windows)]
            links: multishell_scanner(),
            #[cfg(all(test, not(windows)))]
            links: None,
        }
    }

    /// Steps 1–4: everything that does not depend on the link scan.
    fn find_known(&self, name: &str, custom_bin: Option<&str>) -> Option<PathBuf> {
        if let Some(bin) = custom_bin.filter(|v| !v.trim().is_empty()) {
            let bin_path = Path::new(bin.trim());
            if bin_path.exists() {
                return Some(strip_verbatim(upgrade_executable_variant(
                    bin_path.to_path_buf(),
                )));
            }
        }
        #[cfg(any(windows, test))]
        if self.windows {
            if name.eq_ignore_ascii_case("codex") {
                let custom_parent = custom_bin
                    .and_then(|bin| Path::new(bin).parent())
                    .map(Path::to_owned);
                let path = self.path.clone().unwrap_or_default();
                let dirs = self
                    .known
                    .iter()
                    .cloned()
                    .chain(custom_parent)
                    .chain(std::env::split_paths(&path));
                return windows_codex::find(self.local_app_data.as_deref(), dirs);
            }
            if let Some(found) = find_windows_program(name, &self.known) {
                return Some(found);
            }
        }
        let paths = seed_search_paths(custom_bin, self.path.as_deref(), &self.known);
        #[cfg(all(test, not(windows)))]
        if self.windows {
            return find_windows_program(name, &paths);
        }
        match (std::env::join_paths(paths), std::env::current_dir()) {
            // These paths start with the process PATH, so a miss is final.
            (Ok(paths), Ok(cwd)) => which::which_in(name, Some(&paths), &cwd),
            _ => which::which(name),
        }
        .ok()
        .map(upgrade_executable_variant)
    }

    /// Dirs behind fnm's links that are known right now. Never waits.
    #[cfg(any(windows, test))]
    fn known_links(&self) -> fnm::LinkDirs {
        self.links.as_ref().map_or(fnm::LinkDirs::NONE, |links| {
            links.known_dirs(MULTISHELL_RESCAN_INTERVAL)
        })
    }

    /// Dirs behind *all* of fnm's links. With a very large link dir the first
    /// call can take minutes, so ask only after a lookup came up empty.
    #[cfg(any(windows, test))]
    fn all_links(&self, cancel: Option<&AtomicBool>) -> Result<fnm::LinkDirs, Cancelled> {
        self.links
            .as_ref()
            .map_or(Ok(fnm::LinkDirs::NONE), |links| {
                run_blocking(|| links.complete_dirs(RESOLUTION_CACHE_TTL, cancel))
            })
    }

    fn find_without_waiting(&self, name: &str, custom_bin: Option<&str>) -> Option<PathBuf> {
        let found = self.find_known(name, custom_bin);
        #[cfg(any(windows, test))]
        let found = found.or_else(|| find_windows_program(name, &self.known_links().dirs));
        found
    }

    /// `None` is only returned once the links were scanned completely, or
    /// could not be.
    fn find(
        &self,
        name: &str,
        custom_bin: Option<&str>,
        #[cfg_attr(not(any(windows, test)), allow(unused))] cancel: Option<&AtomicBool>,
    ) -> Result<Option<PathBuf>, Cancelled> {
        let found = self.find_without_waiting(name, custom_bin);
        #[cfg(any(windows, test))]
        if found.is_none() && self.links.is_some() {
            let links = self.all_links(cancel)?;
            // The CLI may have been installed into any dir during the wait.
            return Ok(self
                .find_known(name, custom_bin)
                .or_else(|| find_windows_program(name, &links.dirs)));
        }
        Ok(found)
    }

    fn detect(&self, name: &str) -> CliDetection {
        #[cfg(any(windows, test))]
        if let Some(scanner) = &self.links {
            if self.find_known(name, None).is_some() {
                return CliDetection::Found;
            }
            loop {
                let links = scanner.known_dirs(MULTISHELL_RESCAN_INTERVAL);
                if find_windows_program(name, &links.dirs).is_some() {
                    return CliDetection::Found;
                }
                match links.scan {
                    fnm::LinkScan::Complete => return CliDetection::Missing,
                    fnm::LinkScan::Failed => return CliDetection::Failed,
                    // False: it ended just now, so ask again.
                    fnm::LinkScan::Running if scanner.report_running() => {
                        return CliDetection::Searching;
                    }
                    fnm::LinkScan::Running => {}
                }
            }
        }
        match self.find_without_waiting(name, None) {
            Some(_) => CliDetection::Found,
            None => CliDetection::Missing,
        }
    }

    /// PATH dirs for a child running `bin`. Link dirs are added only when no
    /// other dir has Node: they are of no use otherwise, and a PATH that
    /// changes when the scan ends would restart long-lived CLI processes.
    fn child_paths(
        &self,
        #[cfg_attr(not(any(windows, test)), allow(unused))] bin: &str,
        #[cfg_attr(not(any(windows, test)), allow(unused))] cancel: Option<&AtomicBool>,
    ) -> Result<Vec<PathBuf>, Cancelled> {
        let paths = seed_search_paths(None, self.path.as_deref(), &self.known);
        #[cfg(any(windows, test))]
        {
            let has_node = |dirs: &[PathBuf]| dirs.iter().any(|dir| dir.join("node.exe").is_file());
            if self.links.is_some() && !has_node(&paths) {
                let mut links = self.known_links().dirs;
                if !has_node(&links) && script_needs_node_on_path(Path::new(bin)) {
                    links = self.all_links(cancel)?.dirs;
                }
                let mut all = UniquePaths::default();
                all.extend(paths);
                all.extend(links);
                return Ok(all.into_vec());
            }
        }
        Ok(paths)
    }
}

/// Find a CLI binary: see [`Lookup`] for where and in which order. On Windows
/// any extensionless shim result is upgraded to its executable variant.
///
/// `None` is only returned after fnm's per-shell links were scanned
/// completely; use [`find_known_cli_binary`] where waiting is not acceptable.
pub(crate) fn find_cli_binary(name: &str, custom_bin: Option<&str>) -> Option<PathBuf> {
    Lookup::system().find(name, custom_bin, None).ok().flatten()
}

/// [`find_cli_binary`] for a send: `cancel` ends a wait for the link scan
/// without stopping the scan for others.
pub(crate) fn find_cli_binary_or_cancel(
    name: &str,
    cancel: Option<&AtomicBool>,
) -> Result<Option<PathBuf>, Cancelled> {
    Lookup::system().find(name, None, cancel)
}

/// [`find_cli_binary`] over the dirs known right now.
pub(crate) fn find_known_cli_binary(name: &str, custom_bin: Option<&str>) -> Option<PathBuf> {
    Lookup::system().find_without_waiting(name, custom_bin)
}

/// Answer "is it installed" for several CLIs without waiting for a long scan.
pub(crate) fn cli_detector() -> impl Fn(&str) -> CliDetection {
    let lookup = Lookup::system();
    #[cfg(any(windows, test))]
    if let Some(links) = &lookup.links {
        links.settle(MULTISHELL_RESCAN_INTERVAL, MULTISHELL_SETTLE);
    }
    move |name| lookup.detect(name)
}

/// Resolve a CLI name or path to something CreateProcess can actually launch:
/// existing paths get the shim upgrade, bare names go through
/// [`find_cli_binary`], and missing path-like inputs pass through untouched
/// (the spawn error names the path the user configured).
pub(crate) fn resolve_launchable_cli_binary(name_or_path: &str) -> String {
    let trimmed = name_or_path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let path = Path::new(trimmed);
    // A same-named directory in the launcher's cwd is not a CLI override.
    if path.is_absolute() || trimmed.contains('/') || trimmed.contains('\\') {
        if path.is_file() {
            return strip_verbatim(upgrade_executable_variant(path.to_path_buf()))
                .to_string_lossy()
                .into_owned();
        }
        return trimmed.to_string();
    }
    find_cli_binary(trimmed, None)
        .map(|found| found.to_string_lossy().into_owned())
        .unwrap_or_else(|| trimmed.to_string())
}

/// Keep scans of `links` from finishing until the value is dropped.
#[cfg(all(test, windows))]
pub(super) fn hold_link_scan(links: &Path) -> fnm::testing::PausedScan {
    fnm::testing::PausedScan::new(links)
}

#[cfg(test)]
mod tests;
