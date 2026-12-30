use super::*;

#[cfg(unix)]
fn fake_npm(script: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let root = std::env::temp_dir().join(format!("ccgui npm probe {}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let binary = root.join("npm");
    std::fs::write(&binary, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    root
}

#[cfg(unix)]
#[test]
fn npm_probe_times_out_and_reaps_child() {
    let root =
        fake_npm("echo $$ > \"$0.pid\"; /bin/sleep 4 & echo $! > \"$0.child\"; wait; printf /late");
    let started = Instant::now();
    let result = discover_npm_global_bin_dir(&[root.clone(), PathBuf::from("/bin")]);
    let elapsed = started.elapsed();
    let pid: i32 = std::fs::read_to_string(root.join("npm.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let descendant: u32 = std::fs::read_to_string(root.join("npm.child"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let mut status = 0;
    let waited = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
    let wait_error = std::io::Error::last_os_error().raw_os_error();
    std::fs::remove_dir_all(root).unwrap();
    assert!(
        result.is_none(),
        "timed-out npm must not supply a prefix: {result:?}"
    );
    assert!(elapsed < Duration::from_secs(3), "probe took {elapsed:?}");
    assert_eq!(waited, -1);
    assert_eq!(wait_error, Some(libc::ECHILD));
    let mut system = sysinfo::System::new();
    let descendant = sysinfo::Pid::from_u32(descendant);
    system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[descendant]), true);
    assert!(
        system.process(descendant).map_or(true, |process| {
            process.status() == sysinfo::ProcessStatus::Zombie
        }),
        "timed-out npm left a running descendant"
    );
}

#[cfg(unix)]
#[test]
fn npm_probe_does_not_wait_for_descendant_stdout() {
    let root = fake_npm("/bin/sleep 4 &\nprintf '/prefix with spaces\\n'");
    let started = Instant::now();
    let result = discover_npm_global_bin_dir(&[root.clone(), PathBuf::from("/bin")]);
    let elapsed = started.elapsed();
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(result, Some(PathBuf::from("/prefix with spaces/bin")));
    assert!(
        elapsed < Duration::from_secs(1),
        "stdout outlived npm: {elapsed:?}"
    );
}

#[cfg(unix)]
#[test]
fn npm_probe_rejects_failed_command() {
    let root = fake_npm("printf /invalid; exit 1");
    let result = discover_npm_global_bin_dir(&[root.clone(), PathBuf::from("/bin")]);
    std::fs::remove_dir_all(root).unwrap();
    assert!(result.is_none());
}

#[cfg(unix)]
#[test]
fn cli_search_path_covers_well_known_unix_bins() {
    let path = cli_search_path("");
    let joined = path.to_string_lossy();
    assert!(
        joined.contains("/usr/local/bin")
            || joined.contains("/opt/homebrew/bin")
            || joined.contains(".local/bin"),
        "cli_search_path missing well-known dirs: {joined}"
    );
}

#[cfg(unix)]
#[test]
fn merge_cli_search_path_keeps_caller_dirs_first_and_dedupes() {
    let merged = merge_cli_search_path(
        Some(std::ffi::OsStr::new("/opt/plugin/bin:/opt/plugin/bin")),
        "",
    );
    let dirs: Vec<PathBuf> = std::env::split_paths(&merged).collect();
    assert_eq!(
        dirs.first(),
        Some(&PathBuf::from("/opt/plugin/bin")),
        "caller PATH must keep priority: {dirs:?}"
    );
    assert_eq!(
        dirs.iter()
            .filter(|d| d.as_path() == Path::new("/opt/plugin/bin"))
            .count(),
        1,
        "caller dir must be deduped: {dirs:?}"
    );
    // The CLI search dirs still follow, so shebang shims find node.
    let joined = merged.to_string_lossy();
    assert!(
        joined.contains("/usr/local/bin")
            || joined.contains("/opt/homebrew/bin")
            || joined.contains(".local/bin"),
        "merge dropped well-known dirs: {joined}"
    );
}

/// Regression: absolute shebang shim + launchd-like PATH → `env: node: No
/// such file`. Injecting the search PATH (as plugin_exec does) fixes it.
#[cfg(unix)]
#[test]
fn cli_search_path_lets_env_shebang_find_interpreter() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    let root = std::env::temp_dir().join(format!("ccgui-shebang-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let node = root.join("node");
    std::fs::write(&node, "#!/bin/sh\nprintf ok\n").unwrap();
    std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o755)).unwrap();
    let shim = root.join("tool");
    std::fs::write(&shim, "#!/usr/bin/env node\n").unwrap();
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();

    let bare = Command::new(&shim)
        .env("PATH", "/usr/bin:/bin")
        .output()
        .expect("spawn bare");
    assert!(
        !bare.status.success(),
        "launchd-like PATH must fail shebang; stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&bare.stdout),
        String::from_utf8_lossy(&bare.stderr)
    );

    let mut dirs = UniquePaths::default();
    dirs.push(root.clone());
    dirs.extend(std::env::split_paths(&cli_search_path("")));
    let enriched = std::env::join_paths(dirs.into_vec()).unwrap();
    let fixed = Command::new(&shim)
        .env("PATH", &enriched)
        .output()
        .expect("spawn enriched");
    let _ = std::fs::remove_dir_all(&root);
    assert!(
        fixed.status.success(),
        "enriched PATH should run shebang; stderr={}",
        String::from_utf8_lossy(&fixed.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&fixed.stdout), "ok");
}

#[cfg(unix)]
#[test]
fn npm_probe_stops_unlimited_output_before_timeout() {
    let root = fake_npm("while :; do printf '%1024s' x; done");
    let started = Instant::now();
    let result = discover_npm_global_bin_dir(&[root.clone(), PathBuf::from("/bin")]);
    let elapsed = started.elapsed();
    std::fs::remove_dir_all(root).unwrap();
    assert!(result.is_none());
    assert!(
        elapsed < Duration::from_secs(1),
        "output budget took {elapsed:?}"
    );
}

#[cfg(unix)]
#[test]
fn npm_probe_reap_is_bounded_for_running_child() {
    let mut child = {
        let runtime = tauri::async_runtime::handle();
        let _entered = runtime.inner().enter();
        Command::new("/bin/sleep")
            .arg("4")
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    };
    let started = Instant::now();
    let reaped = reap_npm_probe(&mut child, Duration::from_millis(20));
    let elapsed = started.elapsed();
    child.start_kill().unwrap();
    assert!(reap_npm_probe(&mut child, NPM_REAP_TIMEOUT));
    assert!(!reaped);
    assert!(elapsed < Duration::from_secs(1), "reap took {elapsed:?}");
}

#[cfg(windows)]
#[test]
fn npm_probe_windows_cmd_supports_spaces_and_timeout() {
    let root = std::env::temp_dir().join(format!("ccgui npm probe {}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let binary = root.join("npm.cmd");
    let mut paths = vec![root.clone()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    std::fs::write(&binary, "@echo off\r\necho C:\\prefix with spaces\r\n").unwrap();
    let prefix = discover_npm_global_bin_dir(&paths);
    std::fs::write(
        &binary,
        "@echo off\r\nping -n 8 127.0.0.1 > nul\r\necho C:\\late\r\n",
    )
    .unwrap();
    let started = Instant::now();
    let timeout = discover_npm_global_bin_dir(&paths);
    let elapsed = started.elapsed();
    std::fs::write(
        &binary,
        "@echo off\r\n:output\r\necho repeated-prefix-output\r\ngoto output\r\n",
    )
    .unwrap();
    let output_started = Instant::now();
    let oversized = discover_npm_global_bin_dir(&paths);
    let output_elapsed = output_started.elapsed();
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(prefix, Some(PathBuf::from(r"C:\prefix with spaces")));
    assert!(timeout.is_none());
    assert!(elapsed < Duration::from_secs(6), "probe took {elapsed:?}");
    assert!(oversized.is_none());
    assert!(
        output_elapsed < NPM_PROBE_TIMEOUT,
        "output budget took {output_elapsed:?}"
    );
}

#[cfg(windows)]
#[test]
fn npm_probe_windows_sweeps_descendant_after_parent_exit() {
    let root = std::env::temp_dir().join(format!("ccgui npm orphan {}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("child.cmd"),
        "@echo off\r\nping -n 5 127.0.0.1 > nul\r\necho leaked > \"%~dp0leaked\"\r\n",
    )
    .unwrap();
    std::fs::write(
        root.join("npm.cmd"),
        "@echo off\r\nstart \"\" /b cmd /d /c call \"%~dp0child.cmd\"\r\nping -n 2 127.0.0.1 > nul\r\necho C:\\prefix\r\n",
    )
    .unwrap();
    let mut paths = vec![root.clone()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let prefix = discover_npm_global_bin_dir(&paths);
    std::thread::sleep(Duration::from_secs(5));
    let leaked = root.join("leaked").exists();
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(prefix, Some(PathBuf::from(r"C:\prefix")));
    assert!(!leaked, "descendant survived the npm wrapper");
}

#[test]
fn npm_prefix_resolution_uses_bin_on_unix() {
    #[cfg(not(windows))]
    {
        let resolved = resolve_npm_global_bin_dir_from_prefix("/Users/demo/.npm-global").unwrap();
        assert_eq!(resolved, PathBuf::from("/Users/demo/.npm-global/bin"));
    }
}

#[test]
fn npm_prefix_resolution_ignores_empty_values() {
    assert!(resolve_npm_global_bin_dir_from_prefix("").is_none());
    assert!(resolve_npm_global_bin_dir_from_prefix("undefined").is_none());
    assert!(resolve_npm_global_bin_dir_from_prefix("null").is_none());
}

#[test]
fn prefer_windows_executable_variant_prefers_cmd_over_posix_shim() {
    let root = std::env::temp_dir().join(format!("ccgui-posix-shim-{}", std::process::id()));
    std::fs::create_dir_all(&root).expect("create temp dir");
    let posix_shim = root.join("dsh");
    let cmd_path = root.join("dsh.cmd");
    std::fs::write(&posix_shim, "#!/bin/sh\n").expect("write shim");
    std::fs::write(&cmd_path, "@echo off\n").expect("write cmd");

    assert_eq!(
        prefer_windows_executable_variant(posix_shim.clone()),
        cmd_path
    );
    // Already-executable variants and missing dirs pass through.
    assert_eq!(
        prefer_windows_executable_variant(cmd_path.clone()),
        cmd_path
    );
    let missing = PathBuf::from(r"C:\definitely\missing\dsh");
    assert_eq!(prefer_windows_executable_variant(missing.clone()), missing);

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn windows_wrapper_maps_batch_and_ps1() {
    let (program, leading) = windows_wrapper(r"C:\npm\claude.cmd").unwrap();
    assert_eq!(program, "cmd");
    assert_eq!(leading, vec!["/c", r"C:\npm\claude.cmd"]);

    let (program, leading) = windows_wrapper(r"C:\npm\claude.BAT").unwrap();
    assert_eq!(program, "cmd");
    assert_eq!(leading[0], "/c");

    let (program, leading) = windows_wrapper(r"C:\npm\claude.ps1").unwrap();
    assert_eq!(program, "powershell");
    assert_eq!(
        leading,
        vec![
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            r"C:\npm\claude.ps1"
        ]
    );

    assert!(windows_wrapper(r"C:\npm\claude.exe").is_none());
    assert!(windows_wrapper("/usr/local/bin/claude").is_none());
}

#[test]
fn windows_extra_search_paths_cover_npm_global_dir() {
    let user_profile = Path::new(r"C:\Users\demo");
    let appdata = Path::new(r"C:\Users\demo\AppData\Roaming");
    let local_app_data = Path::new(r"C:\Users\demo\AppData\Local");
    let paths = build_windows_extra_search_paths(
        Some(appdata),
        Some(user_profile),
        Some(local_app_data),
        None,
        None,
        &[],
    );
    let normalized: Vec<String> = paths
        .iter()
        .map(|path| path.to_string_lossy().replace('/', "\\"))
        .collect();
    for expected in [
        r"C:\Users\demo\AppData\Roaming\npm",
        r"C:\Users\demo\.local\bin",
        r"C:\Users\demo\scoop\shims",
    ] {
        assert!(
            normalized.iter().any(|p| p == expected),
            "missing {expected} in {normalized:?}"
        );
    }
}

#[test]
fn strip_verbatim_drops_local_prefix_and_keeps_unc() {
    assert_eq!(
        strip_verbatim(PathBuf::from(r"\\?\C:\npm\claude.cmd")),
        PathBuf::from(r"C:\npm\claude.cmd")
    );
    let unc = PathBuf::from(r"\\?\UNC\server\share\claude.cmd");
    assert_eq!(strip_verbatim(unc.clone()), unc);
    let plain = PathBuf::from(r"C:\npm\claude.cmd");
    assert_eq!(strip_verbatim(plain.clone()), plain);
}

#[test]
fn unique_paths_keep_first_occurrence_and_order() {
    let mut paths = UniquePaths::default();
    paths.extend(["b", "a", "b", "c/", "c", "B"].map(PathBuf::from));
    let expected: &[&str] = if cfg!(windows) {
        &["b", "a", "c/"]
    } else {
        &["b", "a", "c/", "B"]
    };
    let actual = paths.into_vec();
    assert_eq!(
        actual.iter().map(|p| p.as_os_str()).collect::<Vec<_>>(),
        expected
    );
}

#[test]
fn concurrent_lookups_compute_search_paths_once() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let cache: SearchPathsCache = StdMutex::new(None);
    let computed = AtomicUsize::new(0);
    let barrier = std::sync::Barrier::new(16);
    std::thread::scope(|scope| {
        for _ in 0..16 {
            scope.spawn(|| {
                barrier.wait();
                let paths = cached_or_compute(&cache, || {
                    computed.fetch_add(1, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(50));
                    vec![PathBuf::from("bin")]
                });
                assert_eq!(paths, vec![PathBuf::from("bin")]);
            });
        }
    });
    assert_eq!(computed.load(Ordering::SeqCst), 1);
}

#[test]
fn long_waits_leave_the_async_worker_free() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    let waiting = runtime.spawn(async move {
        // Runs on the only worker, right behind the wait below.
        tokio::spawn(async move { sender.send(()).unwrap() });
        run_blocking(|| receiver.recv_timeout(Duration::from_secs(5)).is_ok())
    });
    assert!(runtime.block_on(waiting).unwrap());
    assert_eq!(run_blocking(|| 1), 1);
}

#[test]
fn windows_extra_search_paths_cover_openai_codex_installer() {
    // Emulate an existing installation under %LOCALAPPDATA%/Programs.
    let temp = std::env::temp_dir().join(format!("ccgui-openai-codex-{}", std::process::id()));
    let programs = temp.join("Programs");
    std::fs::create_dir_all(&programs).expect("create Programs dir");

    let paths = build_windows_extra_search_paths(None, None, Some(&temp), None, None, &[]);
    let expected = programs.join("OpenAI").join("Codex").join("bin");
    assert!(
        paths.iter().any(|p| p == &expected),
        "missing {} in {paths:?}",
        expected.display()
    );

    let _ = std::fs::remove_dir_all(temp);
}

#[test]
fn windows_extra_search_paths_cover_codemoss_bundled_claude() {
    let temp = std::env::temp_dir().join(format!("ccgui-codemoss-sdk-{}", std::process::id()));
    // Build the expectation the same way the resolver does: the
    // read_dir entry joins with a platform separator, so the final
    // segment is its own component even though the parents carry
    // Windows-style literals.
    let scope_dir = temp.join(".codemoss\\dependencies\\claude-sdk\\node_modules\\@anthropic-ai");
    let sdk_dir = scope_dir.join("claude-agent-sdk-win32-x64");
    std::fs::create_dir_all(&sdk_dir).expect("create sdk dir");
    // An unrelated package under the same scope must not be picked up.
    std::fs::create_dir_all(scope_dir.join("sdk")).expect("create unrelated dir");

    let paths = build_windows_extra_search_paths(None, Some(&temp), None, None, None, &[]);
    assert!(
        paths.iter().any(|p| p == &sdk_dir),
        "missing {} in {paths:?}",
        sdk_dir.display()
    );

    let _ = std::fs::remove_dir_all(temp);
}

#[test]
fn expand_windows_env_vars_resolves_known_and_keeps_unknown() {
    std::env::set_var("CCGUI_TEST_EXPAND_ROOT", r"C:\Users\demo");
    let expanded = expand_windows_env_vars(
        r"%CCGUI_TEST_EXPAND_ROOT%\bin;C:\tools;%CCGUI_NO_SUCH_VAR%\x;100%",
    );
    assert_eq!(
        expanded,
        r"C:\Users\demo\bin;C:\tools;%CCGUI_NO_SUCH_VAR%\x;100%"
    );
    std::env::remove_var("CCGUI_TEST_EXPAND_ROOT");
}

#[test]
fn parse_registry_path_value_splits_and_expands() {
    std::env::set_var("CCGUI_TEST_PATH_ROOT", r"C:\Users\demo");
    let paths = parse_registry_path_value(
        r"C:\Windows;;%CCGUI_TEST_PATH_ROOT%\AppData\Local\Programs\OpenAI\Codex\bin; ",
    );
    assert_eq!(
        paths,
        vec![
            PathBuf::from(r"C:\Windows"),
            PathBuf::from(r"C:\Users\demo\AppData\Local\Programs\OpenAI\Codex\bin"),
        ]
    );
    std::env::remove_var("CCGUI_TEST_PATH_ROOT");
}

#[test]
fn resolve_launchable_cli_binary_passthrough_rules() {
    assert_eq!(resolve_launchable_cli_binary(""), "");
    // Missing absolute paths stay as-is so the spawn error names them.
    let missing = if cfg!(windows) {
        r"C:\definitely\missing\claude.cmd"
    } else {
        "/definitely/missing/claude"
    };
    assert_eq!(resolve_launchable_cli_binary(missing), missing);
}

// ── lookups while the link scan is held ─────────────────────────────────

/// A Windows machine in a temp dir. Every dir is searched only because the
/// test says so, so this also runs on other systems.
struct Machine {
    root: PathBuf,
    known: Vec<PathBuf>,
    path: Vec<PathBuf>,
    links: std::sync::Arc<fnm::MultishellScanner>,
}

impl Machine {
    fn new() -> Self {
        Self::with_npm(|_| None)
    }

    fn with_npm(
        npm: impl Fn(&[PathBuf]) -> Option<fnm::LinkedNpm> + Send + Sync + 'static,
    ) -> Self {
        let root = std::env::temp_dir().join(format!("ccgui-lookup-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("links")).unwrap();
        let root = strip_verbatim(std::fs::canonicalize(&root).unwrap());
        let links = fnm::MultishellScanner::new(root.join("links"), npm, |_| {});
        let machine = Self {
            known: vec![root.join("known")],
            path: vec![root.join("path")],
            links,
            root,
        };
        machine.dir("known");
        machine.dir("path");
        machine
    }

    fn dir(&self, name: &str) -> PathBuf {
        let dir = self.root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn file(&self, name: &str, text: &str) -> PathBuf {
        let file = self.root.join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, text).unwrap();
        file
    }

    fn link(&self, name: &str, target: &str) {
        let (link, target) = (self.root.join("links").join(name), self.dir(target));
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(&target)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap()
            .success());
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    fn hold_scan(&self) -> fnm::testing::PausedScan {
        fnm::testing::PausedScan::new(&self.root.join("links"))
    }

    fn lookup(&self) -> Lookup {
        Lookup {
            known: self.known.clone(),
            path: Some(std::env::join_paths(&self.path).unwrap()),
            windows: true,
            local_app_data: Some(self.root.join("local")),
            links: Some(std::sync::Arc::clone(&self.links)),
        }
    }

    fn find(&self, name: &str) -> Option<PathBuf> {
        self.lookup().find(name, None, None).unwrap()
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

const NODE_SHIM: &str = "@ECHO off\r\nSET \"_prog=node\"\r\n\"%_prog%\" \"%~dp0\\cli.js\" %*\r\n";

/// Run `work` and report whether it returned while the scan was held.
fn returns_during_scan<T: Send>(machine: &Machine, work: impl FnOnce() -> T + Send) -> (bool, T) {
    let held = machine.hold_scan();
    std::thread::scope(|scope| {
        let worker = scope.spawn(work);
        let started = Instant::now();
        while !worker.is_finished() && started.elapsed() < Duration::from_millis(400) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let returned = worker.is_finished();
        drop(held);
        (returned, worker.join().unwrap())
    })
}

#[test]
fn only_a_script_that_lacks_node_waits_for_the_scan() {
    // The same held scan for each: no dir has Node except behind a link.
    for (name, text, waits) in [
        ("known/claude.exe", "MZ", false),
        // npm's wrapper around a native program names node_modules only.
        (
            "known/native.cmd",
            "\"%~dp0\\node_modules\\@x\\cli\\bin\\cli.exe\" %*",
            false,
        ),
        ("known/codex.cmd", NODE_SHIM, true),
    ] {
        let machine = Machine::new();
        let bin = machine.file(name, text);
        machine.file("node/node.exe", "MZ");
        machine.link("shell", "node");
        let node = machine.dir("node");
        let lookup = machine.lookup();
        let (returned, paths) = returns_during_scan(&machine, || {
            lookup.child_paths(bin.to_str().unwrap(), None).unwrap()
        });
        assert_eq!(returned, !waits, "{name}");
        assert_eq!(paths.contains(&node), waits, "{name}: {paths:?}");
    }
}

#[test]
fn a_script_next_to_node_or_with_node_known_does_not_wait() {
    let machine = Machine::new();
    let bin = machine.file("known/codex.cmd", NODE_SHIM);
    machine.file("known/node.exe", "MZ");
    let lookup = machine.lookup();
    let (returned, before) = returns_during_scan(&machine, || {
        lookup.child_paths(bin.to_str().unwrap(), None).unwrap()
    });
    assert!(returned);

    // Nor does the PATH change once links are known: it would restart
    // long-lived CLI processes for nothing.
    machine.file("node/node.exe", "MZ");
    machine.link("shell", "node");
    machine.links.complete_dirs(Duration::ZERO, None).unwrap();
    let after = lookup.child_paths(bin.to_str().unwrap(), None).unwrap();
    assert_eq!(before, after);
}

#[test]
fn the_scan_never_changes_which_program_is_picked() {
    let machine = Machine::new();
    let on_path = machine.file("path/claude.exe", "MZ");
    machine.file("node/claude.exe", "MZ");
    machine.link("shell", "node");
    let (returned, before) = returns_during_scan(&machine, || machine.find("claude"));
    assert!(returned, "a program on the PATH needs no scan");
    machine.links.complete_dirs(Duration::ZERO, None).unwrap();
    assert_eq!(before, Some(on_path.clone()));
    assert_eq!(machine.find("claude"), Some(on_path));
    assert_eq!(machine.lookup().detect("claude"), CliDetection::Found);

    // The link is the fallback, and well-known dirs still come first.
    std::fs::remove_file(machine.root.join("path/claude.exe")).unwrap();
    assert_eq!(
        machine.find("claude"),
        Some(machine.root.join("node").join("claude.exe"))
    );
    let known = machine.file("known/claude.exe", "MZ");
    machine.file("path/claude.exe", "MZ");
    assert_eq!(machine.find("claude"), Some(known));
}

#[test]
fn the_desktop_codex_is_used_without_waiting_when_no_other_is_known() {
    let machine = Machine::new();
    let bundled = machine.file(
        "local/OpenAI/Codex/bin/d4f3af0af09861c7/codex.exe",
        "desktop",
    );
    machine.file("install/codex.cmd", "linked");
    machine.link("1", "install");
    let (returned, found) = returns_during_scan(&machine, || machine.find("codex"));
    assert!(returned);
    assert_eq!(found, Some(bundled.clone()));
    // The end of the scan does not change the answer; a standalone CLI does.
    assert!(machine.links.complete_dirs(Duration::ZERO, None).is_ok());
    assert_eq!(machine.find("codex"), Some(bundled));
    let standalone = machine.file("path/codex.exe", "standalone");
    assert_eq!(machine.find("codex"), Some(standalone));
}

#[test]
fn a_cli_installed_during_the_wait_is_found_by_that_lookup() {
    let machine = Machine::new();
    let held = machine.hold_scan();
    std::thread::scope(|scope| {
        let lookup = scope.spawn(|| machine.find("claude"));
        std::thread::sleep(Duration::from_millis(100));
        assert!(!lookup.is_finished());
        // The searched dirs stay the same; only a file is new.
        let installed = machine.file("path/claude.exe", "MZ");
        drop(held);
        assert_eq!(lookup.join().unwrap(), Some(installed));
    });
}

#[test]
fn a_cancelled_lookup_returns_while_the_scan_goes_on() {
    use std::sync::atomic::Ordering;
    let machine = Machine::new();
    machine.file("node/claude.exe", "MZ");
    machine.link("shell", "node");
    let held = machine.hold_scan();
    let cancel = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let stopped = scope.spawn(|| machine.lookup().find("claude", None, Some(&cancel)));
        let other = scope.spawn(|| machine.find("claude"));
        std::thread::sleep(Duration::from_millis(100));
        cancel.store(true, Ordering::SeqCst);
        assert_eq!(stopped.join().unwrap(), Err(Cancelled));
        assert!(!other.is_finished());
        drop(held);
        assert!(other.join().unwrap().is_some());
    });
}

#[test]
fn detection_tells_searching_missing_and_failed_apart() {
    let machine = Machine::new();
    machine.file("node/claude.exe", "MZ");
    machine.link("shell", "node");
    let held = machine.hold_scan();
    let lookup = machine.lookup();
    assert_eq!(lookup.detect("claude"), CliDetection::Searching);
    assert_eq!(lookup.detect("codex"), CliDetection::Searching);
    drop(held);
    machine
        .links
        .complete_dirs(MULTISHELL_RESCAN_INTERVAL, None)
        .unwrap();
    assert_eq!(lookup.detect("claude"), CliDetection::Found);
    assert_eq!(lookup.detect("codex"), CliDetection::Missing);

    let broken = Machine::new();
    std::fs::remove_dir(broken.root.join("links")).unwrap();
    std::fs::write(broken.root.join("links"), "x").unwrap();
    broken.links.complete_dirs(Duration::ZERO, None).unwrap();
    assert_eq!(broken.lookup().detect("codex"), CliDetection::Failed);
}

#[test]
fn only_absolute_dirs_are_taken_from_the_environment() {
    let absolute = std::env::temp_dir();
    assert_eq!(absolute_dir(Some(absolute.clone().into())), Some(absolute));
    for value in ["", "fnm", "./fnm", "../fnm"] {
        assert_eq!(absolute_dir(Some(value.into())), None, "{value:?}");
    }
    assert_eq!(absolute_dir(None), None);
}

/// npm itself is only reachable through a link, and the CLI is in a custom
/// npm prefix that nothing but that npm knows.
#[cfg(windows)]
#[test]
fn a_custom_npm_prefix_is_found_through_a_linked_npm() {
    let root = std::env::temp_dir().join(format!("ccgui-linked-npm-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(root.join("node")).unwrap();
    std::fs::create_dir_all(root.join("custom prefix")).unwrap();
    std::fs::create_dir_all(root.join("bait")).unwrap();
    std::fs::write(root.join("node/node.exe"), "MZ").unwrap();
    std::fs::write(
        root.join("node/npm.cmd"),
        "@echo off\r\necho %~dp0..\\custom prefix\r\n",
    )
    .unwrap();
    // An npm without its Node is not an install.
    std::fs::write(root.join("bait/npm.cmd"), "@echo off\r\necho C:\\bait\r\n").unwrap();
    let dirs = [root.join("bait"), root.join("node")];
    // Seeds without npm: `find_npm` also looks at the process PATH, which
    // may have one, so ask the linked npm directly in that case.
    let found = if find_npm(&[]).is_none() {
        npm_from_links(&[], &dirs).map(|npm| npm.global_dir)
    } else {
        assert!(npm_from_links(&[], &dirs).is_none(), "a known npm wins");
        npm_global_bin_dir_of(&dirs[1].join("npm.cmd"), &dirs)
    };
    let found = found.expect("npm must answer");
    assert_eq!(
        std::fs::canonicalize(found).unwrap(),
        std::fs::canonicalize(root.join("custom prefix")).unwrap()
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_cli_in_a_linked_npms_prefix_is_found_last() {
    let machine = Machine::with_npm(|dirs| {
        let install = dirs.first()?.clone();
        let global_dir = install.with_file_name("prefix");
        Some(fnm::LinkedNpm {
            install,
            global_dir,
        })
    });
    machine.link("shell", "node");
    let in_prefix = machine.file("prefix/claude.cmd", NODE_SHIM);
    assert_eq!(machine.find("claude"), Some(in_prefix));
    let linked = machine.file("node/claude.cmd", NODE_SHIM);
    assert_eq!(machine.find("claude"), Some(linked));
}
