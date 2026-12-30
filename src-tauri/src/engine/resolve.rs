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

use std::ffi::{OsStr, OsString};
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

struct SearchPathsCache {
    generation: u64,
    entry: Option<(Vec<PathBuf>, Instant)>,
}

impl SearchPathsCache {
    const fn new() -> Self {
        Self {
            generation: 0,
            entry: None,
        }
    }

    fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.entry = None;
    }
}

static EXTRA_SEARCH_PATHS_CACHE: StdMutex<SearchPathsCache> =
    StdMutex::new(SearchPathsCache::new());

fn push_unique_path(paths: &mut Vec<PathBuf>, path: PathBuf) {
    if !paths.iter().any(|existing| paths_equal(existing, &path)) {
        paths.push(path);
    }
}

/// Compare paths (case-insensitive on Windows).
pub(crate) fn paths_equal(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
            || (a.components().count() == b.components().count()
                && a.components()
                    .zip(b.components())
                    .all(|(a, b)| a.as_os_str().eq_ignore_ascii_case(b.as_os_str())))
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

// Shell discovery must never involve PATH, the workspace, or an npm probe.
// Ask Windows for the actual installation roots, even if the launching
// process supplied a different ProgramFiles/SystemRoot/LOCALAPPDATA.
#[cfg(windows)]
fn known_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    // SAFETY: SHGetKnownFolderPath allocates a NUL-terminated string with
    // the COM allocator. Copy before freeing it, including on decode failure.
    unsafe {
        let ptr = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let result = ptr.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(ptr.0.cast()));
        result.filter(|path| path.is_absolute())
    }
}

#[cfg(windows)]
fn is_powershell_alias(path: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
    use windows::Win32::System::IO::DeviceIoControl;
    // Read the alias itself. A normal executable or symlink in this writable
    // directory must never be trusted just because it is named pwsh.exe.
    let Ok(file) = std::fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
    else {
        return false;
    };
    const FSCTL_GET_REPARSE_POINT: u32 = 0x0009_00a8;
    let mut buffer = [0u8; 16 * 1024];
    let mut len = 0;
    // SAFETY: the owned file and writable output buffer outlive this synchronous call.
    let result = unsafe {
        DeviceIoControl(
            HANDLE(file.as_raw_handle()),
            FSCTL_GET_REPARSE_POINT,
            None,
            0,
            Some(buffer.as_mut_ptr().cast()),
            buffer.len() as u32,
            Some(&mut len),
            None,
        )
    };
    result.is_ok()
        && known_folder(&windows::Win32::UI::Shell::FOLDERID_ProgramFiles)
            .is_some_and(|root| powershell_alias_data(&buffer[..len as usize], &root))
}

#[cfg(any(windows, test))]
fn powershell_alias_data(data: &[u8], program_files: &Path) -> bool {
    // IO_REPARSE_TAG_APPEXECLINK, 8-byte header, DWORD version, then
    // NUL-terminated UTF-16 strings beginning with the package family.
    const TAG: u32 = 0x8000_001b;
    if data.len() < 12
        || data[..4] != TAG.to_le_bytes()
        || usize::from(u16::from_le_bytes([data[4], data[5]])) != data.len() - 8
        || data.len() % 2 != 0
        || !data.ends_with(&[0, 0])
    {
        return false;
    }
    let words: Vec<_> = data[12..]
        .chunks_exact(2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .collect();
    let Ok(strings) = String::from_utf16(&words) else {
        return false;
    };
    let mut fields = strings.split('\0');
    const FAMILY: &str = "Microsoft.PowerShell_8wekyb3d8bbwe";
    if fields.next() != Some(FAMILY)
        || !fields
            .next()
            .is_some_and(|id| id.starts_with("Microsoft.PowerShell_8wekyb3d8bbwe!"))
    {
        return false;
    }
    // Check the target too. The alias resides in a user-writable directory.
    let Some(target) = fields.next().map(Path::new) else {
        return false;
    };
    let Some(package) = target.parent() else {
        return false;
    };
    target
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("pwsh.exe"))
        && package
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|n| {
                n.starts_with("Microsoft.PowerShell_") && n.ends_with("__8wekyb3d8bbwe")
            })
        && package
            .parent()
            .is_some_and(|root| paths_equal(root, &program_files.join("WindowsApps")))
}

#[cfg(windows)]
fn installed_shell(path: &Path) -> bool {
    path.is_absolute()
        && path.is_file()
        && path
            .canonicalize()
            .is_ok_and(|resolved| paths_equal(&strip_verbatim(resolved), path))
}

#[cfg(windows)]
pub(crate) fn windows_shell_candidates() -> Vec<PathBuf> {
    use windows::Win32::UI::Shell::{
        FOLDERID_LocalAppData, FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86, FOLDERID_System,
    };
    let mut paths = Vec::new();
    for id in [FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86] {
        if let Some(root) = known_folder(&id) {
            let bin = root.join(r"PowerShell\7\pwsh.exe");
            if installed_shell(&bin) {
                push_unique_path(&mut paths, bin);
            }
        }
    }
    if let Some(local) = known_folder(&FOLDERID_LocalAppData) {
        let alias = local.join(r"Microsoft\WindowsApps\pwsh.exe");
        if is_powershell_alias(&alias) {
            paths.push(alias);
        }
    }
    if let Some(system) = known_folder(&FOLDERID_System) {
        for relative in [r"WindowsPowerShell\v1.0\powershell.exe", "cmd.exe"] {
            let bin = system.join(relative);
            if installed_shell(&bin) {
                paths.push(bin);
            }
        }
    }
    paths
}

#[cfg(windows)]
pub(crate) fn preferred_windows_powershell() -> Result<PathBuf, String> {
    windows_shell_candidates()
        .into_iter()
        .find(|bin| bin.file_name() != Some(OsStr::new("cmd.exe")))
        .ok_or_else(|| "TERMINAL_SPAWN_FAILED".to_owned())
}

// ── npm global prefix discovery ─────────────────────────────────────────────

/// npm's global bin dir from a `npm config get prefix` value: the prefix
/// itself on Windows, `<prefix>/bin` on Unix.
fn resolve_npm_global_bin_dir_from_prefix(prefix: &str) -> Option<PathBuf> {
    let prefix_path = PathBuf::from(prefix.trim());
    if !valid_npm_prefix(&prefix_path) {
        return None;
    }

    #[cfg(windows)]
    {
        Some(prefix_path)
    }
    #[cfg(not(windows))]
    {
        // Even a prefix named "bin" gets its own bin/ subdirectory.
        Some(prefix_path.join("bin"))
    }
}

/// npm may return a directory it has not created yet. It must still be a
/// single absolute filesystem path, safe to put in PATH and pass to npm.
pub(crate) fn valid_npm_prefix(path: &Path) -> bool {
    let Some(text) = path.to_str() else {
        return false;
    };
    if !path.is_absolute()
        || text.chars().any(char::is_control)
        || text.contains(['\u{fffd}', '\u{2028}', '\u{2029}'])
        || std::env::join_paths([path]).is_err()
    {
        return false;
    }
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        for part in path.components() {
            match part {
                Component::Prefix(p) if matches!(p.kind(), Prefix::Disk(_) | Prefix::UNC(..)) => {}
                Component::RootDir => {}
                Component::Normal(name) => {
                    let name = name.to_string_lossy();
                    let stem = name
                        .split('.')
                        .next()
                        .unwrap_or_default()
                        .trim_end()
                        .to_ascii_uppercase();
                    if name.contains([':', ';', '*', '?', '"', '<', '>', '|'])
                        || name.ends_with([' ', '.'])
                        || matches!(stem.as_str(), "CON" | "AUX" | "PRN" | "NUL")
                        || matches!(
                            stem.as_bytes(),
                            [b'C', b'O', b'M', b'1'..=b'9'] | [b'L', b'P', b'T', b'1'..=b'9']
                        )
                    {
                        return false;
                    }
                }
                _ => return false,
            }
        }
    }
    match std::fs::metadata(path) {
        Ok(meta) => meta.is_dir(),
        Err(err) => err.kind() == std::io::ErrorKind::NotFound,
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

#[cfg(all(test, windows))]
thread_local! {
    static NPM_PROBES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn discover_npm_global_bin_dir(seed_paths: &[PathBuf]) -> Option<PathBuf> {
    #[cfg(all(test, windows))]
    NPM_PROBES.with(|count| count.set(count.get() + 1));
    let joined_paths = std::env::join_paths(seed_paths.iter()).ok()?;
    let home = dirs::home_dir()?;
    #[cfg(windows)]
    let npm_bin = seed_paths
        .iter()
        .find_map(|dir| ordinary_candidate(dir, "npm"))?;
    #[cfg(not(windows))]
    let npm_bin = which::which_in("npm", Some(&joined_paths), &home).ok()?;
    let npm_bin = strip_verbatim(upgrade_executable_variant(npm_bin));

    let mut command = command_for_binary(&npm_bin.to_string_lossy());
    // An application launched from a project must not read its local npm config.
    command.current_dir(home);
    command.env("PATH", &joined_paths);
    command.args(["config", "get", "prefix"]);
    command.stdin(std::process::Stdio::null());
    command.stderr(std::process::Stdio::null());
    command.kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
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

        // Observe live writes on Windows using a separate handle. Seeking
        // a clone would change the file position shared with the child.
        #[cfg(windows)]
        let limit_reader = std::fs::File::open(&output_path).ok()?;
        let within_budget = || {
            #[cfg(windows)]
            {
                use std::os::windows::fs::FileExt;
                matches!(
                    limit_reader.seek_read(&mut [0], NPM_PREFIX_MAX_BYTES),
                    Ok(0)
                )
            }
            #[cfg(not(windows))]
            {
                output_file
                    .metadata()
                    .is_ok_and(|m| m.len() <= NPM_PREFIX_MAX_BYTES)
            }
        };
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
                Ok(None) if Instant::now() < deadline && within_budget() => {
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
        resolve_npm_global_bin_dir_from_prefix(std::str::from_utf8(&stdout).ok()?)
    })();
    drop(command);
    drop(output_file);
    if let Err(error) = std::fs::remove_file(output_path) {
        eprintln!("[engine] npm probe output cleanup failed: {error}");
    }
    result
}

// ── extra search paths ──────────────────────────────────────────────────────

/// Well-known CLI install locations on Windows. GUI processes frequently hold
/// a stale PATH, so these are checked directly instead of trusting the env.
#[cfg(any(windows, test))]
fn append_windows_profile_paths(paths: &mut Vec<PathBuf>, user_profile: &Path) {
    // Fallback: npm global install path via USERPROFILE.
    paths.push(user_profile.join("AppData\\Roaming\\npm"));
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

    // Official native installer locations take priority over legacy npm global
    // shims so an outdated npm copy in %APPDATA%\npm cannot shadow a newly
    // installed native binary when neither is in the inherited process PATH.
    if let Some(local_app_data) = local_app_data {
        paths.push(
            local_app_data
                .join("Programs")
                .join("OpenAI")
                .join("Codex")
                .join("bin"),
        );
    }
    if let Some(user_profile) = user_profile {
        paths.push(user_profile.join(".local\\bin"));
    }
    if let Some(local_app_data) = local_app_data {
        // Official OMP CLI Windows installer layout: %LOCALAPPDATA%\omp\omp.exe.
        paths.push(local_app_data.join("omp"));
    }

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
        // Live User/Machine PATH comes first: it reflects the user's current
        // precedence and installs made while the app was running, ahead of
        // static fallback directories.
        for path in registry_environment_paths() {
            push_unique_path(&mut paths, path);
        }
        let appdata = std::env::var("APPDATA").ok();
        let user_profile = std::env::var("USERPROFILE").ok();
        let local_app_data = std::env::var("LOCALAPPDATA").ok();
        let program_files = std::env::var("ProgramFiles").ok();
        let program_files_x86 = std::env::var("ProgramFiles(x86)").ok();
        for path in build_windows_extra_search_paths(
            appdata.as_deref().map(Path::new),
            user_profile.as_deref().map(Path::new),
            local_app_data.as_deref().map(Path::new),
            program_files.as_deref().map(Path::new),
            program_files_x86.as_deref().map(Path::new),
        ) {
            push_unique_path(&mut paths, path);
        }
    }
    #[cfg(not(windows))]
    {
        paths.extend(build_unix_extra_search_paths());
    }

    #[cfg(not(windows))]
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

    let seed_paths = build_seed_search_paths(&paths);
    if let Some(npm_global_bin) = discover_npm_global_bin_dir(&seed_paths) {
        push_unique_path(&mut paths, npm_global_bin);
    }

    paths
}

pub fn clear_search_paths_cache() {
    EXTRA_SEARCH_PATHS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .invalidate();
}

// Never hold the cache mutex across a registry or npm probe. A clear during
// discovery invalidates both the previous entry and every pending publisher.
fn cached_paths(
    cache: &StdMutex<SearchPathsCache>,
    probe: impl Fn() -> Vec<PathBuf>,
) -> Vec<PathBuf> {
    loop {
        let generation = {
            let state = cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((paths, at)) = &state.entry {
                if at.elapsed() <= RESOLUTION_CACHE_TTL {
                    return paths.clone();
                }
            }
            state.generation
        };
        let paths = probe();
        let mut state = cache.lock().unwrap_or_else(|e| e.into_inner());
        if state.generation == generation {
            // A peer may already have filled this miss while we were probing.
            // Make its publication invalidate every other outstanding probe.
            state.generation = state.generation.wrapping_add(1);
            state.entry = Some((paths.clone(), Instant::now()));
            return paths;
        }
    }
}

fn cached_extra_search_paths() -> Vec<PathBuf> {
    cached_paths(&EXTRA_SEARCH_PATHS_CACHE, get_extra_search_paths)
}

#[cfg(windows)]
fn native_installations() -> Vec<(&'static str, PathBuf)> {
    let mut dirs = Vec::new();
    if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        dirs.push(("codex", local.join("Programs/OpenAI/Codex/bin")));
        dirs.push(("omp", local.join("omp")));
    }
    if let Some(home) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
        dirs.push(("claude", home.join(".local/bin")));
    }
    dirs
}

#[cfg(any(windows, test))]
fn prioritize_native(paths: &mut Vec<PathBuf>, installations: &[(&str, PathBuf)]) {
    // Move only an actual native install in front of a competing npm shim.
    // Preserve normal User/Machine ordering for unrelated executables.
    for (name, native) in installations {
        if !native.is_absolute() || !native.join(format!("{name}.exe")).is_file() {
            continue;
        }
        let Some(shim) = paths.iter().position(|dir| {
            ["cmd", "ps1", "bat"]
                .iter()
                .any(|ext| dir.join(format!("{name}.{ext}")).is_file())
                && !dir.join(format!("{name}.exe")).is_file()
        }) else {
            continue;
        };
        if paths[..shim].iter().any(|dir| paths_equal(dir, native)) {
            continue;
        }
        paths.retain(|dir| !paths_equal(dir, native));
        paths.insert(shim, native.clone());
    }
}

fn build_seed_search_paths(extra_paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    #[cfg(not(windows))]
    if let Some(dir) = std::env::var_os("CODEX_INSTALL_DIR").map(PathBuf::from) {
        if dir.is_absolute() && dir.join("codex").is_file() {
            push_unique_path(&mut paths, dir);
        }
    }
    #[cfg(windows)]
    {
        // Explicit overrides and CODEX_HOME outrank even a native install.
        let mut ordinary = Vec::new();
        if let Some(home) = std::env::var_os("CODEX_HOME") {
            let dir = PathBuf::from(home).join("bin");
            let bin = prefer_windows_executable_variant(dir.join("codex"));
            if dir.is_absolute() && bin.extension().is_some() && bin.is_file() {
                push_unique_path(&mut paths, dir);
            }
        }
        if let Some(dir) = std::env::var_os("CODEX_INSTALL_DIR").map(PathBuf::from) {
            if dir.is_absolute() && dir.join("codex.exe").is_file() {
                push_unique_path(&mut paths, dir);
            }
        }
        for dir in extra_paths {
            if dir.is_absolute() && dir.is_dir() {
                push_unique_path(&mut ordinary, dir.clone());
            }
        }
        if let Some(inherited) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&inherited).filter(|dir| dir.is_absolute()) {
                push_unique_path(&mut ordinary, dir);
            }
        }
        prioritize_native(&mut ordinary, &native_installations());
        for dir in ordinary {
            push_unique_path(&mut paths, dir);
        }
        paths.retain(|dir| dir.is_absolute() && !windows_codex::is_bundled(dir));
    }
    #[cfg(not(windows))]
    if let Some(inherited) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&inherited) {
            push_unique_path(&mut paths, dir);
        }
    }
    #[cfg(not(windows))]
    for dir in extra_paths {
        if dir.is_dir() {
            push_unique_path(&mut paths, dir.clone());
        }
    }
    paths
}

pub(crate) const CLI_PATH_CONFLICT: &str = "CLI_PATH_CONFLICT";

#[cfg(windows)]
pub(crate) fn is_windows_posix_shell(program: &Path) -> bool {
    program.file_stem().is_some_and(|name| {
        ["sh", "ash", "bash", "dash", "ksh", "zsh", "fish"]
            .iter()
            .any(|shell| name.eq_ignore_ascii_case(*shell))
    })
}

/// External commands are searched directory first, then extension. PowerShell
/// tries scripts before PATHEXT even when .PS1 is absent from that list.
#[cfg(windows)]
fn shell_extensions(program: &Path, pathext: Option<&OsStr>) -> Vec<String> {
    if is_windows_posix_shell(program) {
        // Git Bash resolves the extensionless shim before the native .exe.
        // It does not consult PATHEXT for a bare command.
        return vec![String::new(), ".exe".into()];
    }
    let mut extensions = Vec::new();
    if program.file_name().is_some_and(|name| {
        name.eq_ignore_ascii_case("pwsh.exe") || name.eq_ignore_ascii_case("powershell.exe")
    }) {
        extensions.push(".ps1".to_owned());
    }
    for ext in pathext
        .and_then(OsStr::to_str)
        .filter(|value| !value.is_empty())
        .unwrap_or(".COM;.EXE;.BAT;.CMD")
        .split(';')
        .map(str::trim)
    {
        if ext.starts_with('.') && !ext.contains(['/', '\\', ':']) {
            extensions.push(ext.to_owned());
        }
    }
    extensions
}

/// The CLI resolver and the shell can prefer different files in the same
/// directory. Select the intended file independently of the shell's PATHEXT.
fn ordinary_candidate(dir: &Path, name: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let bin = prefer_windows_executable_variant(dir.join(name));
        (bin.extension().is_some() && bin.is_file()).then_some(bin)
    }
    #[cfg(not(windows))]
    {
        // An empty PATH entry means cwd. Asking which for a bare name here
        // would instead search the entire parent PATH.
        let dir = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        which::which(dir.join(name)).ok()
    }
}

fn shell_candidate(dir: &Path, name: &str, extensions: &[String]) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        extensions
            .iter()
            .map(|ext| dir.join(format!("{name}{ext}")))
            .find(|bin| bin.is_file())
    }
    #[cfg(not(windows))]
    {
        let _ = extensions;
        ordinary_candidate(dir, name)
    }
}

/// Only a matching command can be selected through PATH. Renamed binaries
/// remain absolute-only overrides and private runtimes stay out of the shell.
fn terminal_override(name: &str, bin: &str) -> Option<PathBuf> {
    let path = strip_verbatim(upgrade_executable_variant(
        crate::settings::validate_bin_override(bin).ok()?,
    ));
    #[cfg(windows)]
    let matches = !windows_codex::is_bundled(&path)
        && path
            .file_stem()
            .is_some_and(|s| s.eq_ignore_ascii_case(name));
    #[cfg(not(windows))]
    let matches = path.file_name() == Some(OsStr::new(name));
    matches.then_some(path)
}

fn terminal_path_with_dirs(
    settings: &crate::settings::AppSettings,
    ordinary: Vec<PathBuf>,
    extensions: &[String],
) -> Result<OsString, String> {
    #[cfg(windows)]
    let ordinary: Vec<_> = ordinary
        .into_iter()
        .filter(|dir| dir.is_absolute() && !windows_codex::is_bundled(dir))
        .collect();
    let mut winners = std::collections::HashMap::new();
    let mut priority = Vec::new();
    for engine in crate::config::ENGINES {
        let name = super::cli_binary_name(engine);
        if let Some(bin) = settings
            .bin_override(engine)
            .and_then(|s| terminal_override(name, s))
        {
            push_unique_path(&mut priority, bin.parent().unwrap().to_owned());
            winners.insert(name, bin);
        }
    }
    if !winners.contains_key("codex") {
        if let Some(bin) = super::discovery::codex_bin_from_home(settings) {
            let bin = PathBuf::from(bin);
            if let Some(dir) = bin.parent().filter(|dir| dir.is_absolute()) {
                #[cfg(windows)]
                let eligible = !windows_codex::is_bundled(dir) && bin.extension().is_some();
                #[cfg(not(windows))]
                let eligible = which::which(&bin).is_ok();
                if eligible {
                    push_unique_path(&mut priority, dir.to_owned());
                    winners.insert("codex", bin);
                }
            }
        }
    }

    // Promoting a directory can shadow another command with no override.
    // Protect its ordinary winner too. Each additional directory comes from
    // a previously unseen command, so even transitive collisions are bounded.
    let mut dependencies = Vec::new();
    while dependencies.len() < priority.len() {
        let index = dependencies.len();
        let mut before = Vec::new();
        for engine in crate::config::ENGINES {
            let name = super::cli_binary_name(engine);
            if shell_candidate(&priority[index], name, extensions).is_none() {
                continue;
            }
            let bin = match winners.entry(name) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let Some(bin) = ordinary
                        .iter()
                        .find_map(|dir| ordinary_candidate(dir, name))
                    else {
                        continue;
                    };
                    entry.insert(bin)
                }
            };
            let selected = bin.parent().unwrap();
            if !paths_equal(&priority[index], selected) {
                push_unique_path(&mut priority, selected.to_owned());
                before.push(selected.to_owned());
            }
        }
        dependencies.push(before);
    }

    // A competing directory must follow the chosen one. Take the first
    // unblocked directory each time to preserve priority on ties.
    let mut ordered: Vec<PathBuf> = Vec::new();
    while !priority.is_empty() {
        let next = dependencies
            .iter()
            .position(|before| {
                before
                    .iter()
                    .all(|dir| ordered.iter().any(|other| paths_equal(other, dir)))
            })
            .ok_or(CLI_PATH_CONFLICT)?;
        dependencies.remove(next);
        ordered.push(priority.remove(next));
    }
    let prefix = ordered.len();
    for dir in ordinary {
        if !ordered[..prefix]
            .iter()
            .any(|first| paths_equal(first, &dir))
        {
            ordered.push(dir);
        }
    }
    // Directory order alone cannot fix e.g. a .ps1 ahead of a selected .exe
    // in the very same directory. Never silently substitute another file.
    for (name, selected) in winners {
        let actual = ordered
            .iter()
            .find_map(|dir| shell_candidate(dir, name, extensions));
        // A script that can't be found by bare name in this shell is
        // still usable via the login flow's absolute interpreter. A
        // different winner, however, must prove it is the same package.
        #[cfg(windows)]
        if actual.is_none()
            && (is_windows_batch(&selected.to_string_lossy())
                || selected
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("ps1")))
        {
            continue;
        }
        if !actual.is_some_and(|bin| {
            paths_equal(&bin, &selected)
                || (cfg!(windows)
                    && crate::cli_lifecycle::same_npm_installation(name, &selected, &bin))
        }) {
            return Err(CLI_PATH_CONFLICT.into());
        }
    }
    std::env::join_paths(ordered).map_err(|_| CLI_PATH_CONFLICT.to_owned())
}

pub(crate) fn terminal_search_path_for_shell(
    settings: &crate::settings::AppSettings,
    base: Option<&OsStr>,
    program: &Path,
    pathext: Option<&OsStr>,
) -> Result<OsString, String> {
    let mut ordinary = build_seed_search_paths(&cached_extra_search_paths());
    if let Some(base) = base {
        for dir in std::env::split_paths(base) {
            push_unique_path(&mut ordinary, dir);
        }
    }
    #[cfg(windows)]
    let extensions = shell_extensions(program, pathext);
    #[cfg(not(windows))]
    let extensions = {
        let _ = (program, pathext);
        Vec::new()
    };
    terminal_path_with_dirs(settings, ordinary, &extensions)
}

pub(crate) fn terminal_search_path(
    settings: &crate::settings::AppSettings,
    base: Option<&OsStr>,
) -> Result<OsString, String> {
    let shell = settings
        .terminal_shell_path
        .as_deref()
        .unwrap_or("powershell.exe");
    terminal_search_path_for_shell(
        settings,
        base,
        Path::new(shell),
        std::env::var_os("PATHEXT").as_deref(),
    )
}

/// PATH for child processes that may run shebang shims (`#!/usr/bin/env …`).
/// Same dirs [`find_cli_binary`] searches: process PATH + well-known install
/// locations. Plugin exec must set this on the child — resolving an absolute
/// shim path is not enough for `/usr/bin/env` to find the interpreter.
pub(crate) fn cli_search_path() -> std::ffi::OsString {
    std::env::join_paths(build_seed_search_paths(&cached_extra_search_paths())).unwrap_or_default()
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
    for preferred_ext in ["exe", "cmd", "bat", "com", "ps1"] {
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

pub(crate) fn is_windows_batch(bin: &str) -> bool {
    Path::new(bin.trim())
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
}

/// The (program, leading args) a batch wrapper needs, or None for binaries
/// CreateProcess can launch directly. Test-gated so the mapping is exercised
/// on every platform.
#[cfg(any(windows, test))]
fn windows_wrapper(bin: &str) -> Option<(&'static str, Vec<String>)> {
    let trimmed = bin.trim();
    if is_windows_batch(trimmed) {
        Some((
            "cmd",
            vec!["/d".to_string(), "/c".to_string(), trimmed.to_string()],
        ))
    } else if trimmed.to_ascii_lowercase().ends_with(".ps1") {
        Some((
            "powershell",
            vec![
                "-NoProfile".to_string(),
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
    // Rust builds the complete /d /c line for an absolute batch file, including
    // the outer quotes required when both the program and arguments have spaces.
    #[cfg(windows)]
    if is_windows_batch(bin) && Path::new(bin).is_absolute() {
        return Command::new(bin);
    }
    #[cfg(windows)]
    if let Some((program, leading)) = windows_wrapper(bin) {
        // These wrappers are non-interactive. Resolve them from Windows'
        // system directory, never from an inherited workspace PATH.
        let relative = if program == "cmd" {
            "cmd.exe"
        } else {
            r"WindowsPowerShell\v1.0\powershell.exe"
        };
        let mut cmd = Command::new(
            known_folder(&windows::Win32::UI::Shell::FOLDERID_System)
                .map(|root| root.join(relative))
                .unwrap_or_default(),
        );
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
pub(crate) fn strip_verbatim(path: PathBuf) -> PathBuf {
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
    #[cfg(windows)]
    for shell in ["pwsh", "powershell", "cmd"] {
        let executable = format!("{shell}.exe");
        if name.eq_ignore_ascii_case(shell) || name.eq_ignore_ascii_case(&executable) {
            return windows_shell_candidates()
                .into_iter()
                .find(|path| path.ends_with(&executable));
        }
    }
    if let Some(path) = custom_bin.and_then(|bin| crate::settings::validate_bin_override(bin).ok())
    {
        return Some(strip_verbatim(upgrade_executable_variant(path)));
    }

    #[cfg(windows)]
    {
        let dirs = build_seed_search_paths(&cached_extra_search_paths());
        if name.eq_ignore_ascii_case("codex") {
            let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
            return windows_codex::find(local.as_deref(), dirs);
        }
        dirs.iter().find_map(|dir| ordinary_candidate(dir, name))
    }
    #[cfg(not(windows))]
    {
        let search_paths = cli_search_path();
        if let Ok(cwd) = std::env::current_dir() {
            if let Ok(found) = which::which_in(name, Some(&search_paths), &cwd) {
                return Some(found);
            }
        }
        which::which(name).ok()
    }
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
