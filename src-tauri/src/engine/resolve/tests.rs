use super::*;

struct TerminalBins(PathBuf);

impl TerminalBins {
    fn new() -> Self {
        // Unix settings reject /tmp and macOS's per-user temporary directory.
        let root = dirs::cache_dir()
            .unwrap()
            .join(format!("ccgui bins {}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        Self(strip_verbatim(root.canonicalize().unwrap()))
    }

    fn write(&self, dir: &str, name: &str, version: &str) -> PathBuf {
        let mut bin = self.0.join(dir).join(name);
        if cfg!(windows) && bin.extension().is_none() {
            bin.set_extension("cmd");
        }
        std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
        #[cfg(windows)]
        std::fs::write(&bin, format!("@echo {version}\r\n")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::write(&bin, format!("#!/bin/sh\necho {version}\n")).unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        bin
    }
}

impl Drop for TerminalBins {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn cross_cli_overrides_and_terminal_path_agree_for_every_binary() {
    let bins = TerminalBins::new();
    let mut settings = crate::settings::AppSettings::default();
    let mut expected = Vec::new();
    for id in crate::config::ENGINES {
        let name = super::super::cli_binary_name(id);
        let key = if id == "qoder-cn" {
            "qoderCnBin".into()
        } else {
            format!("{id}Bin")
        };
        let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
        let selected = bins.write(id, &file, "2.0.0");
        bins.write("old", &file, "1.0.0");
        settings
            .bin_overrides
            .insert(key, serde_json::json!(selected));
        let resolved = super::super::engine_bin(&settings, id);
        assert!(paths_equal(Path::new(&resolved), &selected), "{id}");
        expected.push((name, selected));
    }
    for shell in [
        "powershell.exe",
        "pwsh.exe",
        "cmd.exe",
        "bash.exe",
        "zsh.exe",
    ] {
        #[cfg(windows)]
        let extensions = shell_extensions(Path::new(shell), Some(OsStr::new(".EXE;.CMD")));
        #[cfg(unix)]
        let extensions = vec![];
        let path =
            terminal_path_with_dirs(&settings, vec![bins.0.join("old")], &extensions).unwrap();
        for (name, selected) in &expected {
            let actual = std::env::split_paths(&path)
                .find_map(|dir| shell_candidate(&dir, name, &extensions))
                .unwrap();
            assert!(paths_equal(&actual, selected), "{shell} / {name}");
        }
    }
}

#[test]
fn per_command_override_beats_earlier_sibling() {
    let bins = TerminalBins::new();
    let claude = bins.write("A", "claude", "1.0");
    let old = bins.write("A", "codex", "1.0");
    let codex = bins.write("B", "codex", "2.0");
    let mut settings = crate::settings::AppSettings::default();
    settings
        .bin_overrides
        .insert("claudeBin".into(), serde_json::json!(claude));
    settings
        .bin_overrides
        .insert("codexBin".into(), serde_json::json!(codex));
    let a = old.parent().unwrap();
    let b = codex.parent().unwrap();
    for order in [[a, b], [b, a]] {
        let base = std::env::join_paths(order).unwrap();
        let path = terminal_search_path(&settings, Some(&base)).unwrap();
        let dirs: Vec<_> = std::env::split_paths(&path).collect();
        assert_eq!(&dirs[..2], &[b, a]);
        assert!(paths_equal(
            Path::new(&super::super::engine_bin(&settings, "codex")),
            &codex
        ));
    }
}

#[test]
fn crossed_overrides_report_conflict() {
    let bins = TerminalBins::new();
    let mut settings = crate::settings::AppSettings::default();
    let claude = bins.write("A", "claude", "2.0");
    let codex = bins.write("B", "codex", "2.0");
    bins.write("A", "codex", "1.0");
    bins.write("B", "claude", "1.0");
    settings
        .bin_overrides
        .insert("claudeBin".into(), serde_json::json!(claude));
    settings
        .bin_overrides
        .insert("codexBin".into(), serde_json::json!(codex));
    assert_eq!(
        terminal_search_path(&settings, None).err().as_deref(),
        Some("CLI_PATH_CONFLICT")
    );
}

#[test]
fn clearing_overrides_restores_home_then_ordinary_commands_and_keeps_aliases() {
    let bins = TerminalBins::new();
    let mut settings = crate::settings::AppSettings::default();
    let claude = bins.write("A", "claude", "1.0");
    bins.write("A", "codex", "1.0");
    bins.write("A", "mcode", "1.0");
    bins.write("A", "qoderclicn", "1.0");
    let custom = bins.write("custom", "codex", "2.0");
    let renamed = bins.write("renamed", "different", "3.0");
    bins.write("home/bin", "codex", "4.0");
    bins.write("normal", "codex", "5.0");
    let minimax = bins.write("M", "mcode", "2.0");
    let qoder = bins.write("Q", "qoderclicn", "2.0");
    // Promoting the ordinary Codex directory must not shadow ordinary Pi.
    bins.write("normal", "pi", "1.0");
    bins.write("P", "pi", "2.0");
    let dirs = |names: &[&str]| names.iter().map(|s| bins.0.join(s)).collect::<Vec<_>>();
    let normal = dirs(&["one", "P", "two", "normal", "three"]);
    let resolve = |settings: &crate::settings::AppSettings| {
        let path = terminal_path_with_dirs(settings, normal.clone(), &[".cmd".to_owned()]).unwrap();
        std::env::split_paths(&path).collect::<Vec<_>>()
    };
    settings.codex_home = Some(bins.0.join("home").to_string_lossy().into_owned());
    for (key, path) in [
        ("claudeBin", claude),
        ("codexBin", custom),
        ("minimaxBin", minimax),
        ("qoderCnBin", qoder),
    ] {
        settings
            .bin_overrides
            .insert(key.into(), serde_json::json!(path));
    }
    assert_eq!(&resolve(&settings)[..4], dirs(&["custom", "Q", "M", "A"]));
    settings.bin_overrides.remove("codexBin");
    assert_eq!(&resolve(&settings)[..4], dirs(&["Q", "M", "home/bin", "A"]));
    settings
        .bin_overrides
        .insert("codexBin".into(), serde_json::json!(renamed));
    assert!(paths_equal(
        Path::new(&super::super::engine_bin(&settings, "codex")),
        &renamed
    ));
    assert!(!resolve(&settings).contains(&bins.0.join("renamed")));
    settings.codex_home = None;
    settings
        .bin_overrides
        .insert("codexBin".into(), serde_json::json!(""));
    assert_eq!(
        resolve(&settings),
        dirs(&["Q", "M", "P", "normal", "A", "one", "two", "three"])
    );
    settings.bin_overrides.clear();
    assert_eq!(resolve(&settings), normal);
}

#[cfg(unix)]
#[test]
fn non_executable_sibling_is_not_a_competitor() {
    use std::os::unix::fs::PermissionsExt;
    let bins = TerminalBins::new();
    let mut settings = crate::settings::AppSettings::default();
    let claude = bins.write("A", "claude", "1.0");
    let codex = bins.write("B", "codex", "2.0");
    bins.write("A", "codex", "1.0");
    let inert = bins.write("B", "claude", "1.0");
    std::fs::set_permissions(inert, std::fs::Permissions::from_mode(0o600)).unwrap();
    settings
        .bin_overrides
        .insert("claudeBin".into(), serde_json::json!(claude));
    settings
        .bin_overrides
        .insert("codexBin".into(), serde_json::json!(codex));
    let path = terminal_path_with_dirs(&settings, vec![], &[]).unwrap();
    assert_eq!(
        std::env::split_paths(&path).next().unwrap(),
        bins.0.join("B")
    );
    std::fs::set_permissions(codex, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        terminal_path_with_dirs(&settings, vec![], &[])
            .err()
            .as_deref(),
        Some("CLI_PATH_CONFLICT")
    );
}

#[cfg(windows)]
#[test]
fn windows_old_npm_cmd_does_not_shadow_selected_exe() {
    let bins = TerminalBins::new();
    let mut settings = crate::settings::AppSettings::default();
    let claude = bins.write("npm", "ClAuDe.CMD", "1.0");
    bins.write("npm", "CoDeX.cMd", "1.0");
    let codex = bins.write("native", "CODEX.ExE", "2.0");
    settings
        .bin_overrides
        .insert("claudeBin".into(), serde_json::json!(claude));
    settings.bin_overrides.insert(
        "codexBin".into(),
        serde_json::json!(codex.to_string_lossy().replace('\\', "/")),
    );
    let path = terminal_search_path(&settings, None).unwrap();
    let first = std::env::split_paths(&path).next().unwrap();
    assert!(paths_equal(&first, codex.parent().unwrap()));
    bins.write("native", "codex.Ps1", "1.0");
    bins.write("native", "codex.cmd", "1.0");
    let resolve = |program: &str, pathext: &str| {
        let extensions = shell_extensions(Path::new(program), Some(OsStr::new(pathext)));
        terminal_path_with_dirs(&settings, vec![], &extensions)
    };
    for shell in ["pwsh.exe", "PowerShell.EXE"] {
        assert_eq!(
            resolve(shell, ".EXE;.CMD").err().as_deref(),
            Some("CLI_PATH_CONFLICT")
        );
    }
    assert!(resolve("cmd.exe", ".EXE;.CMD").is_ok());
    assert_eq!(
        resolve("CMD.EXE", ".CMD;.EXE").err().as_deref(),
        Some("CLI_PATH_CONFLICT")
    );

    // Clearing the explicit Codex override still leaves the npm sibling in
    // the Claude directory. Normal CLI discovery selects the native exe.
    settings.bin_overrides.remove("codexBin");
    let ordinary = vec![bins.0.join("native"), bins.0.join("npm")];
    for shell in ["pwsh.exe", "powershell.exe", "cmd.exe"] {
        let extensions = shell_extensions(Path::new(shell), Some(OsStr::new(".EXE;.CMD")));
        let result = terminal_path_with_dirs(&settings, ordinary.clone(), &extensions);
        if shell == "cmd.exe" {
            assert_eq!(
                std::env::split_paths(&result.unwrap()).next(),
                Some(ordinary[0].clone())
            );
        } else {
            assert_eq!(result.unwrap_err(), CLI_PATH_CONFLICT);
        }
    }
}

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
    let root = fake_npm(
        "echo $$ > \"$0.pid\"; /bin/sleep 4 & echo $! > \"$0.child\"; wait; printf /late",
    );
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
    let path = cli_search_path();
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
    let merged = merge_cli_search_path(Some(std::ffi::OsStr::new(
        "/opt/plugin/bin:/opt/plugin/bin",
    )));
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

    let mut dirs = vec![root.clone()];
    for part in std::env::split_paths(&cli_search_path()) {
        push_unique_path(&mut dirs, part);
    }
    let enriched = std::env::join_paths(&dirs).unwrap();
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
        // Reach the byte budget in a few writes, independently of the
        // time needed for hundreds of GOTO scans on busy Windows hosts.
        format!(
            "@echo off\r\n:output\r\necho {}\r\ngoto output\r\n",
            "repeated-prefix-output".repeat(200)
        ),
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
    // Synchronize on a real child startup instead of spending half of
    // the probe deadline on an unrelated ping in the parent wrapper.
    std::fs::write(
        root.join("child.cmd"),
        "@echo off\r\necho ready > \"%~dp0ready\"\r\nping -n 5 127.0.0.1 > nul\r\necho leaked > \"%~dp0leaked\"\r\n",
    )
    .unwrap();
    std::fs::write(
        root.join("npm.cmd"),
        "@echo off\r\nstart \"\" /b cmd /d /c call \"%~dp0child.cmd\"\r\n:wait\r\nif not exist \"%~dp0ready\" goto wait\r\necho C:\\prefix\r\n",
    )
    .unwrap();
    let mut paths = vec![root.clone()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let prefix = discover_npm_global_bin_dir(&paths);
    let started = root.join("ready").exists();
    std::thread::sleep(Duration::from_secs(5));
    let leaked = root.join("leaked").exists();
    std::fs::remove_dir_all(root).unwrap();
    assert!(started, "npm wrapper never started its descendant");
    assert_eq!(prefix, Some(PathBuf::from(r"C:\prefix")));
    assert!(!leaked, "descendant survived the npm wrapper");
}

#[test]
fn npm_prefix_resolution_uses_bin_on_unix() {
    #[cfg(not(windows))]
    {
        let resolved = resolve_npm_global_bin_dir_from_prefix("/Users/demo/.npm-global").unwrap();
        assert_eq!(resolved, PathBuf::from("/Users/demo/.npm-global/bin"));
        assert_eq!(
            resolve_npm_global_bin_dir_from_prefix("/Users/demo/bin").unwrap(),
            PathBuf::from("/Users/demo/bin/bin")
        );
    }
}

#[cfg(windows)]
#[test]
fn cross_cli_shells_accept_only_verified_npm_siblings() {
    let bins = TerminalBins::new();
    let mut settings = crate::settings::AppSettings::default();
    let cmd = bins.write("tools", "pi.cmd", "placeholder");
    let dir = cmd.parent().unwrap();
    let package = dir.join("node_modules/@earendil-works/pi-coding-agent");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(
        package.join("package.json"),
        r#"{"name":"@earendil-works/pi-coding-agent","bin":{"pi":"./cli.js"}}"#,
    )
    .unwrap();
    std::fs::write(package.join("cli.js"), "").unwrap();
    let target = "node_modules/@earendil-works/pi-coding-agent/cli.js";
    std::fs::write(&cmd, format!(r#"node "%dp0%/{target}" %*"#)).unwrap();
    let ps = dir.join("pi.ps1");
    let posix = dir.join("pi");
    settings
        .bin_overrides
        .insert("piBin".to_owned(), serde_json::json!(cmd));
    let bash = shell_extensions(Path::new("bash.exe"), Some(OsStr::new(".EXE;.CMD")));
    assert!(shell_candidate(dir, "pi", &bash).is_none());
    assert!(terminal_path_with_dirs(&settings, vec![], &bash).is_ok());
    for (shell, launcher, dispatch) in [
        (
            "pwsh.exe",
            &ps,
            format!(r#"& "node$exe" "$basedir/{target}" $args"#),
        ),
        (
            "powershell.exe",
            &ps,
            format!(r#"& "$basedir/node$exe" "$basedir/{target}" $args"#),
        ),
        (
            "bash.exe",
            &posix,
            format!(r#"exec node "$basedir/{target}" "$@""#),
        ),
        (
            "zsh.exe",
            &posix,
            format!(r#"exec "$basedir/node" "$basedir/{target}" "$@""#),
        ),
    ] {
        let extensions = shell_extensions(Path::new(shell), Some(OsStr::new(".EXE;.CMD")));
        std::fs::write(launcher, dispatch).unwrap();
        assert!(
            terminal_path_with_dirs(&settings, vec![], &extensions).is_ok(),
            "{shell}"
        );
        std::fs::write(launcher, "unrelated").unwrap();
        assert_eq!(
            terminal_path_with_dirs(&settings, vec![], &extensions).unwrap_err(),
            CLI_PATH_CONFLICT,
            "{shell}"
        );
    }
    let extensions = shell_extensions(Path::new("cmd.exe"), Some(OsStr::new(".EXE;.CMD")));
    assert!(terminal_path_with_dirs(&settings, vec![], &extensions).is_ok());
}

#[test]
fn npm_prefix_resolution_ignores_empty_values() {
    assert!(resolve_npm_global_bin_dir_from_prefix("").is_none());
    assert!(resolve_npm_global_bin_dir_from_prefix("undefined").is_none());
    assert!(resolve_npm_global_bin_dir_from_prefix("null").is_none());
    assert!(resolve_npm_global_bin_dir_from_prefix("relative/prefix").is_none());
    assert!(resolve_npm_global_bin_dir_from_prefix("invalid\n/path").is_none());
}

#[cfg(windows)]
#[test]
fn npm_prefix_cannot_corrupt_the_shared_search_path() {
    for bad in [
        r#"C:\tools"oops"#,
        r"C:\a;D:\b",
        r"C:\bad*name",
        r"C:\bad:dir",
        r"C:\broken�",
        r"C:\one\..\two",
        r"C:\nul\bin",
        r"C:\foo.\bin",
    ] {
        assert_eq!(resolve_npm_global_bin_dir_from_prefix(bad), None, "{bad}");
    }
    let valid = r"C:\O'Neil Apps\npm";
    assert_eq!(
        resolve_npm_global_bin_dir_from_prefix(valid),
        Some(PathBuf::from(valid))
    );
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
    assert_eq!(leading, vec!["/d", "/c", r"C:\npm\claude.cmd"]);

    let (program, leading) = windows_wrapper(r"C:\npm\claude.BAT").unwrap();
    assert_eq!(program, "cmd");
    assert_eq!(leading, vec!["/d", "/c", r"C:\npm\claude.BAT"]);

    let (program, leading) = windows_wrapper(r"C:\npm\claude.ps1").unwrap();
    assert_eq!(program, "powershell");
    assert_eq!(leading, vec!["-NoProfile", "-File", r"C:\npm\claude.ps1"]);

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
fn windows_extra_search_paths_cover_openai_codex_installer() {
    // Emulate an existing installation under %LOCALAPPDATA%/Programs.
    let temp = std::env::temp_dir().join(format!("ccgui-openai-codex-{}", std::process::id()));
    let programs = temp.join("Programs");
    std::fs::create_dir_all(&programs).expect("create Programs dir");

    let paths = build_windows_extra_search_paths(None, None, Some(&temp), None, None);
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
    let scope_dir =
        temp.join(".codemoss\\dependencies\\claude-sdk\\node_modules\\@anthropic-ai");
    let sdk_dir = scope_dir.join("claude-agent-sdk-win32-x64");
    std::fs::create_dir_all(&sdk_dir).expect("create sdk dir");
    // An unrelated package under the same scope must not be picked up.
    std::fs::create_dir_all(scope_dir.join("sdk")).expect("create unrelated dir");

    let paths = build_windows_extra_search_paths(None, Some(&temp), None, None, None);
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

#[test]
fn windows_extra_search_paths_prioritize_native_installers_over_npm() {
    let temp =
        std::env::temp_dir().join(format!("ccgui-native-order-{}", uuid::Uuid::new_v4()));
    let programs = temp.join("Programs");
    std::fs::create_dir_all(&programs).expect("create Programs dir");
    let appdata = Path::new(r"C:\Users\demo\AppData\Roaming");
    let user_profile = Path::new(r"C:\Users\demo");

    let paths = build_windows_extra_search_paths(
        Some(appdata),
        Some(user_profile),
        Some(&temp),
        None,
        None,
    );
    let codex_native = programs.join("OpenAI").join("Codex").join("bin");
    let local_bin = user_profile.join(".local\\bin");
    let npm_global = appdata.join("npm");

    let codex_idx = paths
        .iter()
        .position(|p| p == &codex_native)
        .expect("missing codex native dir");
    let local_bin_idx = paths
        .iter()
        .position(|p| p == &local_bin)
        .expect("missing .local\\bin");
    let npm_idx = paths
        .iter()
        .position(|p| p == &npm_global)
        .expect("missing npm global dir");

    assert!(
        codex_idx < npm_idx,
        "codex native dir must precede npm global dir"
    );
    assert!(
        local_bin_idx < npm_idx,
        ".local\\bin must precede npm global dir"
    );

    let _ = std::fs::remove_dir_all(temp);
}
#[test]
fn slower_concurrent_path_probe_does_not_overwrite_a_newer_result() {
    let cache = StdMutex::new(SearchPathsCache::new());
    let fresh = vec![PathBuf::from("fresh")];
    let result = cached_paths(&cache, || {
        assert_eq!(cached_paths(&cache, || fresh.clone()), fresh);
        vec![PathBuf::from("old")]
    });
    assert_eq!(result, fresh);
    assert_eq!(cached_paths(&cache, || panic!("cache miss")), fresh);
}

#[cfg(windows)]
#[tokio::test]
async fn batch_cli_and_its_argument_can_both_have_spaces() {
    let root = std::env::temp_dir().join(format!("ccgui batch {}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("cli tool.cmd");
    std::fs::write(&path, "@echo [%~1]\r\n").unwrap();
    let output = command_for_binary(path.to_str().unwrap())
        .arg("two words")
        .output()
        .await
        .unwrap();
    std::fs::remove_dir_all(root).unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "[two words]"
    );
}

#[test]
fn old_probe_cannot_repopulate_after_clear() {
    let cache = StdMutex::new(SearchPathsCache::new());
    let first = std::sync::Barrier::new(2);
    let resume = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let slow = scope.spawn(|| {
            cached_paths(&cache, || {
                first.wait();
                resume.wait();
                vec![PathBuf::from("stale")]
            })
        });
        first.wait();
        cache.lock().unwrap().invalidate();
        let fresh = cached_paths(&cache, || vec![PathBuf::from("fresh")]);
        resume.wait();
        assert_eq!(slow.join().unwrap(), fresh);
        assert_eq!(cached_paths(&cache, || panic!("unexpected probe")), fresh);
    });
}

#[test]
fn store_alias_requires_app_execution_tag_and_exact_family() {
    let root = Path::new("Program Files");
    let alias = |family: &str, executable: &str| {
        let mut data = vec![0x1b, 0, 0, 0x80, 0, 0, 0, 0, 3, 0, 0, 0];
        let target = root
            .join("WindowsApps/Microsoft.PowerShell_7.5.0.0_x64__8wekyb3d8bbwe")
            .join(executable);
        let payload = format!("{family}\0{family}!PowerShell\0{}\0", target.display());
        data.extend(payload.encode_utf16().flat_map(u16::to_le_bytes));
        let len = (data.len() - 8) as u16;
        data[4..6].copy_from_slice(&len.to_le_bytes());
        data
    };
    let family = "Microsoft.PowerShell_8wekyb3d8bbwe";
    let mut real = alias(family, "pwsh.exe");
    assert!(powershell_alias_data(&real, root));
    assert!(!powershell_alias_data(
        &alias("Microsoft.PowerShell_8wekyb3d8bbwe.fake", "pwsh.exe"),
        root
    ));
    assert!(!powershell_alias_data(&alias(family, "pwsh.cmd"), root));
    assert!(!powershell_alias_data(&real, Path::new("workspace")));
    assert!(!powershell_alias_data(&real[..real.len() - 2], root));
    real[0] = 0;
    assert!(!powershell_alias_data(&real, root));
    assert!(!powershell_alias_data(&[], root));
}

#[cfg(windows)]
#[test]
fn cold_powershell_lookup_uses_zero_npm_probes_and_only_trusted_exes() {
    clear_search_paths_cache();
    NPM_PROBES.with(|count| count.set(0));
    let shells = windows_shell_candidates();
    assert!(shells.last().is_some_and(|p| p.ends_with("cmd.exe")));
    for shell in &shells {
        assert!(shell.is_absolute());
        assert!(["pwsh.exe", "powershell.exe", "cmd.exe"]
            .iter()
            .any(|name| shell.ends_with(name)));
    }
    assert_eq!(preferred_windows_powershell().unwrap(), shells[0]);
    assert_eq!(
        find_cli_binary("pwsh", None),
        shells.iter().find(|s| s.ends_with("pwsh.exe")).cloned()
    );
    assert_eq!(
        find_cli_binary("powershell", None),
        shells
            .iter()
            .find(|s| s.ends_with("powershell.exe"))
            .cloned()
    );
    assert_eq!(find_cli_binary("cmd.exe", None).as_ref(), shells.last());
    NPM_PROBES.with(|count| assert_eq!(count.get(), 0));
}

#[cfg(windows)]
#[test]
fn plugin_path_keeps_the_callers_priority_and_terminal_excludes_the_private_runtime() {
    let first = PathBuf::from(r"C:\Caller\bin");
    let base = std::env::join_paths([first.clone(), PathBuf::from(r"c:\caller\BIN\")]).unwrap();
    let merged = merge_cli_search_path(Some(&base));
    let dirs: Vec<_> = std::env::split_paths(&merged).collect();
    assert_eq!(dirs.first(), Some(&first));
    assert_eq!(dirs.iter().filter(|p| paths_equal(p, &first)).count(), 1);
    let local = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap());
    let private = local.join(r"OpenAI\Codex\bin\abcdef0123456789");
    let path = terminal_search_path(&Default::default(), Some(private.as_os_str())).unwrap();
    assert!(!std::env::split_paths(&path).any(|dir| paths_equal(&dir, &private)));
}

#[cfg(windows)]
#[test]
fn windows_cli_version_and_path_follow_user_native_home_and_override_precedence() {
    use crate::settings::AppSettings;
    let root = std::env::temp_dir().join(format!("ccgui path {}", uuid::Uuid::new_v4()));
    let user = root.join("user");
    let machine = root.join("machine");
    let native = root.join("native");
    let inherited = root.join("inherited");
    let home = root.join("home");
    let custom = root.join("custom");
    for (dir, version) in [
        (&user, "1.0"),
        (&machine, "2.0"),
        (&inherited, "3.0"),
        (&home.join("bin"), "4.0"),
        (&custom, "5.0"),
    ] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("codex.cmd"), format!("@echo {version}\r\n")).unwrap();
    }
    let version = |path: &Path| {
        let output = std::process::Command::new(path)
            .arg("--version")
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    let mut dirs = vec![
        user.clone(),
        machine.clone(),
        native.clone(),
        inherited.clone(),
    ];
    let check_shells = |dirs: &[PathBuf], expected: &str| {
        let path = std::env::join_paths(dirs).unwrap();
        for shell in windows_shell_candidates() {
            let mut command = std::process::Command::new(&shell);
            command.current_dir(&root).env("PATH", &path);
            if shell.ends_with("cmd.exe") {
                command.args(["/d", "/c", "codex --version"]);
            } else {
                command.args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    "codex --version",
                ]);
            }
            let output = command.output().unwrap();
            assert!(output.status.success(), "failed to run codex in {shell:?}");
            assert_eq!(
                String::from_utf8_lossy(&output.stdout).trim(),
                expected,
                "{shell:?}"
            );
        }
    };
    let selected = windows_codex::find(None, dirs.clone()).unwrap();
    assert_eq!(selected, user.join("codex.cmd"));
    assert_eq!(version(&selected), "1.0");
    check_shells(&dirs, "1.0");
    std::fs::remove_file(user.join("codex.cmd")).unwrap();
    let selected = windows_codex::find(None, dirs.clone()).unwrap();
    assert_eq!(selected, machine.join("codex.cmd"));
    assert_eq!(version(&selected), "2.0");
    std::fs::create_dir_all(&native).unwrap();
    // A copied cmd.exe loses its localized .mui resources. Node is
    // the project build runtime and can report its version when renamed.
    let node = which::which("node.exe").expect("Node.js for the CLI fixture");
    let expected = version(&node);
    assert!(expected.starts_with('v'), "{expected}");
    std::fs::copy(&node, native.join("codex.exe")).unwrap();
    prioritize_native(&mut dirs, &[("codex", native.clone())]);
    check_shells(&dirs, &expected);
    let selected = windows_codex::find(None, dirs).unwrap();
    assert_eq!(selected, native.join("codex.exe"));
    assert_eq!(version(&selected), expected);

    let mut settings = AppSettings::default();
    settings.codex_home = Some(home.to_string_lossy().into_owned());
    let check = |settings: &AppSettings, expected: &Path, expected_version: &str| {
        let path = terminal_search_path(settings, Some(inherited.as_os_str())).unwrap();
        let selected = windows_codex::find(None, std::env::split_paths(&path)).unwrap();
        assert!(paths_equal(&selected, expected));
        assert_eq!(version(&selected), expected_version);
    };
    check(&settings, &home.join("bin/codex.cmd"), "4.0");
    settings.bin_overrides.insert(
        "codexBin".into(),
        serde_json::json!(custom.join("codex.cmd")),
    );
    check(&settings, &custom.join("codex.cmd"), "5.0");
    let renamed = custom.join("other.cmd");
    std::fs::rename(custom.join("codex.cmd"), &renamed).unwrap();
    settings
        .bin_overrides
        .insert("codexBin".into(), serde_json::json!(renamed));
    let actual = super::super::engine_bin(&settings, "codex");
    assert!(paths_equal(Path::new(&actual), &renamed));
    assert_eq!(version(Path::new(&actual)), "5.0");
    std::fs::remove_dir_all(root).unwrap();
}
