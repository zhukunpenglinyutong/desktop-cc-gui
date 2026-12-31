use super::*;

/// Fake ACP daemon that mimics OMP's real transcript behavior:
/// - `session/resume` reads the session file and remembers its last entry
///   id as the in-memory leaf.
/// - `session/close` (and graceful stdin EOF) appends a `custom` /
///   `session_exit` record whose `parentId` is that in-memory leaf.
/// - Hard kill (`SIGKILL` / `TerminateProcess`) exits without writing.
const FAKE_ACP_JS: &str = r#"
const fs = require("fs");
const readline = require("readline");
const file = process.env.FAKE_OMP_SESSION_FILE;
const logFile = process.env.FAKE_OMP_RPC_LOG;
const leaves = new Map();

function readLeaf() {
  const lines = fs.readFileSync(file, "utf8").split(/\r?\n/).filter(Boolean);
  let leaf = null;
  for (const line of lines) {
    const obj = JSON.parse(line);
    if (obj.type !== "session" && obj.id) leaf = obj.id;
  }
  return leaf;
}

function appendExit(sid) {
  const leaf = leaves.get(sid);
  if (!leaf) return;
  leaves.delete(sid);
  const rec = {
    type: "custom",
    customType: "session_exit",
    id: "exit-" + Date.now() + "-" + Math.random().toString(16).slice(2, 8),
    parentId: leaf,
  };
  fs.appendFileSync(file, JSON.stringify(rec) + "\n");
}

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on("line", (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (logFile && msg.method) fs.appendFileSync(logFile, msg.method + "\n");
  if (msg.method === "initialize") {
    process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { protocolVersion: 1 } }) + "\n");
  } else if (msg.method === "session/resume") {
    leaves.set(msg.params.sessionId, readLeaf());
    process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { configOptions: [] } }) + "\n");
  } else if (msg.method === "session/prompt" && process.env.FAKE_OMP_ASK) {
    global.promptId = msg.id;
    process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: 700, method: "session/request_permission",
      params: { sessionId: msg.params.sessionId, options: [{ optionId: "once", name: "Allow", kind: "allow_once" }] } }) + "\n");
  } else if (msg.id === 700 && msg.result) {
    fs.appendFileSync(logFile, "permission-reply\n");
    process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: global.promptId, result: { stopReason: "end_turn" } }) + "\n");
  } else if (msg.method === "session/close") {
    if (fs.existsSync(logFile + ".busy")) {
      process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, error: { code: -32000, message: "busy" } }) + "\n");
      return;
    }
    appendExit(msg.params.sessionId);
    process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: {} }) + "\n");
  } else if (msg.id !== undefined) {
    process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: {} }) + "\n");
  }
});
rl.on("close", () => {
  for (const sid of Array.from(leaves.keys())) appendExit(sid);
});
"#;

fn find_node() -> PathBuf {
    let names: &[&str] = if cfg!(windows) {
        &["node.exe", "node"]
    } else {
        &["node"]
    };
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            for name in names {
                let cand = dir.join(name);
                if cand.is_file() {
                    return cand;
                }
            }
        }
    }
    panic!("node executable not found on PATH for fake ACP daemon test");
}

fn write_fake_acp_bin(dir: &Path) -> String {
    let script = dir.join("fake-acp.cjs");
    std::fs::write(&script, FAKE_ACP_JS).unwrap();
    let node = find_node();
    #[cfg(windows)]
    {
        let cmd = dir.join("fake-omp.cmd");
        std::fs::write(
            &cmd,
            format!(
                "@echo off\r\n\"{}\" \"{}\" %*\r\n",
                node.display(),
                script.display()
            ),
        )
        .unwrap();
        cmd.to_string_lossy().into_owned()
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let sh = dir.join("fake-omp");
        std::fs::write(
            &sh,
            format!(
                "#!/bin/sh\nexec \"{}\" \"{}\" \"$@\"\n",
                node.display(),
                script.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&sh, std::fs::Permissions::from_mode(0o755)).unwrap();
        sh.to_string_lossy().into_owned()
    }
}

fn orphan_parent_ids(path: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(path).unwrap();
    let mut ids = HashSet::new();
    let mut parents = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let v: Value = serde_json::from_str(line).unwrap();
        if v.get("type").and_then(Value::as_str) == Some("session") {
            continue;
        }
        if let Some(id) = v.get("id").and_then(Value::as_str) {
            ids.insert(id.to_string());
        }
        if let Some(pid) = v.get("parentId").and_then(Value::as_str) {
            parents.push(pid.to_string());
        }
    }
    parents.into_iter().filter(|p| !ids.contains(p)).collect()
}

struct AgentEnvGuard {
    _lock: parking_lot::MutexGuard<'static, ()>,
    prev: Option<OsString>,
}

impl AgentEnvGuard {
    fn set(agent: &Path) -> Self {
        let lock = crate::paths::HOME_ENV_LOCK.lock();
        let prev = std::env::var_os("PI_CODING_AGENT_DIR");
        std::env::set_var("PI_CODING_AGENT_DIR", agent);
        Self { _lock: lock, prev }
    }
}

impl Drop for AgentEnvGuard {
    fn drop(&mut self) {
        match &self.prev {
            Some(v) => std::env::set_var("PI_CODING_AGENT_DIR", v),
            None => std::env::remove_var("PI_CODING_AGENT_DIR"),
        }
    }
}

fn fixture_spec(bin: String, session_file: &Path, log_file: &Path) -> OmpDaemonSpec {
    let mut extra_env = BTreeMap::new();
    extra_env.insert(
        "FAKE_OMP_SESSION_FILE".to_string(),
        session_file.to_string_lossy().into_owned(),
    );
    extra_env.insert(
        "FAKE_OMP_RPC_LOG".to_string(),
        log_file.to_string_lossy().into_owned(),
    );
    OmpDaemonSpec {
        bin,
        auto_approve: false,
        service_tier: None,
        extra_env,
        search_path: None,
        proxy_env: BTreeMap::new(),
        config_stamps: Vec::new(),
        omp_on_demand_servers: Vec::new(),
    }
}

fn initial_transcript(sid: &str) -> String {
    [
        json!({"type": "session", "id": sid}),
        json!({"type": "message", "id": "e1", "parentId": null, "role": "user"}),
        json!({"type": "message", "id": "e2", "parentId": "e1", "role": "assistant"}),
        json!({"type": "message", "id": "e3", "parentId": "e2", "role": "user"}),
    ]
    .into_iter()
    .map(|v| v.to_string())
    .collect::<Vec<_>>()
    .join("\n")
        + "\n"
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn workspace_extensions_isolated_resume_cancels_only_its_old_prewarm() {
    let root = std::env::temp_dir().join(format!("ccgui-omp-mount-{}", uuid::Uuid::new_v4()));
    let workspace = root.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let _env = AgentEnvGuard::set(&root.join("agent"));
    let file = root.join("session.jsonl");
    std::fs::write(&file, initial_transcript("a")).unwrap();
    let spec = fixture_spec(write_fake_acp_bin(&root), &file, &root.join("rpc.log"));
    let daemon = OmpDaemonState::default();
    let ticket = |sid| daemon.prewarm_ticket(Some(sid));
    let sibling = ticket("b");
    let pending = ticket("a");
    // Hold startup so the isolated send can close A before a daemon exists.
    let startup = daemon.ensure.lock().await;
    let delayed = daemon.prewarm(&spec, &workspace, ticket("a"));
    tokio::pin!(delayed);
    tokio::select! {
        biased;
        _ = &mut delayed => panic!("prewarm bypassed the startup lock"),
        _ = std::future::ready(()) => {}
    }
    daemon
        .release_for_send("a", &AtomicBool::new(false))
        .await
        .unwrap();
    drop(startup);
    timeout(Duration::from_secs(10), async {
        delayed.await.unwrap();
        daemon.prewarm(&spec, &workspace, sibling).await.unwrap();
        daemon.prewarm(&spec, &workspace, pending).await.unwrap();
        let client = daemon.live_clients().pop().unwrap();
        assert!(!client.has_loaded_session("a"));
        assert!(client.has_loaded_session("b"));

        // Turning the mount off permits a fresh prewarm. Turning it on
        // again releases that already loaded session before --resume.
        daemon
            .prewarm(&spec, &workspace, ticket("a"))
            .await
            .unwrap();
        assert!(client.has_loaded_session("a"));
        assert!(daemon
            .release_for_send("a", &AtomicBool::new(true))
            .await
            .is_err());
        assert!(client.has_loaded_session("a"));
        let busy = root.join("rpc.log.busy");
        std::fs::write(&busy, []).unwrap();
        assert!(daemon
            .release_for_send("a", &AtomicBool::new(false))
            .await
            .unwrap_err()
            .contains("busy"));
        assert!(client.has_loaded_session("a"));
        std::fs::remove_file(busy).unwrap();
        daemon
            .release_for_send("a", &AtomicBool::new(false))
            .await
            .unwrap();
        assert!(!client.has_loaded_session("a"));
        assert!(client.has_loaded_session("b"));
    })
    .await
    .expect("prewarm handoff timed out");
    daemon.kill_spawned();
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn editing_loaded_session_releases_before_read_and_never_orphans_leaf() {
    let root = std::env::temp_dir().join(format!("ccgui-omp-edit-{}", uuid::Uuid::new_v4()));
    let agent = root.join("agent");
    let workspace = root.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let _env = AgentEnvGuard::set(&agent);

    let sid = "sid-edit-1";
    let sess_dir = agent.join("sessions").join(session_dir_name(&workspace));
    std::fs::create_dir_all(&sess_dir).unwrap();
    let session_file = sess_dir.join(format!("2026-11-26T00-00-00Z_{sid}.jsonl"));
    std::fs::write(&session_file, initial_transcript(sid)).unwrap();
    let log_file = root.join("rpc.log");

    let bin = write_fake_acp_bin(&root);
    let spec = fixture_spec(bin, &session_file, &log_file);
    let daemon = OmpDaemonState::default();

    // 1. Prewarm loads the session into the daemon (in-memory leaf = e3).
    daemon
        .prewarm(&spec, &workspace, daemon.prewarm_ticket(Some(sid)))
        .await
        .unwrap();
    assert!(daemon
        .live_clients()
        .iter()
        .any(|c| c.has_loaded_session(sid)));

    // 2. Opening the editor releases the session BEFORE reading:
    //    `session/close` appends `session_exit` (parentId = e3) now.
    daemon.release_session_for_edit(sid).await.unwrap();
    assert!(!daemon
        .live_clients()
        .iter()
        .any(|c| c.has_loaded_session(sid)));

    // 3. Background prewarm while the editor is open must not reload it.
    daemon
        .prewarm(&spec, &workspace, daemon.prewarm_ticket(Some(sid)))
        .await
        .unwrap();
    assert!(!daemon
        .live_clients()
        .iter()
        .any(|c| c.has_loaded_session(sid)));

    // 4. User trims the tail (drops e2, e3, and the session_exit record)
    //    and saves. Write path guards unloaded state, then finishes edit.
    let trimmed = format!(
        "{}\n{}\n",
        json!({"type": "session", "id": sid}),
        json!({"type": "message", "id": "e1", "parentId": null, "role": "user"})
    );
    daemon.ensure_session_unloaded_for_write(sid).await.unwrap();
    std::fs::write(&session_file, &trimmed).unwrap();
    daemon.finish_session_edit(sid);

    // 5. Next resume reloads from disk (leaf = e1), and a subsequent close
    //    chains onto e1 — zero orphan parentIds anywhere in the file.
    daemon
        .prewarm(&spec, &workspace, daemon.prewarm_ticket(Some(sid)))
        .await
        .unwrap();
    daemon.close_session(sid).await;
    assert!(
        orphan_parent_ids(&session_file).is_empty(),
        "orphan parents after edit: {}",
        std::fs::read_to_string(&session_file).unwrap()
    );
    let last: Value = serde_json::from_str(
        std::fs::read_to_string(&session_file)
            .unwrap()
            .lines()
            .last()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(last["parentId"], "e1");

    daemon.kill_spawned();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn external_transcript_edit_hard_kills_idle_daemon_without_session_close() {
    let root = std::env::temp_dir().join(format!("ccgui-omp-ext-{}", uuid::Uuid::new_v4()));
    let agent = root.join("agent");
    let workspace = root.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let _env = AgentEnvGuard::set(&agent);

    let sid = "sid-ext-1";
    let sess_dir = agent.join("sessions").join(session_dir_name(&workspace));
    std::fs::create_dir_all(&sess_dir).unwrap();
    let session_file = sess_dir.join(format!("2026-11-26T00-00-00Z_{sid}.jsonl"));
    std::fs::write(&session_file, initial_transcript(sid)).unwrap();
    let log_file = root.join("rpc.log");

    let bin = write_fake_acp_bin(&root);
    let spec = fixture_spec(bin, &session_file, &log_file);
    let daemon = OmpDaemonState::default();

    // Daemon caches session with in-memory leaf = e3.
    daemon
        .prewarm(&spec, &workspace, daemon.prewarm_ticket(Some(sid)))
        .await
        .unwrap();
    assert!(daemon
        .live_clients()
        .iter()
        .any(|c| c.has_loaded_session(sid)));

    // External editor/CLI trims the tail (e2, e3 removed) behind the daemon's back.
    let trimmed = format!(
        "{}\n{}\n",
        json!({"type": "session", "id": sid}),
        json!({"type": "message", "id": "e1", "parentId": null, "role": "user"})
    );
    std::fs::write(&session_file, &trimmed).unwrap();

    // Direct ensure_session_resumed refuses to send `session/close`.
    let client = daemon.live_clients().pop().unwrap();
    assert!(client
        .ensure_session_resumed(sid, &workspace, None)
        .await
        .is_err());

    // Closing or releasing detects external change and hard-kills the idle
    // daemon without `session/close` or EOF `session_exit`.
    daemon.close_session(sid).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(daemon.live_clients().is_empty());
    let rpc_log = std::fs::read_to_string(&log_file).unwrap_or_default();
    assert!(
        !rpc_log.lines().any(|m| m == "session/close"),
        "must never send session/close onto an externally modified file: {rpc_log}"
    );
    assert_eq!(std::fs::read_to_string(&session_file).unwrap(), trimmed);
    assert!(orphan_parent_ids(&session_file).is_empty());

    daemon.kill_spawned();
    let _ = std::fs::remove_dir_all(&root);
}

/// Real OMP answers `session/cancel` first and appends the aborted
/// assistant line ~1 ms later (later still while another session
/// streams). A stamp taken at the answer read that line as an external
/// edit, so the next send failed or cold-restarted the daemon.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn a_stop_restamps_after_the_aborted_line_lands() {
    let root = std::env::temp_dir().join(format!("ccgui-omp-stop-{}", uuid::Uuid::new_v4()));
    let agent = root.join("agent");
    let workspace = root.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let _env = AgentEnvGuard::set(&agent);

    let sid = "sid-stop-1";
    let sess_dir = agent.join("sessions").join(session_dir_name(&workspace));
    std::fs::create_dir_all(&sess_dir).unwrap();
    let session_file = sess_dir.join(format!("2026-12-05T00-00-00Z_{sid}.jsonl"));
    std::fs::write(&session_file, initial_transcript(sid)).unwrap();
    let log_file = root.join("rpc.log");

    let bin = write_fake_acp_bin(&root);
    let spec = fixture_spec(bin, &session_file, &log_file);
    let daemon = OmpDaemonState::default();
    daemon
        .prewarm(&spec, &workspace, daemon.prewarm_ticket(Some(sid)))
        .await
        .unwrap();
    let client = daemon.live_clients().pop().unwrap();

    // The turn was stopped and OMP has answered the cancel.
    client.settle_cancelled_transcript(sid, &workspace);
    let file = session_file.clone();
    let omp_write = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        let aborted = json!({"type": "message", "id": "e4", "parentId": "e3", "role": "assistant", "stopReason": "aborted"});
        let mut out = std::fs::OpenOptions::new()
            .append(true)
            .open(&file)
            .unwrap();
        std::io::Write::write_all(&mut out, format!("{aborted}\n").as_bytes()).unwrap();
    });

    // The next send waits for the settle first, then checks the stamp.
    let killed = AtomicBool::new(false);
    assert!(client.wait_prompt_settled(sid, &killed).await.unwrap());
    omp_write.await.unwrap();
    assert!(
        !client.is_session_externally_modified(sid),
        "OMP's own aborted line must not read as an external edit"
    );

    // A real edit afterwards is still caught.
    std::fs::write(&session_file, initial_transcript(sid)).unwrap();
    assert!(client.is_session_externally_modified(sid));

    // The line usually lands before the settle even starts: then the
    // session must not stay busy for the whole settle window.
    let aborted = json!({"type": "message", "id": "e5", "parentId": "e3", "message": {"role": "assistant", "stopReason": "aborted"}});
    std::fs::write(
        &session_file,
        format!("{}{aborted}\n", initial_transcript(sid)),
    )
    .unwrap();
    let started = std::time::Instant::now();
    client.settle_cancelled_transcript(sid, &workspace);
    assert!(client.wait_prompt_settled(sid, &killed).await.unwrap());
    assert!(
        started.elapsed() < CANCELLED_TRANSCRIPT_SETTLE,
        "{:?}",
        started.elapsed()
    );
    assert!(!client.is_session_externally_modified(sid));

    daemon.kill_spawned();
    let _ = std::fs::remove_dir_all(&root);
}

use crate::event_sink::{BroadcastEmit, Emit, EventSink};
#[derive(Default)]
struct Observer(Mutex<Vec<Value>>);
impl Emit for Observer {
    fn emit_json(&self, _: &str, raw: &str) {
        self.0
            .lock()
            .unwrap()
            .extend(serde_json::from_str::<Vec<Value>>(raw).unwrap());
    }
}

fn assert_answer(events: &[Value], sid: &str, run: &str, id: &str) {
    let ask = events.iter().find(|e| e["kind"] == "question").unwrap();
    let settled: Vec<_> = events
        .iter()
        .filter(|e| e["kind"] == "question_settled")
        .collect();
    assert_eq!(settled.len(), 1);
    assert_eq!(settled[0]["sessionId"], sid);
    assert_eq!(settled[0]["runId"], run);
    assert_eq!(
        settled[0]["data"],
        json!({ "requestId": id, "status": "answered" })
    );
    assert!(settled[0]["seq"].as_u64().unwrap() > ask["seq"].as_u64().unwrap());
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn update_retires_an_idle_daemon_and_drains_setup_even_with_the_same_spec() {
    let root = std::env::temp_dir().join(format!("ccgui-omp-update-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let _env = AgentEnvGuard::set(&root.join("agent"));
    let spec = fixture_spec(write_fake_acp_bin(&root), &root.join("session.jsonl"), &root.join("rpc.log"));
    let daemon = OmpDaemonState::default();
    let setup = daemon.ensure_daemon(&spec).await.unwrap();
    let old = Arc::clone(&setup.client);
    let startup = daemon.ensure.lock().await;
    let retire = daemon.retire_after_update();
    tokio::pin!(retire);
    tokio::select! {
        biased;
        _ = &mut retire => panic!("retirement raced startup"),
        _ = std::future::ready(()) => {}
    }
    drop(startup);
    retire.await;
    assert!(old.is_alive() && old.is_draining());
    assert!(daemon.matching_live_client(&spec).is_none());
    let next = daemon.ensure_daemon(&spec).await.unwrap();
    assert_ne!(old.daemon_id, next.client.daemon_id);
    drop(setup);
    assert!(!old.is_alive());
    let idle = Arc::clone(&next.client);
    drop(next);
    assert!(idle.is_alive());
    daemon.retire_after_update().await;
    assert!(!idle.is_alive());
    assert!(daemon.live_clients().is_empty());
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn two_clients_answer_one_omp_request_only_once() {
    answer_one_omp_request(false).await;
}

#[tokio::test]
async fn update_preserves_parked_omp_replies_until_the_last_turn_settles() {
    answer_one_omp_request(true).await;
}

#[allow(clippy::await_holding_lock)]
async fn answer_one_omp_request(rotate: bool) {
    let root = std::env::temp_dir().join(format!("ccgui-omp-answer-{}", uuid::Uuid::new_v4()));
    let workspace = root.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let agent = root.join("agent");
    let _env = AgentEnvGuard::set(&agent);
    let sid = "two-clients";
    let file = root.join("session.jsonl");
    let log = root.join("rpc.log");
    std::fs::write(&file, initial_transcript(sid)).unwrap();
    let mut spec = fixture_spec(write_fake_acp_bin(&root), &file, &log);
    spec.extra_env.insert("FAKE_OMP_ASK".into(), "1".into());
    let daemon = Arc::new(OmpDaemonState::default());
    let first = Arc::new(Observer::default());
    let second = Arc::new(Observer::default());
    let fanout = BroadcastEmit::new(first.clone());
    fanout.add(second.clone());
    let sink = EventSink::new(fanout);
    let registry = Arc::new(crate::engine::ProcessRegistry::default());
    let run = "two-client-run";
    let killed = Arc::new(AtomicBool::new(false));
    registry.insert(
        run.into(),
        crate::engine::ChildEntry {
            child: None,
            pid: 1,
            run_id: run.into(),
            killed: killed.clone(),
            reader_abort: Default::default(),
            stdin: None,
            questions: Default::default(),
            plans: Default::default(),
        },
    );
    let mut req = super::tests::sample_req();
    req.workspace = workspace;
    req.session_id = Some(sid.into());
    req.model = None;
    req.effort = None;
    let core = TurnCore {
        sink,
        registry: registry.clone(),
        engine_id: "omp".into(),
        run_id: run.into(),
        db: None,
        followup: None,
    };
    let task = tokio::spawn(run_daemon_turn(core, req, spec, daemon.clone(), killed, 1));
    let entry = registry.get(run).unwrap();
    let (id, input) = timeout(Duration::from_secs(10), async {
        loop {
            if let Some((id, input)) = entry.questions.lock().unwrap().iter().next() {
                break (id.clone(), input.clone());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("permission request");
    let old = daemon.live_clients().pop().unwrap();
    if rotate {
        daemon.retire_after_update().await;
        assert!(old.is_draining() && old.is_alive());
    }
    let ctx = &input["ompAcpPermission"];
    let frame = permission_answer_frame(ctx, Some(&json!({ "": "Allow" }))).unwrap();
    let (a, b) = tokio::join!(
        daemon.answer_parked_question(ctx, run, id.clone(), frame.clone(), true),
        daemon.answer_parked_question(ctx, run, id.clone(), frame, true),
    );
    assert_ne!(a.is_ok(), b.is_ok());
    timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(old.is_alive(), !rotate);
    assert_eq!(
        std::fs::read_to_string(log)
            .unwrap()
            .lines()
            .filter(|line| *line == "permission-reply")
            .count(),
        1
    );
    for observer in [first, second] {
        let events = observer.0.lock().unwrap();

        assert_answer(&events, sid, run, &id);
    }
    daemon.kill_spawned();
    let _ = std::fs::remove_dir_all(root);
}

/// A send refused because the session was edited outside the app while
/// the daemon was busy must not stamp that edit as the daemon's own: the
/// retry would answer from OMP's stale memory and cut the outside turns.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn a_refused_send_keeps_an_outside_edit_flagged() {
    let root = std::env::temp_dir().join(format!("ccgui-omp-refused-{}", uuid::Uuid::new_v4()));
    let agent = root.join("agent");
    let workspace = root.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let _env = AgentEnvGuard::set(&agent);

    let sid = "sid-refused-1";
    let sess_dir = agent.join("sessions").join(session_dir_name(&workspace));
    std::fs::create_dir_all(&sess_dir).unwrap();
    let session_file = sess_dir.join(format!("2026-12-05T00-00-00Z_{sid}.jsonl"));
    std::fs::write(&session_file, initial_transcript(sid)).unwrap();
    let log_file = root.join("rpc.log");

    let bin = write_fake_acp_bin(&root);
    let spec = fixture_spec(bin, &session_file, &log_file);
    let daemon = Arc::new(OmpDaemonState::default());
    daemon
        .prewarm(&spec, &workspace, daemon.prewarm_ticket(Some(sid)))
        .await
        .unwrap();
    let client = daemon.live_clients().pop().unwrap();

    // Another session is still ending a Stop, so the daemon can't be
    // restarted; meanwhile this session's file is continued elsewhere.
    lock_unpoisoned(&client.settling).insert("other-session".into());
    let continued = format!(
        "{}{}\n",
        initial_transcript(sid),
        json!({"type": "message", "id": "e4", "parentId": "e3", "role": "assistant"})
    );
    std::fs::write(&session_file, continued).unwrap();

    struct Discard;
    impl crate::event_sink::Emit for Discard {
        fn emit_json(&self, _: &str, _: &str) {}
    }
    let core = TurnCore {
        sink: crate::event_sink::EventSink::new(Arc::new(Discard)),
        registry: Arc::new(crate::engine::ProcessRegistry::default()),
        engine_id: "omp".into(),
        run_id: "run-refused".into(),
        db: None,
        followup: None,
    };
    let mut req = super::tests::sample_req();
    req.session_id = Some(sid.into());
    req.workspace = workspace.clone();
    req.model = None;
    req.effort = None;
    run_daemon_turn(
        core,
        req,
        spec,
        Arc::clone(&daemon),
        Arc::new(AtomicBool::new(false)),
        1,
    )
    .await;

    assert!(
        client.is_session_externally_modified(sid),
        "the outside edit must stay flagged for the next send"
    );
    lock_unpoisoned(&client.settling).remove("other-session");
    daemon.kill_spawned();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn only_a_trailing_aborted_entry_counts() {
    let dir = std::env::temp_dir().join(format!("ccgui-omp-tail-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("t.jsonl");
    let aborted = json!({"message": {"role": "assistant", "stopReason": "aborted"}});
    let quoted = json!({"message": {"role": "assistant", "content": [{"text": "\"stopReason\":\"aborted\""}], "stopReason": "stop"}});
    for (text, expected) in [
        (format!("{aborted}\n"), true),
        (
            format!(
                "{aborted}\n{}\n",
                json!({"type": "message", "role": "user"})
            ),
            false,
        ),
        (format!("{quoted}\n"), false),
        (String::new(), false),
    ] {
        std::fs::write(&path, &text).unwrap();
        assert_eq!(ends_with_aborted_entry(&path), expected, "{text}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
