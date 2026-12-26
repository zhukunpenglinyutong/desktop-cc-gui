//! Live engine child-process registry: session/run-id keyed entries,
//! interrupt routing, and teardown sweeps.

use super::reader::READER_SETTLE_GRACE;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use tokio::io::AsyncWriteExt;
use tokio::process::Child;
use tokio::sync::{oneshot, Mutex as TokioMutex};

// ==================== Process registry ====================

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
/// Prompt suggestions are intentionally not part of this comparison: they are
/// gated per turn and toggling them must not kill a live background task.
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

pub(crate) struct SessionEditGuard<'a> {
    registry: &'a ProcessRegistry,
    session_id: &'a str,
}

impl Drop for SessionEditGuard<'_> {
    fn drop(&mut self) {
        self.registry.3.lock().unwrap_or_else(|e| e.into_inner()).remove(self.session_id);
    }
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
    /// Atomically exclude existing/launching turns and new sends to this session.
    pub(crate) fn begin_session_edit<'a>(&'a self, session_id: &'a str) -> Result<SessionEditGuard<'a>, String> {
        let map = self.0.lock().map_err(|_| "native session process registry is unavailable".to_string())?;
        if map.contains_key(session_id) {
            return Err("native session cannot be edited while a turn is running or launching".into());
        }
        let mut edits = self.3.lock().map_err(|_| "native session edit registry is unavailable".to_string())?;
        if !edits.insert(session_id.to_string()) {
            return Err("native session save is already in progress".into());
        }
        Ok(SessionEditGuard { registry: self, session_id })
    }

    /// Call under the launch map lock, before inserting the run reservation.
    pub(crate) fn ensure_session_not_editing(&self, session_id: Option<&str>) -> Result<(), String> {
        let Some(session_id) = session_id else { return Ok(()); };
        let edits = self.3.lock().map_err(|_| "native session edit registry is unavailable".to_string())?;
        if edits.contains(session_id) {
            return Err("native session is being saved; wait for the save to finish".into());
        }
        Ok(())
    }

    /// 注册答题命令需要等待的 JSON-RPC 回复，并按运行 id 隔离 app-server 连接。
    pub(crate) fn register_pending_rpc_reply(
        &self,
        run_id: &str,
        request_id: &str,
    ) -> Result<oneshot::Receiver<Result<Value, String>>, String> {
        let (sender, receiver) = oneshot::channel();
        let mut pending = self
            .1
            .lock()
            .map_err(|_| "pending RPC reply state is poisoned".to_string())?;
        let key = (run_id.to_string(), request_id.to_string());
        if pending.contains_key(&key) {
            return Err("a reply is already pending for this RPC request".to_string());
        }
        pending.insert(key, sender);
        Ok(receiver)
    }

    /// 处理 app-server 读取循环收到的回复。
    pub(crate) fn resolve_pending_rpc_reply(
        &self,
        run_id: &str,
        request_id: &str,
        result: Result<Value, String>,
    ) -> bool {
        let sender = self
            .1
            .lock()
            .ok()
            .and_then(|mut pending| pending.remove(&(run_id.to_string(), request_id.to_string())));
        match sender {
            Some(sender) => sender.send(result).is_ok(),
            None => false,
        }
    }

    /// 移除写入失败或等待超时的答题请求。
    pub(crate) fn remove_pending_rpc_reply(&self, run_id: &str, request_id: &str) {
        if let Ok(mut pending) = self.1.lock() {
            pending.remove(&(run_id.to_string(), request_id.to_string()));
        }
    }

    /// app-server 回合在回复前结束时，唤醒仍在等待的答题命令。
    pub(crate) fn settle_pending_rpc_replies(&self, run_id: &str) {
        let pending = match self.1.lock() {
            Ok(mut pending) => {
                let keys: Vec<_> = pending
                    .keys()
                    .filter(|(pending_run, _)| pending_run.as_str() == run_id)
                    .cloned()
                    .collect();
                keys.into_iter()
                    .filter_map(|key| pending.remove(&key))
                    .collect::<Vec<_>>()
            }
            Err(_) => return,
        };
        for sender in pending {
            let _ = sender.send(Err(
                "Codex turn ended before the answer was acknowledged".to_string(),
            ));
        }
    }

    /// Clone the entry registered under `key` (run id or session id).
    pub(crate) fn get(&self, key: &str) -> Option<ChildEntry> {
        self.0
            .lock()
            .ok()
            .and_then(|map| map.get(key).cloned())
            .or_else(|| self.prediction(key))
    }

    pub(crate) fn prediction(&self, run_id: &str) -> Option<ChildEntry> {
        self.6.lock().unwrap_or_else(|e| e.into_inner())
            .get(run_id).map(|parked| parked.entry.clone())
    }

    /// 有界分离辅助阶段，释放活跃会话别名，避免用户下一次发送被旧预测占用。
    /// 同时记住会话 id，便于同会话新发送或按会话停止时及时终止旧预测进程。
    pub(crate) fn park_prediction(&self, engine: &str, run_id: &str, session_id: Option<&str>) -> bool {
        const MAX_PREDICTION_RUNS: usize = 16;
        let Ok(mut active) = self.0.lock() else { return false; };
        let Some(entry) = active.values().find(|entry| entry.run_id == run_id).cloned() else { return false; };
        let session_id = session_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                active
                    .iter()
                    .find(|(k, e)| e.run_id == run_id && k.as_str() != run_id)
                    .map(|(k, _)| k.clone())
            });
        // Lock order: active -> gate -> parked. Keep the gate until insertion
        // so cancellation either prevents parking or sees the parked process.
        let gate = self.7.lock().unwrap_or_else(|e| e.into_inner());
        if !gate.allowed.contains(run_id) || entry.killed.load(std::sync::atomic::Ordering::SeqCst) {
            return false;
        }
        let Ok(mut predictions) = self.6.lock() else { return false; };
        if predictions.len() >= MAX_PREDICTION_RUNS || predictions.contains_key(run_id) {
            return false;
        }
        predictions.insert(run_id.to_string(), ParkedPrediction {
            entry, engine: engine.to_string(), session_id,
        });
        active.retain(|_, entry| entry.run_id != run_id);
        true
    }

    /// Capture before reading settings. A disable invalidates in-flight sends
    /// even if the user enables predictions again before stdin is writable.
    pub(crate) fn prediction_generation(&self) -> u64 {
        self.7.lock().unwrap_or_else(|e| e.into_inner()).generation
    }

    pub(crate) fn activate_prediction(&self, run_id: &str, generation: Option<u64>) -> bool {
        let mut gate = self.7.lock().unwrap_or_else(|e| e.into_inner());
        let allowed = generation == Some(gate.generation);
        if allowed {
            gate.allowed.insert(run_id.to_owned());
        } else {
            gate.allowed.remove(run_id);
        }
        allowed
    }

    #[cfg(test)]
    pub(crate) fn allow_prompt_suggestions(&self, run_id: &str, allowed: bool) {
        self.activate_prediction(run_id, allowed.then(|| self.prediction_generation()));
    }

    pub(crate) fn prompt_suggestions_allowed(&self, run_id: &str) -> bool {
        self.7.lock().unwrap_or_else(|e| e.into_inner()).allowed.contains(run_id)
    }

    fn prune_prompt_suggestions_gate(&self, run_id: &str) {
        let active = self.0.lock().map(|map| map.values().any(|entry| entry.run_id == run_id));
        if !matches!(active, Ok(false)) {
            return;
        }
        let parked = self.6.lock().map(|predictions| predictions.contains_key(run_id));
        if !matches!(parked, Ok(false)) {
            return;
        }
        self.activate_prediction(run_id, None);
    }

    /// 保存关闭开关时同步撤销所有活跃回合的预测权限，并标记取消已停靠的预测尾部；
    /// 进程清理在锁外处理，不能按会话别名误停正常聊天。
    pub(crate) fn cancel_predictions(self: &Arc<Self>) {
        let mut gate = self.7.lock().unwrap_or_else(|e| e.into_inner());
        gate.generation = gate.generation.wrapping_add(1);
        gate.allowed.clear();
        let entries: Vec<_> = self.6.lock().unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|parked| {
                parked.entry.killed.store(true, std::sync::atomic::Ordering::SeqCst);
                parked.entry.clone()
            })
            .collect();
        drop(gate);
        if entries.is_empty() {
            return;
        }
        let registry = Arc::clone(self);
        tauri::async_runtime::spawn_blocking(move || {
            for entry in entries {
                registry.stop_prediction_if_current(entry);
            }
        });
    }

    /// 只快照同引擎同会话的旧预测，不按可能已被复用的会话别名终止活跃运行。
    pub(crate) async fn stop_predictions_for_session(self: &Arc<Self>, engine: &str, session_id: &str) {
        let entries: Vec<_> = self.6.lock().unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|p| p.engine == engine && p.session_id.as_deref() == Some(session_id))
            .map(|p| p.entry.clone())
            .collect();
        if entries.is_empty() {
            return;
        }
        let registry = Arc::clone(self);
        if let Err(error) = tokio::task::spawn_blocking(move || registry.kill_entries(entries)).await {
            eprintln!("[engine] stopping previous prompt predictions failed: {error}");
        }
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

    pub(crate) async fn answer_tool_permission(
        &self,
        run_id: &str,
        request_id: String,
        answer: Option<&Value>,
    ) -> Result<(), String> {
        let allow = match answer {
            None => false,
            Some(value) if *value == serde_json::json!({ "decision": "allow" }) => true,
            Some(_) => return Err("invalid tool permission decision".into()),
        };
        let sender = self.5.lock()
            .map_err(|_| "tool permission state is poisoned".to_string())?
            .get(run_id).cloned()
            .ok_or_else(|| "tool permission request has ended".to_string())?;
        let (reply, response) = oneshot::channel();
        sender.send(ToolPermissionDecision { request_id, allow, reply }).await
            .map_err(|_| "tool permission request has ended".to_string())?;
        response.await.map_err(|_| "tool permission request has ended".to_string())?
    }

    /// Write one NDJSON control line to a live run's interactive stdin.
    /// Err when the run is unknown, its stdin is already closed, or the
    /// pipe refuses the write — a swallowed failure would leave the CLI
    /// parked while the caller believes the answer landed.
    // Capture the pipe before spawning a reply. A turn switch can retire its
    // run id while the previous frame still holds the write lock.
    pub(crate) fn write_line(
        &self,
        key: &str,
        line: String,
    ) -> impl std::future::Future<Output = Result<(), String>> + Send + 'static {
        let stdin = self.get(key).and_then(|entry| entry.stdin);
        async move {
            let stdin =
                stdin.ok_or_else(|| "the session is no longer accepting input".to_string())?;
            let mut guard = stdin.lock().await;
            let handle = guard
                .as_mut()
                .ok_or_else(|| "the session's stdin is already closed".to_string())?;
            handle
                .write_all(line.as_bytes())
                .await
                .map_err(|e| format!("write to the session's stdin: {e}"))?;
            handle
                .write_all(b"\n")
                .await
                .map_err(|e| format!("write to the session's stdin: {e}"))
        }
    }

    /// Close a run's interactive stdin: the CLI treats EOF as the end of the
    /// session and exits once the current turn is done.
    pub(crate) fn close_stdin(&self, key: &str) {
        let Some(stdin) = self.get(key).and_then(|entry| entry.stdin) else {
            return;
        };
        tokio::spawn(async move {
            *stdin.lock().await = None;
        });
    }
    /// Hand a host-stream driver's interactive stdin to the registry. Those
    /// drivers spawn their own child (the entry has `child: None`), but an
    /// answer to a parked question still rides that child's stdin, so
    /// `write_line` has to find it. One run is keyed twice (run id + session
    /// alias) and the alias was cloned before the child existed: both copies
    /// get the same handle or answering by session id would miss.
    pub(crate) fn set_stdin(
        &self,
        key: &str,
        stdin: Arc<TokioMutex<Option<tokio::process::ChildStdin>>>,
    ) {
        if let Ok(mut map) = self.0.lock() {
            let Some(run_id) = map.get(key).map(|entry| entry.run_id.clone()) else {
                return;
            };
            for entry in map.values_mut().filter(|entry| entry.run_id == run_id) {
                entry.stdin = Some(Arc::clone(&stdin));
            }
        }
    }

    /// Drain and return the request ids of a run's pending questions.
    pub(crate) fn take_questions(&self, key: &str) -> Vec<String> {
        let Some(entry) = self.get(key) else {
            return Vec::new();
        };
        let Ok(mut questions) = entry.questions.lock() else {
            return Vec::new();
        };
        let ids: Vec<String> = questions.keys().cloned().collect();
        questions.clear();
        ids
    }
    /// Drain and return a run's parked plan-review contexts as
    /// (plan_id, revision, context): the native request dies with the run, so
    /// the settle path expires every record still open for approval.
    pub(crate) fn take_plans(&self, key: &str) -> Vec<(String, i64, Value)> {
        let Some(entry) = self.get(key) else {
            return Vec::new();
        };
        let Ok(mut plans) = entry.plans.lock() else {
            return Vec::new();
        };
        plans
            .drain()
            .map(|(plan_id, context)| {
                let revision = context
                    .get("revision")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                (plan_id, revision, context)
            })
            .collect()
    }

    /// Record that `run_id` settled its turn but still waits for the CLI's
    /// follow-up turn on `session_id`, snapshotting its launch settings so a
    /// later send can tell whether the live process still matches them.
    pub(crate) fn set_awaiting_followup(
        &self,
        session_id: &str,
        run_id: &str,
        prefs: FollowupPrefs,
        prompt_suggestions: bool,
    ) -> oneshot::Receiver<FollowupRequest> {
        let (sender, receiver) = oneshot::channel();
        if let Ok(mut map) = self.2.lock() {
            map.insert(
                session_id.to_string(),
                ParkedTurn {
                    input: Some(sender),
                    identity: Arc::new(AwaitingFollowup {
                        session_id: session_id.to_string(),
                        run_id: run_id.to_string(),
                        prefs,
                        prompt_suggestions,
                    }),
                },
            );
        }
        receiver
    }

    /// Whether `run_id` settled its turn but stays for a background task's
    /// follow-up turn (see `set_awaiting_followup`).
    pub fn is_awaiting_followup(&self, run_id: &str) -> bool {
        self.2
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .any(|waiting| waiting.identity.run_id == run_id)
    }

    /// The run no longer waits (follow-up arrived, run settled or exited).
    pub(crate) fn clear_awaiting_followup(&self, run_id: &str) {
        if let Ok(mut map) = self.2.lock() {
            map.retain(|_, waiting| waiting.identity.run_id != run_id);
        }
    }

    pub(crate) fn awaiting_followup(&self, session_id: &str) -> Option<Arc<AwaitingFollowup>> {
        let map = self.2.lock().ok()?;
        let parked = map.get(session_id)?;
        parked.input.as_ref().map(|_| Arc::clone(&parked.identity))
    }

    // Keep MCP waiting while the CLI is starting its own reply.
    pub(crate) fn close_followup_input(&self, run: &str) {
        if let Ok(mut map) = self.2.lock() {
            if let Some(parked) = map.values_mut().find(|p| p.identity.run_id == run) {
                parked.input.take();
            }
        }
    }

    // Compare the exact generation and claim the sender under the same lock.
    pub(crate) fn take_awaiting_followup(
        &self,
        expected: &Arc<AwaitingFollowup>,
    ) -> Option<oneshot::Sender<FollowupRequest>> {
        let mut map = self.2.lock().ok()?;
        let current = map.get_mut(&expected.session_id)?;
        if !Arc::ptr_eq(&current.identity, expected) {
            return None;
        }
        // Claim only the input. MCP must keep waiting until the reader actually
        // switches owners, publishes a resumption, or exits.
        current.input.take()
    }

    // 由读取器串行切换轮次。只有进程和管道属于旧轮，新轮使用自己的取消标志和回调。
    pub(crate) fn switch_claude_turn(
        &self,
        session: &str,
        old: &str,
        new: &str,
        reuse: bool,
    ) -> Result<ChildEntry, String> {
        let mut map = self.0.lock().map_err(|e| e.to_string())?;
        let previous = map.get(old).ok_or("CCGUI_FOLLOWUP_CHANGED")?.clone();
        let mut next = map.get(new).ok_or("CCGUI_FOLLOWUP_CHANGED")?.clone();
        if previous.killed.load(std::sync::atomic::Ordering::SeqCst)
            || next.killed.load(std::sync::atomic::Ordering::SeqCst)
            || map.get(session).is_none_or(|e| e.run_id != old)
        {
            return Err("CCGUI_FOLLOWUP_CHANGED".into());
        }
        if reuse {
            next.child = previous.child;
            next.pid = previous.pid;
            next.stdin = previous.stdin;
            next.reader_abort = previous.reader_abort;
            map.retain(|_, entry| entry.run_id != old);
            map.insert(new.to_string(), next.clone());
            let mut senders = self.5.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(sender) = senders.remove(old) {
                senders.insert(new.to_string(), sender);
            }
        }
        map.insert(session.to_string(), next.clone());
        drop(map);
        self.clear_awaiting_followup(old);
        Ok(next)
    }

    pub(crate) fn release_claude_session(&self, session: &str, run: &str) {
        if let Ok(mut map) = self.0.lock() {
            if session != run && map.get(session).is_some_and(|e| e.run_id == run) {
                map.remove(session);
            }
        }
    }

    pub(crate) fn close_idle_codebuddy(&self, session_id: &str) {
        let Ok(active) = self.0.lock() else { return };
        if active.contains_key(session_id) {
            return;
        }
        if let Ok(mut idle) = self.4.lock() {
            if let Some(parked) = idle.get_mut(session_id) {
                parked.resume.take();
            }
        }
    }

    pub(crate) async fn retire_codebuddy(&self, session_id: &str) -> Result<(), String> {
        let exited = self.4.lock().ok().and_then(|mut pool| {
            let parked = pool.get_mut(session_id)?;
            parked.resume.take();
            Some(parked.exited.clone())
        });
        if let Some(mut exited) = exited {
            tokio::time::timeout(READER_SETTLE_GRACE, exited.changed())
                .await
                .map_err(|_| "Timed out waiting for the CodeBuddy process to exit")?
                .ok();
        }
        Ok(())
    }

    /// Move a parked child into the reserved run while both maps are locked.
    /// Shutdown and interrupt can always find the child in one of the maps.
    pub(crate) fn activate_codebuddy(&self, run_id: &str, session_id: &str, child: &ChildEntry) -> bool {
        let mut active = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut idle = self.4.lock().unwrap_or_else(|e| e.into_inner());
        let Some(reserved) = active.get(run_id).cloned() else {
            return false;
        };
        if !idle.get(session_id).is_some_and(|parked| parked.entry.pid == child.pid) {
            return false;
        }
        let entry = ChildEntry {
            child: child.child.clone(),
            pid: child.pid,
            stdin: child.stdin.clone(),
            ..reserved
        };
        for key in [run_id, session_id] {
            if let Some(reserved) = active.get_mut(key).filter(|entry| entry.run_id == run_id) {
                *reserved = entry.clone();
            }
        }
        idle.remove(session_id);
        true
    }

    pub(crate) fn insert(&self, key: String, entry: ChildEntry) {
        if let Ok(mut map) = self.0.lock() {
            for reserved in map.values_mut().filter(|reserved| reserved.pid == 0 && reserved.run_id == entry.run_id) {
                *reserved = entry.clone();
            }
            map.insert(key, entry);
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.0.lock().map(|map| map.len()).unwrap_or(0)
    }

    /// Register a second lookup key for the same live child without
    /// replacing an unrelated concurrent run. A resumed session is keyed
    /// here at spawn: its id is preassigned, so the engine's own session
    /// announcement equals it and never triggers a rekey.
    pub(crate) fn insert_alias(&self, key: String, entry: ChildEntry) {
        if let Ok(mut map) = self.0.lock() {
            if !map.contains_key(&key) {
                map.insert(key, entry);
            }
        }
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

    /// Drop a failed launch's reservation and its preassigned session aliases.
    /// Registered real/virtual runs must remain interruptible.
    pub(crate) fn remove_reservation(&self, key: &str) {
        if let Ok(mut map) = self.0.lock() {
            let reserved = map
                .get(key)
                .map(|entry| entry.child.is_none() && entry.pid == 0)
                .unwrap_or(false);
            if reserved {
                map.retain(|_, entry| entry.run_id != key || entry.pid != 0 || entry.child.is_some());
            }
        }
        self.prune_prompt_suggestions_gate(key);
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
            if predictions.get(run_id).map(|parked| parked.entry.pid) == Some(pid) { predictions.remove(run_id); }
        }
        if let Ok(mut map) = self.0.lock() {
            map.retain(|_, entry| entry.run_id != run_id || entry.pid != pid);
        }
        self.prune_prompt_suggestions_gate(run_id);
    }

    /// Kill one entry (pid-reuse guarded). Returns false when the child was
    /// already reaped — nothing left to signal. Virtual runs (no child) only
    /// raise the killed flag: the transport task observes it on its next
    /// loop tick, cancels the host-side turn, and settles the turn itself.
    fn kill_entry(
        child: Option<&Arc<TokioMutex<tokio::process::Child>>>,
        pid: u32,
        killed: &Arc<std::sync::atomic::AtomicBool>,
    ) -> bool {
        killed.store(true, std::sync::atomic::Ordering::SeqCst);
        let Some(child) = child else {
            return true;
        };
        if let Ok(mut guard) = child.try_lock() {
            // Pid-reuse guard: a reaped child's pid may already belong to
            // someone else — never signal a group we no longer own.
            match guard.try_wait() {
                Ok(Some(_)) => false,
                _ => {
                    kill_process_group(pid);
                    let _ = guard.start_kill();
                    true
                }
            }
        } else {
            // The runner holds the lock only while reaping post-EOF; that
            // window is tiny and the kill flag already settles the turn.
            kill_process_group(pid);
            true
        }
    }

    /// Kill **every** entry matching `key`: the map key (native session id or
    /// run id) and the recorded run id both match. One session resumed into
    /// several parallel runs must all die on a single stop, or the survivors
    /// keep streaming and fight the next run over the session file.
    pub fn kill(self: &Arc<Self>, key: &str) -> bool {
        let entries = match self.0.lock() {
            Ok(map) => {
                let mut idle = self.4.lock().unwrap_or_else(|e| e.into_inner());
                let parked = idle.iter_mut().filter_map(|(session, process)| {
                    if session != key && process.entry.run_id != key {
                        return None;
                    }
                    process.resume.take();
                    Some(&process.entry)
                });
                let predictions = self.6.lock().unwrap_or_else(|e| e.into_inner());
                let predicted = predictions.values().filter_map(|parked| {
                    if parked.entry.run_id == key || parked.session_id.as_deref() == Some(key) {
                        Some(&parked.entry)
                    } else {
                        None
                    }
                });
                let mut seen_pids = std::collections::HashSet::new();
                map.iter()
                    .filter(|(k, e)| *k == key || e.run_id == key)
                    .map(|(_, entry)| entry)
                    .chain(parked)
                    .chain(predicted)
                    .filter(|entry| {
                        // A parked child may be handing off to a pid-0 reservation.
                        // Mark both before releasing the registry locks.
                        entry.killed.store(true, std::sync::atomic::Ordering::SeqCst);
                        seen_pids.insert(entry.pid)
                    })
                    .cloned()
                    .collect()
            }
            Err(_) => Vec::new(),
        };
        self.kill_entries(entries)
    }

    fn kill_entries(self: &Arc<Self>, entries: Vec<ChildEntry>) -> bool {
        // No Iterator::any here: it short-circuits on the first true, which
        // would leave every later parallel run alive — the exact bug this
        // aggregate kill exists to fix.
        let mut killed_any = false;
        for entry in &entries {
            killed_any |= Self::kill_entry(entry.child.as_ref(), entry.pid, &entry.killed);
        }
        // Backstop for a child that ignores SIGKILL (uninterruptible
        // sleep): its reader parks on wait() after EOF, pinning the Arcs it
        // owns. Abort it after a grace long enough for a healthy settle
        // (kill → EOF → wait → terminal event, milliseconds in practice) —
        // on an already-finished task abort is a no-op, so normal stop
        // semantics are unchanged. kill() only runs inside a runtime
        // (spawn_blocking callers), so tokio::spawn is safe here.
        for entry in entries {
            if let Some(handle) = entry.reader_abort.get() {
                let handle = handle.clone();
                // The abort skips the reader's own remove_if_pid cleanup:
                // drain the run's entries here or its slots stay pinned
                // until app exit. On a healthy settle this is a no-op.
                let registry = Arc::clone(self);
                let run_id = entry.run_id;
                let pid = entry.pid;
                tokio::spawn(async move {
                    tokio::time::sleep(READER_SETTLE_GRACE).await;
                    handle.abort();
                    registry.remove_run_if_pid(&run_id, pid);
                });
            }
        }
        killed_any
    }

    /// EOF 宽限期结束后只处理原来的预测实例，正常退出或已经换代时直接返回。
    pub(crate) fn stop_prediction_if_current(self: &Arc<Self>, entry: ChildEntry) {
        if self.prediction(&entry.run_id).is_some_and(|current| Arc::ptr_eq(&current.killed, &entry.killed)) {
            self.kill_entries(vec![entry]);
        }
    }

    pub fn kill_all(&self) {
        // Blocking lock on the teardown path: skipping children because the
        // lock was briefly contended would leak engine processes.
        let mut entries: Vec<ChildEntry> = {
            let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
            let mut idle = self.4.lock().unwrap_or_else(|e| e.into_inner());
            for entry in map.values() {
                entry.killed.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            let mut predictions = self.6.lock().unwrap_or_else(|e| e.into_inner());
            map.drain().map(|(_, entry)| entry)
                .chain(idle.drain().map(|(_, process)| process.entry))
                .chain(predictions.drain().map(|(_, parked)| parked.entry))
                .collect()
        };
        // rekey keys one child under BOTH its session id and run id:
        // de-duplicate by pid or the sweep signals the same process group
        // twice (a second, doomed taskkill on Windows).
        entries.sort_by_key(|e| e.pid);
        entries.dedup_by_key(|e| e.pid);
        for entry in entries {
            entry.killed.store(true, std::sync::atomic::Ordering::SeqCst);
            // Virtual runs own no process group; their task aborts below/via
            // the abort handle.
            if let Some(child) = entry.child.as_ref() {
                kill_process_group(entry.pid);
                if let Ok(mut guard) = child.try_lock() {
                    let _ = guard.start_kill();
                }
            }
            // Teardown: abort the reader outright so it drops its
            // registry/sink Arcs now instead of parking on wait() past
            // exit. Settle events would go nowhere anyway (the window is
            // being destroyed).
            if let Some(handle) = entry.reader_abort.get() {
                handle.abort();
            }
        }
    }
}

impl Drop for ProcessRegistry {
    fn drop(&mut self) {
        // &mut self makes locking unnecessary; poisoning must not skip the
        // kill sweep either (a panicked run leaves live children).
        let map = self.0.get_mut().unwrap_or_else(|e| e.into_inner());
        let idle = self.4.get_mut().unwrap_or_else(|e| e.into_inner());
        let predictions = self.6.get_mut().unwrap_or_else(|e| e.into_inner());
        let mut entries: Vec<ChildEntry> = map.drain().map(|(_, entry)| entry)
            .chain(idle.drain().map(|(_, process)| process.entry))
            .chain(predictions.drain().map(|(_, parked)| parked.entry))
            .collect();
        // Same double-keying as kill_all: signal each process group once.
        entries.sort_by_key(|e| e.pid);
        entries.dedup_by_key(|e| e.pid);
        for entry in entries {
            entry.killed.store(true, std::sync::atomic::Ordering::SeqCst);
            // Virtual runs own no process group; their task aborts below/via
            // the abort handle.
            if let Some(child) = entry.child.as_ref() {
                kill_process_group(entry.pid);
                if let Ok(mut guard) = child.try_lock() {
                    let _ = guard.start_kill();
                }
            }
        }
    }
}

/// SIGKILL the child's whole process group (spawn used `process_group(0)`,
/// so pgid == pid). Grandchildren holding the stdout pipe die too, which is
/// what lets the reader task observe EOF and drain the registry.
#[cfg(unix)]
pub(crate) fn kill_process_group(pid: u32) {
    // SAFETY: kill with a negated pgid signals the group; no memory touched.
    unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
}

/// Windows has no process groups; npm CLIs spawn as `cmd /c x.cmd`, so the
/// real CLI (node/bun) is a grandchild. `taskkill /T /F` walks the tree from
/// the wrapper down.
///
/// This MUST complete before the caller terminates the direct child. It used
/// to be fire-and-forget, and `kill_entry`'s `start_kill()` killed the
/// wrapper first: by the time taskkill ran, its target pid was gone, the
/// tree walk found nothing, and the real CLI kept streaming as an orphan
/// (dangling ppid) long after the user pressed Stop. Waiting here is what
/// makes the stop button actually stop the engine.
#[cfg(not(unix))]
pub(crate) fn kill_process_group(pid: u32) {
    let mut command = std::process::Command::new("taskkill");
    command
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let Ok(mut killer) = command.spawn() else {
        return;
    };
    // Bounded: app teardown sweeps every child, and a wedged taskkill must
    // not hang the exit path. Normal completion is tens of milliseconds.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        match killer.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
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
mod registry_tests {
    use super::*;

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
        registry.set_awaiting_followup("s-1", "run-1", prefs(), true);
        registry.set_awaiting_followup("s-2", "run-2", prefs(), true);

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
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing(),
        );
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
        let status = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            async { child.lock().await.wait().await.unwrap() },
        )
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
        assert!(registry.4.lock().unwrap().remove("session").unwrap().resume.is_none());
    }

    #[test]
    fn full_codebuddy_idle_pool_retires_only_the_longest_idle_process() {
        use super::super::codebuddy::{make_room_for_idle, IdleProcess, MAX_IDLE_PROCESSES};
        let start = std::time::Instant::now();
        let mut receivers = Vec::new();
        let mut pool = HashMap::new();
        let mut park = |pool: &mut HashMap<String, IdleProcess>, session: &str, age: u64, live: bool| {
            let (resume, next) = tokio::sync::oneshot::channel();
            receivers.push(next);
            let (_, exited) = tokio::sync::watch::channel(());
            pool.insert(session.to_string(), IdleProcess {
                entry: stub_entry(session, 1),
                signature: [0; 32],
                resume: live.then_some(resume),
                exited,
                parked_at: start - std::time::Duration::from_secs(age),
            });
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
        registry.set_awaiting_followup("session-b", "run-b", prefs, true);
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
        assert!(registry.0.try_lock().is_ok(), "remote I/O must not hold the process map lock");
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
        registry.remove_reservation("launching-run");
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
        registry.ensure_session_not_editing(Some("another-session")).unwrap();
        drop(edit);
        assert!(registry.begin_session_edit("edited").is_ok());
    }

    #[test]
    fn launch_session_alias_upgrades_and_failed_launch_releases_its_edit_block() {
        let registry = ProcessRegistry::default();
        registry.insert("launch".into(), stub_entry("launch", 0));
        registry.insert_alias("edited".into(), stub_entry("launch", 0));
        registry.insert("launch".into(), stub_entry("launch", 101));
        assert_eq!(registry.get("edited").unwrap().pid, 101);
        registry.remove_run_if_pid("launch", 101);
        registry.insert("failed".into(), stub_entry("failed", 0));
        registry.insert_alias("edited".into(), stub_entry("failed", 0));
        registry.remove_reservation("failed");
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
        let reserve =
            |id, old| super::super::reserve_chat_run(&registry, "claude", Some("session"), id, false, old);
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
    fn prediction_revoked_after_done_check_cannot_park() {
        let registry = Arc::new(ProcessRegistry::default());
        let entry = stub_entry("just-done", 42);
        registry.insert(entry.run_id.clone(), entry.clone());
        registry.allow_prompt_suggestions(&entry.run_id, true);
        assert!(registry.prompt_suggestions_allowed(&entry.run_id));
        // Done passed its early check, then the settings write won the race.
        registry.cancel_predictions();
        assert!(!registry.park_prediction("claude", &entry.run_id, Some("session")));
        assert!(registry.prediction(&entry.run_id).is_none());
        assert!(!entry.killed.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn delayed_prediction_stop_cannot_kill_a_replacement() {
        let registry = Arc::new(ProcessRegistry::default());
        let old = stub_entry("reused", 42);
        registry.insert("reused".into(), old.clone());
        registry.allow_prompt_suggestions("reused", true);
        assert!(registry.park_prediction("claude", "reused", Some("session")));
        registry.remove_run_if_pid("reused", old.pid);
        let new = stub_entry("reused", 42);
        registry.insert("reused".into(), new.clone());
        registry.allow_prompt_suggestions("reused", true);
        assert!(registry.park_prediction("claude", "reused", Some("session")));
        registry.stop_prediction_if_current(old);
        assert!(!new.killed.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn prediction_tail_releases_chat_slot_and_alias_but_remains_controllable() {
        let registry = Arc::new(ProcessRegistry::default());
        let entry = stub_entry("predicting", 9);
        let killed = entry.killed.clone();
        registry.insert("predicting".into(), entry.clone());
        registry.insert_alias("session".into(), entry);
        registry.allow_prompt_suggestions("predicting", true);
        assert!(registry.park_prediction("claude", "predicting", Some("session")));
        assert_eq!(registry.active_run_count(), 0);
        assert!(registry.get("session").is_none());
        assert!(registry.get("predicting").is_some());
        assert!(registry.live_run_ids(&["predicting".into()]).is_empty());
        assert!(registry.kill("predicting"));
        assert!(killed.load(std::sync::atomic::Ordering::SeqCst));
        registry.remove_if_pid("predicting", 8);
        assert!(registry.get("predicting").is_some());
        registry.remove_if_pid("predicting", 9);
        assert!(registry.get("predicting").is_none());
        assert!(registry.prediction("predicting").is_none());
    }

    #[tokio::test]
    async fn prediction_tail_can_be_preempted_by_session_without_touching_active_runs() {
        let registry = Arc::new(ProcessRegistry::default());
        let old = stub_entry("predicting-old", 11);
        let old_killed = old.killed.clone();
        registry.insert("predicting-old".into(), old.clone());
        registry.insert_alias("session-1".into(), old);
        registry.allow_prompt_suggestions("predicting-old", true);
        assert!(registry.park_prediction("claude", "predicting-old", None));

        let active = stub_entry("active-new", 12);
        let active_killed = active.killed.clone();
        registry.insert("active-new".into(), active.clone());
        // 旧 run id 即使恰好成为新会话别名，也不能被当作会话中断来查找。
        registry.insert_alias("predicting-old".into(), active.clone());
        registry.insert_alias("session-1".into(), active);

        registry.stop_predictions_for_session("codex", "session-1").await;
        assert!(!old_killed.load(std::sync::atomic::Ordering::SeqCst));
        registry.stop_predictions_for_session("claude", "session-1").await;
        assert!(old_killed.load(std::sync::atomic::Ordering::SeqCst));
        assert!(!active_killed.load(std::sync::atomic::Ordering::SeqCst));

        // 按会话停止也能命中已泊车的预测进程。
        let parked2 = stub_entry("predicting-2", 13);
        let parked2_killed = parked2.killed.clone();
        registry.insert("predicting-2".into(), parked2);
        registry.allow_prompt_suggestions("predicting-2", true);
        assert!(registry.park_prediction("codex", "predicting-2", Some("session-2")));
        assert!(registry.kill("session-2"));
        assert!(parked2_killed.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test]
    async fn disabling_prediction_cancels_only_parked_tails() {
        let registry = Arc::new(ProcessRegistry::default());
        let claude = stub_entry("claude-tail", 21);
        let codex = stub_entry("codex-tail", 22);
        let active = stub_entry("active", 23);
        for (engine, entry) in [("claude", &claude), ("codex", &codex)] {
            registry.insert(entry.run_id.clone(), entry.clone());
            registry.allow_prompt_suggestions(&entry.run_id, true);
            assert!(registry.park_prediction(engine, &entry.run_id, Some("session")));
        }
        registry.insert(active.run_id.clone(), active.clone());
        registry.insert_alias("session".into(), active.clone());
        registry.allow_prompt_suggestions(&active.run_id, true);
        registry.cancel_predictions();
        assert!(claude.killed.load(std::sync::atomic::Ordering::SeqCst));
        assert!(codex.killed.load(std::sync::atomic::Ordering::SeqCst));
        assert!(!active.killed.load(std::sync::atomic::Ordering::SeqCst));
        assert!(!registry.prompt_suggestions_allowed(&active.run_id));
        assert_eq!(registry.active_run_count(), 1);
    }

    #[test]
    fn prompt_suggestion_gate_is_per_run_and_pruned_with_the_process() {
        let registry = Arc::new(ProcessRegistry::default());
        registry.insert("run-a".into(), stub_entry("run-a", 31));
        registry.allow_prompt_suggestions("run-a", true);
        registry.allow_prompt_suggestions("run-b", false);
        assert!(registry.prompt_suggestions_allowed("run-a"));
        assert!(!registry.prompt_suggestions_allowed("run-b"));

        registry.remove_run_if_pid("run-a", 31);
        assert!(!registry.prompt_suggestions_allowed("run-a"));
        registry.allow_prompt_suggestions("run-b", true);
        registry.cancel_predictions();
        assert!(!registry.prompt_suggestions_allowed("run-b"));
    }

    #[test]
    fn prediction_tails_are_bounded_and_keep_normal_launch_accounting() {
        let registry = ProcessRegistry::default();
        for i in 0..16 {
            let run = format!("prediction-{i}");
            registry.insert(run.clone(), stub_entry(&run, i + 1));
            registry.allow_prompt_suggestions(&run, true);
            assert!(registry.park_prediction("claude", &run, None));
        }
        registry.insert("overflow".into(), stub_entry("overflow", 99));
        registry.allow_prompt_suggestions("overflow", true);
        assert!(!registry.park_prediction("claude", "overflow", None));
        assert_eq!(registry.active_run_count(), 1);
        assert!(registry.get("overflow").is_some());
    }

}
