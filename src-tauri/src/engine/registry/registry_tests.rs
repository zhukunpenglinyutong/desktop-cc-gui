use super::*;

// Seed isolated registry fixtures. Production sends always reserve and activate
// by cancellation token, including the promotion tested below.
impl ProcessRegistry {
    pub(crate) fn insert(&self, key: String, entry: ChildEntry) {
        self.0.lock().unwrap().insert(key, entry);
    }

    pub(crate) fn insert_alias(&self, key: String, entry: ChildEntry) {
        self.0.lock().unwrap().entry(key).or_insert(entry);
    }
}

/// A send on a session whose process idles for a background follow-up
/// retires that process exactly once; any other session is untouched, and
/// a run that settled or resumed no longer counts as idle.
#[test]
fn awaiting_followup_is_taken_once_per_session_and_cleared_by_run() {
    let registry = ProcessRegistry::default();
    let prefs = || FollowupPrefs {
        workspace: Default::default(),
        bin: "claude".into(),
        signature: Some([0; 32]),
        provider_id: None,
    };
    registry.set_awaiting_followup("s-1", "run-1", prefs());
    registry.set_awaiting_followup("s-2", "run-2", prefs());

    let waiting = registry.awaiting_followup("s-1").unwrap();
    assert_eq!(waiting.run_id, "run-1");
    assert!(registry.take_awaiting_followup(&waiting).is_some());
    assert!(registry.take_awaiting_followup(&waiting).is_none());
    assert!(registry.awaiting_followup("s-1").is_none());
    assert!(registry.is_awaiting_followup("run-1"));
    assert!(registry.awaiting_followup("unknown").is_none());

    registry.clear_awaiting_followup("run-2");
    assert!(registry.awaiting_followup("s-2").is_none());
}

/// rekey must COPY (not move) so both the session-id and run-id keys
/// route an interrupt to the same process. A resume whose
/// thread.started never arrives leaves run id as the only route — a
/// moving rekey leaked the child (user pressed Stop, nothing died).
#[tokio::test]
async fn rekey_keeps_both_keys_and_kill_routes_by_either() {
    let child = tokio::process::Command::new(if cfg!(windows) { "cmd" } else { "sh" })
        .args(if cfg!(windows) {
            ["/c", "ping -n 30 127.0.0.1"]
        } else {
            ["-c", "sleep 30"]
        })
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn sleep child");
    let pid = child.id().unwrap_or(0);
    let entry = ChildEntry {
        child: Some(Arc::new(TokioMutex::new(child))),
        pid,
        run_id: "run-1".to_string(),
        killed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        reader_abort: Arc::new(std::sync::OnceLock::new()),
        stdin: None,
        questions: Arc::new(Mutex::new(HashMap::new())),
        plans: Arc::new(Mutex::new(HashMap::new())),
    };
    let registry = Arc::new(ProcessRegistry::default());
    registry.insert("run-1".to_string(), entry);

    // Simulate the engine adopting the native session id mid-run.
    registry.rekey("run-1", "session-9".to_string());

    // Both keys route to the same pid; killing by the RUN id (the
    // fallback route when the session announcement never arrived) must
    // still find it, and the session key must survive the by-run-id
    // kill so a second stop also lands (idempotent, pid-deduped).
    assert!(registry.kill("run-1"));
    // kill does not drain: both keys still map to the (now dying)
    // child, so a second stop via the session id still lands on the
    // same entry. Its boolean result is racy (the child may already be
    // reaped, in which case kill_entry reports false on a SUCCESSFUL
    // interrupt), so assert the routing — not the return value.
    assert_eq!(registry.len(), 2);
    let _ = registry.kill("session-9");

    // The registry drains the entry from both keys on exit.
    registry.remove_if_pid("session-9", pid);
    registry.remove_if_pid("run-1", pid);
    assert_eq!(registry.len(), 0);
}

/// A resumed session is registered under its preassigned id at spawn:
/// the engine's own announcement of that same id equals it, so
/// adopt_session_id early-returns and never rekeys. Without the alias a
/// by-session-id Stop found nothing.
#[tokio::test]
async fn preassigned_session_alias_routes_stop_before_session_event() {
    let child = tokio::process::Command::new(if cfg!(windows) { "cmd" } else { "sh" })
        .args(if cfg!(windows) {
            ["/c", "ping -n 30 127.0.0.1"]
        } else {
            ["-c", "sleep 30"]
        })
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn sleep child");
    let pid = child.id().unwrap_or(0);
    let entry = ChildEntry {
        child: Some(Arc::new(TokioMutex::new(child))),
        pid,
        run_id: "run-preassigned".to_string(),
        killed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        reader_abort: Arc::new(std::sync::OnceLock::new()),
        stdin: None,
        questions: Arc::new(Mutex::new(HashMap::new())),
        plans: Arc::new(Mutex::new(HashMap::new())),
    };
    let registry = Arc::new(ProcessRegistry::default());
    registry.insert("run-preassigned".to_string(), entry.clone());
    registry.insert_alias("session-preassigned".to_string(), entry);

    assert!(registry.kill("session-preassigned"));
    registry.remove_if_pid("session-preassigned", pid);
    registry.remove_if_pid("run-preassigned", pid);
    assert_eq!(registry.len(), 0);
}

/// The real Windows stop bug: engine CLIs run as `cmd /c shim.cmd` and
/// the model process is a grandchild. Killing must take the WHOLE tree
/// down synchronously — a fire-and-forget taskkill that raced the direct
/// child's start_kill orphaned the grandchild (it kept streaming and
/// burning tokens after the user pressed Stop). This spawns a cmd whose
/// grandchild outlives it and asserts the grandchild is gone after kill.
#[cfg(windows)]
#[tokio::test]
async fn kill_reaps_windows_grandchild_process_tree() {
    use std::collections::HashSet;
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

    let child = tokio::process::Command::new("cmd")
        .args(["/c", "ping -n 60 127.0.0.1 > NUL"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn cmd child");
    let cmd_pid = child.id().unwrap_or(0);

    // Let cmd spawn its ping grandchild.
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    let mut sys = System::new();
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    let grandchildren: Vec<Pid> = sys
        .processes()
        .iter()
        .filter(|(_, p)| p.parent() == Some(Pid::from_u32(cmd_pid)))
        .map(|(pid, _)| *pid)
        .collect();
    assert!(
        !grandchildren.is_empty(),
        "expected cmd to have spawned a ping grandchild"
    );

    let entry = ChildEntry {
        child: Some(Arc::new(TokioMutex::new(child))),
        pid: cmd_pid,
        run_id: "run-tree".to_string(),
        killed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        reader_abort: Arc::new(std::sync::OnceLock::new()),
        stdin: None,
        questions: Arc::new(Mutex::new(HashMap::new())),
        plans: Arc::new(Mutex::new(HashMap::new())),
    };
    let registry = Arc::new(ProcessRegistry::default());
    registry.insert("run-tree".to_string(), entry);
    assert!(registry.kill("run-tree"));

    // Poll: process teardown is observable only after the kernel reaps.
    let targets: HashSet<Pid> = grandchildren
        .iter()
        .copied()
        .chain(std::iter::once(Pid::from_u32(cmd_pid)))
        .collect();
    let mut alive = targets.clone();
    for _ in 0..50 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing(),
        );
        alive.retain(|pid| sys.process(*pid).is_some());
        if alive.is_empty() {
            break;
        }
    }
    assert!(
        alive.is_empty(),
        "stop left process-tree survivors alive: {alive:?}"
    );
}
#[cfg(unix)]
#[tokio::test]
async fn codebuddy_stop_kills_child_during_handoff() {
    let registry = Arc::new(ProcessRegistry::default());
    let child = tokio::process::Command::new("/bin/sleep")
        .arg("30")
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut parked = stub_entry("parked", child.id().unwrap());
    let child = Arc::new(TokioMutex::new(child));
    parked.child = Some(Arc::clone(&child));
    let (_, exited) = tokio::sync::watch::channel(());
    registry.4.lock().unwrap().insert(
        "session".into(),
        super::super::codebuddy::IdleProcess {
            entry: parked,
            signature: [0; 32],
            resume: None,
            exited,
            parked_at: std::time::Instant::now(),
        },
    );
    let reservation = stub_entry("next", 0);
    registry.insert("next".into(), reservation.clone());
    registry.insert_alias("session".into(), reservation.clone());

    assert!(registry.kill("session"));
    assert!(reservation.killed.load(std::sync::atomic::Ordering::SeqCst));
    let status = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        child.lock().await.wait().await.unwrap()
    })
    .await
    .expect("the parked child must exit before the handoff finishes");
    assert!(!status.success());
    registry.4.lock().unwrap().clear();
}

#[test]
fn closing_codebuddy_tab_does_not_cancel_an_active_or_reserved_run() {
    let registry = ProcessRegistry::default();
    let active = stub_entry("run", 0);
    registry.insert("run".into(), active.clone());
    registry.insert_alias("session".into(), active.clone());
    let (resume, _next) = tokio::sync::oneshot::channel();
    let (_, exited) = tokio::sync::watch::channel(());
    registry.4.lock().unwrap().insert(
        "session".into(),
        super::super::codebuddy::IdleProcess {
            entry: stub_entry("parked", 1),
            signature: [0; 32],
            resume: Some(resume),
            exited,
            parked_at: std::time::Instant::now(),
        },
    );
    registry.close_idle_codebuddy("session");
    assert!(!active.killed.load(std::sync::atomic::Ordering::SeqCst));
    assert!(registry.4.lock().unwrap()["session"].resume.is_some());
    registry.remove_run_if_pid("run", 0);
    registry.close_idle_codebuddy("session");
    assert!(registry
        .4
        .lock()
        .unwrap()
        .remove("session")
        .unwrap()
        .resume
        .is_none());
}

#[test]
fn full_codebuddy_idle_pool_retires_only_the_longest_idle_process() {
    use super::super::codebuddy::{make_room_for_idle, IdleProcess, MAX_IDLE_PROCESSES};
    let start = std::time::Instant::now();
    let mut receivers = Vec::new();
    let mut pool = HashMap::new();
    let mut park =
        |pool: &mut HashMap<String, IdleProcess>, session: &str, age: u64, live: bool| {
            let (resume, next) = tokio::sync::oneshot::channel();
            receivers.push(next);
            let (_, exited) = tokio::sync::watch::channel(());
            pool.insert(
                session.to_string(),
                IdleProcess {
                    entry: stub_entry(session, 1),
                    signature: [0; 32],
                    resume: live.then_some(resume),
                    exited,
                    parked_at: start - std::time::Duration::from_secs(age),
                },
            );
        };
    // Already handed off: older than all, but no longer counts or gets picked.
    park(&mut pool, "handing-off", 99, false);
    for (index, session) in ["old", "mid", "new"].into_iter().enumerate() {
        park(&mut pool, session, 30 - index as u64 * 10, true);
    }
    assert_eq!(MAX_IDLE_PROCESSES, 3);
    make_room_for_idle(&mut pool);
    let live = ["handing-off", "old", "mid", "new"].map(|session| pool[session].resume.is_some());
    assert_eq!(live, [false, false, true, true]);
    // Below the cap nothing else is retired.
    make_room_for_idle(&mut pool);
    assert!(pool["mid"].resume.is_some() && pool["new"].resume.is_some());
}

fn stub_entry(run_id: &str, pid: u32) -> ChildEntry {
    ChildEntry {
        child: None,
        pid,
        run_id: run_id.to_string(),
        killed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        reader_abort: Arc::new(std::sync::OnceLock::new()),
        stdin: None,
        questions: Arc::new(Mutex::new(HashMap::new())),
        plans: Arc::new(Mutex::new(HashMap::new())),
    }
}

    fn task_event(run: &str, call: &str, status: &str) {
        let details = serde_json::json!({"event":"started","tool_use_id":call,"run_id":call});
        activity::observe(run, "claude", &super::super::EngineEvent::ClaudeTask {
            id: "task".into(),
            status: status.into(),
            details: details.as_object().unwrap().clone(),
        });
    }

    #[tokio::test(start_paused = true)]
    async fn claude_waiting_control_rechecks_after_permission_and_cleans_rpc() {
        use super::super::control_claude_task_in_registry;
        use std::future::Future;
        for change in ["cancel", "replace", "rebind", "generation", "end", "timeout", "drop", "closed"] {
            let registry = ProcessRegistry::default();
            let run = format!("claude-check-{change}");
            let mut entry = stub_entry(&run, 10);
            let stdin = Arc::new(TokioMutex::new(None));
            entry.stdin = Some(stdin.clone());
            registry.insert(run.clone(), entry.clone());
            registry.rekey(&run, "session".into());
            activity::begin(&run, "claude", 10);
            task_event(&run, "a", "running");
            let permit = stdin.lock().await;
            let mut request = Box::pin(control_claude_task_in_registry(
                &registry, "session", "task", Some("a"), true, Some("a"),
            ));
            // Poll once, deterministically parking after the initial snapshot.
            std::future::poll_fn(|cx| {
                assert!(request.as_mut().poll(cx).is_pending());
                std::task::Poll::Ready(())
            }).await;
            assert_eq!(registry.1.lock().unwrap().len(), 1);
            match change {
                "cancel" => entry.killed.store(true, std::sync::atomic::Ordering::SeqCst),
                "replace" => {
                    // Recycled pid, same run id and even the same stdin.
                    let mut next = entry.clone();
                    next.killed = Arc::default();
                    registry.insert(run.clone(), next.clone());
                    registry.insert("session".into(), next);
                }
                "rebind" => registry.insert("session".into(), stub_entry("new", 11)),
                "generation" => {
                    activity::end(&run);
                    activity::begin(&run, "claude", 10);
                    task_event(&run, "a", "running");
                }
                "end" => task_event(&run, "a", "completed"),
                "timeout" => tokio::time::advance(std::time::Duration::from_secs(4)).await,
                "drop" | "closed" => {}
                _ => unreachable!(),
            }
            if change == "drop" {
                drop(request);
            } else {
                if change != "timeout" {
                    drop(permit);
                }
                let expected = match change {
                    "timeout" => "The CLI task did not respond",
                    "closed" => "the session's stdin is already closed",
                    _ => "The CLI task has ended",
                };
                assert_eq!(request.await.unwrap_err(), expected, "{change}");
            }
            assert!(registry.1.lock().unwrap().is_empty(), "{change}");
            activity::end(&run);
        }
    }

    #[test]
    fn claude_only_the_same_process_inherits_ownership() {
        for reuse in [true, false] {
            let old = "claude-ownership-old";
            let new = "claude-ownership-new";
            let registry = ProcessRegistry::default();
            registry.insert(old.into(), stub_entry(old, 101));
            registry.rekey(old, "session".into());
            registry.insert(new.into(), stub_entry(new, 0));
            activity::begin(old, "claude", 101);
            task_event(old, "a", "running");
            let owner = activity::claude_task_owner(old, "task").unwrap();
            registry.switch_claude_turn("session", old, new, reuse).unwrap();
            assert_eq!(activity::claude_task_owner(new, "task"), reuse.then_some(owner));
            assert_eq!(activity::claude_task_owner(old, "task").is_some(), !reuse);
            activity::end(old);
            activity::end(new);
        }
    }

    #[tokio::test]
    async fn stop_confirmation_is_specific_to_each_run() {
        let registry = Arc::new(ProcessRegistry::default());
        let mut child = tokio::process::Command::new(if cfg!(windows) { "cmd" } else { "sh" })
            .args(if cfg!(windows) { ["/c", "exit 0"] } else { ["-c", "exit 0"] })
            .spawn().unwrap();
        let mut ended = stub_entry("requested", child.id().unwrap());
        child.wait().await.unwrap();
        ended.child = Some(Arc::new(TokioMutex::new(child)));
        registry.insert("alias".into(), ended);
        registry.insert("requested".into(), stub_entry("other", 0));
        let results = registry.kill_per_run("requested");
        assert_eq!(results["other"], true);
        assert_eq!(results["requested"], false);
        assert!(!registry.kill("requested"), "a sibling cannot acknowledge this run");
        registry.remove_if_pid("alias", registry.get("alias").unwrap().pid);
    }

#[test]
fn live_run_ids_answers_by_run_id_under_either_key() {
    let registry = ProcessRegistry::default();
    registry.insert("run-a".into(), stub_entry("run-a", 101));
    // After a rekey only the session alias remains; it still carries the
    // run id the frontend routes by.
    registry.insert_alias("session-b".into(), stub_entry("run-b", 102));
    let asked = ["run-a", "run-b", "run-gone"].map(String::from);
    assert_eq!(registry.live_run_ids(&asked), ["run-a", "run-b"]);
    registry.remove_run_if_pid("run-a", 101);
    assert_eq!(registry.live_run_ids(&asked), ["run-b"]);
    // Parked for a background follow-up: the process lives on, but its
    // turn already sent done — an observer that missed it must recover.
    let prefs = FollowupPrefs {
        workspace: Default::default(),
        bin: "claude".into(),
        signature: Some([0; 32]),
        provider_id: None,
    };
    registry.set_awaiting_followup("session-b", "run-b", prefs);
    assert!(registry.live_run_ids(&asked).is_empty());
    registry.clear_awaiting_followup("run-b");
    assert_eq!(registry.live_run_ids(&asked), ["run-b"]);
}

#[test]
fn session_edit_lease_blocks_only_its_session_until_dropped() {
    let registry = ProcessRegistry::default();
    registry.insert("other-run".into(), stub_entry("other-run", 101));
    let edit = registry.begin_session_edit("edited").unwrap();
    assert!(registry.ensure_session_not_editing(Some("edited")).is_err());
    assert!(registry.begin_session_edit("edited").is_err());
    registry.ensure_session_not_editing(Some("other")).unwrap();
    registry.ensure_session_not_editing(None).unwrap();
    assert!(registry.get("other-run").is_some());
    assert!(
        registry.0.try_lock().is_ok(),
        "remote I/O must not hold the process map lock"
    );
    drop(edit);
    registry.ensure_session_not_editing(Some("edited")).unwrap();
    assert!(registry.begin_session_edit("edited").is_ok());
}

#[test]
fn session_edit_lease_rejects_live_and_launching_turns() {
    let registry = ProcessRegistry::default();
    registry.insert_alias("edited".into(), stub_entry("live-run", 101));
    assert!(registry.begin_session_edit("edited").is_err());
    registry.remove_run_if_pid("live-run", 101);
    registry.insert("launching-run".into(), stub_entry("launching-run", 0));
    registry.insert_alias("edited".into(), stub_entry("launching-run", 0));
    assert!(registry.begin_session_edit("edited").is_err());
    registry.release_launch(
        "launching-run",
        &registry.get("launching-run").unwrap().killed,
    );
    assert!(registry.begin_session_edit("edited").is_ok());
}

#[test]
fn unrelated_launch_does_not_block_editing_a_stopped_session() {
    let registry = ProcessRegistry::default();
    registry.insert("other-run".into(), stub_entry("other-run", 0));
    registry.insert_alias("other-session".into(), stub_entry("other-run", 0));
    let edit = registry.begin_session_edit("edited").unwrap();
    assert!(registry.begin_session_edit("other-session").is_err());
    assert!(registry.ensure_session_not_editing(Some("edited")).is_err());
    registry
        .ensure_session_not_editing(Some("another-session"))
        .unwrap();
    drop(edit);
    assert!(registry.begin_session_edit("edited").is_ok());
}

#[test]
fn launch_session_alias_upgrades_and_failed_launch_releases_its_edit_block() {
    let registry = ProcessRegistry::default();
    let reserve = |id| {
        crate::engine::reserve_chat_run(&registry, "omp", Some("edited"), id, false, None)
            .unwrap()
            .0
    };
    let token = reserve("launch");
    registry
        .activate_launch("launch", &token, None, |entry| entry.pid = 101)
        .unwrap();
    assert_eq!(registry.get("edited").unwrap().pid, 101);
    registry.remove_run_if_pid("launch", 101);
    let token = reserve("failed");
    registry.release_launch("failed", &token);
    assert!(registry.get("edited").is_none());
    assert!(registry.begin_session_edit("edited").is_ok());
}

/// The concurrency limit counts RUNS, not map entries: a run keyed
/// under both its run id and its session alias is one run — an entry
/// count halved the real ceiling (16 felt like 8).
#[test]
fn at_capacity_only_the_replaced_session_can_borrow_a_slot() {
    let registry = ProcessRegistry::default();
    registry.insert("session".into(), stub_entry("old", 101));
    for n in 1..super::super::MAX_CONCURRENT_RUNS {
        let id = format!("run-{n}");
        registry.insert(id.clone(), stub_entry(&id, 0));
    }
    let reserve = |id, old| {
        super::super::reserve_chat_run(&registry, "claude", Some("session"), id, false, old)
    };
    assert!(reserve("new", None).is_err());
    assert!(reserve("new", Some("other")).is_err());
    assert!(reserve("new", Some("old")).is_ok());
    assert!(reserve("racing", Some("old")).is_err());
}

#[test]
fn active_run_count_dedupes_session_alias_keys() {
    let registry = ProcessRegistry::default();
    registry.insert("run-1".to_string(), stub_entry("run-1", 101));
    registry.insert_alias("session-1".to_string(), stub_entry("run-1", 101));
    registry.insert("run-2".to_string(), stub_entry("run-2", 102));
    // A pre-spawn reservation (pid 0) is an in-flight run too.
    registry.insert("run-3".to_string(), stub_entry("run-3", 0));
    let map = registry.0.lock().expect("lock registry");
    assert_eq!(map.len(), 4);
    assert_eq!(active_run_count(&map), 3);
}

/// The kill() abort backstop skips the reader's remove_if_pid cleanup;
/// remove_run_if_pid must drain BOTH keys of the run so its slots do
/// not stay pinned until app exit.
#[test]
fn remove_run_if_pid_drains_every_key_of_the_run() {
    let registry = ProcessRegistry::default();
    registry.insert("run-1".to_string(), stub_entry("run-1", 101));
    registry.insert_alias("session-1".to_string(), stub_entry("run-1", 101));
    registry.insert("run-2".to_string(), stub_entry("run-2", 102));
    registry.remove_run_if_pid("run-1", 101);
    assert!(registry.get("run-1").is_none());
    assert!(registry.get("session-1").is_none());
    assert!(registry.get("run-2").is_some());
}

/// A client retry that reused the run id registers a NEW child with a
/// different pid; the backstop for the old run must not evict it (same
/// guard class as remove_if_pid's pid match).
#[test]
fn remove_run_if_pid_spares_same_id_successor() {
    let registry = ProcessRegistry::default();
    registry.insert("run-1".to_string(), stub_entry("run-1", 101));
    registry.remove_run_if_pid("run-1", 999);
    assert!(registry.get("run-1").is_some());
}

#[test]
fn draining_an_expired_session_never_consumes_a_new_runs_cards() {
    let registry = ProcessRegistry::default();
    let old = stub_entry("old", 40);
    old.questions
        .lock()
        .unwrap()
        .insert("q-old".into(), Value::Null);
    let other = stub_entry("new", 41);
    other
        .questions
        .lock()
        .unwrap()
        .insert("q-new".into(), Value::Null);
    other
        .plans
        .lock()
        .unwrap()
        .insert("p-new".into(), serde_json::json!({"revision":12}));
    registry.insert("old".into(), old.clone());
    registry.insert_alias("shared".into(), other.clone());
    let snapshot = registry.entry_for_run("old", 40, Some("shared")).unwrap();
    assert_eq!(snapshot.take_questions(), ["q-old"]);
    assert!(snapshot.take_questions().is_empty());
    assert!(snapshot.take_plans().is_empty());
    assert!(registry.entry_for_run("old", 41, Some("shared")).is_none());
    assert!(registry.entry_for_run("new", 40, Some("shared")).is_none());
    let current = registry.entry_for_run("new", 41, Some("shared")).unwrap();
    assert_eq!(current.take_questions(), ["q-new"]);
    let plans = current.take_plans();
    assert_eq!(plans[0].0, "p-new");
    assert_eq!(plans[0].1, 12);
    assert!(current.take_plans().is_empty());
    // A run ID reused by a successor takes precedence over its predecessor's alias.
    registry.insert("new".into(), stub_entry("new", 42));
    assert!(registry.entry_for_run("new", 41, Some("shared")).is_none());
}

#[tokio::test]
async fn pending_rpc_is_single_use_and_settles_only_the_requested_run() {
    let registry = ProcessRegistry::default();
    let old = registry.register_pending_rpc_reply("old", "same").unwrap();
    let new = registry.register_pending_rpc_reply("new", "same").unwrap();
    assert!(registry.register_pending_rpc_reply("old", "same").is_err());
    registry.settle_pending_rpc_replies("old");
    assert!(old.await.unwrap().is_err());
    assert!(!registry.resolve_pending_rpc_reply("old", "same", Ok(Value::Null)));
    assert!(registry.resolve_pending_rpc_reply("new", "same", Ok(Value::Bool(true))));
    assert!(!registry.resolve_pending_rpc_reply("new", "same", Ok(Value::Bool(false))));
    assert_eq!(new.await.unwrap(), Ok(Value::Bool(true)));
}

#[test]
fn a_cancelled_or_stale_launch_cannot_activate_or_remove_another_run() {
    let registry = Arc::new(ProcessRegistry::default());
    let key = "same-id";
    let reserve = || {
        crate::engine::reserve_chat_run(&registry, "claude", Some("session"), key, true, None)
            .unwrap()
    };
    let (first, _) = reserve();
    assert!(registry.kill(key));
    assert!(registry
        .activate_launch(key, &first, None, |_| panic!("activated after stop"))
        .is_err());
    registry.release_launch(key, &first);
    let (second, _) = reserve();
    registry.release_launch(key, &first);
    assert!(registry
        .activate_launch(key, &first, None, |_| panic!("stale launch was registered"))
        .is_err());
    assert_eq!(registry.active_run_count(), 1);
    registry
        .activate_launch(key, &second, Some("native"), |entry| entry.pid = 123)
        .unwrap();
    registry.release_launch(key, &second);
    for alias in [key, "session", "native"] {
        assert_eq!(registry.get(alias).unwrap().pid, 123);
    }
    registry.remove_run_if_pid(key, 123);
    assert_eq!(registry.active_run_count(), 0);
}

#[test]
fn late_codebuddy_writer_cannot_take_a_retried_launch() {
    let registry = ProcessRegistry::default();
    let reserve = || {
        crate::engine::reserve_chat_run(
            &registry,
            "codebuddy",
            Some("session"),
            "same",
            false,
            None,
        )
        .unwrap()
    };
    let (old, _) = reserve();
    registry.release_launch("same", &old);
    assert!(old.load(std::sync::atomic::Ordering::SeqCst));
    let (current, _) = reserve();
    let parked = stub_entry("parked", 61);
    let (_, exited) = tokio::sync::watch::channel(());
    registry.4.lock().unwrap().insert(
        "session".into(),
        crate::engine::codebuddy::IdleProcess {
            entry: parked.clone(),
            signature: [0; 32],
            resume: None,
            exited,
            parked_at: std::time::Instant::now(),
        },
    );
    assert!(!registry.activate_codebuddy("same", "session", &old, &parked));
    assert_eq!(registry.get("same").unwrap().pid, 0);
    assert_eq!(registry.get("session").unwrap().pid, 0);
    assert!(registry.activate_codebuddy("same", "session", &current, &parked));
    assert_eq!(registry.get("same").unwrap().pid, 61);
}

#[tokio::test]
async fn claude_sparse_run_revokes_queued_read_and_stop_before_the_first_byte() {
    use super::super::{claude::ClaudeEngine, control_claude_task_in_registry, Engine};
    use std::future::Future;
    use tokio::io::AsyncBufReadExt;

    let run = "claude-sparse-pipe";
    let registry = ProcessRegistry::default();
    // Echo each NDJSON frame so a stale or partial write is observable.
    let mut command = if cfg!(windows) {
        // Windows more adds its own output at EOF. Use the same Node
        // runtime as the send-path fixture for a byte-for-byte echo.
        let mut echo = tokio::process::Command::new("node");
        echo.args(["-e", "process.stdin.pipe(process.stdout)"]);
        echo
    } else {
        tokio::process::Command::new("cat")
    };
    let mut child = command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
    let mut entry = stub_entry(run, child.id().unwrap());
    let stdin = Arc::new(TokioMutex::new(child.stdin.take()));
    entry.stdin = Some(stdin.clone());
    activity::begin(run, "claude", entry.pid);
    registry.insert(run.into(), entry);
    registry.rekey(run, "session".into());
    let engine = ClaudeEngine::new();
    let feed = |frame: Value| {
        let mut events = Vec::new();
        engine.parse_line(&frame.to_string(), &mut events);
        for event in &events {
            activity::observe(run, "claude", event);
        }
    };
    let control = |stop, task_run, call| {
        control_claude_task_in_registry(&registry, "session", "task1", task_run, stop, Some(call))
    };
    feed(
        serde_json::json!({"type":"system","subtype":"task_started","task_id":"task1",
        "tool_use_id":"callA","is_backgrounded":true}),
    );
    let guard = stdin.lock().await;
    let mut read = Box::pin(control(false, None, "callA"));
    let mut stop = Box::pin(control(true, None, "callA"));
    std::future::poll_fn(|cx| {
        assert!(read.as_mut().poll(cx).is_pending());
        assert!(stop.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    assert_eq!(registry.1.lock().unwrap().len(), 2);
    feed(
        serde_json::json!({"type":"system","subtype":"background_tasks_changed",
        "tasks":[{"task_id":"task1","run_id":"runB"}]}),
    );
    drop(guard);
    let (read, stop) = tokio::join!(read, stop);
    for result in [read, stop] {
        assert_eq!(result.unwrap_err(), "The CLI task has ended");
    }
    assert!(registry.1.lock().unwrap().is_empty());
    assert!(activity::claude_task_owner(run, "task1").is_none());
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), lines.next_line())
            .await
            .is_err()
    );

    feed(
        serde_json::json!({"type":"system","subtype":"task_started","task_id":"task1",
        "run_id":"runB","tool_use_id":"callB","is_backgrounded":true}),
    );
    for (stop, subtype) in [(false, "get_task_output"), (true, "stop_task")] {
        let mut request = Box::pin(control(stop, Some("runB"), "callB"));
        let line = tokio::select! {
            result = &mut request => panic!("missing frame: {result:?}"),
            line = lines.next_line() => line.unwrap().unwrap(),
        };
        let frame: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(
            frame["request"],
            serde_json::json!({"subtype":subtype,"task_id":"task1"})
        );
        assert!(registry.resolve_pending_rpc_reply(
            run,
            frame["request_id"].as_str().unwrap(),
            Ok(Value::Null)
        ));
        assert_eq!(request.await.unwrap(), Value::Null);
    }
    stdin.lock().await.take();
    assert!(lines.next_line().await.unwrap().is_none());
    assert!(child.wait().await.unwrap().success());
    activity::end(run);
}
