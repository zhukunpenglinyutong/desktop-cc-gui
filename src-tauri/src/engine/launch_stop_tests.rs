//! Sending and stopping while the fnm links are still being read, with a fake
//! CLI. Each test runs again in a process of its own: the lookup reads
//! process-wide variables, and the CLIs installed on this machine must stay
//! out of reach.

use super::*;
use std::time::{Duration, Instant};
use tauri::Manager;

const ISOLATED: &str = "CCGUI_TEST_ISOLATED_ROOT";
const PATIENCE: Duration = Duration::from_secs(20);

/// Reads one line of input like a CLI would, then answers and exits.
const FAKE_CLI: &str = "@echo off\r\n\
    setlocal enabledelayedexpansion\r\n\
    echo started>>\"%CCGUI_TEST_ISOLATED_ROOT%\\started-%~n0.txt\"\r\n\
    set \"LINE=\"\r\n\
    set /p LINE=\r\n\
    echo(!LINE!>>\"%CCGUI_TEST_ISOLATED_ROOT%\\input-%~n0.txt\"\r\n\
    echo {\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"fake\"}\r\n\
    echo {\"type\":\"result\",\"subtype\":\"success\",\"session_id\":\"fake\",\"result\":\"ok\"}\r\n";

/// True in the isolated process; false in the outer one, once that finished.
fn isolated(test: &str) -> bool {
    if std::env::var_os(ISOLATED).is_some() {
        return true;
    }
    let root = std::env::temp_dir().join(format!("ccgui-launch-stop-{}", uuid::Uuid::new_v4()));
    for dir in [
        "workspace",
        "installation",
        "roaming/npm",
        "local/fnm_multishells",
        "temp",
    ] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    let windows = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            &format!("engine::launch_stop_tests::{test}"),
            "--exact",
            "--nocapture",
        ])
        .env_clear()
        .env("SystemRoot", &windows)
        .env("ComSpec", windows.join("System32").join("cmd.exe"))
        .env("PATH", windows.join("System32"))
        .env("PATHEXT", ".COM;.EXE;.BAT;.CMD")
        .env("TEMP", root.join("temp"))
        .env("TMP", root.join("temp"))
        .env("USERPROFILE", &root)
        .env("APPDATA", root.join("roaming"))
        .env("LOCALAPPDATA", root.join("local"))
        .env("CCGUI_TEST_NO_REGISTRY_PATH", "1")
        .env(ISOLATED, &root)
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    false
}

struct Sender {
    app: tauri::App<tauri::test::MockRuntime>,
    root: PathBuf,
}

impl Sender {
    fn new() -> Self {
        let root = PathBuf::from(std::env::var_os(ISOLATED).unwrap());
        let (app, db) = plan_respond_tests::build_state("launch-stop");
        db.0.lock()
            .execute(
                "INSERT INTO workspaces(id,path,name) VALUES('w',?1,'w')",
                [root.join("workspace").to_string_lossy()],
            )
            .unwrap();
        Self { app, root }
    }

    /// Install the fake CLI where only a link from an old terminal leads.
    fn install_behind_link(&self, name: &str) {
        std::fs::write(
            self.root.join("installation").join(format!("{name}.cmd")),
            FAKE_CLI,
        )
        .unwrap();
        let link = self.links().join("1_1");
        if !link.exists() {
            assert!(std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .arg(&link)
                .arg(self.root.join("installation"))
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap()
                .success());
        }
    }

    fn links(&self) -> PathBuf {
        self.root.join("local").join("fnm_multishells")
    }

    fn send(&self, engine: &str, run: &str) -> tokio::task::JoinHandle<Result<SendResult, String>> {
        let handle = self.app.handle().clone();
        let (engine, run) = (engine.to_string(), run.to_string());
        let workspace = self.root.join("workspace").to_string_lossy().into_owned();
        tokio::spawn(async move {
            send_message_inner(
                &handle.state::<crate::AppState>(),
                engine,
                workspace,
                None,
                format!("hello from {run}"),
                Vec::new(),
                None,
                None,
                None,
                None,
                None,
                None,
                Some(run),
                None,
                None,
            )
            .await
        })
    }

    fn state(&self) -> tauri::State<'_, crate::AppState> {
        self.app.state()
    }

    fn is_live(&self, run: &str) -> bool {
        !self
            .state()
            .processes
            .live_run_ids(&[run.to_string()])
            .is_empty()
    }

    fn recorded(&self, what: &str, name: &str) -> String {
        std::fs::read_to_string(self.root.join(format!("{what}-{name}.txt"))).unwrap_or_default()
    }

    /// Files a launch keeps outside the workspace.
    fn staged_files(&self) -> Vec<PathBuf> {
        fn collect(dir: &Path, staged: bool, out: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                let staged = staged || entry.file_name().to_string_lossy().ends_with("staging");
                if path.is_dir() {
                    collect(&path, staged, out);
                } else if staged {
                    out.push(path);
                }
            }
        }
        let mut out = Vec::new();
        collect(&crate::paths::app_home(), false, &mut out);
        out
    }
}

async fn eventually(what: &str, mut holds: impl FnMut() -> bool) {
    let started = Instant::now();
    while !holds() {
        assert!(
            started.elapsed() < PATIENCE,
            "timed out waiting for: {what}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_one_waiting_send_leaves_the_other_alone() {
    if !isolated("stopping_one_waiting_send_leaves_the_other_alone") {
        return;
    }
    let sender = Sender::new();
    sender.install_behind_link("claude");
    let held = resolve::hold_link_scan(&sender.links());
    let stopped = sender.send("claude", "stopped");
    let kept = sender.send("claude", "kept");
    eventually("both runs reserved", || {
        sender.is_live("stopped") && sender.is_live("kept")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!stopped.is_finished() && !kept.is_finished());

    assert!(interrupt_run(sender.state(), "stopped".into())
        .await
        .unwrap());
    // The scan is still held: the stop itself has to end the send.
    let result = tokio::time::timeout(PATIENCE, stopped)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.err().as_deref(), Some(SEND_CANCELLED));
    assert!(!sender.is_live("stopped"));
    assert!(!kept.is_finished() && sender.is_live("kept"));
    assert_eq!(sender.recorded("started", "claude"), "");

    drop(held);
    let sent = tokio::time::timeout(PATIENCE, kept)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(sent.run_id, "kept");
    eventually("the answer", || !sender.is_live("kept")).await;
    // One start and one message, both from the send that was not stopped.
    assert_eq!(sender.recorded("started", "claude").lines().count(), 1);
    let input = sender.recorded("input", "claude");
    assert!(input.contains("hello from kept"), "{input}");
    assert!(!input.contains("hello from stopped"), "{input}");
    eventually("staged files removed", || sender.staged_files().is_empty()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_known_program_is_sent_to_while_links_are_read() {
    if !isolated("a_known_program_is_sent_to_while_links_are_read") {
        return;
    }
    let sender = Sender::new();
    sender.install_behind_link("codebuddy");
    std::fs::write(sender.root.join("roaming/npm/claude.cmd"), FAKE_CLI).unwrap();
    let _held = resolve::hold_link_scan(&sender.links());
    let sent = tokio::time::timeout(PATIENCE, sender.send("claude", "run")).await;
    sent.unwrap().unwrap().unwrap();
    eventually("the message", || {
        sender
            .recorded("input", "claude")
            .contains("hello from run")
    })
    .await;
}

/// Whatever way an engine talks to its CLI, a stop while its program is still
/// being looked for starts nothing, now or once the search ends.
#[tokio::test(flavor = "multi_thread")]
async fn no_engine_starts_after_a_stop_during_the_search() {
    if !isolated("no_engine_starts_after_a_stop_during_the_search") {
        return;
    }
    let sender = Sender::new();
    let engines = crate::config::ENGINES;
    for engine in &engines {
        sender.install_behind_link(cli_binary_name(engine));
    }
    let held = resolve::hold_link_scan(&sender.links());
    for engine in &engines {
        let send = sender.send(engine, engine);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            !send.is_finished(),
            "{engine}: {:?}",
            send.await.map(|sent| sent.err())
        );
        assert!(
            interrupt_run(sender.state(), engine.to_string())
                .await
                .unwrap(),
            "{engine}"
        );
        let result = tokio::time::timeout(PATIENCE, send).await.unwrap().unwrap();
        assert_eq!(result.err().as_deref(), Some(SEND_CANCELLED), "{engine}");
        assert!(!sender.is_live(engine), "{engine}");
    }
    drop(held);
    eventually("the search result", || {
        resolve::find_known_cli_binary("claude", None).is_some()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    for engine in &engines {
        assert_eq!(
            sender.recorded("started", cli_binary_name(engine)),
            "",
            "{engine}"
        );
    }
    assert_eq!(sender.staged_files(), Vec::<PathBuf>::new());
}

/// Drivers with a transport of their own start the CLI later, in their task.
/// On a single thread that task cannot run before the stop is in place.
#[tokio::test]
async fn no_driver_starts_a_run_stopped_before_it_took_over() {
    if !isolated("no_driver_starts_a_run_stopped_before_it_took_over") {
        return;
    }
    let sender = Sender::new();
    let workspace = sender.root.join("workspace").to_string_lossy().into_owned();
    let state = sender.state();
    let mut driven = Vec::new();
    for engine in crate::config::ENGINES {
        let cli = cli_binary_name(engine);
        std::fs::write(sender.root.join(format!("roaming/npm/{cli}.cmd")), FAKE_CLI).unwrap();
        let own = engine_by_id(engine).unwrap().transport_for(false) == Transport::Own;
        if !own && engine != "omp" {
            continue;
        }
        let launch = prepare_launch(
            LaunchPurpose::Send(&state.db),
            engine,
            &workspace,
            None,
            "hello".into(),
            Vec::new(),
            None,
            None,
            None,
            None,
            None,
            Vec::new(),
            None,
            None,
            None,
            None,
            false,
            false,
            None,
        )
        .unwrap_or_else(|error| panic!("{engine}: {error}"));
        let spec = (engine == "omp").then(|| {
            omp_daemon::OmpDaemonSpec::from_launch(
                launch.bin.clone(),
                &launch.req,
                &launch.built.command,
                Some(launch.search_path.clone()),
            )
            .unwrap()
        });
        assert!(
            launch.bin.starts_with(&*sender.root.to_string_lossy()),
            "{}",
            launch.bin
        );
        let run = format!("driven-{engine}");
        send::hand_to_stopped_driver(&state, engine, &run, launch, spec).unwrap();
        eventually(&format!("{engine} to settle"), || !sender.is_live(&run)).await;
        driven.push(engine);
    }
    assert!(driven.len() >= 7, "{driven:?}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    for engine in driven {
        assert_eq!(
            sender.recorded("started", cli_binary_name(engine)),
            "",
            "{engine}"
        );
    }
}

/// A stop can land between registering the process and writing to it.
#[tokio::test]
async fn a_stopped_run_never_gets_its_message() {
    for keep_open in [false, true] {
        for stopped in [false, true] {
            let mut child = tokio::process::Command::new("findstr")
                .arg("^")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let kept = spawn_stdin_writer(
                &mut child,
                Some("hello".into()),
                keep_open,
                Arc::new(std::sync::atomic::AtomicBool::new(stopped)),
            );
            assert_eq!(kept.is_some(), keep_open);
            tokio::time::sleep(Duration::from_millis(200)).await;
            if let Some(stdin) = kept {
                stdin.lock().await.take();
            }
            let output = tokio::time::timeout(PATIENCE, child.wait_with_output())
                .await
                .expect("stdin closed")
                .unwrap();
            let received = String::from_utf8_lossy(&output.stdout).trim().to_string();
            assert_eq!(
                received,
                if stopped { "" } else { "hello" },
                "keep_open={keep_open}"
            );
        }
    }
}
