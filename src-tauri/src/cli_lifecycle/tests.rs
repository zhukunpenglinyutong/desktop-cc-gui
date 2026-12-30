use super::*;
use std::sync::Arc;
use tokio::time::timeout;

#[cfg(unix)]
#[tokio::test]
async fn version_probe_distinguishes_missing_failed_and_healthy_programs() {
    let absent = format!("no-codex-{}", uuid::Uuid::new_v4());
    assert_eq!(
        probe_local_version("codex", &absent).await.error,
        Some("notFound")
    );
    let dir = std::env::temp_dir().join(&absent);
    std::fs::create_dir(&dir).unwrap();
    let bin = dir.join("codex");
    let path = bin.to_str().unwrap();
    std::fs::write(&bin, "#!/bin/sh\necho broken\nexit 1\n").unwrap();
    assert_eq!(
        probe_local_version("codex", path).await.error,
        Some("launchFailed")
    );
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(
        probe_local_version("codex", path).await.error,
        Some("versionFailed")
    );
    std::fs::write(&bin, "#!/bin/sh\necho codex-cli 0.180.0-alpha.5.1\n").unwrap();
    let valid = probe_local_version("codex", path).await;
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
fn local_versions_accept_only_the_selected_engine_banner() {
    assert_eq!(
        parse_version("claude", "2.1.228 (Claude Code)"),
        Some(Version::new(2, 1, 228))
    );
    assert_eq!(parse_version("pi", "v1.2.3"), Some(Version::new(1, 2, 3)));
    assert_eq!(parse_version("pi", "1.2"), Some(Version::new(1, 2, 0)));
    for bad in [
        "no digits",
        "codex-cli 1.0.0",
        "1.2 (Claude Code)",
        "pi 01.0",
        "pi 1.2\n9.9",
    ] {
        assert_eq!(parse_version("pi", bad), None);
    }
}

#[test]
fn dsh_prerelease_round_trip() {
    let versions = ["0.4.0-rc.1", "0.4.0-rc.2", "0.4.0-rc.10", "0.4.0"];
    let prefix = fixture();
    let package = npm_package("dsh").unwrap();
    let probe = |version: &str| CliProbe {
        installed: true,
        version: Some(format!("dsh version {version}")),
        error: None,
    };
    for pair in versions.windows(2) {
        let lower = registry_version(pair[0]).expect("exact registry prerelease");
        let higher = registry_version(pair[1]).expect("exact registry target");
        assert!(lower.cmp_precedence(&higher).is_lt());
        assert_eq!(
            parse_version("dsh", &format!("DSH v{}", pair[0])),
            Some(lower)
        );
        let argv = npm_install_argv("npm", &prefix, package, pair[1]).unwrap();
        assert_eq!(
            argv.last().unwrap(),
            &format!("@deepseek-ai/dsh@{}", pair[1])
        );
        assert_eq!(
            verify_version("dsh", probe(pair[0]), Some(pair[1])).unwrap_err(),
            VERSION_MISMATCH
        );
        assert!(verify_version("dsh", probe(pair[1]), Some(pair[0])).is_ok());
    }
    let target = Some("0.4.0-rc.2+build.9");
    let (_, order) = compare_probe("dsh", probe("0.4.0-rc.2+build.1"), target).unwrap();
    assert!(order.is_eq());
    assert!(verify_version("dsh", probe("0.4.0-rc.2"), target).is_ok());
    for bad in [
        "00.4.0",
        "0.04.0",
        "0.4.00",
        "0.4.0-rc.02",
        "0.4.0-rc..2",
        "0.4.0-",
        "0.4.0+",
        "0.4.0-rc.2\n0.4.0",
        "0.4.0\n",
        "rc.2",
        "0.4",
        "v0.4.0",
        "latest",
        "^0.4.0",
        "0.4.0 --force",
    ] {
        assert!(registry_version(bad).is_none(), "{bad}");
        assert_eq!(
            npm_install_argv("npm", &prefix, package, bad).unwrap_err(),
            VERIFY_FAILED
        );
    }
    assert!(parse_version("dsh", "dsh 0.4.0-rc.01").is_none());
    assert!(single_line("0.4.0\n\n").is_none());
    std::fs::remove_dir_all(prefix).unwrap();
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

/// All spawned test programs live in a disposable directory. No global
/// packages or real installers are invoked.
fn test_program(root: &Path, name: &str, windows: &str, unix: &str) -> String {
    let path = root.join(if cfg!(windows) {
        format!("{name}.cmd")
    } else {
        name.to_owned()
    });
    std::fs::write(&path, if cfg!(windows) { windows } else { unix }).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    path.to_str().unwrap().to_owned()
}

fn version_program(root: &Path, engine: &str, line: &str) -> String {
    test_program(
        root,
        engine,
        &format!("@echo {line}\r\n"),
        &format!("#!/bin/sh\necho '{line}'\n"),
    )
}

// Product, actual command, local banner, managed npm distribution. Keep the
// expected names independent of the resolver and the lifecycle tables.
const CLI_MATRIX: &[(&str, &str, &str, Option<&str>)] = &[
    (
        "claude",
        "claude",
        "1.2.3 (Claude Code)",
        Some("@anthropic-ai/claude-code"),
    ),
    ("codex", "codex", "codex-cli 1.2.3", Some("@openai/codex")),
    ("opencode", "opencode", "1.2.3", Some("opencode-ai")),
    (
        "pi",
        "pi",
        "pi v1.2.3",
        Some("@earendil-works/pi-coding-agent"),
    ),
    ("omp", "omp", "omp 1.2.3", Some("@oh-my-pi/pi-coding-agent")),
    (
        "kimi",
        "kimi",
        "Kimi Code CLI 1.2.3",
        Some("@moonshot-ai/kimi-code"),
    ),
    ("minimax", "mcode", "mcode 1.2.3", None),
    ("qoder", "qodercli", "qodercli 1.2.3", None),
    ("qoder-cn", "qoderclicn", "qoderclicn 1.2.3", None),
    ("grok", "grok", "grok 1.2.3", None),
    ("codebuddy", "codebuddy", "CodeBuddy Code v1.2.3", None),
    ("dsh", "dsh", "dsh version 1.2.3", Some("@deepseek-ai/dsh")),
    ("agy", "agy", "agy 1.2.3", None),
];

#[tokio::test]
async fn cross_cli_channels_packages_and_confirmation_matrix() {
    let root = fixture();
    let server = Default::default();
    let ids: std::collections::BTreeSet<_> = CLI_MATRIX.iter().map(|row| row.0).collect();
    assert_eq!(ids, crate::config::ENGINES.into_iter().collect());
    for &(engine, name, _, package) in CLI_MATRIX {
        assert_eq!(crate::engine::cli_binary_name(engine), name);
        assert_eq!(npm_package(engine), package);
        let fresh = match engine {
            "claude" | "codex" => Some("native"),
            _ => package.map(|_| "npm"),
        };
        assert_eq!(source(engine, None).kind(), fresh, "{engine}");
        for (dir, suffix) in [
            ("pnpm", ".cmd"),
            (".bun/bin", ""),
            ("brew/Cellar/tools/bin", ""),
            ("WinGet/Links", ".exe"),
            ("custom", ".ps1"),
        ] {
            let dir = root.join(dir);
            std::fs::create_dir_all(&dir).unwrap();
            let bin = dir.join(format!("{name}{suffix}"));
            if let (".cmd", Some(pkg)) = (suffix, package) {
                // Even a matching package next to a pnpm launcher does
                // not authorize updating it through npm.
                npm_fixture(&dir, engine);
                std::fs::write(
                    &bin,
                    format!(r#"node "%~dp0global/5/node_modules/{pkg}/cli.js" %*"#),
                )
                .unwrap();
            } else {
                std::fs::write(&bin, "external CLI").unwrap();
            }
            assert_eq!(
                source(engine, bin.to_str()).kind(),
                package.map(|_| "manual"),
                "{engine} in {}",
                dir.display()
            );
        }
        let Some(package) = package else {
            for path in [None, Some(root.join(name).to_string_lossy().into_owned())] {
                let selected = Selection {
                    source: source(engine, path.as_deref()),
                    path,
                    npm: None,
                };
                let plan = plan_for_selection(engine.into(), &selected, &server, |_| async {
                    panic!("unmanaged CLI queried a native release")
                })
                .await
                .unwrap();
                assert!(!plan.can_run && plan.expected.command.is_empty());
                assert_eq!(plan.expected.kind, "none");
                assert!(plan.terminal_command.is_none() && plan.manual_command.is_empty());
                assert_eq!(plan.validate(&plan.expected, false).unwrap_err(), MANUAL);
            }
            continue;
        };
        let npm = test_program(
            &root,
            "mock-npm",
            &format!(
                "@echo off\r\n\
                 if \"%~1 %~2 %~3\"==\"view {package} version\" (echo 2.0.0&exit /b 0)\r\n\
                 if \"%~1 %~2\"==\"prefix -g\" (echo %~dp0.&exit /b 0)\r\n\
                 exit /b 2\r\n"
            ),
            &format!(
                "#!/bin/sh\ncase \"$*\" in\n\
                 'view {package} version') echo 2.0.0;;\n\
                 'prefix -g') dirname \"$0\";;\n\
                 *) exit 2;;\nesac\n"
            ),
        );
        let shim = npm_fixture(&root, engine);
        let selected = Selection {
            source: source(engine, shim.to_str()),
            path: Some(shim.to_string_lossy().into_owned()),
            npm: Some(npm.clone()),
        };
        let plan = plan_for_selection(engine.into(), &selected, &server, |_| async {
            panic!("npm upgrade queried a native release")
        })
        .await
        .unwrap();
        assert!(plan.can_run && plan.terminal_command.is_none(), "{engine}");
        assert_eq!(plan.expected.action, "update");
        assert_eq!(
            &plan.expected.command[1..5],
            ["install", "-g", "--prefix", root.to_str().unwrap()]
        );
        assert_eq!(
            plan.expected.command.last().unwrap(),
            &format!("{package}@2.0.0")
        );
        assert!(plan.validate(&plan.expected, false).is_ok());
        assert_eq!(plan.validate(&plan.expected, true).unwrap_err(), CHANGED);
        if fresh == Some("npm") {
            let missing = Selection {
                source: source(engine, None),
                path: None,
                npm: Some(npm),
            };
            let install = plan_for_selection(engine.into(), &missing, &server, |_| async {
                panic!("npm install queried a native release")
            })
            .await
            .unwrap();
            assert_eq!(install.expected.action, "install");
            assert_eq!(
                install.expected.command.last(),
                plan.expected.command.last()
            );
            #[cfg(unix)]
            {
                std::fs::create_dir_all(root.join("bin")).unwrap();
                std::fs::write(root.join("bin").join(name), "").unwrap();
            }
            assert_eq!(install.require_pending().await.unwrap_err(), CHANGED);
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn cross_cli_probes_require_success_and_clean_one_colored_banner() {
    let root = fixture();
    for &(engine, name, banner, package) in CLI_MATRIX {
        let line = format!("\x1b[1;32m{banner}\x1b[0m");
        let path = test_program(
            &root,
            name,
            &format!("@if not \"%~1\"==\"--version\" exit /b 2\r\n@echo {line}\r\n"),
            &format!("#!/bin/sh\n[ \"$1\" = --version ] || exit 2\nprintf '%s\\n' '{line}'\n"),
        );
        let selected = Selection {
            source: source(engine, Some(&path)),
            path: Some(path.clone()),
            npm: None,
        };
        let status = status_for_selection(engine.into(), selected, |_| async {
            panic!("local CLI probe queried a native release")
        })
        .await;
        assert_eq!(status.local_version.as_deref(), Some(banner), "{engine}");
        assert_eq!(status.probe_error, None);
        test_program(
            &root,
            name,
            &format!("@echo {line} 1>&2\r\n"),
            &format!("#!/bin/sh\nprintf '%s\\n' '{line}' >&2\n"),
        );
        let probe = probe_local_version(engine, &path).await;
        assert_eq!(probe.version.as_deref(), Some(banner), "{engine} stderr");
        if package.is_some() {
            assert_eq!(
                verify_version(engine, probe, Some("1.2.3")).unwrap(),
                banner
            );
        }
        test_program(
            &root,
            name,
            "@echo 9.9.9\r\n@exit /b 7\r\n",
            "#!/bin/sh\necho 9.9.9\nexit 7\n",
        );
        let failed = probe_local_version(engine, &path).await;
        assert!(failed.installed);
        assert_eq!(failed.error, Some("versionFailed"));
        assert!(failed.version.is_none(), "{engine} exposed a failed probe");
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn cross_cli_first_install_guards_all_generated_launchers() {
    let prefix = fixture();
    let npm = version_program(&prefix, "fixture-npm", "2.0.0");
    let selected = Selection {
        source: Source::Npm(Some(prefix.clone())),
        path: None,
        npm: Some(npm),
    };
    let plan = plan_for_selection("pi".into(), &selected, &Default::default(), |_| async {
        None
    })
    .await
    .unwrap();
    plan.require_pending().await.unwrap();
    #[cfg(windows)]
    let entries = ["pi.ps1", "pi", "pi.cmd", "pi.exe", "pi.bat", "pi.com"];
    #[cfg(unix)]
    let entries = ["bin/pi"];
    for name in entries {
        let entry = prefix.join(name);
        std::fs::create_dir_all(entry.parent().unwrap()).unwrap();
        std::fs::write(&entry, "").unwrap();
        assert_eq!(plan.require_pending().await.unwrap_err(), CHANGED, "{name}");
        std::fs::remove_file(entry).unwrap();
    }
    std::fs::remove_dir_all(prefix).unwrap();
}

#[test]
fn cross_cli_version_noise_never_becomes_a_target() {
    for text in [
        "\x1b[2K1.2.3",
        "1.2.3\x1b[",
        "\x1b[31m\x1b[0m",
        "1.2.3\r2.0.0",
        "1.2.3\n\n",
    ] {
        assert!(version_line(text).is_none(), "{text:?}");
    }
    for &(id, _, banner, _) in CLI_MATRIX {
        for &(other, _, _, _) in CLI_MATRIX {
            if other != id && banner != "1.2.3" {
                assert!(
                    parse_version(other, banner).is_none(),
                    "{other} accepted {banner}"
                );
            }
        }
        assert_eq!(parse_version(id, banner), Some(Version::new(1, 2, 3)));
    }
    assert!(registry_version("\x1b[31m1.2.3\x1b[0m").is_none());
}

#[tokio::test]
async fn cross_cli_registry_requires_a_successful_single_version() {
    let root = fixture();
    for (stdout, exit, expected) in [
        ("\x1b[32m2.0.0-rc.1\x1b[0m", 0, Some("2.0.0-rc.1")),
        ("2.0.0", 1, None),
        ("update available 2.0.0", 0, None),
        ("1.0.0 2.0.0", 0, None),
    ] {
        let npm = test_program(
            &root,
            "registry",
            &format!("@echo {stdout}\r\n@exit /b {exit}\r\n"),
            &format!("#!/bin/sh\necho '{stdout}'\nexit {exit}\n"),
        );
        let selected = Selection {
            path: None,
            source: Source::Npm(None),
            npm: Some(npm),
        };
        assert_eq!(
            latest_version("dsh", &selected, |_| async { None })
                .await
                .as_deref(),
            expected
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn sparse_path_finds_interpreter_in_all_cli_children() {
    // Re-enter just this test in a fresh process. The resolver cache and
    // inherited PATH must be isolated even when other tests run in parallel.
    const CHILD: &str = "CCGUI_TEST_SPARSE_HOME";
    let Some(home) = std::env::var_os(CHILD).map(PathBuf::from) else {
        let home = fixture();
        let scripts = home.join("scripts");
        std::fs::create_dir(&scripts).unwrap();
        let result = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "cli_lifecycle::tests::sparse_path_finds_interpreter_in_all_cli_children",
            ])
            .env(CHILD, &home)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("PATH", &scripts)
            .env("NPM_CONFIG_PREFIX", home.join("prefix"))
            .env("npm_config_cache", home.join("cache"))
            .output()
            .await
            .unwrap();
        std::fs::remove_dir_all(home).unwrap();
        let output = String::from_utf8_lossy(&result.stdout);
        assert!(
            result.status.success() && output.contains("1 passed"),
            "{output}"
        );
        return;
    };

    let scripts = home.join("scripts");
    let runtime = home.join(".local/bin");
    std::fs::create_dir_all(&runtime).unwrap();
    // A unique interpreter name rules out any system or registry fallback.
    let name = format!("runtime-{}", uuid::Uuid::new_v4());
    test_program(&runtime, &name,
        "@echo off\r\nif \"%~1\"==\"--version\" (echo 1.0.0&exit /b 0)\r\nif \"%~1\"==\"view\" (echo 2.0.0&exit /b 0)\r\nif \"%~1\"==\"prefix\" (echo local-prefix&exit /b 0)\r\nif \"%~1\"==\"install\" exit /b 0\r\nexit /b 1\r\n",
        "#!/bin/sh\ncase \"$2\" in\n--version) echo 1.0.0;;\nview) echo 2.0.0;;\nprefix) echo local-prefix;;\ninstall) exit 0;;\n*) exit 1;;\nesac\n",
    );
    let shim = test_program(
        &scripts,
        "shim",
        &format!("@{name}.cmd %*\r\n"),
        &format!("#!/usr/bin/env {name}\n"),
    );
    let control = command_for_binary(&shim)
        .arg("--version")
        .output()
        .await
        .unwrap();
    assert!(!control.status.success());
    let probe = probe_local_version("dsh", &shim).await;
    assert_eq!(probe.error, None);
    assert_eq!(probe.version.as_deref(), Some("1.0.0"));
    assert_eq!(
        npm_value(&shim, &["view", "pkg", "version"])
            .await
            .as_deref(),
        Some("2.0.0")
    );
    assert_eq!(
        npm_value(&shim, &["prefix", "-g"]).await.as_deref(),
        Some("local-prefix")
    );
    struct Sink;
    impl crate::event_sink::Emit for Sink {
        fn emit_json(&self, _: &str, _: &str) {}
    }
    let reporter = ProgressReporter::new(
        crate::event_sink::BroadcastEmit::new(Arc::new(Sink)),
        "test".into(),
        "dsh".into(),
    );
    let argv = npm_install_argv(&shim, &home, npm_package("dsh").unwrap(), "2.0.0").unwrap();
    let mut command = npm_install_command(&argv).await.unwrap();
    run_npm_install(&mut command, &reporter).await.unwrap();
    assert!(std::env::var_os("PATH").as_deref() == Some(scripts.as_os_str()));
}

#[tokio::test]
async fn stale_pi_confirmation_never_installs_older_target() {
    use std::cell::Cell;

    let root = fixture();
    let server = Default::default();
    let selected = Selection {
        path: Some(version_program(&root, "pi", "pi 1.0")),
        source: Source::Npm(Some(root.clone())),
        npm: Some(version_program(&root, "test-npm", "2.0.0")),
    };
    let rebuild = || {
        plan_for_selection("pi".into(), &selected, &server, |_| async {
            panic!("npm must not read native release metadata")
        })
    };
    let expected = rebuild().await.unwrap().expected;
    assert_eq!(expected.target_version.as_deref(), Some("2.0.0"));
    assert_eq!(
        expected.command.last().unwrap(),
        "@earendil-works/pi-coding-agent@2.0.0"
    );
    let never_start = |_, _| async {
        panic!("stale plan reached service stop, PTY binding or installation");
        #[allow(unreachable_code)]
        Ok(())
    };
    for (line, error) in [
        ("pi 3.0", CHANGED),
        ("pi 2.0.0", CHANGED),
        ("pi 2.0.0+build.1", CHANGED),
        ("unknown", VERIFY_FAILED),
        ("codex-cli 1.0", VERIFY_FAILED),
    ] {
        version_program(&root, "pi", line);
        assert_eq!(
            run_confirmed("pi", &expected, None, rebuild(), never_start)
                .await
                .unwrap_err(),
            error
        );
    }
    test_program(
        &root,
        "pi",
        "@echo 1.0\r\n@exit /b 1\r\n",
        "#!/bin/sh\necho 1.0\nexit 1\n",
    );
    assert_eq!(
        run_confirmed("pi", &expected, None, rebuild(), never_start)
            .await
            .unwrap_err(),
        VERIFY_FAILED
    );

    // Both confirmations were made at 1.0. The second rebuild must wait
    // until the first installer has replaced the same entry and verified it.
    version_program(&root, "pi", "pi 1.0");
    let starts = &Cell::new(0);
    let directory = &root;
    let submit = || {
        run_confirmed("pi", &expected, None, rebuild(), |plan, _| async move {
            starts.set(starts.get() + 1);
            tokio::task::yield_now().await;
            let bin = version_program(directory, "pi", "pi 2.0");
            verify_version(
                "pi",
                probe_local_version("pi", &bin).await,
                plan.expected.target_version.as_deref(),
            )
        })
    };
    let (a, b) = tokio::join!(submit(), submit());
    assert_eq!(starts.get(), 1);
    assert!(matches!((a,b), (Ok(_), Err(e)) | (Err(e), Ok(_)) if e == CHANGED));
    std::fs::remove_dir_all(root).unwrap();
}

fn native_metadata(url: String) -> std::future::Ready<Option<Vec<u8>>> {
    let bytes = if url == format!("{CLAUDE_RELEASES}/latest") {
        b"2.0.0\n".to_vec()
    } else if url == format!("{CLAUDE_RELEASES}/2.0.0/manifest.json") {
        serde_json::to_vec(&serde_json::json!({
            "version": "2.0.0",
            "platforms": { (native_artifact("claude").unwrap()): {
                "binary": format!("claude{}", std::env::consts::EXE_SUFFIX),
                "size": 1, "checksum": "a".repeat(64)
            }}
        }))
        .unwrap()
    } else {
        assert_eq!(url, CODEX_LATEST);
        let target = match std::env::consts::OS {
            "windows" => "pc-windows-msvc",
            "macos" => "apple-darwin",
            "linux" => "unknown-linux-musl",
            _ => unreachable!(),
        };
        let asset = format!("codex-package-{}-{target}.tar.gz", std::env::consts::ARCH);
        serde_json::to_vec(&serde_json::json!({
            "tag_name": "rust-v2.0.0", "draft": false, "prerelease": false,
            "assets": [{
                "name": asset, "size": 1,
                "browser_download_url": format!("https://github.com/openai/codex/releases/download/rust-v2.0.0/{asset}")
            }]
        })).unwrap()
    };
    std::future::ready(Some(bytes))
}

#[tokio::test]
async fn native_plan_works_without_npm() {
    let root = fixture();
    let server = Default::default();
    let failing_npm = test_program(&root, "test-npm", "@exit /b 1\r\n", "#!/bin/sh\nexit 1\n");
    for engine in ["claude", "codex"] {
        for installed in [false, true] {
            let path = installed.then(|| version_program(&root, engine, "1.0.0"));
            let mut selected = Selection {
                source: Source::Native(
                    path.as_ref()
                        .map(PathBuf::from)
                        .unwrap_or_else(|| root.join(engine)),
                ),
                path,
                npm: None,
            };
            let plan = plan_for_selection(engine.into(), &selected, &server, native_metadata)
                .await
                .unwrap();
            assert!(plan.can_run && plan.blockers.is_empty());
            assert_eq!(plan.expected.kind, "native");
            assert_eq!(
                plan.expected.action,
                if installed { "update" } else { "install" }
            );
            assert_eq!(plan.expected.target_version.as_deref(), Some("2.0.0"));
            assert_eq!(plan.terminal_command.as_ref(), Some(&plan.manual_command));
            assert!(plan.validate(&plan.expected, true).is_ok());
            assert_eq!(plan.validate(&plan.expected, false).unwrap_err(), CHANGED);
            selected.npm = Some(failing_npm.clone());
            let rebuilt = plan_for_selection(engine.into(), &selected, &server, native_metadata)
                .await
                .unwrap();
            assert_eq!(plan.expected, rebuilt.expected);
            let status = status_for_selection(engine.into(), selected, native_metadata).await;
            assert_eq!(status.latest_version.as_deref(), Some("2.0.0"));
            assert_eq!(status.installed, installed);
            assert_eq!(status.update_available, installed);
            let tab = InstallTab {
                id: "reserved".into(),
                instance_id: "original".into(),
            };
            let never_bind = |_, _| async {
                panic!("must not bind a reserved tab");
                #[allow(unreachable_code)]
                Ok(())
            };
            // A newly present entry or a newer version invalidates the tab
            // before it can be bound to the official installer.
            std::fs::write(
                match &rebuilt.destination {
                    Source::Native(entry) => entry,
                    _ => unreachable!(),
                },
                "",
            )
            .unwrap();
            if installed {
                version_program(&root, engine, "3.0.0");
            }
            let result = run_confirmed(
                engine,
                &plan.expected,
                Some(tab.clone()),
                async { Ok(rebuilt) },
                never_bind,
            )
            .await;
            assert_eq!(result.unwrap_err(), CHANGED);
            if installed {
                version_program(&root, engine, "unknown");
                let expected = plan.expected.clone();
                let result =
                    run_confirmed(engine, &expected, Some(tab), async { Ok(plan) }, never_bind)
                        .await;
                assert_eq!(result.unwrap_err(), CHANGED);
            }
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn native_metadata_failure_keeps_manual_command() {
    let server = Default::default();
    for engine in ["claude", "codex"] {
        let entry = native_entry(engine).unwrap();
        for installed in [false, true] {
            let selected = Selection {
                path: installed.then(|| entry.to_string_lossy().into_owned()),
                source: Source::Native(entry.clone()),
                npm: None,
            };
            for response in [
                None,
                Some("not a version"),
                Some("1.2.3\n3.2.1"),
                Some("{}"),
            ] {
                let plan = plan_for_selection(engine.into(), &selected, &server, |_| {
                    std::future::ready(response.map(|s| s.as_bytes().to_vec()))
                })
                .await
                .unwrap();
                assert_eq!(plan.expected.kind, "manual");
                assert_eq!(
                    plan.expected.action,
                    if installed { "update" } else { "install" }
                );
                assert_eq!(plan.expected.selected_path, selected.path);
                assert!(plan.expected.target_version.is_none() && plan.expected.command.is_empty());
                assert!(!plan.expected.will_stop_idle && !plan.can_run);
                assert!(plan.terminal_command.is_none());
                let urls = installer_urls(engine);
                assert!(plan
                    .manual_command
                    .contains(if cfg!(windows) { urls.1 } else { urls.0 }));
                assert_eq!(plan.blockers, [NATIVE_UNAVAILABLE]);
                assert_eq!(plan.validate(&plan.expected, false).unwrap_err(), MANUAL);
                let mut forced = plan.expected.clone();
                forced.kind = "native".into();
                forced.target_version = Some("2.0.0".into());
                assert_eq!(plan.validate(&forced, true).unwrap_err(), CHANGED);
            }
        }
    }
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
    let mut command = npm_command(&argv[0]).await.unwrap();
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
fn cross_cli_copied_npm_command_preserves_argv_and_exit_in_windows_shells() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let root = fixture();
    let prefix = root.join("O'Neil Tools");
    std::fs::create_dir(&prefix).unwrap();
    // Like npm.cmd, forward %* to Node. Batch positional parameters split
    // on '=' and cannot tell us which options actually reached the CLI.
    std::fs::write(
        prefix.join("args.cjs"),
        "console.log('mock-argv ' + JSON.stringify(process.argv.slice(2))); process.exitCode = 7;",
    )
    .unwrap();
    let npm = test_program(
        &prefix,
        "mock-npm",
        "@node \"%~dp0args.cjs\" %*\r\n@exit /b %ERRORLEVEL%\r\n",
        "",
    );
    let argv = npm_install_argv(&npm, &prefix, "opencode-ai", "1.2.3").unwrap();
    let mut shells = resolve::windows_shell_candidates();
    // Git for Windows is optional. When installed, exercise its real MSYS
    // argument conversion in addition to the Windows shells above.
    if let Some(bash) = which::which("git.exe")
        .ok()
        .and_then(|git| Some(git.parent()?.parent()?.join("bin/bash.exe")))
        .filter(|path| path.is_file())
    {
        shells.push(bash);
    }
    assert!(!shells.is_empty());
    for shell in shells {
        let kind = shell_kind(shell.to_str().unwrap());
        let line = manual_invocation(&argv, kind).unwrap();
        let mut command = Command::new(&shell);
        command.current_dir(&root);
        let result = match kind {
            ShellKind::PowerShell => command
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    &format!("{line}; exit $LASTEXITCODE"),
                ])
                .output()
                .unwrap(),
            ShellKind::Cmd => {
                let mut child = command
                    .args(["/d", "/q"])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap();
                writeln!(child.stdin.take().unwrap(), "{line}\r\nexit %ERRORLEVEL%\r").unwrap();
                child.wait_with_output().unwrap()
            }
            ShellKind::Posix => command
                .args(["--noprofile", "--norc", "-c", &line])
                .output()
                .unwrap(),
            _ => unreachable!(),
        };
        assert_eq!(result.status.code(), Some(7), "{kind:?}");
        let text = String::from_utf8_lossy(&result.stdout);
        let args: Vec<String> = text
            .lines()
            .find_map(|line| line.split_once("mock-argv "))
            .and_then(|(_, json)| serde_json::from_str(json).ok())
            .expect("fixture must report its argument vector");
        assert_eq!(&args[..3], &argv[1..4], "{kind:?}");
        assert!(same_path(Path::new(&args[3]), &prefix), "{kind:?}");
        assert_eq!(&args[4..], &argv[5..], "{kind:?}");
    }
    std::fs::remove_dir_all(root).unwrap();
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
    std::fs::write(
        root.join("node_modules/opencode-ai/package.json"),
        r#"{"name":"opencode-ai","bin":"cli.js"}"#,
    )
    .unwrap();
    assert_eq!(source("opencode", shim.to_str()), Source::Manual);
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
            verify_version("codex", probe(line), target).unwrap_err(),
            VERIFY_FAILED
        );
    }
    assert!(registry_version("01.2.3").is_none());
    for line in ["v1.2.2", "codex-cli 1.2.3-alpha.5"] {
        assert_eq!(
            verify_version("codex", probe(line), target).unwrap_err(),
            VERSION_MISMATCH
        );
    }
    for line in ["v1.2.3", "1.2.4 (Claude Code)"] {
        assert_eq!(verify_version("claude", probe(line), target).unwrap(), line);
    }
    let failed = CliProbe {
        error: Some("versionFailed"),
        ..probe("1.2.3")
    };
    assert_eq!(
        verify_version("codex", failed, target).unwrap_err(),
        VERIFY_FAILED
    );
    assert_eq!(
        verify_version("codex", probe("error 404"), target).unwrap_err(),
        VERIFY_FAILED
    );
    assert_eq!(
        verify_version("codex", probe("1.2.3"), None).unwrap_err(),
        VERIFY_FAILED
    );
    assert_eq!(
        verify_version("codex", probe("1.2.3"), Some("latest")).unwrap_err(),
        VERIFY_FAILED
    );
}
