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

use std::path::{Path, PathBuf};
use std::sync::Mutex as StdMutex;
use std::time::{Duration, Instant};

use tokio::process::Command;

#[cfg(any(windows, test))]
mod windows_codex;

/// `npm config get prefix` probing is a blocking spawn; a process-level cache
/// (30s TTL) keeps repeated detection rounds from re-probing. Worst-case
/// staleness after a fresh CLI install is one TTL.
const RESOLUTION_CACHE_TTL: Duration = Duration::from_secs(30);
const NPM_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const NPM_REAP_TIMEOUT: Duration = Duration::from_millis(250);
const NPM_PREFIX_MAX_BYTES: u64 = 16 * 1024;

static EXTRA_SEARCH_PATHS_CACHE: StdMutex<Option<(Vec<PathBuf>, Instant)>> = StdMutex::new(None);

fn push_unique_path(paths: &mut Vec<PathBuf>, path: PathBuf) {
    if !paths.iter().any(|existing| paths_equal(existing, &path)) {
        paths.push(path);
    }
}

/// Compare paths (case-insensitive on Windows).
fn paths_equal(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        a.to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        a == b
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

fn discover_npm_global_bin_dir(seed_paths: &[PathBuf]) -> Option<PathBuf> {
    let joined_paths = std::env::join_paths(seed_paths.iter()).ok()?;
    let cwd = std::env::current_dir().ok()?;
    let npm_bin = which::which_in("npm", Some(&joined_paths), &cwd)
        .ok()
        .or_else(|| which::which("npm").ok())?;
    let npm_bin = strip_verbatim(upgrade_executable_variant(npm_bin));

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
    // fnm (Fast Node Manager).
    let fnm_root = user_profile.join("AppData\\Local\\fnm\\node-versions");
    if let Ok(entries) = std::fs::read_dir(&fnm_root) {
        for entry in entries.flatten() {
            let bin_path = entry.path().join("installation");
            if bin_path.is_dir() {
                paths.push(bin_path);
            }
        }
    }
    // nvm-windows.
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
    let fnm_multishells = local_app_data.join("fnm_multishells");
    if let Ok(entries) = std::fs::read_dir(&fnm_multishells) {
        for entry in entries.flatten() {
            let candidate = entry.path();
            if candidate.is_dir() {
                paths.push(candidate);
            }
        }
    }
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
) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = Vec::new();

    if let Some(appdata) = appdata {
        // npm -g default prefix on Windows (%APPDATA%\npm).
        paths.push(appdata.join("npm"));
    }
    if let Some(user_profile) = user_profile {
        append_windows_profile_paths(&mut paths, user_profile);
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
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    use winreg::RegKey;

    let mut paths: Vec<PathBuf> = Vec::new();
    for (root, subkey) in [
        (HKEY_CURRENT_USER, "Environment"),
        (
            HKEY_LOCAL_MACHINE,
            r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
        ),
    ] {
        if let Ok(key) = RegKey::predef(root).open_subkey(subkey) {
            if let Ok(value) = key.get_value::<String, _>("Path") {
                for path in parse_registry_path_value(&value) {
                    push_unique_path(&mut paths, path);
                }
            }
        }
    }
    paths
}

fn get_extra_search_paths() -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = Vec::new();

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
            push_unique_path(&mut paths, PathBuf::from(codex_home.trim()).join("bin"));
        }
    }

    for prefix_key in ["NPM_CONFIG_PREFIX", "npm_config_prefix"] {
        if let Some(env_prefix) = std::env::var_os(prefix_key)
            .and_then(|value| value.into_string().ok())
            .and_then(|value| resolve_npm_global_bin_dir_from_prefix(&value))
        {
            push_unique_path(&mut paths, env_prefix);
        }
    }

    let seed_paths = build_seed_search_paths(None, &paths);
    if let Some(npm_global_bin) = discover_npm_global_bin_dir(&seed_paths) {
        push_unique_path(&mut paths, npm_global_bin);
    }

    paths
}

pub fn clear_search_paths_cache() {
    if let Ok(mut guard) = EXTRA_SEARCH_PATHS_CACHE.lock() {
        *guard = None;
    }
}

fn cached_extra_search_paths() -> Vec<PathBuf> {
    if let Ok(guard) = EXTRA_SEARCH_PATHS_CACHE.try_lock() {
        if let Some((paths, cached_at)) = guard.as_ref() {
            if cached_at.elapsed() <= RESOLUTION_CACHE_TTL {
                return paths.clone();
            }
        }
    }
    let paths = get_extra_search_paths();
    if let Ok(mut guard) = EXTRA_SEARCH_PATHS_CACHE.lock() {
        *guard = Some((paths.clone(), Instant::now()));
    }
    paths
}

fn build_seed_search_paths(custom_bin: Option<&str>, extra_paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut all_paths: Vec<PathBuf> = Vec::new();

    if let Some(bin_path) = custom_bin.filter(|v| !v.trim().is_empty()) {
        if let Some(parent) = Path::new(bin_path)
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            push_unique_path(&mut all_paths, parent.to_path_buf());
        }
    }
    if let Ok(system_path) = std::env::var("PATH") {
        for p in std::env::split_paths(&system_path) {
            push_unique_path(&mut all_paths, p);
        }
    }
    for extra in extra_paths {
        if extra.is_dir() {
            push_unique_path(&mut all_paths, extra.clone());
        }
    }
    all_paths
}

fn build_search_paths(custom_bin: Option<&str>) -> std::ffi::OsString {
    let all_paths = build_seed_search_paths(custom_bin, &cached_extra_search_paths());
    std::env::join_paths(all_paths).unwrap_or_default()
}

/// PATH for child processes that may run shebang shims (`#!/usr/bin/env …`).
/// Same dirs [`find_cli_binary`] searches: process PATH + well-known install
/// locations. Plugin exec must set this on the child — resolving an absolute
/// shim path is not enough for `/usr/bin/env` to find the interpreter.
pub(crate) fn cli_search_path() -> std::ffi::OsString {
    build_search_paths(None)
}
/// [`cli_search_path`] merged after a caller-supplied PATH: caller entries
/// keep priority (its intent wins on conflicts), the CLI search dirs are
/// appended so shebang shims still find their interpreter. Order-preserving,
/// deduped.
pub(crate) fn merge_cli_search_path(base: Option<&std::ffi::OsStr>) -> std::ffi::OsString {
    let mut all_paths: Vec<PathBuf> = Vec::new();
    if let Some(base) = base {
        for p in std::env::split_paths(base) {
            push_unique_path(&mut all_paths, p);
        }
    }
    for p in std::env::split_paths(&cli_search_path()) {
        push_unique_path(&mut all_paths, p);
    }
    std::env::join_paths(&all_paths).unwrap_or_default()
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

/// Find a CLI binary using the `which` crate over PATH + the well-known
/// install dirs. On Windows the known dirs are checked for `<name>.<ext>`
/// directly first (more reliable than PATH/PATHEXT), and any extensionless
/// shim result is upgraded to its executable variant.
pub(crate) fn find_cli_binary(name: &str, custom_bin: Option<&str>) -> Option<PathBuf> {
    if let Some(bin) = custom_bin.filter(|v| !v.trim().is_empty()) {
        let bin_path = Path::new(bin.trim());
        if bin_path.exists() {
            return Some(strip_verbatim(upgrade_executable_variant(
                bin_path.to_path_buf(),
            )));
        }
    }

    #[cfg(windows)]
    {
        let extra = cached_extra_search_paths();
        if name.eq_ignore_ascii_case("codex") {
            let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
            let path = std::env::var_os("PATH").unwrap_or_default();
            let custom_parent = custom_bin
                .and_then(|bin| Path::new(bin).parent())
                .map(Path::to_owned);
            let dirs = extra
                .into_iter()
                .chain(custom_parent)
                .chain(std::env::split_paths(&path));
            return windows_codex::find(local.as_deref(), dirs);
        }
        for search_path in extra {
            for ext in ["cmd", "exe", "bat", "com", "ps1"] {
                let candidate = search_path.join(format!("{name}.{ext}"));
                if candidate.exists() {
                    return Some(candidate);
                }
            }
        }
    }

    let search_paths = build_search_paths(custom_bin);
    if let Ok(cwd) = std::env::current_dir() {
        if let Ok(found) = which::which_in(name, Some(&search_paths), &cwd) {
            return Some(upgrade_executable_variant(found));
        }
    }

    which::which(name).ok().map(upgrade_executable_variant)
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

#[cfg(test)]
mod tests;
