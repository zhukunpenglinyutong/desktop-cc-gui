//! Live engine child-process registry: session/run-id keyed entries,
//! interrupt routing, and teardown sweeps.

use super::reader::READER_SETTLE_GRACE;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use tokio::process::Child;
use tokio::sync::{oneshot, Mutex as TokioMutex};

mod editing;
mod parked;
mod predictions;
mod replies;
mod stop;

pub(crate) use stop::kill_process_group;

/// Live engine child processes keyed by session key (native session id once
/// known, otherwise the run id). Drop kills everything synchronously. Clone
/// is a refcount bump: the registry keys the same child under BOTH keys —
/// its run id and its session id (preassigned at spawn, or adopted via
/// `rekey`) — so either route can interrupt it.
#[derive(Clone)]
pub struct ChildEntry {
    /// The child process. `None` for virtual runs (host-stream engines): the
    /// entry then only routes interrupt to the transport task via `killed` /
    /// `reader_abort`, and `pid` is a synthetic identity token (see
    /// `next_virtual_pid`), never a real process id.
    pub child: Option<Arc<TokioMutex<Child>>>,
    pub pid: u32,
    /// The run id this entry started under; after a rekey the map key is the
    /// native session id, but the frontend may still cancel by run id.
    pub run_id: String,
    /// Set by `kill()`: a user-initiated stop is not an error — at EOF the
    /// runner commits the partial turn as done instead of pushing a bogus
    /// "exited with status …" error.
    pub killed: Arc<std::sync::atomic::AtomicBool>,
    /// Abort handle for this run's detached stdout-reader task, set by
    /// send_message right after spawn (a OnceLock so registry insertion
    /// still happens before the task starts). A child that closed stdout
    /// but refuses to die would park the reader on `wait()` forever,
    /// pinning the registry/EventSink/engine Arcs it owns: kill() aborts
    /// the reader after a settle grace, kill_all() aborts immediately.
    pub reader_abort: Arc<std::sync::OnceLock<tokio::task::AbortHandle>>,
    /// Interactive stdin kept open past the payload (`keep_stdin_open`):
    /// control responses (question answers) are written on it. Shared by the
    /// run-id and session-id entries; `None` for one-shot runs.
    pub stdin: Option<Arc<TokioMutex<Option<tokio::process::ChildStdin>>>>,
    /// Pending question requests (request_id -> full tool input) awaiting the
    /// user's answer; shared by both registry keys of the run.
    pub questions: Arc<Mutex<HashMap<String, Value>>>,
    /// 停住的计划审批原生回复上下文(plan_id -> {revision, context}):只存
    /// 后端,永不下发前端;由 respond_plan_review 按 planId+revision 消费,
    /// 运行结束时随进程一并过期(与 questions 同生命周期)。
    pub plans: Arc<Mutex<HashMap<String, Value>>>,
}

/// Launch-time settings of a run parked for a background follow-up turn.
/// A live process cannot accept new launch flags, so a send whose settings
/// differ must not be written into it — it falls back to a fresh process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FollowupPrefs {
    pub workspace: std::path::PathBuf,
    pub bin: String,
    pub signature: Option<[u8; 32]>,
    pub provider_id: Option<String>,
}
impl FollowupPrefs {
    pub(crate) fn can_reuse(&self, next: &Self) -> bool {
        self.signature.is_some() && self == next
    }
}

/// A settled run kept alive for the CLI's self-started follow-up turn.
pub(crate) struct AwaitingFollowup {
    session_id: String,
    pub run_id: String,
    pub prefs: FollowupPrefs,
    /// Whether the live process was initialized with Claude prediction
    /// capability. A reused process cannot take new launch flags, so a turn
    /// is allowed to receive suggestions only when both this capability and
    /// the current send's per-turn gate are true.
    pub prompt_suggestions: bool,
}

/// 已完成、只等待预测的本应用子进程，附带会话 id 以便同会话新发送或按会话停止时清理。
struct ParkedPrediction {
    entry: ChildEntry,
    engine: String,
    session_id: Option<String>,
}

struct ParkedTurn {
    identity: Arc<AwaitingFollowup>,
    input: Option<oneshot::Sender<FollowupRequest>>,
}

#[derive(Default)]
struct PredictionGate {
    generation: u64,
    allowed: HashSet<String>,
}

pub(crate) struct FollowupRequest {
    pub prediction_generation: Option<u64>,
    pub run_id: String,
    pub payload: Option<String>,
    pub stdin: Option<tokio::sync::OwnedMutexGuard<Option<tokio::process::ChildStdin>>>,
    /// The CLI can consume a complete line before the old turn gives up ownership.
    pub committed: Arc<std::sync::atomic::AtomicBool>,
    pub reply: oneshot::Sender<Result<bool, String>>,
}

#[derive(Default)]
pub struct ProcessRegistry(
    pub Mutex<HashMap<String, ChildEntry>>,
    Mutex<HashMap<(String, String), oneshot::Sender<Result<Value, String>>>>,
    /// native session id -> settled-but-parked run waiting for a background
    /// task's self-started follow-up turn.
    Mutex<HashMap<String, ParkedTurn>>,
    /// Sessions being saved; leases never hold the live-process map across I/O.
    Mutex<HashSet<String>>,
    /// CodeBuddy children between turns, excluded from active-run accounting.
    pub(crate) Mutex<HashMap<String, super::codebuddy::IdleProcess>>,
    pub(crate) Mutex<HashMap<String, tokio::sync::mpsc::Sender<ToolPermissionDecision>>>,
    /// 已完成、只等待预测的本应用子进程；不占聊天并发槽，不保留会话别名。
    Mutex<HashMap<String, ParkedPrediction>>,
    /// Claude / Codex 当前回合允许转发预测的 run id；关闭开关时整体清空，
    /// 活跃回复因此不会被杀，但 Done 后不会再停靠等待或转发迟到建议。
    Mutex<PredictionGate>,
);

pub(crate) struct ToolPermissionDecision {
    pub(crate) request_id: String,
    pub(crate) allow: bool,
    pub(crate) reply: oneshot::Sender<Result<(), String>>,
}

/// Count in-flight runs, not map entries: one run is keyed twice (run id +
/// session alias), so `map.len()` would halve the real concurrency limit.
/// Reservations (pid 0, pre-spawn) count too — a spawn storm must not slip
/// past the limit before the children register.
pub(crate) fn active_run_count(map: &HashMap<String, ChildEntry>) -> usize {
    map.values()
        .map(|entry| entry.run_id.as_str())
        .collect::<std::collections::HashSet<_>>()
        .len()
}

/// Two concurrent runs of one session must never evict each other's entries:
/// an evicted child leaks (no key routes an interrupt to it).
impl ProcessRegistry {
    /// Clone the entry registered under `key` (run id or session id).
    pub(crate) fn get(&self, key: &str) -> Option<ChildEntry> {
        self.0
            .lock()
            .ok()
            .and_then(|map| map.get(key).cloned())
            .or_else(|| self.prediction(key))
    }

    /// Number of in-flight runs, ignoring the run-id/session-id alias
    /// duplication. The macOS quit guard asks this before letting Cmd+Q /
    /// AppleScript `quit` take the app down mid-turn.
    pub fn active_run_count(&self) -> usize {
        match self.0.lock() {
            Ok(map) => active_run_count(&map),
            Err(poisoned) => active_run_count(&poisoned.into_inner()),
        }
    }

    /// The subset of `run_ids` still mid-turn. Matched on the entry's run
    /// id, not the map key: after a rekey a run may be keyed only by its
    /// session id, while the frontend still routes it by run id. A run parked
    /// for a background follow-up keeps its process but already sent done,
    /// so it is not live; its follow-up arrives as `turn_resumed`.
    pub fn live_run_ids(&self, run_ids: &[String]) -> Vec<String> {
        // One lock at a time: the parked set is read and released before the
        // process map, so no lock order is introduced between the two.
        let parked: HashSet<String> = self
            .2
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .map(|waiting| waiting.identity.run_id.clone())
            .collect();
        let map = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let live: HashSet<&str> = map
            .values()
            .map(|entry| entry.run_id.as_str())
            .filter(|run_id| !parked.contains(*run_id))
            .collect();
        run_ids
            .iter()
            .filter(|run_id| live.contains(run_id.as_str()))
            .cloned()
            .collect()
    }

    /// Resolve and snapshot the exact run before draining any interaction.
    /// A newer run can already own either key by the time an old reader exits.
    pub(crate) fn entry_for_run(
        &self,
        run_id: &str,
        pid: u32,
        session: Option<&str>,
    ) -> Option<ChildEntry> {
        let map = self.0.lock().ok()?;
        map.get(run_id)
            .or_else(|| session.and_then(|key| map.get(key)))
            .cloned()
            .filter(|entry| entry.pid == pid && entry.run_id == run_id)
            .or_else(|| self.prediction(run_id).filter(|entry| entry.pid == pid))
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.0.lock().map(|map| map.len()).unwrap_or(0)
    }

    /// Copy the entry to the native-session key once known. The run_id key
    /// STAYS: the frontend interrupts by session id and by run id (a resume
    /// whose session-id announcement never arrives leaves run id as the only
    /// route), and a moving rekey closed exactly that path — the user hit
    /// Stop, the by-run-id lookup found nothing, and the CLI kept streaming.
    /// `kill` de-duplicates by pid: hitting both keys kills the tree once.
    /// A colliding target key belongs to another live run — never overwrite.
    pub(crate) fn rekey(&self, from: &str, to: String) {
        if from == to {
            return;
        }
        if let Ok(mut map) = self.0.lock() {
            if map.contains_key(&to) {
                return;
            }
            if let Some(entry) = map.get(from).cloned() {
                map.insert(to, entry);
            }
        }
    }

    /// Complete the same reservation that survived preparation. Stop and
    /// promotion take the map lock in the same order, so a cancelled or
    /// evicted launch can never overwrite a retry or start its stdin writer.
    pub(super) fn activate_launch<T>(
        &self,
        key: &str,
        token: &Arc<std::sync::atomic::AtomicBool>,
        session: Option<&str>,
        complete: impl FnOnce(&mut ChildEntry) -> T,
    ) -> Result<T, String> {
        let mut map = self.0.lock().map_err(|e| e.to_string())?;
        let mut entry = map
            .get(key)
            .filter(|entry| {
                entry.pid == 0
                    && entry.run_id == key
                    && Arc::ptr_eq(&entry.killed, token)
                    && !token.load(std::sync::atomic::Ordering::SeqCst)
            })
            .cloned()
            .ok_or("send cancelled")?;
        let result = complete(&mut entry);
        for pending in map
            .values_mut()
            .filter(|pending| Arc::ptr_eq(&pending.killed, token))
        {
            *pending = entry.clone();
        }
        if let Some(alias) = session {
            map.entry(alias.to_owned()).or_insert(entry);
        }
        Ok(result)
    }

    /// Release only this launch's placeholders. A registered child or a
    /// same-ID retry has its own lifetime and must remain interruptible.
    pub(super) fn release_launch(&self, key: &str, token: &Arc<std::sync::atomic::AtomicBool>) {
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if map.get(key).is_some_and(|entry| {
            entry.pid == 0
                && entry.child.is_none()
                && entry.run_id == key
                && Arc::ptr_eq(&entry.killed, token)
        }) {
            // A parked process may still be holding this launch's handoff.
            token.store(true, std::sync::atomic::Ordering::SeqCst);
            map.retain(|_, entry| entry.run_id != key || entry.pid != 0 || entry.child.is_some());
        }
    }
    /// Remove only if the entry is still the same child (pid match): a run
    /// that lost its session key to nothing must not evict another run's
    /// entry that now lives under that key.
    pub(crate) fn remove_if_pid(&self, key: &str, pid: u32) {
        let mut removed_run = None;
        if let Ok(mut predictions) = self.6.lock() {
            if predictions.get(key).map(|parked| parked.entry.pid) == Some(pid) {
                predictions.remove(key);
                removed_run = Some(key.to_string());
            }
        }
        if let Ok(mut map) = self.0.lock() {
            if map.get(key).map(|entry| entry.pid) == Some(pid) {
                if let Some(entry) = map.remove(key) {
                    removed_run = Some(entry.run_id);
                }
            }
        }
        if let Some(run_id) = removed_run {
            self.prune_prompt_suggestions_gate(&run_id);
        }
    }
    /// Backstop for the abort path in `kill`: an aborted reader never
    /// reaches its `remove_if_pid` calls, so its entries would pin a run
    /// slot forever (no sweeper walks dead pids). Drop every entry still
    /// owned by this run here. Run id AND pid must both match — a client
    /// retry that reused the run id, or an OS-recycled pid, must not evict
    /// the live successor.
    pub(crate) fn remove_run_if_pid(&self, run_id: &str, pid: u32) {
        if let Ok(mut predictions) = self.6.lock() {
            if predictions.get(run_id).map(|parked| parked.entry.pid) == Some(pid) {
                predictions.remove(run_id);
            }
        }
        if let Ok(mut map) = self.0.lock() {
            map.retain(|_, entry| entry.run_id != run_id || entry.pid != pid);
        }
        self.prune_prompt_suggestions_gate(run_id);
    }
}
/// Synthetic registry identity for virtual (host-stream) runs: they own no
/// process, but the registry's dedup/remove paths are pid-keyed, so each run
/// gets a unique token well above any real pid. Never passed to an OS call.
pub(crate) fn next_virtual_pid() -> u32 {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(u32::MAX / 2);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
mod registry_tests;
