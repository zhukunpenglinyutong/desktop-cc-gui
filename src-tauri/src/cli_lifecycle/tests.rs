use super::*;
use std::sync::Arc;
use tokio::time::timeout;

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
