//! Stdout reader and per-turn streaming state: the capped line reader,
//! event dispatch core, and settle/cleanup path for engine process runs.

use super::claude::ToolDenial;
use super::codex_usage;
use super::events::EngineEvent;
#[cfg(test)]
use super::grok;
#[cfg(windows)]
use super::job;
use super::plan_review;
use super::registry::{kill_process_group, FollowupPrefs, ProcessRegistry};
use super::Engine;
use crate::event_sink;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
#[cfg(test)]
use tokio::process::Command;
use tokio::process::{Child, ChildStderr, ChildStdout};
use tokio::sync::Mutex as TokioMutex;

/// Grace between a Stop kill and force-aborting the reader task. A healthy
/// settle (kill → EOF → wait → terminal event) finishes in milliseconds;
/// the abort only fires when a killed child still won't die and the reader
/// would otherwise park on `wait()` forever.
pub(crate) const READER_SETTLE_GRACE: std::time::Duration = std::time::Duration::from_secs(10);
/// Silence timeout for draining the stdout pipe after the child exits. The
/// bytes the CLI wrote before dying are already buffered by the OS, so a
/// read either completes immediately or never will: a background
/// grandchild that inherited the pipe keeps it open with nothing to say.
/// Bounded by silence rather than EOF, the reader settles the run instead
/// of parking on the grandchild forever (which leaked the run's registry
/// entries — ps shows no process, yet the concurrency gate stays full).
pub(crate) const POST_EXIT_DRAIN: std::time::Duration = std::time::Duration::from_millis(200);
const PREDICTION_EXIT_GRACE: std::time::Duration = std::time::Duration::from_millis(500);
/// Hard cap on one NDJSON line from an engine. Real events are kilobytes;
/// `BufReader::lines` has no limit, so a runaway engine writing without
/// newlines would buffer the line whole and OOM the host.
pub(crate) const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;
// 任务归零不是续答完成。仅限制等待首个续答事件的时间，不限制后台任务的执行时间。
const FOLLOWUP_START_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
const TOOL_PERMISSION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

mod control;
mod dispatch;
mod frame;
mod handoff;
mod process;
mod settle;
mod transport;

pub(super) use handoff::{accept_claude_turn, stage_claude_frame};
use handoff::{
    begin_claude_frame, finish_frame, frame_live, park_codebuddy, write_codebuddy_prompt,
    ParkedCodeBuddy,
};
pub(crate) use process::run_process_reader;
use settle::finish_process;
pub(super) use transport::redact_secrets;
pub use transport::sweep_staging_dirs;
pub(crate) use transport::{
    cleanup_staged_files, read_line_capped, ring_push, spawn_reusable_stderr_capture,
    spawn_stderr_capture, spawn_stdin_writer, LineRead,
};
use transport::{reset_process_diagnostics, StderrReset};

/// Mutable per-run streaming state shared by the reader loop's dispatch.
pub(crate) struct TurnState {
    seq: u64,
    slash_catalog: Option<Arc<crate::slash_commands::snapshot::Catalog>>,
    pub(crate) native_session_id: Option<String>,
    #[cfg(any(windows, test))]
    new_agy_workspace: Option<String>,
    pub(crate) saw_done: bool,
    pub(crate) saw_error: bool,
    attempt_error: Option<String>,
    permission_deadlines: HashMap<String, tokio::time::Instant>,
    resolved_denials: HashSet<String>,
    // 主动发送切换运行编号时重建 TurnState，不能沿用上轮的输出和终态。
    saw_any_output: bool,
    pending_terminal: Option<(String, Value)>,
    exit_confirmed: bool,
    /// Start of the model-generation window currently open, if any.
    gen_open_since: Option<Instant>,
    /// The open window was opened by an explicit start marker
    /// (`Generation{active:true}`), so only an explicit end / usage report
    /// may close it — tool rows stream inside such a response.
    gen_explicit: bool,
    /// Generation milliseconds closed but not yet attached to a usage report.
    gen_ms: u64,
    /// Background tasks the CLI reported as still running.
    pending_background_tasks: usize,
    /// `done` went out while a background task was still running and the CLI
    /// is kept alive: its self-started follow-up turn is still to come.
    awaiting_followup: bool,
    /// 回复已结束但允许接收预测；使用固定截止时间，不被其它输出无限延长。
    prompt_suggestion_deadline: Option<tokio::time::Instant>,
    prompt_suggestion_received: bool,
    /// CLI 拒绝初始化能力或本地无模型回合（num_turns == 0）时置位，Done 后直接关闭 stdin。
    prompt_suggestion_disabled: bool,
    /// Unlike a local command, an initialization error applies to all turns on this pipe.
    prediction_init_rejected: bool,
    /// 预测超时主动收敛时置位，避免把随后终止进程导致的非零退出误报为 engine stderr 警告。
    prompt_suggestion_expired: bool,
    pub(super) followup_deadline: Option<tokio::time::Instant>,
    pub(super) followup_rx:
        Option<tokio::sync::oneshot::Receiver<super::registry::FollowupRequest>>,
}
impl TurnState {
    pub(crate) fn new(preassigned: Option<String>) -> Self {
        Self {
            seq: 0,
            slash_catalog: None,
            native_session_id: preassigned,
            #[cfg(any(windows, test))]
            new_agy_workspace: None,
            saw_done: false,
            saw_error: false,
            attempt_error: None,
            permission_deadlines: HashMap::new(),
            resolved_denials: HashSet::new(),
            saw_any_output: false,
            pending_terminal: None,
            exit_confirmed: false,
            gen_open_since: None,
            gen_explicit: false,
            gen_ms: 0,
            pending_background_tasks: 0,
            awaiting_followup: false,
            prompt_suggestion_deadline: None,
            prompt_suggestion_received: false,
            prompt_suggestion_disabled: false,
            prediction_init_rejected: false,
            prompt_suggestion_expired: false,
            followup_deadline: None,
            followup_rx: None,
        }
    }

    pub(super) fn next_permission_deadline(&self) -> Option<(String, tokio::time::Instant)> {
        self.permission_deadlines
            .iter()
            .min_by_key(|(_, deadline)| **deadline)
            .map(|(id, deadline)| (id.clone(), *deadline))
    }

    fn push(
        &mut self,
        sink: &Arc<event_sink::EventSink>,
        run_id: &str,
        engine_id: &str,
        kind: &str,
        data: Value,
    ) {
        self.push_meta(sink, run_id, engine_id, kind, data, None)
    }

    /// Push a usage/done report carrying the measured generation window.
    fn push_with_gen_ms(
        &mut self,
        sink: &Arc<event_sink::EventSink>,
        run_id: &str,
        engine_id: &str,
        kind: &str,
        data: Value,
        gen_ms: Option<u64>,
    ) {
        self.push_meta(sink, run_id, engine_id, kind, data, gen_ms)
    }

    fn push_meta(
        &mut self,
        sink: &Arc<event_sink::EventSink>,
        run_id: &str,
        engine_id: &str,
        kind: &str,
        data: Value,
        gen_ms: Option<u64>,
    ) {
        if !self.exit_confirmed
            && run_id.starts_with("pa-")
            && matches!(engine_id, "pi" | "codex")
            && matches!(kind, "done" | "error")
        {
            self.pending_terminal = Some((kind.to_string(), data));
            return;
        }
        self.seq += 1;
        let mut payload = serde_json::json!({
            "runId": run_id,
            "sessionId": self.native_session_id,
            "engine": engine_id,
            "seq": self.seq,
            "kind": kind,
            "data": data,
            // Emit-side timestamp (Unix ms): plugins compute throughput from
            // consecutive reports; arrival time would add IPC batching jitter.
            "ts": std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0),
        });
        if let Some(gen_ms) = gen_ms {
            // Measured generation window (stream open → close, tool execution
            // excluded) for the report that just landed. Absent on every
            // report the host could not time; consumers fall back to
            // consecutive-report timing in that case.
            payload["genMs"] = Value::from(gen_ms);
        }
        sink.push(payload);
    }

    /// Mark the model as generating: opens the window when none is open.
    /// `explicit` records an engine-provided start marker (message_start),
    /// which only an explicit end or a usage report may close.
    fn gen_begin(&mut self, explicit: bool) {
        if self.gen_open_since.is_none() {
            self.gen_open_since = Some(Instant::now());
            self.gen_explicit = explicit;
        }
    }

    /// Close the open window, accumulating its span.
    fn gen_end(&mut self) {
        if let Some(since) = self.gen_open_since.take() {
            self.gen_ms += since.elapsed().as_millis() as u64;
        }
        self.gen_explicit = false;
    }

    /// Close the open window and consume the accumulated span as this
    /// report's `genMs`. None when nothing measurable was collected, so the
    /// consumer keeps its report-to-report fallback.
    fn take_gen_ms(&mut self) -> Option<u64> {
        self.gen_end();
        let ms = std::mem::take(&mut self.gen_ms);
        (ms > 0).then_some(ms)
    }

    pub(crate) fn confirm_exit(&mut self, core: &TurnCore) {
        self.exit_confirmed = true;
        if let Some((kind, data)) = self.pending_terminal.take() {
            self.push(&core.sink, &core.run_id, &core.engine_id, &kind, data);
        }
    }
}
/// Event-routing core shared by process runs ([`RunContext`]) and virtual
/// host-stream runs ([`dsh_session::run_host_turn`]): the fields
/// `dispatch_event` needs to route engine events to the UI sink and keep the
/// registry's session aliasing in step.
pub(crate) struct TurnCore {
    pub(crate) sink: Arc<event_sink::EventSink>,
    pub(crate) registry: Arc<ProcessRegistry>,
    pub(crate) engine_id: String,
    pub(crate) run_id: String,
    /// 审批事实源:计划事件到达即落盘(engine/plan_review.rs)。驱动内部与
    /// 测试构造点没有 db 句柄时为 None——那些路径不产生计划事件。
    pub(crate) db: Option<Arc<crate::db::Db>>,
    /// Launch settings of a chat run eligible for background-follow-up
    /// parking (`Some` only for chat-sink claude runs). `None` — plugin and
    /// mission turns, other engines, tests — keeps the old settle behavior:
    /// stdin closes at `done` and the process exits instead of idling.
    pub(crate) followup: Option<FollowupPrefs>,
    pub(crate) prompt_suggestions: bool,
}

// A native session can still belong to another turn while this resume is
// cancelled or refused. Fall back to the legacy session key only when the run
// key is missing, and check both the process identity and run id before draining.
pub(crate) fn settle_pending_cards(
    core: &TurnCore,
    state: &mut TurnState,
    pid: u32,
) -> HashSet<String> {
    let Some(entry) =
        core.registry
            .entry_for_run(&core.run_id, pid, state.native_session_id.as_deref())
    else {
        return HashSet::new();
    };
    settle_entry_cards(core, state, &entry)
}

/// The entry is a snapshot. Do not re-lookup the key during notification:
/// a successor may already be using it, even with the same question id.
pub(super) fn settle_entry_cards(
    core: &TurnCore,
    state: &mut TurnState,
    entry: &super::registry::ChildEntry,
) -> HashSet<String> {
    let pending = entry.take_questions();
    for request_id in &pending {
        super::activity::observe(
            &core.run_id,
            &core.engine_id,
            &EngineEvent::QuestionSettled {
                request_id: request_id.clone(),
            },
        );
        core.push_question_settled(state, request_id);
    }
    if let Some(db) = &core.db {
        expire_pending_plans(db, entry.take_plans(), |plan_id, revision, status| {
            super::activity::observe(
                &core.run_id,
                &core.engine_id,
                &EngineEvent::PlanReviewSettled {
                    plan_id: plan_id.clone(),
                    revision,
                    status: status.clone(),
                },
            );
            core.push_plan_settled(state, plan_id, revision, status);
        });
    }
    pending.into_iter().collect()
}

/// Native requests die with the run. Expire still-open plans in storage
/// before notifying the UI. Paths without a database never park plans.
fn expire_pending_plans(
    db: &crate::db::Db,
    plans: Vec<(String, i64, Value)>,
    mut emit: impl FnMut(String, i64, String),
) {
    let parked: Vec<(String, i64)> = plans
        .into_iter()
        .map(|(plan_id, revision, _)| (plan_id, revision))
        .collect();
    if let Ok(expired) = plan_review::expire_reviews(db, &parked) {
        for (plan_id, revision, _previous) in expired {
            emit(
                plan_id,
                revision,
                plan_review::PlanStatus::Expired.as_str().to_string(),
            );
        }
    }
}

impl TurnCore {
    /// Adopt a native session id: rekey the registry entry (no overwrite) and
    /// remember it for subsequent event payloads.
    fn adopt_session_id(&self, state: &mut TurnState, id: &str, announce: bool) {
        if state.native_session_id.as_deref() == Some(id) {
            return;
        }
        state.native_session_id = Some(id.to_string());
        self.registry.rekey(&self.run_id, id.to_string());
        #[cfg(any(windows, test))]
        if !state.saw_error && !state.saw_done {
            if let (Some(db), Some(workspace)) = (&self.db, state.new_agy_workspace.take()) {
                if let Err(error) = db.remember_agy_workspace(id, &workspace) {
                    eprintln!("[agy] failed to remember launch workspace: {error}");
                }
            }
        }
        if announce {
            state.push(
                &self.sink,
                &self.run_id,
                &self.engine_id,
                "session",
                Value::String(id.to_string()),
            );
        }
    }

    /// Engines retain their native request in the registry before publishing.
    /// Only the display payload and an opaque request id cross the UI boundary.
    pub(super) fn announce_tool_permission(
        &self,
        state: &mut TurnState,
        request_id: &str,
        tool_name: &str,
        tool_use_id: Option<&str>,
        input: &Value,
    ) {
        state.permission_deadlines.insert(
            request_id.to_owned(),
            tokio::time::Instant::now() + TOOL_PERMISSION_TIMEOUT,
        );
        state.gen_end();
        super::activity::tool_permission_requested(&self.run_id, &self.engine_id, request_id);
        state.push(
            &self.sink,
            &self.run_id,
            &self.engine_id,
            "question",
            serde_json::json!({
                "requestId": request_id,
                "toolUseId": tool_use_id,
                "permission": { "toolName": tool_name, "input": input },
            }),
        );
    }

    async fn resolve_tool_permission(
        &self,
        state: &mut TurnState,
        request_id: &str,
        verdict: Result<(), ToolDenial>,
    ) -> Result<(), String> {
        let entry = self
            .registry
            .get(&self.run_id)
            .ok_or_else(|| "tool permission request has ended".to_string())?;
        let pending = entry
            .questions
            .lock()
            .map_err(|_| "question state is poisoned".to_string())?
            .get(request_id)
            .cloned()
            .ok_or_else(|| "tool permission request is no longer pending".to_string())?;
        let input = pending
            .get("claudePermission")
            .ok_or_else(|| "request is not a tool permission".to_string())?;
        let tool_name = pending["toolName"].as_str().unwrap_or("tool");
        let line =
            super::claude::tool_permission_response(request_id, tool_name, verdict.map(|()| input));
        self.registry
            .write_line(&self.run_id, line.to_string())
            .await?;
        if verdict == Err(ToolDenial::User) {
            if let Some(id) = pending["toolUseId"]
                .as_str()
                .filter(|id| !id.trim().is_empty())
            {
                state.resolved_denials.insert(id.to_string());
            }
        }
        // Only the user's own choice is a decision; automatic denials expire the card.
        let decision = match verdict {
            Ok(()) => Some(true),
            Err(ToolDenial::User) => Some(false),
            Err(_) => None,
        };
        self.settle_tool_permission(state, request_id, decision);
        Ok(())
    }

    pub(super) fn settle_tool_permission(
        &self,
        state: &mut TurnState,
        request_id: &str,
        decision: Option<bool>,
    ) {
        if let Some(allow) = decision {
            if let Some(entry) = self.registry.get(&self.run_id) {
                if let Ok(mut questions) = entry.questions.lock() {
                    questions.remove(request_id);
                }
            }
            state.permission_deadlines.remove(request_id);
            let decision = if allow { "allow" } else { "deny" };
            super::activity::observe(
                &self.run_id,
                &self.engine_id,
                &EngineEvent::QuestionSettled {
                    request_id: request_id.to_string(),
                },
            );
            state.push(
                &self.sink,
                &self.run_id,
                &self.engine_id,
                "question_settled",
                serde_json::json!({
                    "requestId": request_id,
                    "decision": decision,
                }),
            );
        } else {
            self.dispatch_event(
                state,
                EngineEvent::QuestionSettled {
                    request_id: request_id.to_string(),
                },
            );
        }
    }

    pub(crate) fn settle_answered_question(
        &self,
        state: &mut TurnState,
        request_id: &str,
        answered: bool,
    ) {
        if let Some(entry) = self.registry.get(&self.run_id) {
            if let Ok(mut questions) = entry.questions.lock() {
                questions.remove(request_id);
            }
        }
        super::activity::observe(
            &self.run_id,
            &self.engine_id,
            &EngineEvent::QuestionSettled {
                request_id: request_id.to_owned(),
            },
        );
        state.push(
            &self.sink,
            &self.run_id,
            &self.engine_id,
            "question_settled",
            serde_json::json!({
                "requestId": request_id,
                "status": if answered { "answered" } else { "dismissed" },
            }),
        );
    }

    /// Claude / Codex 的预测权限按回合存于 registry：关闭开关、插件/自动发送都会清掉
    /// 本 run 的门控，而进程本身仍可继续完成正常回复或后台任务。
    fn prompt_suggestions_active(&self) -> bool {
        self.prompt_suggestions && self.registry.prompt_suggestions_allowed(&self.run_id)
    }

    pub(crate) fn dispatch_event(&self, state: &mut TurnState, event: EngineEvent) {
        self.dispatch(state, event, false);
    }

    pub(crate) fn complete_for_prediction(
        &self,
        state: &mut TurnState,
        usage: Option<Value>,
        owner: &Arc<std::sync::atomic::AtomicBool>,
    ) -> bool {
        // 延迟完成的读取器不能清空同名重试回合的审批或发送旧的 Done。
        let Some(entry) = self
            .registry
            .get(&self.run_id)
            .filter(|entry| entry.run_id == self.run_id && Arc::ptr_eq(&entry.killed, owner))
        else {
            return false;
        };
        settle_entry_cards(self, state, &entry);
        self.registry.settle_pending_rpc_replies(&self.run_id);
        let session_id = state.native_session_id.clone();
        let parked =
            self.registry
                .park_prediction(&self.engine_id, &self.run_id, session_id.as_deref());
        self.dispatch(state, EngineEvent::Done { session_id, usage }, parked);
        parked
    }

    fn expire_prompt_suggestion(&self, state: &mut TurnState) {
        state.prompt_suggestion_expired = true;
        // Timeout cleanup must not depend on the per-run permission: after the
        // user turns predictions off, the normal PromptSuggestion(None) event
        // is filtered, which used to leave the deadline and parked child alive.
        if state.prompt_suggestion_deadline.take().is_some() && !state.prompt_suggestion_received {
            state.prompt_suggestion_received = true;
            state.push(
                &self.sink,
                &self.run_id,
                &self.engine_id,
                "prompt_suggestion",
                serde_json::json!({ "text": null }),
            );
            self.finish_claude_prediction();
        }
    }

    fn finish_claude_prediction(&self) {
        let Some(entry) = self.registry.prediction(&self.run_id) else {
            return;
        };
        // 退出监视器可能一直持有 child 锁。先发 EOF，若仍未退出再走进程组终止路径。
        let registry = Arc::clone(&self.registry);
        tokio::spawn(async move {
            if let Some(stdin) = &entry.stdin {
                let until = tokio::time::Instant::now() + PREDICTION_EXIT_GRACE;
                if let Ok(mut guard) = tokio::time::timeout_at(until, stdin.lock()).await {
                    guard.take();
                }
                tokio::time::sleep_until(until).await;
            }
            if entry.killed.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            if let Err(error) =
                tokio::task::spawn_blocking(move || registry.stop_prediction_if_current(entry))
                    .await
            {
                eprintln!("[engine] stopping Claude prompt prediction failed: {error}");
            }
        });
    }

    fn park_input(&self, state: &mut TurnState) {
        if let (Some(id), Some(prefs)) = (&state.native_session_id, &self.followup) {
            state.followup_rx = Some(self.registry.set_awaiting_followup(
                id,
                &self.run_id,
                prefs.clone(),
                self.prompt_suggestions && !state.prediction_init_rejected,
            ));
        }
    }
}
/// Everything the stdout reader task needs (moved in at spawn).
pub(crate) struct RunContext {
    pub(crate) core: TurnCore,
    pub(crate) engine_impl: Box<dyn Engine>,
    pub(crate) pid: u32,
    /// Session id fixed before spawn (grok `-s`); seeds TurnState.
    pub(crate) preassigned_session_id: Option<String>,
    pub(crate) initial_model: Option<String>,
    pub(crate) comparison_model: Option<Option<String>>,
    pub(crate) initial_effort: Option<String>,
    pub(crate) child: Arc<TokioMutex<Child>>,
    pub(crate) killed: Arc<std::sync::atomic::AtomicBool>,
    pub(crate) cleanup_files: Vec<PathBuf>,
    /// omp computer-use workspace injection; restored with the same
    /// lifetime as cleanup_files (every exit path funnels through here).
    pub(crate) mcp_restore: Option<crate::computer_use::McpRestore>,
    pub(crate) stderr_buf: Arc<Mutex<String>>,
    /// Off-protocol stdout lines (plain text from CLI startup failures,
    /// wrapper errors, node crashes): parse_line drops non-JSON lines, so
    /// without this ring a failed run with empty stderr surfaces as a bare
    /// "exited with status" banner.
    pub(crate) stdout_plain_buf: Arc<Mutex<String>>,
    /// Kill-on-close job guard: drops with this context at settle, sweeping
    /// any grandchild the CLI orphaned (Windows pwsh.exe/conhost.exe).
    #[cfg(windows)]
    pub(crate) _tree_guard: Option<Arc<job::KillOnCloseJob>>,
}
impl Drop for RunContext {
    fn drop(&mut self) {
        // Also runs when the reader is aborted during interrupt or shutdown.
        super::activity::end(&self.core.run_id);
        if self.core.engine_id == "claude" && self.core.sink.is_chat() {
            self.core
                .registry
                .clear_awaiting_followup(&self.core.run_id);
            if let Ok(mut senders) = self.core.registry.5.lock() {
                senders.remove(&self.core.run_id);
            }
        }
        cleanup_staged_files(&self.cleanup_files);
        if let Some(restore) = &self.mcp_restore {
            restore.restore();
        }
        // Last line of defence for the run's concurrency slot. The settle
        // path removes keys by name and `kill`'s abort backstop drains them
        // by run id, but a reader that dies any other way (a panic inside
        // dispatch, a task dropped without either path running) never
        // reaches those — and nothing sweeps dead pids, so the slot would
        // stay pinned until app exit and sending would eventually wedge on
        // "too many concurrent runs". Idempotent: on a healthy settle the
        // keys are already gone and this finds nothing.
        self.core
            .registry
            .remove_run_if_pid(&self.core.run_id, self.pid);
        if self.core.engine_id == "codebuddy" {
            self.core
                .registry
                .4
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|_, idle| {
                    idle.entry.run_id != self.core.run_id || idle.entry.pid != self.pid
                });
        }
    }
}
impl RunContext {
    fn dispatch_event(&self, state: &mut TurnState, event: EngineEvent) {
        self.core.dispatch_event(state, event);
    }
}
/// Abort-safe registry cleanup for virtual (host-stream) runs, which own no
/// [`RunContext`]: their settle code sits at the end of the transport task,
/// so an abort (`kill`'s force-abort, shutdown) or a panic inside the turn
/// would strand their keys and pin a concurrency slot until app exit. Held
/// by the task for its whole life; idempotent on a healthy settle.
pub(crate) struct VirtualRunGuard {
    registry: Arc<ProcessRegistry>,
    run_id: String,
    virtual_pid: u32,
}

impl VirtualRunGuard {
    pub(crate) fn new(registry: Arc<ProcessRegistry>, run_id: String, virtual_pid: u32) -> Self {
        Self {
            registry,
            run_id,
            virtual_pid,
        }
    }
}

impl Drop for VirtualRunGuard {
    fn drop(&mut self) {
        super::activity::end(&self.run_id);
        self.registry
            .remove_run_if_pid(&self.run_id, self.virtual_pid);
    }
}

/// `{model?, effort?}` for the launch/served selection events. Absent sides
/// are omitted, not nulled: a sparse report must never read as an
/// authoritative empty one.
fn selection_payload(model: Option<String>, effort: Option<String>) -> Value {
    let mut out = serde_json::Map::new();
    if let Some(model) = model.filter(|m| !m.trim().is_empty()) {
        out.insert("model".to_string(), Value::String(model));
    }
    if let Some(effort) = effort.filter(|e| !e.trim().is_empty()) {
        out.insert("effort".to_string(), Value::String(effort));
    }
    Value::Object(out)
}
fn begin_process_turn(ctx: &RunContext) -> TurnState {
    super::activity::begin(&ctx.core.run_id, &ctx.core.engine_id, ctx.pid);
    let mut state = TurnState::new(ctx.preassigned_session_id.clone());
    // The launch selection is one `launch` event, not `model`/`effort`
    // reports: the response check compares it against what the stream later
    // reports as served, and neither side may be read as the other.
    if ctx.initial_model.is_some() || ctx.initial_effort.is_some() {
        ctx.dispatch_event(
            &mut state,
            EngineEvent::Launch {
                comparison_model: ctx.comparison_model.clone(),
                model: ctx.initial_model.clone(),
                effort: ctx.initial_effort.clone(),
                reports_served: ctx.engine_impl.reports_served(),
            },
        );
    }
    state
}

/// Read NDJSON stdout until EOF, dispatch events, then settle the turn:
/// registry cleanup, temp-file cleanup, and the terminal done/error event.
#[cfg(test)]
pub(crate) async fn run_reader(stdout: ChildStdout, ctx: RunContext) {
    run_process_reader(
        stdout,
        ctx,
        None,
        None,
        None,
        #[cfg(windows)]
        None,
    )
    .await;
}

#[cfg(test)]
mod plan_dispatch_tests;
#[cfg(test)]
mod staging_tests;
#[cfg(test)]
mod terminal_event_tests;
