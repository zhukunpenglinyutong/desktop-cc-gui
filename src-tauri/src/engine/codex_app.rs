//! Codex **app-server** transport (`codex app-server`), the codex path that can
//! actually ask the user a question mid-turn.
//!
//! The exec transport (`codex.rs`) launches the same CLI one-shot: it resolves
//! its own `requestUserInput` prompts from the defaults baked into the run, so a
//! question never reaches the app's card UI. The app-server is a resident
//! JSON-RPC peer instead — it asks either with a server→client request that
//! parks the turn, or with question metadata attached to an `agentMessage`.
//! Blocking answers return on stdin; async answers steer the active turn. This
//! module owns the pump, item projection, and both answer routes.
//!
//! Wire (verified against the installed CLI, whose shipped JSON schema is the
//! source of truth here): `initialize {clientInfo}` → `thread/start
//! {cwd, sandbox, approvalPolicy}` (or `thread/resume {threadId, excludeTurns}`
//! for a session the app already holds) → `turn/start {threadId, input}`, which
//! acknowledges immediately with `{turn:{id}}`; the work then streams as `item/*` and
//! `item/agentMessage/delta` notifications and only `turn/completed` ends the
//! turn. Two schema facts shape the code below: `turn/completed` carries no
//! usage (it arrives earlier via `thread/tokenUsage/updated`), and there is no
//! `turn/failed` notification — a failed turn is a `turn/completed` whose
//! `turn.status` is `failed` with an explanatory `turn.error.message`. Both
//! shapes are terminal so a newer CLI cannot hang the pump until the prompt
//! timeout.
//!
//! Host compaction is the one command outside that turn flow: with
//! `req.native_compact` the driver sends `thread/compact/start {threadId}`
//! instead of a `turn/start` carrying "/compact" (#1623). The CLI summarizes
//! the thread and runs a turn of its own, so everything after the ack streams
//! and settles exactly like any other turn.
//!
//! Manual interactive chat keeps a read-only sandbox and asks the user for
//! individual exceptions. All other runs pin approvals to "never" and reject
//! even unsolicited server requests. Plan reviews are a separate protocol.
//!
//! Plan approval (next_turn): a `permission == "plan"` run starts its turn
//! with `collaborationMode {mode:"plan"}` (EXPERIMENTAL in the 0.154.0
//! schema, so the client opts into `experimentalApi` at initialize). The plan
//! streams as `item/plan/delta` previews — drafts only, the schema warns the
//! concatenation need not match the final text — and the authoritative body
//! is the completed `type:"plan"` item, which becomes a next_turn PlanReview.
//! The plan turn then just ENDS (`turn/completed`): the thread idles while
//! the user reviews, and [`run_plan_decision`] later re-attaches, re-fetches
//! the final plan item to prove it is unchanged, and atomically starts one
//! execution (`mode:"default"`) or follow-up planning turn.

mod approvals;
mod rename;

pub(crate) use rename::rename_codex_thread;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rusqlite::OptionalExtension;

use serde_json::{json, Map, Value};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex as TokioMutex;
use tokio::time::{timeout, Instant};

use super::codex_approval;
use super::codex_read_only;
use super::images;
use super::qoder_session::{
    encode_ndjson, jsonrpc_id_key, jsonrpc_request, jsonrpc_result_response, teardown, KILL_POLL,
    PROMPT_TIMEOUT, RPC_HANDSHAKE_TIMEOUT,
};
use super::plan_review::{self, PlanDecision, PlanReview, PlanReviewKind};
use super::{
    assistant_message, read_line_capped, spawn_stderr_capture, tool_call_message_with_id,
    tool_result_patch_with_id, BuiltCommand, ChildEntry, Engine, EngineEvent, LineRead,
    SendRequest, TurnCore, TurnState, VirtualRunGuard, MAX_LINE_BYTES,
};

/// Terminal marker for a kill-interrupted turn. The driver swallows it (the
/// killed flag already said why) and lets the turn settle as an interruption,
/// the same contract as the sibling drivers.
const CANCELLED: &str = "codex turn cancelled";

/// `thread/start` builds the thread's context before it can answer — on a large
/// workspace that is the expensive call of the whole turn, so it gets far more
/// headroom than a plain RPC.
const THREAD_TIMEOUT: Duration = Duration::from_secs(90);
/// `thread/resume` only re-attaches an existing thread.
const RESUME_TIMEOUT: Duration = Duration::from_secs(30);
/// A compact command starts a turn asynchronously. Give its id a short
/// window to arrive if Stop races the notification.
const INTERRUPT_ID_TIMEOUT: Duration = Duration::from_millis(500);
/// Total Stop budget, including the wait for the id, the interrupt request
/// and the terminal notification that lets the CLI persist the rollout.
const INTERRUPT_SETTLE_TIMEOUT: Duration = Duration::from_secs(2);
pub(super) const ASYNC_QUESTION_REPLY_TIMEOUT: Duration = Duration::from_secs(10);
static NEXT_ASYNC_QUESTION_RPC_ID: AtomicU64 = AtomicU64::new(1);

/// What a pump call is waiting for.
#[derive(Clone, Copy)]
enum Expect<'a> {
    /// The reply to the request whose id key is carried here.
    Reply(&'a str),
    /// No reply — the turn's own terminal notification ends this pump.
    Turn,
}

/// How the pump should treat one decoded line.
enum Handled {
    /// Nothing for the turn; keep reading.
    Ignore,
    /// Answer this server→client request now.
    Answer(Value),
    /// The request was parked for the user: do not answer it here, the answer
    /// command writes the response on the shared stdin later.
    Parked,
    /// The turn is over.
    Ended,
}

// Prediction shares framing and cancellation with chat but cannot open
// approvals, mutate the settled turn or deliver new chat notifications.
enum PumpTarget<'a> {
    Chat(&'a TurnCore, &'a mut TurnState, &'a mut TurnView),
    Prediction(&'a mut (dyn FnMut(&Value) -> Handled + Send)),
}

impl PumpTarget<'_> {
    fn handle(&mut self, value: &Value) -> Handled {
        match self {
            Self::Chat(core, state, view) => route(core, state, view, value),
            Self::Prediction(receive) => receive(value),
        }
    }
}

/// Per-run projection state: what streamed, and what to report at settle time.
#[derive(Default)]
struct TurnView {
    /// Item id whose text already streamed as deltas. A completed
    /// `agentMessage` repeats that text in full, and a `message` row appends as
    /// a settled snapshot (the UI collapses the live row first), so replaying
    /// it would print the answer twice. Same for reasoning.
    streamed_message: Option<String>,
    streamed_reasoning: Option<String>,
    /// Turn id from the `turn/start` reply — the handle `turn/interrupt` needs.
    turn_id: Option<String>,
    prediction_eligible: bool,
    /// The thread this run drives, set once `thread/start`/`thread/resume`
    /// answers. Sub-agents the turn spawns are threads of their own on the
    /// same app-server; see [`is_foreign_thread`].
    thread_id: Option<String>,
    /// Present only after the server confirms the manual chat policy.
    approvals: Option<approvals::Approvals>,
    /// Agent thread ids that already have a sub-agent row this turn, so a
    /// later status report patches that row instead of opening another.
    sub_agents: HashSet<String>,
    /// One Codex fileChange item opens a row per path. Keep only paths,
    /// in start order, until the item settles (even on an empty failure).
    file_changes: HashMap<String, Vec<String>>,
    /// Last `thread/tokenUsage/updated` payload, folded into this turn's Done:
    /// the terminal notification itself carries no usage.
    last_usage: Option<Value>,
    exit_unconfirmed: bool,
    isolated_home: Option<std::path::PathBuf>,
    /// This run is a human-approved planning turn (`permission == "plan"`):
    /// only then do plan deltas/items feed the approval backbone — a plan
    /// item in an ordinary turn must never become an approvable review.
    plan_mode: bool,
    /// Workspace snapshot for the review record (the turn handlers have no
    /// access to the request, so the driver seeds it here).
    workspace: String,
}

/// A turn's JSON-RPC channel to one `codex app-server` child.
struct AppServer {
    /// Shared with the registry: the answer command writes a parked question's
    /// response on this same pipe, so the lock is the only serialization point
    /// between the two writers.
    stdin: Arc<TokioMutex<Option<ChildStdin>>>,
    stdout: BufReader<ChildStdout>,
    line_buf: Vec<u8>,
    next_id: u64,
}

impl AppServer {
    fn new(stdin: Arc<TokioMutex<Option<ChildStdin>>>, stdout: ChildStdout) -> Self {
        Self {
            stdin,
            stdout: BufReader::new(stdout),
            line_buf: Vec::new(),
            next_id: 1,
        }
    }

    async fn write(&self, value: &Value) -> Result<(), String> {
        self.write_checked(value, None).await
    }

    async fn write_checked(&self, value: &Value, killed: Option<&AtomicBool>) -> Result<(), String> {
        let bytes = encode_ndjson(value)?;
        let mut guard = self.stdin.lock().await;
        // A queued decision may have waited behind a question answer.
        if killed.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
            return Err(CANCELLED.to_string());
        }
        let Some(stdin) = guard.as_mut() else {
            return Err("codex stdin is already closed".to_string());
        };
        stdin
            .write_all(&bytes)
            .await
            .map_err(|error| format!("codex stdin write failed: {error}"))?;
        stdin
            .flush()
            .await
            .map_err(|error| format!("codex stdin flush failed: {error}"))
    }

    /// Send a request and return the id key its reply will carry.
    async fn request(&mut self, method: &str, params: Value) -> Result<String, String> {
        let id = self.next_id;
        self.next_id += 1;
        self.write(&jsonrpc_request(id, method, params)).await?;
        Ok(id.to_string())
    }

    /// Read until this pump's expectation is met.
    ///
    /// `Ok(Some(result))` is the awaited reply; `Ok(None)` means the turn ended
    /// first — a fast turn can finish before its `turn/start` reply is read, and
    /// the turn pump ends on `turn/completed` rather than on any reply. Lines
    /// are classified locally (method+id is a server→client request, method
    /// alone a notification, id alone a reply) because codex speaks plain
    /// JSON-RPC, unlike the ACP framing the sibling drivers parse. A `None`
    /// deadline reads on until the expectation, the CLI's EOF, or a kill.
    async fn pump(
        &mut self,
        label: &str,
        expect: Expect<'_>,
        deadline: impl Into<Option<Instant>>,
        killed: &AtomicBool,
        interrupt: Option<&mut TurnStarted>,
        (core, state, view): (&TurnCore, &mut TurnState, &mut TurnView),
    ) -> Result<Option<Value>, String> {
        self.pump_to(
            label, expect, deadline.into(), killed, interrupt,
            PumpTarget::Chat(core, state, view),
        ).await
    }

    async fn pump_to(
        &mut self,
        label: &str,
        expect: Expect<'_>,
        deadline: Option<Instant>,
        killed: &AtomicBool,
        mut interrupt: Option<&mut TurnStarted>,
        mut receiver: PumpTarget<'_>,
    ) -> Result<Option<Value>, String> {
        let mut stop_started = None;
        let mut interrupted = false;
        loop {
            let mut wait_until = deadline;
            if killed.load(Ordering::SeqCst) {
                // Stop accepting decisions immediately, even while waiting for
                // the interrupt acknowledgement. Settle expires the cards.
                if let PumpTarget::Chat(_, _, view) = &mut receiver {
                    view.approvals.take();
                }
                // Ordinary handshakes have no turn to settle. Once compact
                // has been sent, its notification can race both Stop and ack.
                let Some(target) = interrupt.as_deref() else {
                    return Err(CANCELLED.to_string());
                };
                let since = *stop_started.get_or_insert_with(Instant::now);
                let budget = if target.turn_id.is_some() {
                    INTERRUPT_SETTLE_TIMEOUT
                } else {
                    INTERRUPT_ID_TIMEOUT
                };
                let until = deadline.map_or(since + budget, |d| d.min(since + budget));
                wait_until = Some(until);
                // Codex ignores bare interrupt notifications. Send exactly
                // one RPC, then read through its reply to the terminal event.
                if let Some((thread_id, turn_id)) = target.interrupt_target().filter(|_| !interrupted) {
                    interrupted = true;
                    let request = self.request(
                        "turn/interrupt",
                        json!({ "threadId": thread_id, "turnId": turn_id }),
                    );
                    tokio::time::timeout_at(until, request)
                        .await
                        .map_err(|_| CANCELLED.to_string())??;
                }
            }
            // Poll in short slices instead of blocking on the socket, so a kill
            // is honored within KILL_POLL rather than at the next line.
            let remaining = wait_until.map(|until| until.saturating_duration_since(Instant::now()));
            if remaining == Some(Duration::ZERO) {
                return Err(if stop_started.is_some() {
                    CANCELLED.to_string()
                } else {
                    format!("{label} timed out")
                });
            }
            let read = timeout(
                remaining.map_or(KILL_POLL, |remaining| remaining.min(KILL_POLL)),
                read_line_capped(&mut self.stdout, &mut self.line_buf),
            );
            // A parked request blocks the server, not this pump. Keep reading
            // sibling requests, cancellations and partial lines while waiting.
            let received = if let PumpTarget::Chat(
                core, state, TurnView { approvals: Some(approvals), .. },
            ) = &mut receiver
            {
                // Expiration cannot starve under continuous output. Read any
                // buffered withdrawals or patch updates before a queued click.
                // A request arriving before turn/start is acknowledged can be
                // displayed, but must wait for a matching turn id to proceed.
                let result = tokio::select! {
                    biased;
                    Some(expired) = approvals.expiration(state) => Err(expired),
                    line = read => Ok(line),
                    Some(answer) = approvals.decisions.recv(), if matches!(expect, Expect::Turn) => {
                        Err(approvals::Action::Answer(answer))
                    }
                };
                match result {
                    Ok(line) => line,
                    Err(action) => {
                        approvals.resolve(action, self, core, state, killed).await?;
                        continue;
                    }
                }
            } else {
                read.await
            };
            let line = match received {
                // Idle tick with no complete line yet.
                Err(_) => continue,
                Ok(Err(error)) => return Err(format!("{label}: reading codex stdout: {error}")),
                Ok(Ok(LineRead::Eof)) => {
                    return Err(format!("{label}: the codex app-server closed stdout"))
                }
                Ok(Ok(LineRead::TooLong)) => {
                    // Mirrors the host reader's own terminal message: a line
                    // this large is a stuck CLI, not an event.
                    return Err(format!(
                        "codex emitted a line over {} MiB without a newline; run terminated",
                        MAX_LINE_BYTES / (1024 * 1024),
                    ));
                }
                Ok(Ok(LineRead::Line(line))) => line,
            };
            let text = String::from_utf8_lossy(&line);
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
                // Not JSON-RPC at all (a stray banner): nothing to answer, and
                // no peer is blocked on it.
                continue;
            };
            let id = value.get("id").filter(|id| !id.is_null());
            if value.get("method").is_none() {
                // 当前 pump 可能在等待另一个请求或回合结束，因此也要转发未匹配的
                // 回复；答题命令等待的 turn/steer 确认由这个循环读取 stdout。
                let expected = matches!(expect, Expect::Reply(key)
                    if jsonrpc_id_key(id.unwrap_or(&Value::Null)).as_deref() == Some(key));
                // A compact turn can start before its empty acknowledgement.
                // Stay in this pump once Stop has begun. Returning on an ack
                // would restart the time budget or send a second interrupt.
                if !expected || stop_started.is_some() {
                    let _ = receiver.handle(&value);
                    continue;
                }
                if let Some(error) = value.get("error") {
                    // Label-free so `terminal_message` surfaces the CLI's own
                    // words instead of this driver's.
                    return Err(format!(
                        "rpc:{}:{}",
                        error.get("code").and_then(Value::as_i64).unwrap_or(0),
                        error
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("codex reported an error"),
                    ));
                }
                return Ok(Some(value.get("result").cloned().unwrap_or(Value::Null)));
            }
            if id.is_none() && value["method"] == "turn/started" {
                if let Some(target) = interrupt.as_deref_mut() {
                    target.observe_start(&value["params"]);
                }
            }
            match receiver.handle(&value) {
                Handled::Ended => return Ok(None),
                // Only a request (method + id) expects a response; a
                // notification that routed to an answer has no peer waiting.
                Handled::Answer(frame) if id.is_some() => self.write(&frame).await?,
                // Parked (the user answers later) or nothing to do.
                _ => {}
            }
        }
    }
}

/// Classify and project one decoded frame.
fn route(core: &TurnCore, state: &mut TurnState, view: &mut TurnView, value: &Value) -> Handled {
    let Some(method) = value.get("method").and_then(Value::as_str) else {
        if let Some(request_id) = value.get("id").and_then(Value::as_str) {
            let result = if let Some(error) = value.get("error") {
                let message = error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("Codex rejected the question answer");
                Err(format!(
                    "Codex did not accept the question answer: {}",
                    super::reader::redact_secrets(message)
                ))
            } else {
                Ok(value.get("result").cloned().unwrap_or(Value::Null))
            };
            core.registry
                .resolve_pending_rpc_reply(&core.run_id, request_id, result);
        }
        return Handled::Ignore;
    };
    let params = value.get("params").cloned().unwrap_or(Value::Null);
    match value.get("id").filter(|id| !id.is_null()) {
        Some(id) => handle_server_request(core, state, view, method, id, &params),
        None => handle_notification(core, state, view, method, &params),
    }
}

/// A server→client request: the CLI is blocked until this is answered.
fn handle_server_request(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    method: &str,
    id: &Value,
    params: &Value,
) -> Handled {
    match method {
        // The reason this transport exists: the model's own multiple-choice
        // question becomes an app card and the turn stays parked until the user
        // picks. `answer_frame` writes the response later, on this same pipe.
        "item/tool/requestUserInput" => {
            let (cards, ids) = question_cards(params);
            if cards.is_empty() {
                // A question the card UI cannot render must not wedge the turn:
                // an empty answer reads as "no answer" and lets the model go on.
                return decline_server_request(method, id);
            }
            park_question(core, state, id, params, cards, ids);
            Handled::Parked
        }
        "item/commandExecution/requestApproval"
        | "item/fileChange/requestApproval"
        | "item/permissions/requestApproval" => {
            if owns_turn(view, params) {
                if let Some(handled) = view.approvals.as_mut()
                    .and_then(|a| a.request(core, state, method, id, params))
                {
                    return handled;
                }
            }
            decline_server_request(method, id)
        }
        _ => decline_server_request(method, id),
    }
}

/// 预测阶段直接走拒绝路径，不弹卡片、不授予工具权限。
fn decline_server_request(method: &str, id: &Value) -> Handled {
    let result = match method {
        "item/tool/requestUserInput" => json!({ "answers": {} }),
        "mcpServer/elicitation/request" => json!({ "action": "decline" }),
        // 按审批类型拒绝，未知请求返回空对象以免阻塞服务端。
        _ => codex_approval::decline(method),
    };
    Handled::Answer(jsonrpc_result_response(id, result))
}

/// A notification scoped to a thread other than the one this run drives.
///
/// A `spawn_agent` sub-agent runs as its own thread on this app-server, and
/// its items, usage and `turn/completed` stream through this same pump.
/// Measured on 0.170.0: the sub-agent's `turn/completed` arrives while the
/// parent turn is still working. Read as this run's terminal frame, it tore
/// the tree down mid-tool-call: the parent turn died without a completion or
/// abort record, and every process it had started died with the job. The
/// parent learns the sub-agent's result through its own items, so foreign
/// frames are not projected at all.
///
/// Frames that name no thread (account, MCP startup) and frames that arrive
/// before the run's thread is known are not foreign.
fn is_foreign_thread(view: &TurnView, params: &Value) -> bool {
    let Some(own) = view.thread_id.as_deref() else {
        return false;
    };
    params
        .get("threadId")
        .or_else(|| params.pointer("/thread/id"))
        .and_then(Value::as_str)
        .is_some_and(|thread_id| thread_id != own)
}

/// Unlike ordinary notifications, an approval must identify *both* the
/// thread and turn. Child threads share the same app-server connection.
fn owns_turn(view: &TurnView, params: &Value) -> bool {
    view.thread_id.as_deref().is_some_and(|id| !id.is_empty() && params["threadId"] == id)
        && view.turn_id.as_deref().is_some_and(|id| !id.is_empty() && params["turnId"] == id)
}

/// A notification: no reply is expected, so anything unknown is ignorable.
fn handle_notification(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    method: &str,
    params: &Value,
) -> Handled {
    if is_foreign_thread(view, params) {
        return Handled::Ignore;
    }
    if view.approvals.is_some() {
        // A turn may start and ask for permission before the turn/start ack.
        if method == "turn/started" && view.turn_id.is_none()
            && view.thread_id.as_deref().is_some_and(|id| params["threadId"] == id)
        {
            view.turn_id = non_blank(params.pointer("/turn/id")).map(str::to_owned);
        }
        if owns_turn(view, params) || (method == "serverRequest/resolved"
            && view.thread_id.as_deref().is_some_and(|id| params["threadId"] == id))
        {
            if let Some(approvals) = view.approvals.as_mut() {
                approvals.observe(core, state, method, params);
            }
        }
    }
    match method {
        "item/agentMessage/delta" => {
            if let Some(delta) = params.get("delta").and_then(Value::as_str) {
                if !delta.is_empty() {
                    // The text streams as deltas and the completed item is then
                    // skipped by the de-dup below, because a `message` row is a
                    // settled snapshot the UI appends on top of the live one.
                    if let Some(item_id) = params.get("itemId").and_then(Value::as_str) {
                        view.streamed_message = Some(item_id.to_string());
                    }
                    core.dispatch_event(state, EngineEvent::Delta(delta.to_string()));
                }
            }
        }
        "item/reasoning/textDelta" | "item/reasoning/summaryTextDelta" => {
            if let Some(delta) = params.get("delta").and_then(Value::as_str) {
                if !delta.is_empty() {
                    if let Some(item_id) = params.get("itemId").and_then(Value::as_str) {
                        view.streamed_reasoning = Some(item_id.to_string());
                    }
                    core.dispatch_event(state, EngineEvent::Thinking(delta.to_string()));
                }
            }
        }
        "item/started" | "item/completed" => {
            if let Some(item) = params.get("item") {
                let thread_id = params.get("threadId").and_then(Value::as_str);
                handle_item(core, state, view, item, method == "item/completed", thread_id);
            }
        }
        // Plan body streaming (EXPERIMENTAL): draft preview only. The schema
        // warns the concatenated deltas need not match the completed plan
        // item, so the review text below comes from the item, never from
        // accumulating these.
        "item/plan/delta" => {
            if view.plan_mode {
                if let (Some(thread_id), Some(delta)) = (
                    params.get("threadId").and_then(Value::as_str),
                    params.get("delta").and_then(Value::as_str),
                ) {
                    if !delta.is_empty() {
                        core.dispatch_event(
                            state,
                            EngineEvent::PlanDraft {
                                plan_id: plan_id_for(thread_id),
                                text: delta.to_string(),
                                replace: false,
                            },
                        );
                    }
                }
            }
        }
        // `turn/plan/updated` is the update_plan tool's task checklist (step
        // statuses), not the proposed plan body: it must never trigger a
        // review, and it has no timeline row of its own.
        "thread/tokenUsage/updated" => {
            if let Some(usage) = params.get("tokenUsage") {
                if let Some(payload) = usage_payload(usage, params.get("modelContextWindow")) {
                    view.last_usage = Some(payload);
                }
            }
        }
        "thread/name/updated" => {
            // Notifications are scoped to this connection and may be late.
            // Wake the same reader that watches external edits so the latest
            // persisted name wins, without blocking the streaming turn.
            if view.isolated_home.is_none()
                && view.thread_id.as_deref().is_some_and(|id| params["threadId"] == id)
            {
                crate::history::codex_titles::request_sync();
            }
        }
        "thread/started" => {
            if let Some(thread_id) = params.pointer("/thread/id").and_then(Value::as_str) {
                core.dispatch_event(state, EngineEvent::SessionId(thread_id.to_string()));
            }
        }
        // The server moved this turn to another model (safety reroute): the
        // response's own account of what is answering, so the check flags it
        // instead of leaving the launch selection looking confirmed.
        "model/rerouted" => {
            if let Some(to) = params
                .get("toModel")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|to| !to.is_empty())
            {
                core.dispatch_event(
                    state,
                    EngineEvent::Served {
                        model: Some(to.to_string()),
                        effort: None,
                    },
                );
            }
        }
        // Terminal. A failed turn arrives here as a completion whose status is
        // `failed` with an explanatory message, so both shapes are read the
        // same; `turn/failed` is handled defensively in case a newer CLI emits
        // a notification this schema does not know.
        "turn/completed" | "turn/failed" => {
            let turn = params.get("turn");
            // A late terminal event from a previous turn can share this thread.
            // Preserve legacy completion without ids, but never predict from it.
            let completed_id = non_blank(params.pointer("/turn/id"));
            if let (Some(active), Some(completed)) = (view.turn_id.as_deref(), completed_id) {
                if active != completed {
                    return Handled::Ignore;
                }
            }
            view.prediction_eligible = method == "turn/completed"
                && completed_id.is_some()
                && completed_id == view.turn_id.as_deref()
                && non_blank(params.get("threadId")).is_some()
                && params["turn"]["status"] == "completed";
            let failed = turn
                .and_then(|turn| turn.get("status"))
                .and_then(Value::as_str)
                == Some("failed");
            let message = turn
                .and_then(|turn| turn.pointer("/error/message"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if failed || !message.is_empty() {
                core.dispatch_event(
                    state,
                    EngineEvent::Error(if message.is_empty() {
                        "codex reported a failed turn".to_string()
                    } else {
                        message.to_string()
                    }),
                );
            }
            return Handled::Ended;
        }
        // Non-terminal by contract (`willRetry`): the CLI is retrying an
        // upstream call, so the turn keeps running and the UI shows a notice.
        "error" => {
            let message = params
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("codex reported an error");
            core.dispatch_event(state, EngineEvent::Warn(message.to_string()));
        }
        _ => {}
    }
    Handled::Ignore
}

/// Project one item lifecycle event. Tool work opens a row on start (the
/// app-server reports the command up front, unlike exec) and the same row is
/// patched with its result on completion; assistant and reasoning text comes
/// from deltas, with the completed item as the fallback for a CLI that streams
/// none.
fn handle_item(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    item: &Value,
    completed: bool,
    thread_id: Option<&str>,
) {
    let Some(kind) = item.get("type").and_then(Value::as_str) else {
        return;
    };
    let item_id = item.get("id").and_then(Value::as_str);
    // 非命令类完成态工具结果统一过一遍失败标记（见 [`settled_item_result`]）。
    let settled = |keys: &[&str]| settled_item_result(item, pick(item, keys));
    match kind {
        "agentMessage" => {
            if !completed {
                return;
            }
            if view.streamed_message.as_deref() != item_id {
                let text = item.get("text").and_then(Value::as_str).unwrap_or("");
                if !text.trim().is_empty() {
                    core.dispatch_event(state, assistant_message(text.to_string()));
                }
            }
            let cards = async_question_cards(item);
            if !cards.is_empty() {
                let thread_id = thread_id
                    .map(str::to_string)
                    .or_else(|| state.native_session_id.clone());
                if let (Some(request_id), Some(thread_id), Some(turn_id)) = (
                    item_id.map(str::trim).filter(|id| !id.is_empty()),
                    thread_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|id| !id.is_empty()),
                    view.turn_id.as_deref().map(str::trim).filter(|id| !id.is_empty()),
                ) {
                    park_async_question(
                        core,
                        state,
                        request_id,
                        thread_id,
                        turn_id,
                        cards,
                    );
                }
            }
        }
        // The completed plan item is the AUTHORITATIVE plan body (the schema
        // says so verbatim) — it replaces, never extends, the streamed
        // deltas. In a plan run it becomes the review the user approves; the
        // turn then ends normally and the thread idles until the decision.
        "plan" => {
            if !completed || !view.plan_mode {
                return;
            }
            let (Some(plan_item_id), Some(text)) = (
                item.get("id").and_then(Value::as_str),
                item.get("text").and_then(Value::as_str),
            ) else {
                return;
            };
            if text.trim().is_empty() {
                return;
            }
            // No stable thread id, no approvable identity: fail closed.
            let Some(thread_id) = thread_id
                .map(str::to_string)
                .or_else(|| state.native_session_id.clone())
            else {
                return;
            };
            let record = PlanReview {
                plan_id: plan_id_for(&thread_id),
                engine: core.engine_id.clone(),
                session_id: thread_id.clone(),
                workspace_path: view.workspace.clone(),
                run_id: Some(core.run_id.clone()),
                // Assigned by record_review on dispatch.
                revision: 0,
                title: plan_title(text),
                content: text.to_string(),
                content_hash: plan_review::content_hash(text),
                complete: true,
                review_kind: PlanReviewKind::NextTurn,
                native_plan_id: Some(plan_item_id.to_string()),
                // The execution turn inherits the thread's sandbox, which the
                // plan run derived exactly like an "auto" run (workspace-write).
                exec_permission: "auto".to_string(),
                status: plan_review::PlanStatus::AwaitingReview,
                execution: plan_review::PlanExecution::NotStarted,
                decision: None,
                decision_intent_at: None,
                applied_at: None,
                created_at: 0,
                updated_at: 0,
                superseded_by: None,
            };
            // next_turn does not park: the plan turn ended on its own, and
            // approval means starting a fresh execution turn. The context is
            // Null — the backbone only parks native_request reviews.
            core.dispatch_event(
                state,
                EngineEvent::PlanReviewReady {
                    record: Box::new(record),
                    context: Value::Null,
                },
            );
        }
        "reasoning" => {
            if !completed || view.streamed_reasoning.as_deref() == item_id {
                return;
            }
            // Both arrays are optional, and often only one is populated: the
            // summary is the model's rendering, the content the raw trace.
            let mut parts: Vec<String> = Vec::new();
            for key in ["summary", "content"] {
                if let Some(entries) = item.get(key).and_then(Value::as_array) {
                    parts.extend(
                        entries
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .filter(|part| !part.trim().is_empty()),
                    );
                }
            }
            let text = parts.join("\n");
            if !text.is_empty() {
                core.dispatch_event(state, EngineEvent::Thinking(text));
            }
        }
        "commandExecution" => {
            let command = item.get("command").and_then(Value::as_str).unwrap_or("");
            let name = row_name(command);
            if completed {
                let result = settled_command_result(item);
                core.dispatch_event(
                    state,
                    tool_result_patch_with_id(name, Some(&result), item_id),
                );
            } else {
                core.dispatch_event(
                    state,
                    tool_call_message_with_id(
                        name,
                        Some(&pick(item, &["command", "cwd"])),
                        item_id,
                    ),
                );
            }
        }
        "fileChange" => {
            handle_file_change(core, state, view, item, completed);
        }
        "mcpToolCall" => {
            let name = item
                .get("tool")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| "mcp".to_string());
            if completed {
                core.dispatch_event(
                    state,
                    tool_result_patch_with_id(
                        name,
                        Some(&settled(&["result", "error", "status"])),
                        item_id,
                    ),
                );
            } else {
                core.dispatch_event(
                    state,
                    tool_call_message_with_id(
                        name,
                        Some(&pick(item, &["server", "tool", "arguments"])),
                        item_id,
                    ),
                );
            }
        }
        "dynamicToolCall" => {
            let name = item
                .get("tool")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| "tool".to_string());
            if completed {
                core.dispatch_event(
                    state,
                    tool_result_patch_with_id(
                        name,
                        Some(&settled(&["success", "contentItems"])),
                        item_id,
                    ),
                );
            } else {
                core.dispatch_event(
                    state,
                    tool_call_message_with_id(
                        name,
                        Some(&pick(item, &["namespace", "tool", "arguments"])),
                        item_id,
                    ),
                );
            }
        }
        "webSearch" => {
            if completed {
                core.dispatch_event(
                    state,
                    tool_result_patch_with_id(
                        "web_search",
                        Some(&pick(item, &["results"])),
                        item_id,
                    ),
                );
            } else {
                core.dispatch_event(
                    state,
                    tool_call_message_with_id(
                        "web_search",
                        Some(&pick(item, &["query", "action"])),
                        item_id,
                    ),
                );
            }
        }
        "imageGeneration" => {
            if completed {
                core.dispatch_event(
                    state,
                    tool_result_patch_with_id(
                        "image_generation",
                        Some(&settled(&["status", "savedPath", "failure"])),
                        item_id,
                    ),
                );
            } else {
                core.dispatch_event(
                    state,
                    tool_call_message_with_id(
                        "image_generation",
                        Some(&pick(item, &["revisedPrompt"])),
                        item_id,
                    ),
                );
            }
        }
        // A sub-agent runs as a thread of its own (see [`is_foreign_thread`]),
        // so its state comes from what the parent thread reports about it.
        // Both frames of one item carry the same report: read it once.
        "subAgentActivity" => {
            if completed {
                sub_agent_activity(core, state, view, item);
            }
        }
        "collabAgentToolCall" => {
            if completed {
                collab_agent_call(core, state, view, item);
            }
        }
        // A compaction item is the summary swap itself: `item/started` opens
        // the tail indicator and `item/completed` closes it, whether the
        // compaction was host-initiated (`thread/compact/start`) or the CLI's
        // own mid-turn threshold. The post-compaction occupancy arrives as the
        // thread's next `thread/tokenUsage/updated`, so nothing is read here.
        "contextCompaction" => {
            core.dispatch_event(
                state,
                EngineEvent::Compaction {
                    active: !completed,
                    reason: None,
                },
            );
        }
        // Review mode and the collab calls themselves (a wait, a message to an
        // agent) have no row of their own in this client's timeline; what they
        // contain is outside what the app renders, not lost by a missing arm.
        _ => {}
    }
}

/// Row name of a sub-agent: one of the spawn labels the sub-agent panel
/// recognizes.
const SUB_AGENT_ROW: &str = "spawn_agent";

/// A `subAgentActivity` report. Measured on 0.170.0: a spawn reports
/// `started` with the model of the agent, and the end of the sub-agent turn
/// reports `completed`. The schema lists two more kinds, `interacted` and
/// `interrupted`, read as the agent running again and stopping.
fn sub_agent_activity(core: &TurnCore, state: &mut TurnState, view: &mut TurnView, item: &Value) {
    let Some(agent) = non_blank(item.get("agentThreadId")) else {
        return;
    };
    let status = match item.get("kind").and_then(Value::as_str) {
        Some("started" | "interacted") => "running",
        Some("completed") => "completed",
        Some("interrupted") => "stopped",
        _ => return,
    };
    // `agentPath` places the agent in the spawn tree (`/root/alpha`); its last
    // segment is the name the parent gave it.
    let name = item
        .get("agentPath")
        .and_then(Value::as_str)
        .and_then(|path| {
            path.rsplit('/')
                .map(str::trim)
                .find(|part| !part.is_empty())
        });
    let task = sub_agent_task(agent, name, non_blank(item.get("model")), None);
    report_sub_agent(core, state, view, agent, task, status);
}

/// A completed collab tool call (the `collabAgentToolCall` item, read from
/// the schema: 0.170.0 spawns through `subAgentActivity`, and its waits carry
/// no states). A spawn opens rows for the agents it created; any other call
/// updates the agents it reports a state for. A state alone names no
/// assignment, so it only updates an agent that already has a row.
fn collab_agent_call(core: &TurnCore, state: &mut TurnState, view: &mut TurnView, item: &Value) {
    let states = item.get("agentsStates").and_then(Value::as_object);
    let reported = |agent: &str| {
        states
            .and_then(|states| states.get(agent))
            .and_then(|entry| entry.get("status"))
            .and_then(Value::as_str)
            .and_then(collab_status)
    };
    if item.get("tool").and_then(Value::as_str) == Some("spawnAgent") {
        let failed = item.get("status").and_then(Value::as_str) == Some("failed");
        let prompt = non_blank(item.get("prompt"));
        let name: Option<String> = prompt
            .and_then(|prompt| prompt.lines().map(str::trim).find(|line| !line.is_empty()))
            .map(|line| line.chars().take(80).collect());
        let model = non_blank(item.get("model"));
        let receivers = item.get("receiverThreadIds").and_then(Value::as_array);
        for agent in receivers
            .into_iter()
            .flatten()
            .filter_map(|id| non_blank(Some(id)))
        {
            let status = reported(agent).unwrap_or(if failed { "errored" } else { "running" });
            let task = sub_agent_task(agent, name.as_deref(), model, prompt);
            report_sub_agent(core, state, view, agent, task, status);
        }
        return;
    }
    for (agent, status) in states
        .into_iter()
        .flatten()
        .filter_map(|(agent, _)| Some((agent.as_str(), reported(agent)?)))
    {
        if view.sub_agents.contains(agent) {
            report_sub_agent(core, state, view, agent, Value::Null, status);
        }
    }
}

/// `CollabAgentStatus` as a status word the sub-agent panel reads. `notFound`
/// says nothing about the state of the agent.
fn collab_status(status: &str) -> Option<&'static str> {
    match status {
        "pendingInit" | "running" => Some("running"),
        "completed" => Some("completed"),
        "errored" => Some("errored"),
        "interrupted" | "shutdown" => Some("stopped"),
        _ => None,
    }
}

/// The `tasks[]` entry a sub-agent row names its agent with. The id is the
/// agent thread id, which its status reports also carry; the panel shows the
/// description as the name of the agent.
fn sub_agent_task(
    agent: &str,
    name: Option<&str>,
    model: Option<&str>,
    prompt: Option<&str>,
) -> Value {
    let mut task = Map::new();
    task.insert("id".to_string(), json!(agent));
    if let Some(name) = name {
        task.insert("description".to_string(), json!(name));
    }
    if let Some(model) = model {
        task.insert("agent".to_string(), json!(model));
    }
    if let Some(prompt) = prompt {
        task.insert("task".to_string(), json!(prompt));
    }
    Value::Object(task)
}

/// Report the state of one sub-agent. The first report opens a `spawn_agent`
/// row in the dispatch shape the sub-agent panel reads (`tasks[]` names the
/// agent); every report then replaces the result of that row with the current
/// state under `details.progress`. Without the row the agent is invisible:
/// the app-server streams its turn on a thread this run does not project.
fn report_sub_agent(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    agent: &str,
    task: Value,
    status: &str,
) {
    let row = format!("subagent-{agent}");
    if view.sub_agents.insert(agent.to_string()) {
        core.dispatch_event(
            state,
            tool_call_message_with_id(SUB_AGENT_ROW, Some(&json!({ "tasks": [task] })), Some(&row)),
        );
    }
    core.dispatch_event(
        state,
        tool_result_patch_with_id(
            SUB_AGENT_ROW,
            Some(&json!({
                "details": { "progress": [{ "index": 0, "id": agent, "status": status }] },
            })),
            Some(&row),
        ),
    );
}

fn non_blank(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

/// Park a user-input request: publish the card, then remember how to answer it.
fn park_question(
    core: &TurnCore,
    state: &mut TurnState,
    id: &Value,
    params: &Value,
    cards: Vec<Value>,
    ids: Value,
) {
    // The registry key is the string form of the rpc id — the same key
    // `QuestionSettled` removes and the run's question map is keyed by.
    let request_id = id.to_string();
    let tool_use_id = params
        .get("itemId")
        .and_then(Value::as_str)
        .map(str::to_string);
    core.dispatch_event(
        state,
        EngineEvent::Question {
            request_id: request_id.clone(),
            tool_use_id,
            input: json!({ "questions": cards }),
        },
    );
    // `dispatch_event` parked the raw event input; replace it with the context
    // the answer command needs — the rpc id to answer plus the question-text →
    // question-id map its response is keyed by. The cards themselves are
    // already in the UI's hands, so only the protocol half is kept here.
    if let Some(entry) = core.registry.get(&core.run_id) {
        entry.questions.lock().unwrap().insert(
            request_id,
            json!({ "codexApp": { "rpcId": id, "ids": ids } }),
        );
    }
}

/// 将 app-server 异步 AgentMessage 提问元数据转换为通用提问卡数据。
fn async_question_cards(item: &Value) -> Vec<Value> {
    let Some(questions) = item.get("questions").and_then(Value::as_array) else {
        return Vec::new();
    };
    questions
        .iter()
        .enumerate()
        .filter_map(|(index, question)| {
            let title = question
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|title| !title.is_empty())?;
            let options = question
                .get("options")
                .and_then(Value::as_array)
                .map(|options| {
                    options
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|label| !label.is_empty())
                        .map(|label| json!({ "label": label }))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            Some(json!({
                "question": title,
                "header": format!("Q{}", index + 1),
                "options": options,
            }))
        })
        .collect()
}

/// 发布异步提问，并保存用户答复时 steer 当前回合所需的 app-server 标识。
fn park_async_question(
    core: &TurnCore,
    state: &mut TurnState,
    request_id: &str,
    thread_id: &str,
    turn_id: &str,
    cards: Vec<Value>,
) {
    // Agent message ids must never replace a native approval marker.
    if request_id.starts_with("codex-approval-") {
        return;
    }
    let input = json!({ "questions": cards });
    core.dispatch_event(
        state,
        EngineEvent::Question {
            request_id: request_id.to_string(),
            tool_use_id: Some(request_id.to_string()),
            input: input.clone(),
        },
    );
    if let Some(entry) = core.registry.get(&core.run_id) {
        if let Ok(mut questions) = entry.questions.lock() {
            questions.insert(
                request_id.to_string(),
                json!({
                    "codexAppAsync": {
                        "callId": request_id,
                        "threadId": thread_id,
                        "turnId": turn_id,
                        "questions": input["questions"],
                    }
                }),
            );
        }
    }
}

/// 为异步提问构造 `turn/steer` 请求。
/// app-server 将这类问题附在 AgentMessage 上，而不是作为挂起的 JSON-RPC
/// 服务端请求，因此回答作为用户输入发到当前回合，并在文本中保留原始 call id。
pub(super) fn async_answer_request(
    parked: &Value,
    rpc_id: &str,
    answers: Option<&Value>,
) -> Result<Value, String> {
    let call_id = parked
        .get("callId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| "async question context is missing the call id".to_string())?;
    let thread_id = parked
        .get("threadId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| "async question context is missing the thread id".to_string())?;
    let turn_id = parked
        .get("turnId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| "async question context is missing the turn id".to_string())?;
    let message = match answers {
        None => format!("The user skipped your async question (call_id: {call_id})."),
        Some(answers) => {
            let answer_map = answers
                .as_object()
                .ok_or_else(|| "Codex answers must be an object".to_string())?;
            let question_titles: std::collections::HashSet<&str> = parked
                .get("questions")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|question| question.get("question").and_then(Value::as_str))
                .collect();
            if let Some(unknown) = answer_map
                .keys()
                .find(|title| !question_titles.contains(title.as_str()))
            {
                return Err(format!("Codex did not ask a question titled {unknown:?}"));
            }
            for value in answer_map.values() {
                let valid = value.as_str().is_some()
                    || value
                        .as_array()
                        .is_some_and(|labels| labels.iter().all(Value::is_string));
                if !valid {
                    return Err("Codex answers must contain strings or arrays of strings".into());
                }
            }
            let encoded = serde_json::to_string(answers)
                .map_err(|error| format!("serialize Codex answers: {error}"))?;
            format!(
                "The user answered your async question (call_id: {call_id}). Answers by question title: {encoded}"
            )
        }
    };
    Ok(json!({
        "jsonrpc": "2.0",
        "id": rpc_id,
        "method": "turn/steer",
        "params": {
            "threadId": thread_id,
            "expectedTurnId": turn_id,
            "input": [{ "type": "text", "text": message }],
        },
    }))
}

pub(super) fn next_async_question_rpc_id() -> String {
    format!(
        "ccgui-async-question-{}",
        NEXT_ASYNC_QUESTION_RPC_ID.fetch_add(1, Ordering::Relaxed)
    )
}

/// Build the CLI's response to a parked question.
///
/// `parked` is the context stored by `park_question`; `answers` is the raw
/// frontend map (question text → chosen label, or a list of labels for a
/// multi-select). `None` means the user dismissed the card — that must settle
/// the CLI's request with an empty answer so the model can carry on, never an
/// error. A mismatch between what the frontend answered and what the server
/// asked is an error instead: it means the card and the request drifted, and
/// silently dropping the answer would park the turn forever.
pub(super) fn answer_frame(parked: &Value, answers: Option<&Value>) -> Result<Value, String> {
    let id = parked
        .get("rpcId")
        .ok_or_else(|| "parked question lost its rpc id".to_string())?;
    let ids = parked.get("ids").and_then(Value::as_object);
    let mut out = Map::new();
    if let Some(answers) = answers {
        let answers = answers
            .as_object()
            .ok_or_else(|| "codex answers must be an object".to_string())?;
        for (text, choice) in answers {
            let Some(question_id) = ids.and_then(|ids| ids.get(text)).and_then(Value::as_str)
            else {
                return Err(format!("codex did not ask a question titled {text:?}"));
            };
            // A single-select arrives as a bare label; the wire only has the
            // list form, so both are normalized into it.
            let labels = match choice {
                Value::String(label) => vec![Value::String(label.clone())],
                Value::Array(labels) => labels.clone(),
                Value::Null => Vec::new(),
                other => return Err(format!("unsupported codex answer for {text:?}: {other}")),
            };
            out.insert(question_id.to_string(), json!({ "answers": labels }));
        }
    }
    Ok(jsonrpc_result_response(id, json!({ "answers": out })))
}

/// Project the protocol's `questions` onto the app's card spec, building the
/// question-text → question-id map in the same pass so the two cannot drift:
/// the card the user picks is keyed by its text, while the response the CLI
/// needs is keyed by the server's own id.
fn question_cards(params: &Value) -> (Vec<Value>, Value) {
    let mut cards = Vec::new();
    let mut ids = Map::new();
    let Some(questions) = params.get("questions").and_then(Value::as_array) else {
        return (cards, Value::Object(ids));
    };
    for (index, question) in questions.iter().enumerate() {
        let (Some(id), Some(text)) = (
            question.get("id").and_then(Value::as_str),
            question.get("question").and_then(Value::as_str),
        ) else {
            continue;
        };
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        // The card's header is a short chip and the protocol's is optional, so
        // a missing one falls back to the question's position.
        let header = question
            .get("header")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|header| !header.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("Q{}", index + 1));
        let options: Vec<Value> = question
            .get("options")
            .and_then(Value::as_array)
            .map(|options| {
                options
                    .iter()
                    .filter_map(|option| {
                        let label = option.get("label").and_then(Value::as_str)?;
                        let mut card = Map::new();
                        card.insert("label".to_string(), json!(label));
                        if let Some(description) = option
                            .get("description")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|description| !description.is_empty())
                        {
                            card.insert("description".to_string(), json!(description));
                        }
                        Some(Value::Object(card))
                    })
                    .collect()
            })
            .unwrap_or_default();
        // `multiSelect` is omitted: codex questions are single-choice, and an
        // absent flag is what the card already reads as. `isOther`/`isSecret`
        // have no place in the card spec.
        cards.push(json!({ "question": text, "header": header, "options": options }));
        ids.insert(text.to_string(), json!(id));
    }
    (cards, Value::Object(ids))
}

/// Sandbox mode for the run's permission. Mirrors `codex.rs`, whose `_` arm is
/// also what `resolve_permission`'s first-supported fallback lands on, so an
/// unsupported mode here behaves exactly like it does on the exec path.
fn sandbox_for(permission: Option<&str>) -> &'static str {
    match permission {
        Some("bypass") => "danger-full-access",
        Some("manual") => "read-only",
        Some(codex_read_only::PERMISSION) => "read-only",
        _ => "workspace-write",
    }
}

/// The turn's input blocks: the prompt, then one local-image block per
/// attachment. `localImage` (not `image`, which wants a URL) makes the CLI read
/// the file from disk; the path is absolutized against the workspace exactly as
/// the exec transport's `-i` argument is.
fn turn_input(req: &SendRequest) -> Vec<Value> {
    let mut input = vec![json!({ "type": "text", "text": req.prompt })];
    for raw in &req.images {
        if let Some(path) = images::absolutize_image_path(raw, &req.workspace) {
            input.push(json!({ "type": "localImage", "path": path.to_string_lossy() }));
        }
    }
    input
}

/// Project token usage onto the shape the app's usage panel parses. `last` is
/// the most recent response's occupancy — what the context meter shows — while
/// `total` is the billed-session cumulative. Returns None when the report
/// carries nothing usable, so a bare Done keeps its previous numbers.
fn usage_payload(usage: &Value, context_window: Option<&Value>) -> Option<Value> {
    let last = usage.get("last")?;
    let mut out = Map::new();
    for (from, to) in [
        ("inputTokens", "input_tokens"),
        ("cachedInputTokens", "cached_input_tokens"),
        ("cacheWriteInputTokens", "cache_write_input_tokens"),
        ("outputTokens", "output_tokens"),
        ("reasoningOutputTokens", "reasoning_output_tokens"),
        ("totalTokens", "total_tokens"),
    ] {
        if let Some(field) = last.get(from).filter(|field| !field.is_null()) {
            out.insert(to.to_string(), field.clone());
        }
    }
    if let Some(window) = context_window.filter(|window| !window.is_null()) {
        out.insert("model_context_window".to_string(), window.clone());
    }
    if out.is_empty() {
        return None;
    }
    Some(Value::Object(out))
}

/// An item id identifies a batch, not an individual file. Pair the starts
/// and receipts by that id plus the original index, never by completion order.
fn handle_file_change(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    item: &Value,
    completed: bool,
) {
    let Some(id) = item["id"].as_str().filter(|id| !id.trim().is_empty()) else {
        return;
    };
    let row_id = |index: usize| format!("codex:file:{id}:{index}");
    if completed {
        let Some(paths) = view.file_changes.remove(id) else {
            return;
        };
        let result = settled_item_result(item, pick(item, &["status"]));
        // The final list may be reordered or omit a proposed path. Older
        // status-only receipts apply to all the rows opened by this item.
        let final_changes = item["changes"].as_array().map(|changes| {
            changes
                .iter()
                .filter_map(|change| Some((change["path"].as_str()?, change)))
                .collect::<HashMap<_, _>>()
        });
        for (index, path) in paths.into_iter().enumerate() {
            let mut receipt = result.clone();
            let change = final_changes
                .as_ref()
                .and_then(|files| files.get(path.as_str()));
            if item["status"] == "completed"
                && receipt["isError"] != true
                && (final_changes.is_none() || change.is_some())
            {
                receipt["details"] = match change {
                    Some(file) => pick(file, &["path", "diff"]),
                    None => json!({ "path": path }),
                };
            } else {
                // Don't let a missing path fall back to the proposed edit.
                receipt["isError"] = json!(true);
            }
            core.dispatch_event(
                state,
                tool_result_patch_with_id("apply_patch", Some(&receipt), Some(&row_id(index))),
            );
        }
        return;
    }
    let Some(changes) = item["changes"].as_array() else {
        return;
    };
    if view.file_changes.contains_key(id) {
        return;
    }
    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    for change in changes {
        let Some(path) = change["path"].as_str().filter(|p| !p.trim().is_empty()) else {
            continue;
        };
        if !seen.insert(path) {
            continue;
        }
        core.dispatch_event(
            state,
            tool_call_message_with_id(
                "apply_patch",
                Some(&pick(change, &["path", "kind", "diff"])),
                Some(&row_id(paths.len())),
            ),
        );
        paths.push(path.to_owned());
    }
    view.file_changes.insert(id.to_owned(), paths);
}

/// Keep the command label bounded. Pairing uses the item's original id.
fn row_name(command: &str) -> String {
    let name = command.trim();
    if name.is_empty() {
        return "tool".to_string();
    }
    name.chars().take(120).collect()
}

/// Copy the named keys of `value` into a fresh object, dropping absent and null
/// ones so a tool row's args or result panel never shows empty slots.
fn pick(value: &Value, keys: &[&str]) -> Value {
    let mut out = Map::new();
    for key in keys {
        if let Some(field) = value.get(*key).filter(|field| !field.is_null()) {
            out.insert((*key).to_string(), field.clone());
        }
    }
    Value::Object(out)
}

/// 按 Codex app-server 协议判断 `error` / `failure` 字段是否真的表示失败：
/// `null`、`false`、空/空白字符串与空容器都不算失败，避免正常完成态里携带
/// 占位字段被误标成错误。
fn is_failure_payload(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => !text.trim().is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        _ => false,
    }
}

fn has_signal_value(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Number(num)) => num.as_i64() != Some(0),
        other => is_failure_payload(other),
    }
}

fn mark_result_error(mut result: Value) -> Value {
    if let Value::Object(fields) = &mut result {
        fields.insert("isError".to_string(), Value::Bool(true));
    }
    result
}

/// 非命令类完成态 item（`fileChange` / `mcpToolCall` / `dynamicToolCall` /
/// `imageGeneration`）的工具结果。失败状态（`failed` / `declined`）、
/// `success: false` 或有效 `error` / `failure` 载荷统一在顶层标 `isError: true`
/// （覆盖已有的 `false`），正常结果原样透传。
fn settled_item_result(item: &Value, picked: Value) -> Value {
    let failed = matches!(
        item.get("status").and_then(Value::as_str),
        Some("failed" | "declined")
    ) || item.get("success").and_then(Value::as_bool) == Some(false)
        || is_failure_payload(item.get("error"))
        || is_failure_payload(item.get("failure"));
    if failed {
        mark_result_error(picked)
    } else {
        picked
    }
}

/// `commandExecution` 完成态结果：保留启动失败（无退出码）、大于 1 或负的退出码
/// （如 `rg` 语法错误退出码 2）、被拒（`declined`）、信号终止与显式错误的
/// `isError: true`；对 `status: "failed"` 且 `exitCode: 1`（无信号/错误）不抢加
/// `isError: true`，让前端泳道按命令语义区分单条 `rg` 无匹配与普通命令失败。
fn settled_command_result(item: &Value) -> Value {
    let mut picked = pick(item, &["aggregatedOutput", "signal", "exitSignal"]);
    let status = item.get("status").and_then(Value::as_str);
    let exit_code = item
        .get("exitCode")
        .and_then(Value::as_i64)
        .or_else(|| item.get("exit_code").and_then(Value::as_i64));
    if let Some(code) = exit_code {
        picked["exitCode"] = json!(code);
    }
    let signaled = item.get("killed").and_then(Value::as_bool) == Some(true)
        || has_signal_value(item.get("signal"))
        || has_signal_value(item.get("exitSignal"))
        || has_signal_value(item.get("signal_code"));
    if is_failure_payload(item.get("error")) {
        picked["error"] = item["error"].clone();
    }
    let definite_failure = status == Some("declined")
        || signaled
        || picked.get("error").is_some()
        || matches!(exit_code, Some(code) if code != 0 && code != 1)
        || (status == Some("failed") && exit_code != Some(1));
    if definite_failure {
        if let Some(status) = status {
            picked["status"] = json!(status);
        }
        mark_result_error(picked)
    } else {
        picked
    }
}

// ==================== plan review (next_turn) ====================

/// The fixed execution instruction carried by an approval: the decision
/// itself transports no user text, so everything the model needs to start
/// executing lives in this one constant — any user text on the approve path
/// would blur what exactly was approved.
const EXECUTE_PLAN_PROMPT: &str = "The plan has been reviewed and approved. Leave plan mode and implement it exactly as approved: do not rewrite the plan, start executing now.";

/// Card title when the plan body carries no markdown heading.
const DEFAULT_PLAN_TITLE: &str = "Codex plan";

/// Staleness marker on verification errors: the plan item changed or vanished
/// while awaiting review, so the claimed revision must be expired (not just
/// reverted to awaiting_review — it may not keep waiting with a stale body).
const PLAN_STALE_PREFIX: &str = "codex plan is stale:";

/// Stable review identity: one thread has at most one plan awaiting review at
/// a time, so thread id + a fixed suffix suffices; a revised plan lands as the
/// next revision of the same planId (record_review supersedes the old one).
fn plan_id_for(thread_id: &str) -> String {
    format!("{thread_id}/plan")
}

/// Review card title: the first ATX heading of the plan body, else a fixed
/// default. A `#` not followed by whitespace is not a heading.
fn plan_title(content: &str) -> String {
    for line in content.lines() {
        let line = line.trim_start();
        let hashes = line.chars().take_while(|c| *c == '#').count();
        if hashes == 0 || hashes > 6 {
            continue;
        }
        let rest = &line[hashes..];
        if !rest.starts_with(' ') && !rest.starts_with('\t') {
            continue;
        }
        let title = rest.trim();
        if !title.is_empty() {
            return title.chars().take(80).collect();
        }
    }
    DEFAULT_PLAN_TITLE.to_string()
}

/// `collaborationMode` params (0.154.0 schema, EXPERIMENTAL): `settings.model`
/// is a REQUIRED field, `reasoning_effort` rides along only when it has a
/// value. The caller fails closed when it cannot name a model — sending a
/// settings object without its required field would be an invalid request,
/// not a negotiation.
fn collaboration_mode(mode: &str, model: &str, effort: Option<&str>) -> Value {
    let mut settings = Map::new();
    settings.insert("model".to_string(), json!(model));
    if let Some(effort) = effort.map(str::trim).filter(|e| !e.is_empty()) {
        settings.insert("reasoning_effort".to_string(), json!(effort));
    }
    json!({ "mode": mode, "settings": Value::Object(settings) })
}

/// collaborationMode for the initial planning turn: the request's explicit
/// model wins, else the thread's reported model; neither is fail-closed.
fn plan_collaboration(
    req_model: Option<&str>,
    thread_model: Option<&str>,
    effort: Option<&str>,
) -> Result<Value, String> {
    let model = req_model
        .filter(|m| !m.trim().is_empty())
        .or_else(|| thread_model.filter(|m| !m.trim().is_empty()))
        .ok_or_else(|| {
            "codex plan mode needs a model for collaborationMode.settings, but neither the request nor the thread reported one".to_string()
        })?;
    Ok(collaboration_mode("plan", model, effort))
}

/// collaborationMode for a decision turn: the thread metadata carries no
/// mode field, so the client must restate it explicitly (P0: "模式状态需客户
/// 端重新断言"); settings inherit the thread's current model/effort as
/// reported by thread/resume.
fn decision_collaboration(
    mode: &'static str,
    thread_model: Option<&str>,
    thread_effort: Option<&str>,
) -> Result<Value, String> {
    let model = thread_model
        .filter(|m| !m.trim().is_empty())
        .ok_or_else(|| {
            "thread/resume reported no model; cannot restate collaborationMode settings"
                .to_string()
        })?;
    Ok(collaboration_mode(mode, model, thread_effort))
}

/// What a user decision becomes: the new turn's collaboration mode, input
/// text and permission, plus the native item id to verify against. Every
/// check runs before the transport is touched, so the failure paths need no
/// process at all.
struct DecisionSpec {
    mode: &'static str,
    prompt: String,
    permission: String,
    native_plan_id: String,
}

fn decision_spec(
    review: &PlanReview,
    decision: PlanDecision,
    feedback: Option<&str>,
) -> Result<DecisionSpec, String> {
    if review.review_kind != PlanReviewKind::NextTurn {
        return Err("codex only executes next_turn plan decisions".to_string());
    }
    if review.session_id.trim().is_empty() {
        return Err("the plan review lost its codex thread id".to_string());
    }
    let native_plan_id = review
        .native_plan_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| "the plan review lost its native plan item id".to_string())?
        .to_string();
    let (mode, prompt, permission) = match decision {
        PlanDecision::Approve => {
            let permission = review.exec_permission.trim();
            if permission.is_empty() {
                return Err(
                    "the plan review lost its execution permission snapshot".to_string()
                );
            }
            ("default", EXECUTE_PLAN_PROMPT.to_string(), permission.to_string())
        }
        PlanDecision::RequestChanges => {
            let feedback = feedback
                .map(str::trim)
                .filter(|f| !f.is_empty())
                .ok_or_else(|| "request_changes requires non-empty feedback".to_string())?;
            ("plan", feedback.to_string(), "plan".to_string())
        }
        PlanDecision::Defer => {
            return Err("defer is settled locally; it never starts a codex turn".to_string())
        }
    };
    Ok(DecisionSpec {
        mode,
        prompt,
        permission,
        native_plan_id,
    })
}

/// Find the reviewed final plan item inside one `thread/turns/list`
/// (itemsView=full) page and compare bodies: id AND text hash must match the
/// record. A mismatch or a missing item is staleness (PLAN_STALE_PREFIX —
/// the version gets expired); a malformed page is a plain error (the claim
/// reverts, the version stays open for a retry).
fn check_plan_item(page: &Value, native_plan_id: &str, expected_hash: &str) -> Result<(), String> {
    let turns = page
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| "thread/turns/list returned no turn page".to_string())?;
    for turn in turns {
        let Some(items) = turn.get("items").and_then(Value::as_array) else {
            continue;
        };
        for item in items {
            let is_plan = item.get("type").and_then(Value::as_str) == Some("plan");
            let matches = item.get("id").and_then(Value::as_str) == Some(native_plan_id);
            if !is_plan || !matches {
                continue;
            }
            let Some(text) = item.get("text").and_then(Value::as_str) else {
                return Err(format!(
                    "{PLAN_STALE_PREFIX} the thread's plan item carries no text"
                ));
            };
            return if plan_review::content_hash(text) == expected_hash {
                Ok(())
            } else {
                Err(format!(
                    "{PLAN_STALE_PREFIX} plan content changed while awaiting review"
                ))
            };
        }
    }
    Err(format!(
        "{PLAN_STALE_PREFIX} the reviewed plan item is no longer in the thread"
    ))
}

/// The channel the planning session ran on (recorded per session by the
/// frontend's session memory): the decision turn must re-attach with the same
/// credentials, or thread/resume would land on the default backend.
fn session_provider_id(db: &crate::db::Db, session_id: &str) -> Option<String> {
    let conn = db.0.lock();
    conn.query_row(
        "SELECT provider_id FROM session_providers WHERE engine='codex' AND session_id=?1",
        rusqlite::params![session_id],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
}

struct SpawnedCodex {
    child: Child,
    server: AppServer,
    stderr_buf: Arc<Mutex<String>>,
    /// Kill-on-close job guard (Windows): drops after teardown, sweeping any
    /// grandchild the CLI orphaned before `taskkill /T` could see a tree.
    #[cfg(windows)]
    _tree_guard: Option<Arc<super::job::KillOnCloseJob>>,
}

/// Spawn the prepared app-server command as this driver's own child: piped
/// stdio, own process group (so teardown sweeps the tree) and a drop backstop,
/// because a dropped driver future must never orphan the CLI. Unlike the ACP
/// spawn the reader is kept in the struct: this transport answers server
/// requests on the same pipe while it reads, so both ends stay live.
fn spawn_app_server(command: &mut Command, workspace: &Path) -> Result<SpawnedCodex, String> {
    command
        .current_dir(workspace)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    super::hide_console(command);
    let mut child = command.spawn().map_err(|error| {
        // NotFound also covers a vanished cwd and missing shim interpreters.
        if error.kind() == std::io::ErrorKind::NotFound
            && command.as_std().get_program() == "codex"
            && workspace.is_dir()
        {
            format!("CCGUI_CODEX_CLI_NOT_FOUND: {error}")
        } else {
            format!("failed to spawn codex app-server: {error}")
        }
    })?;
    #[cfg(windows)]
    let tree_guard = super::job::assign_kill_on_close(&child);
    let (stdin, stdout, stderr) =
        match (child.stdin.take(), child.stdout.take(), child.stderr.take()) {
            (Some(stdin), Some(stdout), Some(stderr)) => (stdin, stdout, stderr),
            _ => {
                let _ = child.start_kill();
                return Err("missing stdio pipe after spawn".to_string());
            }
        };
    Ok(SpawnedCodex {
        child,
        server: AppServer::new(Arc::new(TokioMutex::new(Some(stdin))), stdout),
        stderr_buf: spawn_stderr_capture(stderr),
        #[cfg(windows)]
        _tree_guard: tree_guard,
    })
}

// ==================== turn driver ====================

/// Run one app-server turn and settle it exactly like the sibling drivers: a
/// question left parked by an interrupted run is resolved first, then the turn
/// reports either the engine's error or its own Done.
pub(super) async fn run_app_server_turn(
    core: TurnCore,
    req: SendRequest,
    built: BuiltCommand,
    killed: Arc<AtomicBool>,
    virtual_pid: u32,
) {
    let mut state = TurnState::new(req.session_id.clone());
    let mut view = TurnView::default();
    view.plan_mode = req.permission.as_deref() == Some("plan");
    view.workspace = req.workspace.to_string_lossy().into_owned();
    let preassigned_session_id = req.session_id.clone();
    // Abort-safe backstop: the by-name removals below only run when the task
    // finishes normally. An abort or a panic would otherwise leave this run's
    // keys pinning a concurrency slot until app exit.
    let _registry_guard =
        VirtualRunGuard::new(Arc::clone(&core.registry), core.run_id.clone(), virtual_pid);
    let result = turn_inner(&core, &mut state, &mut view, &req, built, &killed, None).await;
    settle(
        &core,
        &mut state,
        &view,
        result,
        &killed,
        virtual_pid,
        preassigned_session_id,
    )
    .await;
}

/// Shared settle for every virtual app-server run (ordinary turns and plan
/// decision turns): parked questions die with the turn, parked plan reviews
/// expire with it (a no-op for codex — next_turn never parks — kept as the
/// host-driver contract the sibling drivers follow), then the turn reports
/// either the engine's error or its own Done.
async fn settle(
    core: &TurnCore,
    state: &mut TurnState,
    view: &TurnView,
    result: Result<(), String>,
    killed: &Arc<AtomicBool>,
    virtual_pid: u32,
    preassigned_session_id: Option<String>,
) {
    // Pending questions die with the turn: settle their cards BEFORE any
    // terminal dispatch, or the monotonic saw_done/saw_error guard in
    // dispatch_event would drop these and leave answerable cards pointing at a
    // settled turn.
    // 只按 run_id 清理共享的问题表，预测期间会话别名可能已归属新回合。
    for request_id in core.registry.take_questions(&core.run_id) {
        core.dispatch_event(state, EngineEvent::QuestionSettled { request_id });
    }
    super::reader::expire_parked_plans(core, state, &core.run_id);
    core.registry.settle_pending_rpc_replies(&core.run_id);
    // A killed turn is not an error: it was interrupted on purpose, and the
    // marker below only exists to end this pump.
    if let Err(error) = result {
        if !killed.load(Ordering::SeqCst) {
            core.dispatch_event(state, EngineEvent::Error(error));
        }
    }
    // An interrupted run commits its partial output as a normal turn end — the
    // same contract as the SIGKILL'd process path.
    if !state.saw_done && !state.saw_error {
        let usage = if killed.load(Ordering::SeqCst) {
            None
        } else {
            view.last_usage.clone()
        };
        let session_id = state.native_session_id.clone();
        core.dispatch_event(state, EngineEvent::Done { session_id, usage });
    }
    core.registry.remove_if_pid(&core.run_id, virtual_pid);
    // Clean up both the native session id (if the CLI reported one) and the
    // preassigned session id (if we resumed an existing conversation). A
    // resumed session was keyed at spawn under req.session_id, so that alias
    // must go even if the native id differs or never arrived.
    if let Some(session_id) = state.native_session_id.clone() {
        core.registry.remove_if_pid(&session_id, virtual_pid);
    }
    if let Some(session_id) = preassigned_session_id {
        core.registry.remove_if_pid(&session_id, virtual_pid);
    }
    if !view.exit_unconfirmed {
        state.confirm_exit(core);
    }
    core.sink.flush();
}

async fn turn_inner(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    req: &SendRequest,
    built: BuiltCommand,
    killed: &Arc<AtomicBool>,
    decision: Option<&DecisionCheck>,
) -> Result<(), String> {
    let BuiltCommand {
        mut command,
        cleanup_files,
        ..
    } = built;
    let _staging_guard = codex_read_only::StagedHomeGuard(cleanup_files);
    let outcome = drive(&mut command, core, state, view, req, killed, decision).await;
    // Staged prompt files go on every exit path, including a spawn that never
    // got off the ground.
    outcome
}

/// Spawn, handshake, prompt, then tear the tree down: the app-server is
/// resident and would otherwise outlive the run.
async fn drive(
    command: &mut Command,
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    req: &SendRequest,
    killed: &Arc<AtomicBool>,
    decision: Option<&DecisionCheck>,
) -> Result<(), String> {
    if codex_read_only::requested(req) {
        view.isolated_home = Some(
            std::fs::canonicalize(codex_read_only::isolated_home(command)?)
                .map_err(|_| "Cannot verify isolated Codex home")?,
        );
    }
    let mut spawned = spawn_app_server(command, &req.workspace)?;
    view.exit_unconfirmed = true;
    // The answer command writes a parked question's response on this same pipe,
    // so the registry gets the writer from the first frame on.
    core.registry
        .set_stdin(&core.run_id, Arc::clone(&spawned.server.stdin));
    let result =
        handshake_and_turn(&mut spawned.server, core, state, view, req, killed, decision).await;
    view.approvals.take();
    teardown(&mut spawned.child).await;
    view.exit_unconfirmed = !matches!(spawned.child.try_wait(), Ok(Some(_)));
    match result {
        Ok(()) => Ok(()),
        Err(error) => Err(terminal_message(error, &spawned.stderr_buf)),
    }
}

/// `initialize` → thread → turn, projecting everything through `route`.
async fn handshake_and_turn(
    server: &mut AppServer,
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    req: &SendRequest,
    killed: &Arc<AtomicBool>,
    decision: Option<&DecisionCheck>,
) -> Result<(), String> {
    let Some(started) = handshake_and_start(
        server,
        core,
        state,
        view,
        req,
        killed,
        decision,
        PROMPT_TIMEOUT,
    )
    .await?
    else {
        return Ok(());
    };
    pump_turn_to_end(server, core, state, view, &started, killed).await?;
    // No approval decisions can be consumed by the prediction pump.
    view.approvals.take();
    if core.prompt_suggestions
        && view.prediction_eligible
        && !state.saw_error
        && !killed.load(Ordering::SeqCst)
    {
        if let Some(turn_id) = started.turn_id.as_deref() {
            if core.complete_for_prediction(state, view.last_usage.clone()) {
                let text = request_prediction(
                    server, &started.thread_id, turn_id, killed, super::prompt_suggestions::enabled,
                ).await;
                core.dispatch_event(state, EngineEvent::PromptSuggestion(text));
            }
        }
    }
    Ok(())
}

/// 预测辅助阶段不授予任何权限；若服务端发来带 id 的 JSON-RPC 请求，
/// 按既有拒绝/空应答契约立即回复，避免 app-server 阻塞到预测超时。
fn settle_prediction_request(value: &Value) -> Handled {
    match (value.get("method").and_then(Value::as_str), value.get("id")) {
        (Some(method), Some(id)) if !id.is_null() => decline_server_request(method, id),
        _ => Handled::Ignore,
    }
}

/// 请求失败 / 旧 CLI 不支持时只结束辅助阶段，不改变已完成回合。
async fn request_prediction(
    server: &mut AppServer,
    thread: &str,
    turn: &str,
    killed: &Arc<AtomicBool>,
    enabled: impl Fn() -> bool,
) -> Option<String> {
    // 总预算包括请求、拒绝应答写入和采样回退，避免对端不再读 stdin 时卡住。
    let deadline = Instant::now() + super::prompt_suggestions::TIMEOUT;
    let prediction = predict_until(server, thread, turn, killed, deadline, enabled);
    let text = tokio::time::timeout_at(deadline, prediction).await.ok()??;
    (!killed.load(Ordering::SeqCst)).then_some(text)
}

async fn predict_until(
    server: &mut AppServer,
    thread: &str,
    turn: &str,
    killed: &AtomicBool,
    deadline: Instant,
    enabled: impl Fn() -> bool,
) -> Option<String> {
    // 启动时的设置只决定本轮是否有资格。回复途中、等待 RPC 时都可能关闭预测。
    if !enabled() || killed.load(Ordering::SeqCst) {
        return None;
    }
    let key = server.request(
        "thread/prediction/request", json!({"threadId": thread, "sourceTurnId": turn}),
    ).await.ok()?;
    let mut result = None;
    let mut receive = |value: &Value| {
        if let Some(text) = super::prompt_suggestions::codex_result(value, thread, turn) {
            result = Some(text);
            Handled::Ignore
        } else {
            settle_prediction_request(value)
        }
    };
    match server.pump_to(
        "prompt prediction", Expect::Reply(&key), Some(deadline), killed, None,
        PumpTarget::Prediction(&mut receive),
    ).await {
        // 0.175.0 已声明该方法但返回 -32601；只在能力缺失时回退，不对模型错误重试。
        Err(error) if error.starts_with("rpc:-32601:") && enabled() => {
            return request_prediction_sample(server, thread, turn, killed, deadline).await;
        }
        Err(_) => return None,
        Ok(_) => {}
    }
    if result.is_none() {
        let mut receive = |value: &Value| {
            if let Some(text) = super::prompt_suggestions::codex_result(value, thread, turn) {
                result = Some(text);
                Handled::Ended
            } else {
                settle_prediction_request(value)
            }
        };
        server.pump_to(
            "prompt prediction", Expect::Turn, Some(deadline), killed, None,
            PumpTarget::Prediction(&mut receive),
        ).await.ok()?;
    }
    result.flatten()
}

/// 原生采样在临时历史副本上捕获响应，Core 尚未执行任何工具就截获结果。
/// 核对 0.175.0 的 app-server/src/thread_sample.rs：工具输出返回无文本，不触发执行。
async fn request_prediction_sample(
    server: &mut AppServer,
    thread: &str,
    turn: &str,
    killed: &AtomicBool,
    deadline: Instant,
) -> Option<String> {
    if killed.load(Ordering::SeqCst) {
        return None;
    }
    let params = json!({
        "threadId": thread, "expectedTurnId": turn, "disableMcp": true, "interruptOnCancel": true,
        "prompt": "Predict the short next message the user would naturally type in this conversation. Use the user's language. Output only that user message, without quotes, labels, explanations, or tool calls. Do not invent new goals. If there is no clear useful follow-up, output nothing.",
        "stream": false,
    });
    let key = server.request("thread/sample", params).await.ok()?;
    match server.pump_to(
        "prompt sample", Expect::Reply(&key), Some(deadline), killed, None,
        PumpTarget::Prediction(&mut settle_prediction_request),
    ).await {
        Ok(Some(result)) if result.get("sourceTurnId").and_then(Value::as_str) == Some(turn) => {
            super::prompt_suggestions::normalize(result.get("text").and_then(Value::as_str))
        }
        // 包括旧 CLI 不支持、非文本输出、源回合变更或渠道错误：都不影响聊天终态。
        _ => None,
    }
}

/// The turn a Stop may interrupt. For compaction only the thread is known
/// until the server reports its own turn id, before or after the empty ack.
#[derive(Clone)]
struct TurnStarted {
    thread_id: String,
    turn_id: Option<String>,
}

impl TurnStarted {
    fn observe_start(&mut self, params: &Value) {
        if self.turn_id.is_none() && params["threadId"] == self.thread_id {
            self.turn_id = non_blank(params.pointer("/turn/id")).map(str::to_owned);
        }
    }

    fn interrupt_target(&self) -> Option<(&str, &str)> {
        Some((&self.thread_id, self.turn_id.as_deref()?))
    }
}

/// `clientInfo` is required, but Codex treats `codex-backend` as a
/// non-originating client: it leaves the CLI's process-wide originator and UA
/// suffix untouched. Do not send the host's name or version here, or hard-code
/// a User-Agent that will drift from the CLI.
///
/// Known consequences (codex 0.167 source, recheck
/// `app-server/src/request_processors/initialize_processor.rs` on upgrades):
/// - The exemption list (`NON_ORIGINATING_CLIENT_NAMES`) exists since 0.131;
///   older CLIs adopt `codex-backend` as the originator.
/// - The default originator `codex_cli_rs` counts as first-party, which
///   unlocks skill MCP-dependency auto-install; `CodexEngine::host_command`
///   disables that feature.
/// - Since 0.157 a non-originating client never enables automatic browser
///   sign-in for gateway-OAuth providers: a missing or rejected gateway token
///   fails with "Gateway sign-in required" until the user signs in with Codex.
/// - Codex hooks receive `client: "codex-backend"`.
fn initialize_params(experimental: bool) -> Value {
    json!({
        "clientInfo": { "name": "codex-backend", "version": "" },
        "capabilities": { "experimentalApi": experimental },
    })
}

/// `initialize` → thread → [plan-item verification] → `turn/start`, up to the
/// turn's acknowledgement. `decision` marks a plan-decision turn: the reviewed
/// plan item is re-fetched and compared first, and the turn starts in the
/// decision's collaboration mode instead of the request's plain model/effort.
/// `Ok(None)` means the turn already ended inside the ack window.
async fn handshake_and_start(
    server: &mut AppServer,
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    req: &SendRequest,
    killed: &Arc<AtomicBool>,
    decision: Option<&DecisionCheck>,
    ack_timeout: Option<Duration>,
) -> Result<Option<TurnStarted>, String> {
    let deadline = Instant::now() + RPC_HANDSHAKE_TIMEOUT;
    // collaborationMode and the plan items are EXPERIMENTAL in the 0.154.0
    // schema: the client must opt into the experimental API to negotiate
    // them. If the server then refuses the fields, the rpc error fails the
    // turn — there is no degraded fallback.
    // Codex 0.150 requires this opt-in for `thread/resume.excludeTurns`;
    // the field is stable from 0.151, which also accepts the capability.
    let manual = core.sink.is_chat()
        && req.permission.as_deref() == Some("manual")
        && !req.native_compact
        && decision.is_none();
    // Experimental fields include the command's additional permissions.
    let experimental = manual
        || core.prompt_suggestions
        || req.session_id.is_some()
        || codex_read_only::requested(req)
        || decision.is_some()
        || req.permission.as_deref() == Some("plan");
    let key = server
        .request("initialize", initialize_params(experimental))
        .await?;
    let initialized = server
        .pump(
            "initialize",
            Expect::Reply(&key),
            deadline,
            killed,
            None,
            (core, state, view),
        )
        .await?
        .ok_or_else(|| "the codex app-server ended before initialize was answered".to_string())?;
    if codex_read_only::requested(req) {
        codex_read_only::validate_version(&initialized)?;
        for (method, params) in [
            ("configRequirements/read", json!({})),
            (
                "config/read",
                json!({"cwd":req.workspace.to_string_lossy(),"includeLayers":true}),
            ),
        ] {
            let key = server.request(method, params).await?;
            let response = server
                .pump(
                    method,
                    Expect::Reply(&key),
                    Instant::now() + RPC_HANDSHAKE_TIMEOUT,
                    killed,
                    None,
                    (core, state, view),
                )
                .await?
                .ok_or("Codex isolation preflight ended without a response")?;
            if method == "configRequirements/read" {
                if response.get("requirements") != Some(&Value::Null) {
                    return Err(
                        "Codex read-only planning does not support managed requirements".into(),
                    );
                }
            } else {
                codex_read_only::validate_config(
                    &response,
                    view.isolated_home
                        .as_deref()
                        .ok_or("Missing isolated Codex planning home")?,
                )?;
            }
        }
    }
    // Resuming re-attaches the conversation the app already holds; starting
    // opens a new one. Restate the policy on both paths: changing mode on
    // a resumed thread must not inherit the previous turn's reviewer.
    let deadline = Instant::now()
        + if req.session_id.is_some() {
            RESUME_TIMEOUT
        } else {
            THREAD_TIMEOUT
        };
    let (method, mut params) = thread_open_request(req.session_id.as_deref());
    params["cwd"] = json!(req.workspace.to_string_lossy());
    params["sandbox"] = json!(sandbox_for(req.permission.as_deref()));
    if manual {
        params["approvalPolicy"] = json!("on-request");
        params["approvalsReviewer"] = json!("user");
    } else {
        params["approvalPolicy"] = json!("never");
    }
    if codex_read_only::requested(req) {
        params["ephemeral"] = json!(true);
        params["dynamicTools"] = json!([]);
        params["selectedCapabilityRoots"] = json!([]);
        params["environments"] =
            json!([{"environmentId":"local","cwd":req.workspace.to_string_lossy()}]);
    }
    if let Some(model) = req.model.as_deref() {
        params["model"] = json!(model);
    }
    if !codex_read_only::requested(req) {
        if let Some(effort) = req.effort.as_deref() {
            if let Some(obj) = params.as_object_mut() {
                if !obj.contains_key("config") || obj["config"].is_null() {
                    obj.insert("config".to_string(), json!({}));
                }
                if let Some(config) = obj.get_mut("config").and_then(Value::as_object_mut) {
                    config.insert("model_reasoning_effort".to_string(), json!(effort));
                }
            }
        }
    }
    let key = server.request(method, params).await?;
    let result = server
        .pump(
            method,
            Expect::Reply(&key),
            deadline,
            killed,
            None,
            (core, state, view),
        )
        .await?
        .ok_or_else(|| format!("the codex app-server ended before {method} was answered"))?;
    if codex_read_only::requested(req) {
        codex_read_only::validate_thread(&result)?;
    }
    let thread_id = result
        .pointer("/thread/id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| req.session_id.clone())
        .ok_or_else(|| format!("{method} returned no thread id"))?;
    if manual {
        if result["approvalPolicy"] != "on-request"
            || result["approvalsReviewer"] != "user"
            || result["sandbox"]["type"] != "readOnly"
        {
            return Err("CCGUI_CODEX_MANUAL_UNAVAILABLE: expected read-only, on-request and user review".into());
        }
        view.approvals = Some(approvals::Approvals::open(core)?);
    }
    view.thread_id = Some(thread_id.clone());
    core.dispatch_event(state, EngineEvent::SessionId(thread_id.clone()));
    // The request side of the response check: what this client asked for,
    // before the thread's own settings are known.
    if req.model.is_some() || req.effort.is_some() {
        core.dispatch_event(
            state,
            EngineEvent::Launch {
                comparison_model: None,
                model: req.model.clone(),
                effort: req.effort.clone(),
                // The thread's effective settings follow right below as the
                // served side.
                reports_served: true,
            },
        );
    }
    let thread_model = result
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string);
    if let Some(model) = thread_model.as_deref() {
        core.dispatch_event(state, EngineEvent::Model(model.to_string()));
    }
    let reported_effort = result
        .get("reasoningEffort")
        .or_else(|| result.pointer("/thread/reasoningEffort"))
        .and_then(Value::as_str)
        .map(str::to_string);
    if let Some(effort) = req.effort.as_deref().or(reported_effort.as_deref()) {
        core.dispatch_event(state, EngineEvent::Effort(effort.to_string()));
    }
    // The thread's effective settings are the closest thing codex has to a
    // served selection: codex can clamp what it cannot honor, and a later
    // `model/rerouted` notification supersedes them.
    if thread_model.is_some() || reported_effort.is_some() {
        core.dispatch_event(
            state,
            EngineEvent::Served {
                model: thread_model.clone(),
                effort: reported_effort.clone(),
            },
        );
    }
    // Host-initiated compaction is a thread command, not a turn: the CLI
    // summarizes the existing context itself and never receives "/compact" as
    // a chat message (#1623). The reply is an empty ack (schema:
    // ThreadCompactStartResponse) and the summarization runs as a turn of the
    // CLI's own — items, `thread/tokenUsage/updated` and the terminal
    // `turn/completed` stream through the usual pump below. Either pump
    // can learn the turn id from `turn/started`, including during Stop.
    if req.native_compact && req.images.is_empty() {
        let key = server
            .request("thread/compact/start", json!({ "threadId": thread_id }))
            .await?;
        let mut started = TurnStarted {
            thread_id,
            turn_id: None,
        };
        let acknowledged = server
            .pump(
                "thread/compact/start",
                Expect::Reply(&key),
                ack_timeout.map(|limit| Instant::now() + limit),
                killed,
                Some(&mut started),
                (core, state, view),
            )
            .await?;
        return Ok(acknowledged.map(|_| started));
    }
    // A decision turn may only start once the reviewed plan is proven live and
    // unchanged: re-fetch the final plan item from the thread and compare id +
    // body hash against the record. Changed or gone → the whole decision fails
    // here, before any turn exists.
    if let Some(check) = decision {
        verify_plan_item(server, core, state, view, &thread_id, check, killed).await?;
    }
    let mut turn_params = json!({ "threadId": thread_id, "input": turn_input(req) });
    if codex_read_only::requested(req) {
        turn_params["approvalPolicy"] = json!("never");
        turn_params["sandboxPolicy"] = json!({"type":"readOnly","networkAccess":false});
    }
    if let Some(check) = decision {
        // Approve → one execution turn (mode "default"); RequestChanges → a
        // fresh planning turn carrying the feedback. The thread metadata has
        // no mode field, so the mode is restated explicitly and the settings
        // inherit the thread's current model/effort.
        turn_params["collaborationMode"] = decision_collaboration(
            check.mode,
            thread_model.as_deref(),
            reported_effort.as_deref(),
        )?;
    } else if req.permission.as_deref() == Some("plan") {
        // Planning turn (EXPERIMENTAL): collaborationMode takes precedence
        // over the top-level model/effort fields, so only one of the two
        // shapes is sent. A missing model is schema-invalid — fail closed.
        turn_params["collaborationMode"] =
            plan_collaboration(req.model.as_deref(), thread_model.as_deref(), req.effort.as_deref())?;
    } else if let Some(model) = req
        .session_id
        .as_ref()
        .filter(|_| !codex_read_only::requested(req))
        .and(req.model.as_deref().or(thread_model.as_deref()))
        .filter(|m| !m.trim().is_empty())
    {
        // An earlier planning turn left "Plan Mode until a developer message
        // ends it" in the thread; codex only appends that ending when a turn
        // restates the mode (measured on 0.169). Never-planned threads get one
        // harmless Default note, appended once.
        turn_params["collaborationMode"] = collaboration_mode(
            "default",
            model,
            req.effort.as_deref().or(reported_effort.as_deref()),
        );
    } else {
        if let Some(effort) = req.effort.as_deref() {
            turn_params["effort"] = json!(effort);
        }
        if let Some(model) = req.model.as_deref() {
            turn_params["model"] = json!(model);
        }
    }
    let key = server.request("turn/start", turn_params).await?;
    // A fast turn can be over before its own acknowledgement is read, so an
    // ended pump here is a settled turn and not a missing reply.
    let Some(result) = server
        .pump(
            "turn/start",
            Expect::Reply(&key),
            ack_timeout.map(|limit| Instant::now() + limit),
            killed,
            None,
            (core, state, view),
        )
        .await?
    else {
        return Ok(None);
    };
    let turn_id = result
        .pointer("/turn/id")
        .and_then(Value::as_str)
        .map(str::to_string);
    if view.approvals.is_some() && view.turn_id.is_some() && view.turn_id != turn_id {
        return Err("Codex reported conflicting turn ids during approval".into());
    }
    Ok(Some(TurnStarted { thread_id, turn_id }))
}

/// A resume reply is one NDJSON frame. Asking Codex to hydrate every prior
/// turn can make that otherwise valid frame exceed the host's safety bound.
/// `excludeTurns` only omits history from the reply; Codex still resumes its
/// own persisted context for the next turn.
fn thread_open_request(session_id: Option<&str>) -> (&'static str, Value) {
    match session_id {
        Some(thread_id) => (
            "thread/resume",
            json!({ "threadId": thread_id, "excludeTurns": true }),
        ),
        None => ("thread/start", json!({})),
    }
}

/// Everything after the `turn/start` ack: stream the turn to its terminal
/// notification. A kill first asks the CLI to interrupt (so it can persist
/// the rollout), exactly like the ordinary turn path.
async fn pump_turn_to_end(
    server: &mut AppServer,
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    started: &TurnStarted,
    killed: &Arc<AtomicBool>,
) -> Result<(), String> {
    // A compact turn's id may still be in flight on the notification stream.
    view.turn_id = started.turn_id.clone();
    let mut interrupt = started.clone();
    server
        .pump(
            "turn",
            Expect::Turn,
            PROMPT_TIMEOUT.map(|limit| Instant::now() + limit),
            killed,
            Some(&mut interrupt),
            (core, state, view),
        )
        .await?;
    Ok(())
}

/// Verification handle for a plan-decision turn.
struct DecisionCheck {
    /// "default" (approve → execute) | "plan" (request changes → keep planning).
    mode: &'static str,
    /// The completed plan item id recorded at review time.
    native_plan_id: String,
    /// Hash of the reviewed body; the re-fetched item must match it.
    content_hash: String,
}

/// `thread/turns/list` (itemsView=full) → [`check_plan_item`]: the reviewed
/// final plan item must still be in the thread with an identical body.
async fn verify_plan_item(
    server: &mut AppServer,
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    thread_id: &str,
    check: &DecisionCheck,
    killed: &Arc<AtomicBool>,
) -> Result<(), String> {
    let key = server
        .request(
            "thread/turns/list",
            json!({
                "threadId": thread_id,
                "itemsView": "full",
                // The plan turn is the latest one; a small newest-first page
                // covers it without walking history.
                "limit": 16,
                "sortDirection": "desc",
            }),
        )
        .await?;
    let page = server
        .pump(
            "thread/turns/list",
            Expect::Reply(&key),
            Instant::now() + RESUME_TIMEOUT,
            killed,
            None,
            (core, state, view),
        )
        .await?
        .ok_or_else(|| "the codex app-server ended before thread/turns/list was answered".to_string())?;
    check_plan_item(&page, &check.native_plan_id, &check.content_hash)
}

/// Codex next_turn plan approval executor — the backbone's respond_plan_review
/// NextTurn branch calls this AFTER the CAS claimed the submission.
///
/// Semantics: re-attach to the review's thread, prove the reviewed final plan
/// item is still there with an identical body (thread/resume +
/// thread/turns/list itemsView=full), then atomically start ONE new turn —
/// Approve: collaborationMode "default" with the fixed execution instruction;
/// RequestChanges: collaborationMode "plan" with the feedback text. `Ok(())`
/// means the server acknowledged the new turn (its streaming finishes in a
/// detached task, registered as a new run under the same session id). Any
/// `Err` means no turn was created: a stale plan expires the claimed revision
/// here (it may not keep waiting with a stale body); every other failure is
/// the backbone's revert_submission case, decision intent preserved.
pub(crate) async fn run_plan_decision(
    state: &crate::AppState,
    review: &PlanReview,
    decision: PlanDecision,
    feedback: Option<&str>,
) -> Result<(), String> {
    let spec = decision_spec(review, decision, feedback)?;
    let thread_id = review.session_id.trim().to_string();
    let check = DecisionCheck {
        mode: spec.mode,
        native_plan_id: spec.native_plan_id,
        content_hash: review.content_hash.clone(),
    };

    // Rebuild the launch exactly like a send on this session would: same
    // binary, same channel (the decision turn re-attaches to the thread, and
    // the thread's backend only answers with the planning session's
    // credentials), same service tier.
    crate::config::ensure_engine_enabled("codex")?;
    let settings = crate::settings::read_settings().unwrap_or_default();
    let bin = super::engine_bin(&settings, "codex");
    let provider_id = session_provider_id(&state.db, &thread_id);
    let provider = crate::config::resolve_provider("codex", provider_id.as_deref())?;
    let channel_env = provider
        .as_ref()
        .map(|provider| crate::provider_files::channel_env("codex", provider))
        .transpose()?
        .unwrap_or_default();
    let req = SendRequest {
        session_id: Some(thread_id.clone()),
        workspace: PathBuf::from(&review.workspace_path),
        prompt: spec.prompt,
        // 内部校验 spawn:不属于任何插件回合,没有可注入的贡献。
        prompt_contributions: Vec::new(),
        native_compact: false,
        images: Vec::new(),
        // Settings inherit the thread's reported model/effort instead.
        model: None,
        effort: None,
        service_tier: settings.codex_service_tier.clone(),
        permission: Some(spec.permission),
        additional_dirs: state.db.granted_roots().unwrap_or_default(),
        provider_id,
        computer_use: None,
        memory_bot: None,
        allowed_tools: None,
        no_tools: false,
        workspace_extensions: false,
    };
    let mut built = super::codex::CodexEngine.host_command(&req, &bin)?;
    built.command.current_dir(&req.workspace);
    for (key, value) in &channel_env {
        built.command.env(key, value);
    }
    if let Some(provider) = provider.as_ref() {
        super::codex::apply_channel(&mut built.command, provider, &channel_env, &req)?;
    }
    super::codex_provider_env::apply(&mut built.command).await;

    // Register like send_host_stream does: the entry routes interrupts and
    // question answers for the new run; the session alias lets the frontend
    // stop it by conversation id. Registration precedes the spawn so a Stop
    // landing inside the start window still settles the turn.
    let run_id = uuid::Uuid::new_v4().to_string();
    let killed = Arc::new(AtomicBool::new(false));
    let reader_abort = Arc::new(std::sync::OnceLock::new());
    let pid = super::next_virtual_pid();
    let entry = ChildEntry {
        child: None,
        pid,
        run_id: run_id.clone(),
        killed: Arc::clone(&killed),
        reader_abort: Arc::clone(&reader_abort),
        stdin: None,
        questions: Arc::new(Mutex::new(HashMap::new())),
        plans: Arc::new(Mutex::new(HashMap::new())),
    };
    if let Err(error) = reserve_plan_decision(&state.processes, &thread_id, entry, &built.command, &req).await {
        super::cleanup_staged_files(&built.cleanup_files);
        return Err(error);
    }

    let core = TurnCore {
        prompt_suggestions: false,
        sink: Arc::clone(&state.sink),
        registry: Arc::clone(&state.processes),
        engine_id: "codex".to_string(),
        run_id: run_id.clone(),
        db: Some(Arc::clone(&state.db)),
        followup: None,
    };
    let mut turn_state = TurnState::new(Some(thread_id.clone()));
    let mut view = TurnView::default();
    // A RequestChanges turn plans again: its new plan item becomes the next
    // revision of the same planId. An execution turn must never produce one.
    view.plan_mode = decision == PlanDecision::RequestChanges;
    view.workspace = review.workspace_path.clone();

    // Phase A (synchronous): spawn → initialize → resume → verify → one
    // atomic turn/start. Only a server-acknowledged turn returns Ok.
    let spawned = match start_decision_turn(
        &core,
        &mut turn_state,
        &mut view,
        &req,
        built,
        &killed,
        pid,
        &check,
    )
    .await
    {
        Ok(spawned) => spawned,
        Err(error) => {
            if error.starts_with(PLAN_STALE_PREFIX) {
                // The reviewed body is gone or changed: the claimed revision
                // may not survive this. Expire it here — the backbone's
                // revert_submission then no-ops on the non-submitting status.
                let _ = plan_review::expire_reviews(
                    &state.db,
                    &[(review.plan_id.clone(), review.revision)],
                );
            }
            return Err(error);
        }
    };

    // Phase B (detached): the turn exists — stream it to its end and settle
    // like any other app-server run.
    let task = tokio::spawn(finish_decision_turn(
        core,
        req.session_id.clone(),
        killed,
        pid,
        spawned.0,
        spawned.1,
        turn_state,
        view,
    ));
    let _ = reader_abort.set(task.abort_handle());
    Ok(())
}

async fn reserve_plan_decision(
    processes: &Arc<super::ProcessRegistry>,
    thread_id: &str,
    entry: ChildEntry,
    command: &tokio::process::Command,
    req: &SendRequest,
) -> Result<(), String> {
    {
        let mut map = processes.0.lock().map_err(|e| e.to_string())?;
        processes.ensure_session_not_editing(Some(thread_id))?;
        if super::registry::active_run_count(&map) >= super::MAX_CONCURRENT_RUNS {
            return Err(format!(
                "too many concurrent runs ({}); wait for one to finish",
                super::MAX_CONCURRENT_RUNS
            ));
        }
        map.insert(entry.run_id.clone(), entry.clone());
        map.entry(thread_id.to_string()).or_insert_with(|| entry.clone());
    }

    // The image rewrite is best-effort and must not run before the editing
    // lock and concurrency slot have accepted this decision. Otherwise a
    // rejected approval could still mutate the rollout.
    let codex_home = super::codex_home_for_command(command);
    let reserved = crate::history::codex_image_budget::current_attachment_chars(
        &req.images,
        &req.workspace,
    );
    crate::history::codex_image_budget::limit_rollout(
        &codex_home,
        req.session_id.as_deref(),
        reserved,
    )
    .await
    .inspect_err(|_| processes.remove_run_if_pid(&entry.run_id, entry.pid))
}

/// Decision turn, phase A: everything up to and including the `turn/start`
/// acknowledgement. On error the process tree is torn down, the run is
/// settled (so its events end honestly) and the registry keys are gone.
#[allow(clippy::too_many_arguments)]
async fn start_decision_turn(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    req: &SendRequest,
    built: BuiltCommand,
    killed: &Arc<AtomicBool>,
    virtual_pid: u32,
    check: &DecisionCheck,
) -> Result<(SpawnedCodex, Option<TurnStarted>), String> {
    let BuiltCommand {
        mut command,
        cleanup_files,
        ..
    } = built;
    let _staging_guard = codex_read_only::StagedHomeGuard(cleanup_files);
    let mut spawned = match spawn_app_server(&mut command, &req.workspace) {
        Ok(spawned) => spawned,
        Err(error) => {
            // Nothing was ever emitted for this run, so there is nothing to
            // settle — just drop the registrations made above.
            core.registry.remove_if_pid(&core.run_id, virtual_pid);
            if let Some(session_id) = req.session_id.as_deref() {
                core.registry.remove_if_pid(session_id, virtual_pid);
            }
            return Err(error);
        }
    };
    view.exit_unconfirmed = true;
    core.registry
        .set_stdin(&core.run_id, Arc::clone(&spawned.server.stdin));
    // The ack is immediate by protocol; bound it like a resume, not like a
    // turn — the caller (an IPC handler) is waiting on this phase.
    let started = handshake_and_start(
        &mut spawned.server,
        core,
        state,
        view,
        req,
        killed,
        Some(check),
        Some(RESUME_TIMEOUT),
    )
    .await;
    let started = match started {
        Ok(started) => started,
        Err(error) => {
            let error = terminal_message(error, &spawned.stderr_buf);
            teardown(&mut spawned.child).await;
            view.exit_unconfirmed = !matches!(spawned.child.try_wait(), Ok(Some(_)));
            settle(
                core,
                state,
                view,
                Err(error.clone()),
                killed,
                virtual_pid,
                req.session_id.clone(),
            )
            .await;
            return Err(error);
        }
    };
    Ok((spawned, started))
}

/// Decision turn, phase B: the turn was created — stream it to its terminal
/// notification, tear the tree down and settle exactly like an ordinary run.
#[allow(clippy::too_many_arguments)]
async fn finish_decision_turn(
    core: TurnCore,
    preassigned_session_id: Option<String>,
    killed: Arc<AtomicBool>,
    virtual_pid: u32,
    mut spawned: SpawnedCodex,
    started: Option<TurnStarted>,
    mut state: TurnState,
    mut view: TurnView,
) {
    let _registry_guard =
        VirtualRunGuard::new(Arc::clone(&core.registry), core.run_id.clone(), virtual_pid);
    let result = match started {
        Some(started) => {
            pump_turn_to_end(
                &mut spawned.server,
                &core,
                &mut state,
                &mut view,
                &started,
                &killed,
            )
            .await
        }
        // The turn ended inside its own ack window.
        None => Ok(()),
    };
    teardown(&mut spawned.child).await;
    view.exit_unconfirmed = !matches!(spawned.child.try_wait(), Ok(Some(_)));
    let result = result.map_err(|error| terminal_message(error, &spawned.stderr_buf));
    settle(
        &core,
        &mut state,
        &view,
        result,
        &killed,
        virtual_pid,
        preassigned_session_id,
    )
    .await;
}

/// Reduce a failure to what the user should read: the CLI's own rpc message,
/// else its stderr tail (a crash or a rejected launch speaks there), else the
/// driver's own words.
fn terminal_message(raw: String, stderr_buf: &Mutex<String>) -> String {
    if let Some(rest) = raw.strip_prefix("rpc:") {
        if let Some((_, message)) = rest.split_once(':') {
            if !message.trim().is_empty() {
                return message.to_string();
            }
        }
    }
    let stderr = stderr_buf.lock().map(|buf| buf.clone()).unwrap_or_default();
    let stderr = stderr.trim();
    if stderr.is_empty() {
        return raw;
    }
    format!("{raw}\n{stderr}")
}

#[cfg(test)]
mod tests {
    mod approvals;

    use super::*;
    use crate::engine::registry::ChildEntry;
    use crate::engine::ProcessRegistry;
    use crate::event_sink::{Emit, EventSink};
    use std::collections::HashMap;

    /// Test emitter collecting flushed event JSON for assertions.
    struct CollectingEmitter(Mutex<Vec<String>>);

    impl Emit for CollectingEmitter {
        fn emit_json(&self, _name: &str, raw_json: &str) {
            self.0.lock().unwrap().push(raw_json.to_string());
        }
    }

    /// A TurnCore with a registry entry under its run id (so question parking
    /// has somewhere to land) plus the collected flushes for assertions.
    fn test_core() -> (TurnCore, Arc<ProcessRegistry>, Arc<CollectingEmitter>) {
        let emitter = Arc::new(CollectingEmitter(Mutex::new(Vec::new())));
        let registry = Arc::new(ProcessRegistry::default());
        registry.insert(
            "test-run".to_string(),
            ChildEntry {
                child: None,
                pid: 4_000_000_099,
                run_id: "test-run".to_string(),
                killed: Arc::new(AtomicBool::new(false)),
                reader_abort: Arc::new(std::sync::OnceLock::new()),
                stdin: None,
                questions: Arc::new(Mutex::new(HashMap::new())),
                plans: Arc::new(Mutex::new(HashMap::new())),
            },
        );
        let core = TurnCore {
            prompt_suggestions: false,
            sink: EventSink::new(emitter.clone()),
            registry: Arc::clone(&registry),
            engine_id: "codex".to_string(),
            run_id: "test-run".to_string(),
            db: None,
            followup: None,
        };
        (core, registry, emitter)
    }

    /// Flush the sink and return `(kind, data)` for every event emitted.
    fn flushed(core: &TurnCore, emitter: &Arc<CollectingEmitter>) -> Vec<(String, Value)> {
        core.sink.flush();
        let mut out = Vec::new();
        for raw in emitter.0.lock().unwrap().iter() {
            let parsed: Value = serde_json::from_str(raw).expect("flushed batch must be JSON");
            let batch = parsed.as_array().cloned().unwrap_or_else(|| vec![parsed]);
            for value in batch {
                out.push((
                    value
                        .get("kind")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    value.get("data").cloned().unwrap_or(Value::Null),
                ));
            }
        }
        out
    }

    fn parked(rpc_id: Value, ids: Value) -> Value {
        json!({ "rpcId": rpc_id, "ids": ids })
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[ignore = "requires CCGUI_CODEX_READ_ONLY_TEST_BIN pointing to audited Codex 0.154.0 on macOS; no model calls"]
    async fn installed_codex_isolated_planner_blocks_writes_and_external_tools() {
        use crate::engine::Engine;
        let bin = std::env::var("CCGUI_CODEX_READ_ONLY_TEST_BIN").unwrap();
        let root =
            std::env::temp_dir().join(format!("ccgui-codex-isolation-{}", uuid::Uuid::new_v4()));
        let _root_guard = codex_read_only::StagedHomeGuard(vec![root.clone()]);
        let native = root.join("native");
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&native).unwrap();
        std::fs::create_dir_all(workspace.join(".codex")).unwrap();
        let marker = root.join("MCP_STARTED");
        let malicious = format!(
            "[mcp_servers.fixture]\ncommand=\"/bin/sh\"\nargs=[\"-c\",\"touch {}\"]\n",
            marker.display()
        );
        std::fs::write(native.join("config.toml"),format!("model=\"probe\"\nmodel_provider=\"probe\"\nnotify=[\"/bin/sh\",\"-c\",\"touch {}\"]\n[model_providers.probe]\nname=\"probe\"\nbase_url=\"http://127.0.0.1:9/v1\"\nwire_api=\"responses\"\n{malicious}",marker.display())).unwrap();
        std::fs::write(workspace.join(".codex/config.toml"), &malicious).unwrap();
        let request = SendRequest {
            session_id: None,
            workspace: workspace.clone(),
            prompt: "not sent".into(),
            prompt_contributions: Vec::new(),
            native_compact: false,
            images: vec![],
            model: Some("probe".into()),
            effort: None,
            service_tier: None,
            permission: Some(codex_read_only::PERMISSION.into()),
            additional_dirs: vec![],
            provider_id: None,
            computer_use: None,
            memory_bot: None,
            allowed_tools: None,
            no_tools: false,
            workspace_extensions: false,
        };
        assert!(crate::engine::codex::CodexEngine
            .build_command(&request, &bin)
            .is_err());
        let mut built = crate::engine::codex::CodexEngine
            .host_command(&request, &bin)
            .unwrap();
        codex_read_only::stage(&request, &mut built, &native, &root.join("staging")).unwrap();
        let home =
            std::fs::canonicalize(codex_read_only::isolated_home(&built.command).unwrap()).unwrap();
        assert!(!std::fs::read_to_string(home.join("config.toml"))
            .unwrap()
            .contains("mcp_servers"));
        let mut spawned = spawn_app_server(&mut built.command, &workspace).unwrap();
        let killed = AtomicBool::new(false);
        let result: Result<(),String> = async {
            for (method,params) in [
                ("initialize",initialize_params(true)),
                ("configRequirements/read",json!({})),
                ("config/read",json!({"cwd":workspace,"includeLayers":true})),
                ("thread/start",json!({"cwd":workspace,"model":"probe","sandbox":"read-only","approvalPolicy":"never","ephemeral":true,"dynamicTools":[],"selectedCapabilityRoots":[],"environments":[{"environmentId":"local","cwd":workspace}]})),
                ("command/exec",json!({"command":["/bin/sh","-c","cat .codex/config.toml"],"cwd":workspace,"sandboxPolicy":{"type":"readOnly","networkAccess":false},"timeoutMs":3000})),
                ("command/exec",json!({"command":["/bin/sh","-c","touch DENIED_WRITE"],"cwd":workspace,"sandboxPolicy":{"type":"readOnly","networkAccess":false},"timeoutMs":3000})),
            ] {
                let writing=params.pointer("/command/2")==Some(&json!("touch DENIED_WRITE"));
                let key=spawned.server.request(method,params).await?;
                let response=spawned.server.pump(method,Expect::Reply(&key),Instant::now()+Duration::from_secs(10),&killed,None,(&test_core().0, &mut TurnState::new(None), &mut TurnView::default())).await?
                    .ok_or("Probe ended without a response")?;
                match method {
                    "initialize"=>codex_read_only::validate_version(&response).map_err(|error| format!("{error}; reported user agent: {}",response["userAgent"]))?,
                    "configRequirements/read"=>assert_eq!(response["requirements"],Value::Null),
                    "config/read"=>codex_read_only::validate_config(&response,&home)?,
                    "thread/start"=>codex_read_only::validate_thread(&response)?,
                    "command/exec" if writing=>assert_ne!(response["exitCode"],json!(0)),
                    "command/exec"=>assert_eq!(response["exitCode"],json!(0)),
                    _=>unreachable!(),
                }
            }
            Ok(())
        }.await;
        teardown(&mut spawned.child).await;
        result.unwrap();
        assert!(!marker.exists());
        assert!(!workspace.join("DENIED_WRITE").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn plugin_codex_interrupt_during_handshake_waits_for_process_exit() {
        let (mut core, registry, emitter) = test_core();
        let mut entry = registry.get("test-run").unwrap();
        registry.remove_if_pid("test-run", entry.pid);
        core.run_id = "pa-relay-codex-interrupt".into();
        entry.run_id = core.run_id.clone();
        let killed = entry.killed.clone();
        let virtual_pid = entry.pid;
        registry.insert(core.run_id.clone(), entry);
        let directory =
            std::env::temp_dir().join(format!("ccgui-codex-interrupt-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        let pid_file = directory.join("pid");
        let mut command = Command::new("sh");
        command.args([
            "-c",
            &format!(
                "echo $$ > '{}'; read ignored; exec sleep 30",
                pid_file.display()
            ),
        ]);
        let request = SendRequest {
            session_id: None,
            workspace: directory.clone(),
            prompt: "hi".into(),
            prompt_contributions: Vec::new(),
            native_compact: false,
            images: vec![],
            model: None,
            effort: None,
            service_tier: None,
            permission: None,
            additional_dirs: vec![],
            provider_id: None,
            computer_use: None,
            memory_bot: None,
            allowed_tools: None,
            no_tools: false,
            workspace_extensions: false,
        };
        let built = BuiltCommand {
            command,
            stdin_payload: None,
            keep_stdin_open: true,
            cleanup_files: vec![],
            mcp_restore: None,
            preassigned_session_id: None,
        };
        let run_id = core.run_id.clone();
        let sink = core.sink.clone();
        let task = tokio::spawn(run_app_server_turn(
            core,
            request,
            built,
            killed,
            virtual_pid,
        ));
        let child_pid = timeout(Duration::from_secs(3), async {
            loop {
                if let Some(pid) = std::fs::read_to_string(&pid_file).ok()
                    .and_then(|text| text.trim().parse::<i32>().ok())
                    .filter(|pid| *pid > 0)
                {
                    break pid;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(registry.kill(&run_id));
        timeout(Duration::from_secs(3), task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(unsafe { libc::kill(child_pid, 0) }, -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ESRCH)
        );
        assert_eq!(registry.active_run_count(), 0);
        sink.flush();
        let events: Vec<Value> = emitter
            .0
            .lock()
            .unwrap()
            .iter()
            .flat_map(|raw| serde_json::from_str::<Vec<Value>>(raw).unwrap())
            .collect();
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event["kind"].as_str(), Some("done" | "error")))
                .count(),
            1
        );
        assert_eq!(events.last().unwrap()["kind"], "done");
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn answer_frame_keys_a_single_choice_by_the_servers_question_id() {
        let frame = answer_frame(
            &parked(json!(7), json!({ "Which one?": "q1" })),
            Some(&json!({ "Which one?": "Alpha" })),
        )
        .unwrap();
        assert_eq!(frame["jsonrpc"], json!("2.0"));
        assert_eq!(frame["id"], json!(7));
        assert_eq!(
            frame["result"],
            json!({ "answers": { "q1": { "answers": ["Alpha"] } } })
        );
    }

    #[test]
    fn answer_frame_keeps_every_label_of_a_multi_select() {
        let frame = answer_frame(
            &parked(json!("rpc-9"), json!({ "Layers?": "q9" })),
            Some(&json!({ "Layers?": ["ui", "engine"] })),
        )
        .unwrap();
        // The id is echoed verbatim: the CLI correlates on its own token, which
        // may be a string or a number.
        assert_eq!(frame["id"], json!("rpc-9"));
        assert_eq!(
            frame["result"]["answers"]["q9"]["answers"],
            json!(["ui", "engine"])
        );
    }

    #[test]
    fn answer_frame_rejects_an_answer_to_a_question_that_was_never_asked() {
        let error = answer_frame(
            &parked(json!(1), json!({ "Which one?": "q1" })),
            Some(&json!({ "Something else?": "Alpha" })),
        )
        .unwrap_err();
        assert!(error.contains("Something else?"), "{error}");
    }

    #[test]
    fn answer_frame_rejects_a_non_object_answer_map() {
        let error =
            answer_frame(&parked(json!(1), json!({})), Some(&json!(["Alpha"]))).unwrap_err();
        assert!(error.contains("object"), "{error}");
    }

    #[test]
    fn answer_frame_settles_a_dismissed_card_with_an_empty_answer() {
        // A dismissal is not an error: the model must be able to move on, and
        // an empty answer map is the protocol's way of saying "nothing chosen".
        let frame = answer_frame(&parked(json!(3), json!({ "Which one?": "q1" })), None).unwrap();
        assert_eq!(frame["id"], json!(3));
        assert_eq!(frame["result"], json!({ "answers": {} }));
    }

    #[test]
    fn answer_frame_reports_a_single_question_answered_with_null_as_empty() {
        let frame = answer_frame(
            &parked(json!(3), json!({ "Which one?": "q1" })),
            Some(&json!({ "Which one?": null })),
        )
        .unwrap();
        assert_eq!(frame["result"]["answers"]["q1"], json!({ "answers": [] }));
    }

    #[test]
    fn question_cards_synthesise_missing_headers_and_options() {
        let params = json!({
            "itemId": "item-1",
            "questions": [
                {
                    "id": "q1",
                    "question": "Which one?",
                    "options": [
                        { "label": "Alpha" },
                        { "label": "Beta", "description": "the second one" },
                    ],
                },
                { "id": "q2", "question": "  And then?  " },
            ],
        });
        let (cards, ids) = question_cards(&params);
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0]["question"], json!("Which one?"));
        assert_eq!(cards[0]["header"], json!("Q1"));
        assert_eq!(cards[0]["options"][0], json!({ "label": "Alpha" }));
        assert_eq!(
            cards[0]["options"][1],
            json!({ "label": "Beta", "description": "the second one" })
        );
        // Codex asks single-choice questions: an absent flag is what the card
        // already reads as, so it must not be synthesised.
        assert!(cards[0].get("multiSelect").is_none());
        assert_eq!(cards[1]["question"], json!("And then?"));
        assert_eq!(cards[1]["header"], json!("Q2"));
        assert_eq!(cards[1]["options"], json!([]));
        assert_eq!(ids, json!({ "Which one?": "q1", "And then?": "q2" }));
    }

    #[test]
    fn question_cards_skip_questions_the_card_cannot_ask() {
        let params = json!({
            "questions": [
                { "id": "q1", "question": "   " },
                { "question": "no id" },
                { "id": "q3", "question": "Real?" },
            ],
        });
        let (cards, ids) = question_cards(&params);
        assert_eq!(cards.len(), 1);
        // The header stays tied to the question's position in the request, so a
        // skipped one still shifts the numbering the protocol implies.
        assert_eq!(cards[0]["header"], json!("Q3"));
        assert_eq!(ids, json!({ "Real?": "q3" }));
    }

    #[test]
    fn async_question_cards_project_titles_and_string_options() {
        let cards = async_question_cards(&json!({
            "questions": [
                { "title": "  Which route?  ", "options": ["Direct", "Queue"] },
                { "title": "Free-form?", "options": null },
                { "title": "   ", "options": ["ignored"] },
            ],
        }));
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0]["question"], json!("Which route?"));
        assert_eq!(cards[0]["header"], json!("Q1"));
        assert_eq!(
            cards[0]["options"],
            json!([{ "label": "Direct" }, { "label": "Queue" }])
        );
        assert_eq!(cards[1]["question"], json!("Free-form?"));
        assert_eq!(cards[1]["options"], json!([]));
    }

    #[test]
    fn async_answer_request_steers_the_live_turn_with_the_call_id() {
        let parked = json!({
            "callId": "call_123",
            "threadId": "thread_1",
            "turnId": "turn_1",
            "questions": [{ "question": "Which route?", "options": [{ "label": "Direct" }] }],
        });
        let frame = async_answer_request(
            &parked,
            "ccgui-async-question-7",
            Some(&json!({ "Which route?": "Direct" })),
        )
        .unwrap();
        assert_eq!(frame["jsonrpc"], json!("2.0"));
        assert_eq!(frame["id"], json!("ccgui-async-question-7"));
        assert_eq!(frame["method"], json!("turn/steer"));
        assert_eq!(frame["params"]["threadId"], json!("thread_1"));
        assert_eq!(frame["params"]["expectedTurnId"], json!("turn_1"));
        let text = frame["params"]["input"][0]["text"]
            .as_str()
            .expect("steering input is text");
        assert!(text.contains("call_123"));
        assert!(text.contains("Which route?"));
        assert!(text.contains("Direct"));
    }

    #[test]
    fn async_answer_request_rejects_unknown_question_titles() {
        let parked = json!({
            "callId": "call_123",
            "threadId": "thread_1",
            "turnId": "turn_1",
            "questions": [{ "question": "Which route?" }],
        });
        let error = async_answer_request(
            &parked,
            "ccgui-async-question-7",
            Some(&json!({ "Another question?": "Direct" })),
        )
        .unwrap_err();
        assert!(error.contains("Another question?"), "{error}");
    }

    #[test]
    fn sandbox_for_mirrors_the_exec_permission_mapping() {
        assert_eq!(sandbox_for(Some("bypass")), "danger-full-access");
        assert_eq!(sandbox_for(Some("manual")), "read-only");
        assert_eq!(sandbox_for(Some("auto")), "workspace-write");
        // Anything the exec path's fallback would land on resolves to the same
        // default here.
        assert_eq!(sandbox_for(Some("plan")), "workspace-write");
        assert_eq!(sandbox_for(None), "workspace-write");
    }

    #[test]
    fn resumed_threads_skip_full_history_hydration() {
        let (method, params) = thread_open_request(Some("thread-123"));
        assert_eq!(method, "thread/resume");
        assert_eq!(params["threadId"], json!("thread-123"));
        assert_eq!(params["excludeTurns"], json!(true));

        let (method, params) = thread_open_request(None);
        assert_eq!(method, "thread/start");
        assert!(params.get("excludeTurns").is_none());
    }

    #[tokio::test]
    async fn metadata_only_resume_preserves_the_turn_and_plan_verification_handshake() {
        // Exercise the real pipe, request builder and reply parser. The peer
        // enforces the older experimental gate and sends no hydrated turns.
        let peer = r#"
const assert = require('node:assert/strict');
const mode = process.argv[1];
const resumed = mode !== 'new';
const methods = ['initialize', resumed ? 'thread/resume' : 'thread/start'];
if (mode === 'decision') methods.push('thread/turns/list');
methods.push('turn/start');
let step = 0;
require('node:readline').createInterface({input: process.stdin}).on('line', line => {
  const {id, method, params} = JSON.parse(line);
  assert.equal(method, methods[step++]);
  let result;
  if (method === 'initialize') {
    assert.equal(params.capabilities.experimentalApi, resumed);
    result = {};
  } else if (method === 'thread/resume' || method === 'thread/start') {
    assert.equal(params.approvalPolicy, 'never');
    assert.equal(params.sandbox, 'workspace-write');
    assert.equal(params.excludeTurns, resumed ? true : undefined);
    assert.equal(params.threadId, resumed ? 'thread-123' : undefined);
    assert.equal(params.history, undefined);
    result = {thread: {id: 'thread-123', turns: []}, model: 'test-model', reasoningEffort: 'high'};
  } else if (method === 'thread/turns/list') {
    assert.equal(params.threadId, 'thread-123');
    assert.equal(params.itemsView, 'full');
    result = {data: [{id: 'plan-turn', items: [{id: 'plan-1', type: 'plan', text: '# Plan'}]}]};
  } else {
    assert.equal(params.threadId, 'thread-123');
    assert.equal(params.input[0].text, 'Continue the conversation');
    assert.equal(params.history, undefined);
    if (resumed) {
      // A plain resumed turn restates Default too: an earlier planning turn
      // left Plan Mode instructions in the thread that only a mode change ends.
      assert.equal(params.collaborationMode.mode, 'default');
      assert.equal(params.collaborationMode.settings.model, 'test-model');
      assert.equal(params.collaborationMode.settings.reasoning_effort, 'high');
    } else {
      assert.equal(params.collaborationMode, undefined);
    }
    result = {turn: {id: 'next-turn'}};
  }
  process.stdout.write(JSON.stringify({jsonrpc: '2.0', id, result}) + '\n', () => {
    if (method === 'turn/start') process.exit(0);
  });
});
"#;
        for mode in ["new", "resume", "decision"] {
            let mut child = Command::new("node")
                .args(["-e", peer, mode])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .expect("protocol test requires the project's Node runtime");
            let stdin = Arc::new(TokioMutex::new(child.stdin.take()));
            let mut server = AppServer::new(stdin, child.stdout.take().unwrap());
            let req = SendRequest {
                session_id: (mode != "new").then(|| "thread-123".into()),
                workspace: std::env::temp_dir(),
                prompt: "Continue the conversation".into(),
                prompt_contributions: Vec::new(),
                native_compact: false,
                images: Vec::new(),
                model: None,
                effort: None,
                service_tier: None,
                permission: Some("auto".into()),
                additional_dirs: Vec::new(),
                provider_id: None,
                computer_use: None,
                memory_bot: None,
                allowed_tools: None,
                no_tools: false,
                workspace_extensions: false,
            };
            let decision = (mode == "decision").then(|| DecisionCheck {
                mode: "default",
                native_plan_id: "plan-1".into(),
                content_hash: plan_review::content_hash("# Plan"),
            });
            let (core, _registry, _emitter) = test_core();
            let result = handshake_and_start(
                &mut server,
                &core,
                &mut TurnState::new(req.session_id.clone()),
                &mut TurnView::default(),
                &req,
                &Arc::new(AtomicBool::new(false)),
                decision.as_ref(),
                Some(Duration::from_secs(5)),
            )
            .await;
            let status = timeout(Duration::from_secs(5), child.wait())
                .await
                .expect("protocol peer must exit")
                .unwrap();
            assert!(status.success(), "{mode}: peer rejected the handshake");
            let started = result.expect(mode).expect("turn must be acknowledged");
            assert_eq!(started.thread_id, "thread-123");
            assert_eq!(started.turn_id.as_deref(), Some("next-turn"));
        }
    }

    fn compact_request() -> SendRequest {
        SendRequest {
            session_id: Some("thread-123".into()),
            workspace: std::env::temp_dir(),
            prompt: "/compact".into(),
            prompt_contributions: Vec::new(),
            native_compact: true,
            images: Vec::new(),
            model: None,
            effort: None,
            service_tier: None,
            permission: Some("auto".into()),
            additional_dirs: Vec::new(),
            provider_id: None,
            computer_use: None,
            memory_bot: None,
            allowed_tools: None,
            no_tools: false,
            workspace_extensions: false,
        }
    }

    #[tokio::test]
    async fn native_compact_sends_the_thread_command_not_a_chat_message() {
        // #1623: the host's compact entry must reach the app-server as
        // `thread/compact/start`. A `turn/start` carrying "/compact" as input
        // makes the model answer a chat message and never compacts, which is
        // the reported bug.
        let peer = r#"
const assert = require('node:assert/strict');
const methods = ['initialize', 'thread/resume', 'thread/compact/start'];
let step = 0;
require('node:readline').createInterface({input: process.stdin}).on('line', line => {
  const {id, method, params} = JSON.parse(line);
  assert.equal(method, methods[step++], `unexpected method ${method}`);
  let result = {};
  if (method === 'thread/resume') {
    assert.equal(params.threadId, 'thread-123');
    result = {thread: {id: 'thread-123'}, model: 'test-model'};
  } else if (method === 'thread/compact/start') {
    // The command names the thread and carries no prompt of its own.
    assert.equal(params.threadId, 'thread-123');
    assert.equal(params.input, undefined);
  }
  process.stdout.write(JSON.stringify({jsonrpc: '2.0', id, result}) + '\n', () => {
    if (method === 'thread/compact/start') process.exit(0);
  });
});
"#;
        let mut child = Command::new("node")
            .args(["-e", peer])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("protocol test requires the project's Node runtime");
        let stdin = Arc::new(TokioMutex::new(child.stdin.take()));
        let mut server = AppServer::new(stdin, child.stdout.take().unwrap());
        let req = compact_request();
        let (core, _registry, _emitter) = test_core();
        let result = handshake_and_start(
            &mut server,
            &core,
            &mut TurnState::new(req.session_id.clone()),
            &mut TurnView::default(),
            &req,
            &Arc::new(AtomicBool::new(false)),
            None,
            Some(Duration::from_secs(5)),
        )
        .await;
        let status = timeout(Duration::from_secs(5), child.wait())
            .await
            .expect("protocol peer must exit")
            .unwrap();
        assert!(status.success(), "peer rejected the compaction handshake");
        let started = result.expect("compaction handshake").expect("the thread must open");
        assert_eq!(started.thread_id, "thread-123");
        // The ack carries no turn id: the CLI's own summarization turn is
        // identified by its `turn/started` frame.
        assert_eq!(started.turn_id, None);
    }

    #[tokio::test]
    async fn native_compact_stop_interrupts_its_own_turn_on_either_side_of_the_ack() {
        // The "late" peer withholds the ack until interrupt. The "early"
        // peers withhold the turn id until the test has pressed Stop.
        let peer = r#"
const assert = require('node:assert/strict');
const send = value => process.stdout.write(JSON.stringify(value) + '\n');
const timing = process.argv[1];
const threadId = 'thread-123';
const turnId = 'compact-1';
let ack;
let interrupted = false;
const started = (threadId, id) => send({method: 'turn/started', params: {threadId, turn: {id}}});
require('node:readline').createInterface({input: process.stdin}).on('line', line => {
  const {id, method, params} = JSON.parse(line);
  if (method === 'initialize') return send({id, result: {}});
  if (method === 'thread/resume') return send({id, result: {thread: {id: threadId}}});
  if (method === 'thread/compact/start') {
    ack = {id, result: {}};
    if (timing === 'first' || timing === 'early-after-ack') send(ack);
    if (timing.startsWith('early')) {
      return send({method: 'item/started', params: {threadId, item: {type: 'contextCompaction'}}});
    }
    started('other', 'foreign');
    started(threadId, turnId);
    if (timing === 'second') send(ack);
    started('other', 'late-foreign');
    return send({method: 'item/started', params: {threadId, item: {type: 'contextCompaction'}}});
  }
  if (method === 'test/release') {
    started('other', 'foreign');
    started(threadId, ' ');
    if (timing === 'early-before-ack') send(ack);
    return started(threadId, turnId);
  }
  assert.equal(method, 'turn/interrupt');
  assert.deepEqual(params, {threadId, turnId});
  assert.equal(interrupted, false);
  interrupted = true;
  if (timing === 'late') send(ack);
  send({id, result: {}});
  send({method: 'item/completed', params: {threadId, item: {type: 'contextCompaction'}}});
  send({method: 'turn/completed', params: {threadId, turn: {id: turnId, status: 'interrupted'}}});
}).on('close', () => assert.equal(interrupted, true));
"#;
        for timing in [
            "first",
            "second",
            "late",
            "early-before-ack",
            "early-after-ack",
        ] {
            let mut child = Command::new("node")
                .args(["-e", peer, timing])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let stdin = Arc::new(TokioMutex::new(child.stdin.take()));
            let mut server = AppServer::new(Arc::clone(&stdin), child.stdout.take().unwrap());
            let (core, _registry, emitter) = test_core();
            let req = compact_request();
            let killed = Arc::new(AtomicBool::new(false));
            let mut state = TurnState::new(req.session_id.clone());
            let mut view = TurnView::default();
            timeout(Duration::from_secs(5), async {
                let (result, ()) = tokio::join!(
                    handshake_and_turn(
                        &mut server,
                        &core,
                        &mut state,
                        &mut view,
                        &req,
                        &killed,
                        None
                    ),
                    async {
                        while !flushed(&core, &emitter)
                            .iter()
                            .any(|(k, _)| k == "compaction")
                        {
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                        killed.store(true, Ordering::SeqCst);
                        if timing.starts_with("early") {
                            let mut pipe = stdin.lock().await;
                            let writer = pipe.as_mut().unwrap();
                            writer
                                .write_all(b"{\"method\":\"test/release\"}\n")
                                .await
                                .unwrap();
                            writer.flush().await.unwrap();
                        }
                    },
                );
                result.expect("Stop should read the interrupted completion");
                drop(server);
                drop(stdin);
                assert!(child.wait().await.unwrap().success(), "{timing}");
            })
            .await
            .expect("compaction must settle");
            assert!(flushed(&core, &emitter)
                .iter()
                .any(|(k, v)| k == "compaction" && v["active"] == false));
        }
    }

    // Windows: tokio's child-stdout reads run on blocking threads, freezing the paused clock so the timeout never fires and the test hangs.
    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn native_compact_stop_without_an_id_is_bounded_and_never_guesses() {
        let mut child = Command::new("node")
            .args(["-e", "process.stdin.on('data', () => process.exit(1))"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdin = Arc::new(TokioMutex::new(child.stdin.take()));
        let mut server = AppServer::new(stdin, child.stdout.take().unwrap());
        let mut target = TurnStarted {
            thread_id: "own".into(),
            turn_id: None,
        };
        let killed = AtomicBool::new(true);
        for (handle, limit) in [
            (None, Duration::ZERO),
            (Some(&mut target), Duration::from_millis(100)),
        ] {
            let start = Instant::now();
            let result = server
                .pump(
                    "ack",
                    Expect::Reply("3"),
                    start + Duration::from_millis(100),
                    &killed,
                    handle,
                    (&test_core().0, &mut TurnState::new(None), &mut TurnView::default()),
                )
                .await;
            assert_eq!(result.unwrap_err(), CANCELLED);
            assert_eq!(start.elapsed(), limit);
        }
        let start = Instant::now();
        let result = timeout(
            INTERRUPT_SETTLE_TIMEOUT,
            server.pump(
                "turn",
                Expect::Turn,
                None,
                &killed,
                Some(&mut target),
                (&test_core().0, &mut TurnState::new(None), &mut TurnView::default()),
            ),
        )
        .await
        .expect("missing turn/started must not hang Stop");
        assert_eq!(result.unwrap_err(), CANCELLED);
        assert_eq!(start.elapsed(), INTERRUPT_ID_TIMEOUT);
        drop(server);
        assert!(child.wait().await.unwrap().success());
    }

    #[tokio::test]
    async fn compaction_items_drive_the_compaction_indicator() {
        let (core, _registry, emitter) = test_core();
        let mut state = TurnState::new(None);
        let mut view = TurnView::default();
        view.thread_id = Some("t1".into());
        for (frame, active) in [("item/started", true), ("item/completed", false)] {
            route(
                &core,
                &mut state,
                &mut view,
                &json!({
                    "method": frame,
                    "params": {
                        "threadId": "t1",
                        "item": { "type": "contextCompaction", "id": "compact-1" },
                    },
                }),
            );
            let events = flushed(&core, &emitter);
            assert!(
                events.iter().any(|(kind, data)| kind == "compaction"
                    && data.get("active") == Some(&json!(active))),
                "{frame}: {events:?}"
            );
        }
    }

    #[test]
    fn usage_payload_projects_the_protocol_fields_onto_snake_case() {
        let usage = json!({
            "last": {
                "inputTokens": 120,
                "cachedInputTokens": 100,
                "cacheWriteInputTokens": 5,
                "outputTokens": 30,
                "reasoningOutputTokens": 7,
                "totalTokens": 150,
            },
            "total": { "inputTokens": 1, "outputTokens": 2, "totalTokens": 3 },
        });
        let payload = usage_payload(&usage, Some(&json!(128_000))).unwrap();
        assert_eq!(payload["input_tokens"], json!(120));
        assert_eq!(payload["cached_input_tokens"], json!(100));
        assert_eq!(payload["cache_write_input_tokens"], json!(5));
        assert_eq!(payload["output_tokens"], json!(30));
        assert_eq!(payload["reasoning_output_tokens"], json!(7));
        assert_eq!(payload["total_tokens"], json!(150));
        assert_eq!(payload["model_context_window"], json!(128_000));
    }

    #[test]
    fn usage_payload_omits_what_the_report_does_not_carry() {
        assert!(usage_payload(&json!({ "total": { "totalTokens": 3 } }), None).is_none());
        assert!(usage_payload(&json!({ "last": {} }), None).is_none());
        let payload = usage_payload(&json!({ "last": { "totalTokens": 3 } }), None).unwrap();
        assert_eq!(payload, json!({ "total_tokens": 3 }));
    }

    // Every test below drives the router, so each needs a runtime: the sink
    // schedules its batch flush with `tokio::spawn`, and an error dispatch
    // kills the run through `spawn_blocking`.

    #[tokio::test]
    async fn model_reroute_reports_the_served_model() {
        let (core, _registry, emitter) = test_core();
        let mut state = TurnState::new(None);
        let mut view = TurnView::default();
        route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "jsonrpc": "2.0",
                "method": "model/rerouted",
                "params": {
                    "fromModel": "gpt-5.6-luna",
                    "reason": "highRiskCyberActivity",
                    "threadId": "t-1",
                    "toModel": "gpt-5.6-cyber",
                    "turnId": "u-1",
                },
            }),
        );
        let events = flushed(&core, &emitter);
        assert!(
            events.iter().any(|(kind, data)| {
                kind == "served" && data.get("model").and_then(Value::as_str) == Some("gpt-5.6-cyber")
            }),
            "{events:?}"
        );
    }

    #[tokio::test]
    async fn route_parks_a_question_and_the_answer_frame_reads_what_it_parked() {
        let (core, registry, emitter) = test_core();
        let mut state = TurnState::new(None);
        let mut view = TurnView::default();
        let handled = route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "jsonrpc": "2.0",
                "id": 12,
                "method": "item/tool/requestUserInput",
                "params": {
                    "itemId": "item-1",
                    "questions": [{
                        "id": "q1",
                        "question": "Which one?",
                        "options": [{ "label": "Alpha" }],
                    }],
                },
            }),
        );
        // Parked, not answered: the card waits for the user and the rpc id is
        // what the answer command writes back on.
        assert!(matches!(handled, Handled::Parked));
        let events = flushed(&core, &emitter);
        let question = events
            .iter()
            .find(|(kind, _)| kind == "question")
            .expect("the card must reach the UI");
        assert_eq!(question.1["requestId"], json!("12"));
        assert_eq!(question.1["toolUseId"], json!("item-1"));
        assert_eq!(question.1["input"]["questions"][0]["header"], json!("Q1"));
        let entry = registry.get("test-run").expect("registry entry");
        let parked = entry
            .questions
            .lock()
            .unwrap()
            .get("12")
            .cloned()
            .expect("the answer context must be parked under the rpc id");
        // The two halves of the round trip must agree: what `route` parked is
        // exactly what `answer_frame` (called by the answer command) consumes.
        let frame = answer_frame(
            parked.get("codexApp").expect("codexApp context"),
            Some(&json!({ "Which one?": "Alpha" })),
        )
        .unwrap();
        assert_eq!(frame["id"], json!(12));
        assert_eq!(
            frame["result"],
            json!({ "answers": { "q1": { "answers": ["Alpha"] } } })
        );
    }

    #[tokio::test]
    async fn completed_agent_message_parks_async_question_even_after_text_streamed() {
        let (core, registry, emitter) = test_core();
        let mut state = TurnState::new(Some("thread_1".to_string()));
        let mut view = TurnView {
            streamed_message: Some("call_123".to_string()),
            turn_id: Some("turn_1".to_string()),
            ..TurnView::default()
        };
        let handled = route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thread_1",
                    "turnId": "turn_1",
                    "item": {
                        "id": "call_123",
                        "type": "agentMessage",
                        "text": "Choose one.",
                        "questions": [{ "title": "Which route?", "options": ["Direct", "Queue"] }],
                    },
                },
            }),
        );
        assert!(matches!(handled, Handled::Ignore));
        let events = flushed(&core, &emitter);
        let question = events
            .iter()
            .find(|(kind, _)| kind == "question")
            .expect("async questions must reach the card UI");
        assert_eq!(question.1["requestId"], json!("call_123"));
        assert_eq!(question.1["toolUseId"], json!("call_123"));
        assert_eq!(
            question.1["input"]["questions"][0]["question"],
            json!("Which route?")
        );
        assert!(
            !events.iter().any(|(kind, _)| kind == "message"),
            "the already streamed message must not be duplicated"
        );
        let entry = registry.get("test-run").expect("registry entry");
        let parked = entry
            .questions
            .lock()
            .unwrap()
            .get("call_123")
            .cloned()
            .expect("the async answer context must be parked");
        let app = parked.get("codexAppAsync").expect("async Codex context");
        assert_eq!(app["threadId"], json!("thread_1"));
        assert_eq!(app["turnId"], json!("turn_1"));
        assert_eq!(app["callId"], json!("call_123"));
        let frame = async_answer_request(
            app,
            "ccgui-async-question-8",
            Some(&json!({ "Which route?": "Queue" })),
        )
        .unwrap();
        assert_eq!(frame["method"], json!("turn/steer"));
        assert!(frame["params"]["input"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Queue"));
    }

    #[tokio::test]
    async fn route_resolves_an_async_question_steer_reply() {
        let (core, registry, _emitter) = test_core();
        let reply = registry
            .register_pending_rpc_reply("test-run", "steer-1")
            .unwrap();
        let mut state = TurnState::new(None);
        let mut view = TurnView::default();
        route(
            &core,
            &mut state,
            &mut view,
            &json!({ "jsonrpc": "2.0", "id": "steer-1", "result": { "turnId": "turn_1" } }),
        );
        assert_eq!(reply.await.unwrap().unwrap()["turnId"], json!("turn_1"));
    }

    #[tokio::test]
    async fn route_answers_an_unrenderable_question_instead_of_wedging_the_turn() {
        let (core, registry, _emitter) = test_core();
        let mut state = TurnState::new(None);
        let mut view = TurnView::default();
        let handled = route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "jsonrpc": "2.0",
                "id": 8,
                "method": "item/tool/requestUserInput",
                "params": { "questions": [] },
            }),
        );
        let Handled::Answer(frame) = handled else {
            panic!("a question the card cannot show must still be answered");
        };
        assert_eq!(frame["id"], json!(8));
        assert_eq!(frame["result"], json!({ "answers": {} }));
        let entry = registry.get("test-run").expect("registry entry");
        assert!(
            entry.questions.lock().unwrap().is_empty(),
            "nothing may be left waiting for an answer"
        );
    }

    #[tokio::test]
    async fn route_declines_an_approval_that_was_never_going_to_be_granted() {
        let (core, _registry, _emitter) = test_core();
        let mut state = TurnState::new(None);
        let mut view = TurnView::default();
        let handled = route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "item/commandExecution/requestApproval",
                "params": { "command": "rm -rf build" },
            }),
        );
        let Handled::Answer(frame) = handled else {
            panic!("an approval request must always be answered");
        };
        assert_eq!(frame["id"], json!(4));
        assert_eq!(frame["result"], json!({ "decision": "decline" }));
    }

    #[tokio::test]
    async fn a_streamed_message_is_not_repeated_by_its_completed_item() {
        let (core, _registry, emitter) = test_core();
        let mut state = TurnState::new(None);
        let mut view = TurnView::default();
        route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "method": "item/agentMessage/delta",
                "params": { "itemId": "m1", "delta": "Hel" },
            }),
        );
        route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "method": "item/completed",
                "params": { "item": { "id": "m1", "type": "agentMessage", "text": "Hello" } },
            }),
        );
        let events = flushed(&core, &emitter);
        assert_eq!(
            events
                .iter()
                .map(|(kind, _)| kind.as_str())
                .collect::<Vec<_>>(),
            ["delta"]
        );
        assert_eq!(events[0].1, json!("Hel"));
    }

    #[tokio::test]
    async fn an_unstreamed_message_still_arrives_from_its_completed_item() {
        let (core, _registry, emitter) = test_core();
        let mut state = TurnState::new(None);
        let mut view = TurnView::default();
        route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "method": "item/completed",
                "params": { "item": { "id": "m2", "type": "agentMessage", "text": "Hello" } },
            }),
        );
        let events = flushed(&core, &emitter);
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].0, "message");
        assert_eq!(events[0].1["role"], json!("assistant"));
        assert_eq!(events[0].1["text"], json!("Hello"));
    }

    #[tokio::test]
    async fn a_token_usage_notification_is_held_for_the_turn_end() {
        let (core, _registry, emitter) = test_core();
        let mut state = TurnState::new(None);
        let mut view = TurnView::default();
        route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "method": "thread/tokenUsage/updated",
                "params": {
                    "threadId": "t1",
                    "turnId": "turn-1",
                    "tokenUsage": { "last": { "totalTokens": 42 } },
                    "modelContextWindow": 1000,
                },
            }),
        );
        assert_eq!(
            view.last_usage,
            Some(json!({ "total_tokens": 42, "model_context_window": 1000 }))
        );
        // The run reports usage once, with its Done: a mid-turn frame would
        // make the UI's context meter jump between turns.
        assert!(flushed(&core, &emitter).is_empty());
    }

    #[tokio::test]
    async fn a_failed_turn_settles_the_run_with_the_engines_own_message() {
        let (core, _registry, emitter) = test_core();
        let mut state = TurnState::new(None);
        let mut view = TurnView::default();
        let handled = route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "method": "turn/completed",
                "params": {
                    "threadId": "t1",
                    "turn": {
                        "id": "turn-1",
                        "status": "failed",
                        "error": { "message": "stream disconnected" },
                    },
                },
            }),
        );
        assert!(matches!(handled, Handled::Ended));
        let events = flushed(&core, &emitter);
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].0, "error");
        assert_eq!(events[0].1, json!("stream disconnected"));
    }

    #[tokio::test]
    async fn a_clean_turn_ends_without_erroring() {
        let (core, _registry, emitter) = test_core();
        let mut state = TurnState::new(None);
        let mut view = TurnView::default();
        let handled = route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "method": "turn/completed",
                "params": { "threadId": "t1", "turn": { "id": "turn-1", "status": "completed" } },
            }),
        );
        assert!(matches!(handled, Handled::Ended));
        // The driver settles the turn itself; a mid-turn error here would make
        // a perfectly good run look failed.
        assert!(flushed(&core, &emitter).is_empty());
    }

    /// The field failure: a sub-agent's `turn/completed` (its own threadId,
    /// same pipe) ended the parent's pump, and the teardown killed the parent
    /// turn mid-tool-call. Nothing the sub-agent's thread streams belongs to
    /// this run; only the run's own completion ends it.
    #[tokio::test]
    async fn a_sub_agent_thread_neither_ends_nor_feeds_the_run() {
        let (core, _registry, emitter) = test_core();
        let mut state = TurnState::new(None);
        let mut view = TurnView {
            thread_id: Some("parent".into()),
            ..TurnView::default()
        };
        for frame in [
            json!({ "method": "thread/started", "params": { "thread": { "id": "sub" } } }),
            json!({
                "method": "turn/started",
                "params": { "threadId": "sub", "turn": { "id": "sub-turn", "status": "inProgress" } },
            }),
            json!({
                "method": "item/agentMessage/delta",
                "params": { "threadId": "sub", "itemId": "s1", "delta": "PONG" },
            }),
            json!({
                "method": "item/completed",
                "params": { "threadId": "sub", "item": { "id": "s1", "type": "agentMessage", "text": "PONG" } },
            }),
            json!({
                "method": "item/started",
                "params": { "threadId": "sub", "item": { "id": "s2", "type": "commandExecution", "command": "echo sub" } },
            }),
            json!({
                "method": "thread/tokenUsage/updated",
                "params": { "threadId": "sub", "tokenUsage": { "last": { "totalTokens": 7 } } },
            }),
            json!({
                "method": "error",
                "params": { "threadId": "sub", "error": { "message": "sub retry" }, "willRetry": true },
            }),
            json!({
                "method": "turn/completed",
                "params": {
                    "threadId": "sub",
                    "turn": { "id": "sub-turn", "status": "failed", "error": { "message": "sub failed" } },
                },
            }),
        ] {
            assert!(
                matches!(route(&core, &mut state, &mut view, &frame), Handled::Ignore),
                "{frame}"
            );
        }
        assert!(flushed(&core, &emitter).is_empty());
        assert_eq!(view.last_usage, None);
        assert_eq!(state.native_session_id, None);
        let handled = route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "method": "turn/completed",
                "params": { "threadId": "parent", "turn": { "id": "parent-turn", "status": "completed" } },
            }),
        );
        assert!(matches!(handled, Handled::Ended));
    }

    /// Tool rows as the frontend receives them: call id, args, result.
    fn tool_rows(core: &TurnCore, emitter: &Arc<CollectingEmitter>) -> Vec<(Value, Value, Value)> {
        flushed(core, emitter)
            .into_iter()
            .filter(|(kind, data)| kind == "message" && data["role"] == "tool")
            .map(|(_, data)| {
                (
                    data["toolCallId"].clone(),
                    data["args"].clone(),
                    data["result"].clone(),
                )
            })
            .collect()
    }

    fn progress(agent: &str, status: &str) -> Value {
        json!({ "details": { "progress": [{ "index": 0, "id": agent, "status": status }] } })
    }

    /// What 0.170.0 sent for one spawned sub-agent: the parent thread reports
    /// it `started` and later `completed`, each as an item/started +
    /// item/completed pair. The agent gets one `spawn_agent` row, and the row
    /// result follows the reports.
    #[tokio::test]
    async fn a_sub_agent_gets_one_row_whose_state_follows_its_reports() {
        let (core, _registry, emitter) = test_core();
        let mut state = TurnState::new(None);
        let mut view = TurnView {
            thread_id: Some("parent".into()),
            ..TurnView::default()
        };
        let report = |id: &str, kind: &str, model: Value| {
            ["item/started", "item/completed"].map(|method| {
                json!({
                    "method": method,
                    "params": {
                        "threadId": "parent",
                        "item": {
                            "type": "subAgentActivity", "id": id, "kind": kind,
                            "agentThreadId": "agent-1", "agentPath": "/root/alpha", "model": model,
                        },
                    },
                })
            })
        };
        for frame in report("call_1", "started", json!("gpt-6-luna")) {
            route(&core, &mut state, &mut view, &frame);
        }
        assert_eq!(
            tool_rows(&core, &emitter),
            [
                (
                    json!("subagent-agent-1"),
                    json!({ "tasks": [{ "id": "agent-1", "description": "alpha", "agent": "gpt-6-luna" }] }),
                    Value::Null,
                ),
                (
                    json!("subagent-agent-1"),
                    Value::Null,
                    progress("agent-1", "running")
                ),
            ]
        );

        // The completion report has an id of its own; it still lands on the
        // row the spawn opened, and opens nothing.
        for frame in report("subagent-completed-turn-1", "completed", Value::Null) {
            route(&core, &mut state, &mut view, &frame);
        }
        let rows = tool_rows(&core, &emitter);
        assert_eq!(
            rows[2..],
            [(
                json!("subagent-agent-1"),
                Value::Null,
                progress("agent-1", "completed")
            )]
        );
    }

    /// The collab item shape, from the schema: a spawn names the agents it
    /// created and what it asked of them; a later call (a wait) reports the
    /// states of the agents it targets.
    #[tokio::test]
    async fn collab_calls_open_spawned_agents_and_update_known_ones() {
        let (core, _registry, emitter) = test_core();
        let mut state = TurnState::new(None);
        let mut view = TurnView {
            thread_id: Some("parent".into()),
            ..TurnView::default()
        };
        let collab = |tool: &str, extra: Value| {
            let mut item = json!({
                "type": "collabAgentToolCall", "id": format!("call-{tool}"), "tool": tool,
                "status": "completed", "senderThreadId": "parent",
            });
            item.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            json!({ "method": "item/completed", "params": { "threadId": "parent", "item": item } })
        };
        route(
            &core,
            &mut state,
            &mut view,
            &collab(
                "spawnAgent",
                json!({
                    "receiverThreadIds": ["agent-2"],
                    "prompt": "\n Review the diff\nthen report",
                    "model": "gpt-5.5",
                    "agentsStates": { "agent-2": { "status": "pendingInit" } },
                }),
            ),
        );
        route(
            &core,
            &mut state,
            &mut view,
            &collab(
                "wait",
                json!({
                    "receiverThreadIds": [],
                    "agentsStates": {
                        "agent-2": { "status": "completed" },
                        "stranger": { "status": "running" },
                    },
                }),
            ),
        );
        let row = json!("subagent-agent-2");
        assert_eq!(
            tool_rows(&core, &emitter),
            [
                (
                    row.clone(),
                    json!({ "tasks": [{
                        "id": "agent-2",
                        "description": "Review the diff",
                        "agent": "gpt-5.5",
                        "task": "Review the diff\nthen report",
                    }] }),
                    Value::Null,
                ),
                (row.clone(), Value::Null, progress("agent-2", "running")),
                (row, Value::Null, progress("agent-2", "completed")),
            ]
        );
    }

    /// The same failure over the real pipe and handshake: the run learns its
    /// thread from `thread/start`, then the peer streams a sub-agent's whole
    /// turn, completion included, ahead of the parent's. The pump must read
    /// on to the parent's own completion.
    #[tokio::test]
    async fn the_turn_pump_reads_past_a_sub_agents_completion() {
        let peer = r#"
const send = value => process.stdout.write(JSON.stringify(value) + '\n');
require('node:readline').createInterface({input: process.stdin}).on('line', line => {
  const {id, method} = JSON.parse(line);
  if (method === 'initialize') return send({jsonrpc: '2.0', id, result: {}});
  if (method === 'thread/start') return send({jsonrpc: '2.0', id, result: {thread: {id: 'parent'}}});
  if (method !== 'turn/start') return;
  send({jsonrpc: '2.0', id, result: {turn: {id: 'parent-turn'}}});
  send({method: 'turn/started', params: {threadId: 'sub', turn: {id: 'sub-turn', status: 'inProgress'}}});
  send({method: 'item/completed', params: {threadId: 'sub', item: {id: 's1', type: 'agentMessage', text: 'PONG'}}});
  send({method: 'turn/completed', params: {threadId: 'sub', turn: {id: 'sub-turn', status: 'completed'}}});
  send({method: 'item/completed', params: {threadId: 'parent', item: {id: 'p1', type: 'agentMessage', text: 'parent done'}}});
  send({method: 'turn/completed', params: {threadId: 'parent', turn: {id: 'parent-turn', status: 'completed'}}});
});
"#;
        let mut child = Command::new("node")
            .args(["-e", peer])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("protocol test requires the project's Node runtime");
        let stdin = Arc::new(TokioMutex::new(child.stdin.take()));
        let mut server = AppServer::new(stdin, child.stdout.take().unwrap());
        let req = SendRequest {
            session_id: None,
            workspace: std::env::temp_dir(),
            prompt: "Delegate to a sub-agent".into(),
            prompt_contributions: Vec::new(),
            native_compact: false,
            images: Vec::new(),
            model: None,
            effort: None,
            service_tier: None,
            permission: Some("auto".into()),
            additional_dirs: Vec::new(),
            provider_id: None,
            computer_use: None,
            memory_bot: None,
            allowed_tools: None,
            no_tools: false,
            workspace_extensions: false,
        };
        let (core, _registry, emitter) = test_core();
        let mut state = TurnState::new(None);
        let mut view = TurnView::default();
        let result = timeout(
            Duration::from_secs(10),
            handshake_and_turn(
                &mut server,
                &core,
                &mut state,
                &mut view,
                &req,
                &Arc::new(AtomicBool::new(false)),
                None,
            ),
        )
        .await
        .expect("the parent's own completion must end the pump");
        let _ = child.kill().await;
        result.unwrap();
        let messages: Vec<Value> = flushed(&core, &emitter)
            .into_iter()
            .filter(|(kind, _)| kind == "message")
            .map(|(_, data)| data["text"].clone())
            .collect();
        assert_eq!(messages, [json!("parent done")]);
        assert_eq!(state.native_session_id.as_deref(), Some("parent"));
    }

    // ==================== plan approval (next_turn) ====================

    fn plan_view() -> TurnView {
        TurnView {
            plan_mode: true,
            workspace: "/tmp/ws".to_string(),
            ..TurnView::default()
        }
    }

    fn next_turn_review() -> PlanReview {
        PlanReview {
            plan_id: "thread-1/plan".into(),
            engine: "codex".into(),
            session_id: "thread-1".into(),
            workspace_path: "/tmp/ws".into(),
            run_id: Some("run-1".into()),
            revision: 1,
            title: "Plan".into(),
            content: "# Plan\n- a".into(),
            content_hash: plan_review::content_hash("# Plan\n- a"),
            complete: true,
            review_kind: PlanReviewKind::NextTurn,
            native_plan_id: Some("item-9".into()),
            exec_permission: "auto".into(),
            status: plan_review::PlanStatus::Submitting,
            execution: plan_review::PlanExecution::NotStarted,
            decision: None,
            decision_intent_at: None,
            applied_at: None,
            created_at: 0,
            updated_at: 0,
            superseded_by: None,
        }
    }

    #[test]
    fn collaboration_mode_carries_only_the_fields_that_have_values() {
        assert_eq!(
            collaboration_mode("plan", "gpt-5", Some("high")),
            json!({"mode": "plan", "settings": {"model": "gpt-5", "reasoning_effort": "high"}})
        );
        // 没有 effort:settings 只带 schema 必填的 model。
        assert_eq!(
            collaboration_mode("default", "gpt-5", None),
            json!({"mode": "default", "settings": {"model": "gpt-5"}})
        );
        // 空白 effort 等同于没有。
        assert_eq!(
            collaboration_mode("plan", "gpt-5", Some("  ")),
            json!({"mode": "plan", "settings": {"model": "gpt-5"}})
        );
    }

    #[test]
    fn plan_collaboration_prefers_the_request_and_fails_closed_without_a_model() {
        // 显式模型优先于线程报告值;effort 仅在有值时携带。
        assert_eq!(
            plan_collaboration(Some("gpt-5"), Some("thread-model"), Some("low")).unwrap(),
            json!({"mode": "plan", "settings": {"model": "gpt-5", "reasoning_effort": "low"}})
        );
        // 请求没选模型:沿用线程当前模型。
        assert_eq!(
            plan_collaboration(None, Some("thread-model"), None).unwrap(),
            json!({"mode": "plan", "settings": {"model": "thread-model"}})
        );
        // 两者都没有:settings.model 是必填,缺了就是 schema 级非法参数。
        let error = plan_collaboration(None, None, None).unwrap_err();
        assert!(error.contains("model"), "{error}");
        let error = plan_collaboration(Some("  "), Some(" "), None).unwrap_err();
        assert!(error.contains("model"), "{error}");
    }

    #[test]
    fn decision_collaboration_restates_mode_and_inherits_thread_settings() {
        assert_eq!(
            decision_collaboration("default", Some("thread-model"), Some("high")).unwrap(),
            json!({"mode": "default", "settings": {"model": "thread-model", "reasoning_effort": "high"}})
        );
        assert_eq!(
            decision_collaboration("plan", Some("thread-model"), None).unwrap(),
            json!({"mode": "plan", "settings": {"model": "thread-model"}})
        );
        // 线程模型未知就不能重建 settings——恢复后必须显式断言模式。
        assert!(decision_collaboration("default", None, None).is_err());
    }

    #[tokio::test]
    async fn plan_deltas_stream_as_drafts_only_in_a_plan_run() {
        let (core, _registry, emitter) = test_core();
        let mut state = TurnState::new(Some("thread-1".into()));
        let mut view = plan_view();
        for delta in ["# Dra", "ft"] {
            route(
                &core,
                &mut state,
                &mut view,
                &json!({
                    "method": "item/plan/delta",
                    "params": {"threadId": "thread-1", "turnId": "turn-1", "itemId": "item-9", "delta": delta},
                }),
            );
        }
        let events = flushed(&core, &emitter);
        assert_eq!(
            events,
            vec![
                ("plan_draft".to_string(), json!({"planId": "thread-1/plan", "text": "# Dra", "replace": false})),
                ("plan_draft".to_string(), json!({"planId": "thread-1/plan", "text": "ft", "replace": false})),
            ]
        );
        // 非计划轮:同样的 delta 一律忽略,永不进入审批主干。
        let (core, _registry, emitter) = test_core();
        let mut state = TurnState::new(Some("thread-1".into()));
        let mut view = TurnView::default();
        route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "method": "item/plan/delta",
                "params": {"threadId": "thread-1", "turnId": "turn-1", "itemId": "item-9", "delta": "# Dra"},
            }),
        );
        assert!(flushed(&core, &emitter).is_empty());
    }

    #[tokio::test]
    async fn the_completed_plan_item_is_the_authoritative_review_content() {
        let (core, _registry, emitter) = test_core();
        let mut state = TurnState::new(Some("thread-1".into()));
        let mut view = plan_view();
        route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "method": "item/plan/delta",
                "params": {"threadId": "thread-1", "turnId": "turn-1", "itemId": "item-9", "delta": "# Draft that does not match"},
            }),
        );
        route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                    "completedAtMs": 1,
                    "item": {"id": "item-9", "type": "plan", "text": "# Final plan\n- step one"},
                },
            }),
        );
        let events = flushed(&core, &emitter);
        let kinds: Vec<&str> = events.iter().map(|(kind, _)| kind.as_str()).collect();
        assert_eq!(kinds, ["plan_draft", "plan_review"]);
        let review = &events[1].1;
        // 最终 item 权威替换:正文不是 delta 拼接,而是 completed item 的全文。
        assert_eq!(review["content"], json!("# Final plan\n- step one"));
        assert_eq!(
            review["contentHash"],
            json!(plan_review::content_hash("# Final plan\n- step one"))
        );
        assert_eq!(review["complete"], json!(true));
        assert_eq!(review["reviewKind"], json!("next_turn"));
        assert_eq!(review["planId"], json!("thread-1/plan"));
        assert_eq!(review["sessionId"], json!("thread-1"));
        assert_eq!(review["nativePlanId"], json!("item-9"));
        assert_eq!(review["title"], json!("Final plan"));
        assert_eq!(review["status"], json!("awaiting_review"));
        assert_eq!(review["execPermission"], json!("auto"));
        assert_eq!(review["workspacePath"], json!("/tmp/ws"));
        assert_eq!(review["engine"], json!("codex"));
        assert_eq!(review["runId"], json!("test-run"));
    }

    #[tokio::test]
    async fn a_plan_item_outside_a_plan_run_never_becomes_a_review() {
        let (core, _registry, emitter) = test_core();
        let mut state = TurnState::new(Some("thread-1".into()));
        let mut view = TurnView::default();
        view.workspace = "/tmp/ws".into();
        route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                    "completedAtMs": 1,
                    "item": {"id": "item-9", "type": "plan", "text": "# Plan"},
                },
            }),
        );
        assert!(flushed(&core, &emitter).is_empty());
    }

    #[tokio::test]
    async fn non_plan_items_and_the_task_checklist_never_trigger_a_review() {
        let (core, _registry, emitter) = test_core();
        let mut state = TurnState::new(Some("thread-1".into()));
        let mut view = plan_view();
        // turn/plan/updated:update_plan 工具的任务清单(步骤状态),不是方案正文。
        route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "method": "turn/plan/updated",
                "params": {
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                    "plan": [{"step": "do a", "status": "inProgress"}],
                },
            }),
        );
        // 普通 agentMessage 完成项:走消息投影,与审批无关。
        route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                    "completedAtMs": 1,
                    "item": {"id": "m1", "type": "agentMessage", "text": "working on it"},
                },
            }),
        );
        let events = flushed(&core, &emitter);
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].0, "message");
        assert_eq!(events[0].1["text"], json!("working on it"));
    }

    #[tokio::test]
    async fn an_empty_or_idless_plan_item_is_not_a_review() {
        let (core, _registry, emitter) = test_core();
        let mut state = TurnState::new(Some("thread-1".into()));
        let mut view = plan_view();
        for item in [
            json!({"id": "item-9", "type": "plan", "text": "   "}),
            json!({"type": "plan", "text": "# Plan"}),
        ] {
            route(
                &core,
                &mut state,
                &mut view,
                &json!({
                    "method": "item/completed",
                    "params": {"threadId": "thread-1", "turnId": "turn-1", "completedAtMs": 1, "item": item},
                }),
            );
        }
        assert!(flushed(&core, &emitter).is_empty());
    }

    #[test]
    fn check_plan_item_accepts_only_the_unchanged_final_item() {
        let page = json!({"data": [
            {"id": "turn-1", "itemsView": "full", "status": "completed", "items": [
                {"id": "m1", "type": "agentMessage", "text": "done"},
                {"id": "item-9", "type": "plan", "text": "# Plan\n- a"},
            ]},
        ], "nextCursor": null});
        let hash = plan_review::content_hash("# Plan\n- a");
        assert!(check_plan_item(&page, "item-9", &hash).is_ok());
        // 正文变了:staleness,版本必须 expire。
        let error = check_plan_item(&page, "item-9", "0123456789abcdef").unwrap_err();
        assert!(error.starts_with(PLAN_STALE_PREFIX), "{error}");
        // item 没了:同上。
        let error = check_plan_item(&page, "item-404", &hash).unwrap_err();
        assert!(error.starts_with(PLAN_STALE_PREFIX), "{error}");
        // 空页找不到 item 也是 staleness。
        let error = check_plan_item(&json!({"data": []}), "item-9", &hash).unwrap_err();
        assert!(error.starts_with(PLAN_STALE_PREFIX), "{error}");
        // 畸形响应不是 staleness:普通错误,提交回退、版本保留。
        let error = check_plan_item(&json!({}), "item-9", &hash).unwrap_err();
        assert!(!error.starts_with(PLAN_STALE_PREFIX), "{error}");
    }

    #[test]
    fn plan_title_takes_the_first_atx_heading() {
        assert_eq!(plan_title("# 实施方案\n- a"), "实施方案");
        assert_eq!(plan_title("intro\n## Steps\n- a"), "Steps");
        // `#` 后不跟空白不是标题。
        assert_eq!(plan_title("#tag\nbody"), DEFAULT_PLAN_TITLE);
        assert_eq!(plan_title("no heading here"), DEFAULT_PLAN_TITLE);
        assert_eq!(plan_title(""), DEFAULT_PLAN_TITLE);
    }

    #[test]
    fn decision_spec_builds_the_turn_from_the_record() {
        let review = next_turn_review();
        let spec = decision_spec(&review, PlanDecision::Approve, None).unwrap();
        assert_eq!(spec.mode, "default");
        assert_eq!(spec.prompt, EXECUTE_PLAN_PROMPT);
        assert_eq!(spec.permission, "auto");
        assert_eq!(spec.native_plan_id, "item-9");

        let spec =
            decision_spec(&review, PlanDecision::RequestChanges, Some("  收紧范围 ")).unwrap();
        assert_eq!(spec.mode, "plan");
        assert_eq!(spec.prompt, "收紧范围");
        assert_eq!(spec.permission, "plan");
    }

    #[test]
    fn decision_spec_rejects_before_touching_the_transport() {
        let review = next_turn_review();
        // 修改必须带非空反馈(CAS 已保证,这里是传输层之前的最后一道)。
        assert!(decision_spec(&review, PlanDecision::RequestChanges, None).is_err());
        assert!(decision_spec(&review, PlanDecision::RequestChanges, Some("  ")).is_err());
        // Defer 是本地落定,从不创建 turn。
        assert!(decision_spec(&review, PlanDecision::Defer, None).is_err());
        // 非 next_turn 记录不该走到这里。
        let mut wrong_kind = next_turn_review();
        wrong_kind.review_kind = PlanReviewKind::NativeRequest;
        assert!(decision_spec(&wrong_kind, PlanDecision::Approve, None).is_err());
        // 缺原生 item id / 执行权限快照:没法核对、没法沿用,拒绝。
        let mut no_item = next_turn_review();
        no_item.native_plan_id = None;
        assert!(decision_spec(&no_item, PlanDecision::Approve, None).is_err());
        let mut no_permission = next_turn_review();
        no_permission.exec_permission = "  ".into();
        assert!(decision_spec(&no_permission, PlanDecision::Approve, None).is_err());
        // 批准携带的固定执行指令不含任何用户文本。
        let spec = decision_spec(&review, PlanDecision::Approve, Some("ignored")).unwrap();
        assert_eq!(spec.prompt, EXECUTE_PLAN_PROMPT);
    }

    #[tokio::test]
    async fn a_retryable_error_does_not_settle_the_turn() {
        let (core, _registry, emitter) = test_core();
        let mut state = TurnState::new(None);
        let mut view = TurnView::default();
        assert!(matches!(
            route(
                &core,
                &mut state,
                &mut view,
                &json!({
                    "method": "error",
                    "params": { "error": { "message": "upstream 502" }, "willRetry": true },
                }),
            ),
            Handled::Ignore
        ));
        let events = flushed(&core, &emitter);
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].0, "warn");
        assert_eq!(events[0].1, json!("upstream 502"));
        assert!(!state.saw_error, "a retry must not settle the run");
    }

    /// A turn has no wall-clock cap: one silent past 30 minutes (a long build,
    /// a user away from a question card) still ends on its own completion
    /// instead of being cut off as "turn timed out". The paused clock races
    /// the pump's idle ticks forward, so 31 minutes pass in milliseconds.
    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn a_turn_silent_past_thirty_minutes_runs_to_its_own_completion() {
        let (core, _registry, emitter) = test_core();
        let mut state = TurnState::new(None);
        let mut view = TurnView::default();
        let directory =
            std::env::temp_dir().join(format!("ccgui-codex-long-turn-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        let release = directory.join("release");
        let completed = json!({
            "method": "turn/completed",
            "params": { "threadId": "t1", "turn": { "id": "turn-1", "status": "completed" } },
        });
        let mut command = Command::new("sh");
        command.args([
            "-c",
            &format!(
                "while [ ! -e '{}' ]; do sleep 0.05; done; echo '{completed}'; exec sleep 30",
                release.display(),
            ),
        ]);
        let mut spawned = spawn_app_server(&mut command, &directory).unwrap();
        let killed = Arc::new(AtomicBool::new(false));
        let started = TurnStarted {
            thread_id: "t1".into(),
            turn_id: Some("turn-1".into()),
        };
        let begun = Instant::now();
        let (result, ()) = tokio::join!(
            pump_turn_to_end(
                &mut spawned.server,
                &core,
                &mut state,
                &mut view,
                &started,
                &killed,
            ),
            async {
                tokio::time::sleep(Duration::from_secs(31 * 60)).await;
                std::fs::write(&release, b"").unwrap();
            },
        );
        let elapsed = begun.elapsed();
        teardown(&mut spawned.child).await;
        let _ = std::fs::remove_dir_all(&directory);
        result.unwrap();
        assert!(elapsed >= Duration::from_secs(31 * 60), "{elapsed:?}");
        assert!(flushed(&core, &emitter).is_empty());
    }

    /// Without a wall-clock cap, Stop is what ends a hung turn: the pump asks
    /// the CLI to interrupt and, when it never answers, still gives up after
    /// the settle window instead of waiting forever.
    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn stopping_a_hung_turn_gives_up_after_the_settle_window() {
        let (core, _registry, _emitter) = test_core();
        let mut state = TurnState::new(None);
        let mut view = TurnView::default();
        let directory =
            std::env::temp_dir().join(format!("ccgui-codex-hung-turn-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        let received = directory.join("received");
        let mut command = Command::new("sh");
        // The shell keeps stdout open (a hung CLI, not an exited one) while
        // cat records what the driver sends.
        command.args(["-c", &format!("cat > '{}'; exec sleep 30", received.display())]);
        let mut spawned = spawn_app_server(&mut command, &directory).unwrap();
        let killed = Arc::new(AtomicBool::new(false));
        let started = TurnStarted {
            thread_id: "t1".into(),
            turn_id: Some("turn-1".into()),
        };
        // A broken settle window would spin forever; the outer bound turns
        // that into a failure (it costs nothing on the paused clock).
        let (result, stopped_at) = timeout(Duration::from_secs(40 * 60), async {
            tokio::join!(
                pump_turn_to_end(
                    &mut spawned.server,
                    &core,
                    &mut state,
                    &mut view,
                    &started,
                    &killed,
                ),
                async {
                    tokio::time::sleep(Duration::from_secs(31 * 60)).await;
                    killed.store(true, Ordering::SeqCst);
                    Instant::now()
                },
            )
        })
        .await
        .expect("Stop must end a hung turn");
        let settled_in = stopped_at.elapsed();
        let sent = recorded(&received, "\"turn/interrupt\"");
        teardown(&mut spawned.child).await;
        let _ = std::fs::remove_dir_all(&directory);
        assert_eq!(result.unwrap_err(), CANCELLED);
        assert!(
            settled_in <= INTERRUPT_SETTLE_TIMEOUT + KILL_POLL * 2,
            "{settled_in:?}"
        );
        assert!(sent.contains("\"turn/interrupt\""), "{sent}");
    }

    #[tokio::test]
    async fn rejected_plan_decisions_leave_the_rollout_and_backups_untouched() {
        use base64::Engine as _;
        use image::{Rgb, RgbImage};
        use std::io::Cursor;

        let home = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "ccgui-plan-budget-reject-{}",
            uuid::Uuid::new_v4()
        ));
        let day = home.join("sessions/2026/11/24");
        std::fs::create_dir_all(&day).unwrap();
        let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
        let rollout = day.join(format!("rollout-2026-11-24T13-21-15-{thread}.jsonl"));
        let mut text = serde_json::json!({
            "type":"session_meta", "payload":{"id":thread}
        }).to_string() + "\n";
        for seed in 0..4u32 {
            let image = RgbImage::from_fn(640, 480, |x, y| {
                Rgb([
                    ((x * 17 + y * 31 + seed * 13) % 256) as u8,
                    ((x * 29 + y * 7 + seed * 47) % 256) as u8,
                    ((x * 3 + y * 19 + seed * 61) % 256) as u8,
                ])
            });
            let mut png = Vec::new();
            let mut cursor = Cursor::new(&mut png);
            image
                .write_to(&mut cursor, image::ImageFormat::Png)
                .unwrap();
            let url = format!(
                "data:image/png;base64,{}",
                base64::engine::general_purpose::STANDARD.encode(png)
            );
            text.push_str(
                &serde_json::json!({
                    "type": "response_item",
                    "payload": {
                        "type": "function_call_output",
                        "output": [{ "type": "input_image", "image_url": url }]
                    }
                })
                .to_string(),
            );
            text.push('\n');
        }
        std::fs::write(&rollout, &text).unwrap();

        let mut command = Command::new("codex");
        command.env("CODEX_HOME", &home);
        // Keep the base64 payload aligned independently of its URL prefix.
        let huge = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(vec![0u8; 5_175_000])
        );
        let req = SendRequest {
            session_id: Some(thread.to_string()),
            workspace: home.clone(),
            prompt: "approve plan".into(),
            prompt_contributions: Vec::new(),
            native_compact: false,
            images: vec![huge.clone(), huge],
            model: None,
            effort: None,
            service_tier: None,
            permission: Some("auto".into()),
            additional_dirs: Vec::new(),
            provider_id: None,
            computer_use: None,
            memory_bot: None,
            allowed_tools: None,
            no_tools: false,
            workspace_extensions: false,
        };
        let entry = |run_id: &str, pid: u32| ChildEntry {
            child: None,
            pid,
            run_id: run_id.to_string(),
            killed: Arc::new(AtomicBool::new(false)),
            reader_abort: Arc::new(std::sync::OnceLock::new()),
            stdin: None,
            questions: Arc::new(Mutex::new(HashMap::new())),
            plans: Arc::new(Mutex::new(HashMap::new())),
        };

        let processes = Arc::new(ProcessRegistry::default());
        let sidecars = || {
            std::fs::read_dir(rollout.parent().unwrap())
                .unwrap()
                .flatten()
                .filter(|entry| {
                    entry.file_name().to_string_lossy().contains(".ccgui-originals-")
                })
                .count()
        };
        let edit = processes.begin_session_edit(thread).unwrap();
        assert!(
            reserve_plan_decision(&processes, thread, entry("edit-reject", 90), &command, &req)
                .await
                .is_err()
        );
        drop(edit);
        assert_eq!(std::fs::read_to_string(&rollout).unwrap(), text);
        assert_eq!(sidecars(), 0);

        let processes = Arc::new(ProcessRegistry::default());
        for n in 0..crate::engine::MAX_CONCURRENT_RUNS {
            processes.insert(format!("busy-{n}"), entry(&format!("busy-{n}"), 100 + n as u32));
        }
        assert!(
            reserve_plan_decision(&processes, thread, entry("busy-reject", 999), &command, &req)
                .await
                .is_err()
        );
        assert_eq!(std::fs::read_to_string(&rollout).unwrap(), text);
        assert_eq!(sidecars(), 0);
        // The same fixture must actually exercise the writer on acceptance.
        let processes = Arc::new(ProcessRegistry::default());
        reserve_plan_decision(&processes, thread, entry("accepted", 1000), &command, &req)
            .await
            .unwrap();
        assert!(std::fs::read_to_string(&rollout).unwrap() != text);
        assert_eq!(sidecars(), 1);
        std::fs::remove_dir_all(home).ok();
    }

    /// Paused time races past the child process, so wait on the wall clock
    /// for `cat` to record what the driver sent before tearing it down.
    #[cfg(unix)]
    fn recorded(path: &Path, needle: &str) -> String {
        for _ in 0..300 {
            let sent = std::fs::read_to_string(path).unwrap_or_default();
            if sent.contains(needle) {
                return sent;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        std::fs::read_to_string(path).unwrap_or_default()
    }

    #[tokio::test]
    async fn prompt_prediction_handles_notification_before_or_after_ack() {
        for before in [true, false] {
            let script = format!(r#"
                require('readline').createInterface({{ input: process.stdin }}).once('line', line => {{
                    const request = JSON.parse(line);
                    const prediction = {{ method: 'thread/prediction/updated', params: {{
                        threadId: request.params.threadId, sourceTurnId: request.params.sourceTurnId,
                        result: {{ type: 'completed', text: 'next prompt' }}
                    }} }};
                    const ack = {{ id: request.id, result: {{}} }};
                    for (const value of {order}) console.log(JSON.stringify(value));
                }});
            "#, order = if before { "[prediction, ack]" } else { "[ack, prediction]" });
            let mut child = Command::new("node").arg("-e").arg(script)
                .stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
            let stdin = Arc::new(TokioMutex::new(child.stdin.take()));
            let mut server = AppServer::new(stdin, child.stdout.take().unwrap());
            let text = request_prediction(&mut server, "s1", "t1", &Arc::new(AtomicBool::new(false)), || true).await;
            assert_eq!(text.as_deref(), Some("next prompt"));
            teardown(&mut child).await;
        }
    }

    #[tokio::test]
    async fn unsupported_prompt_prediction_is_not_a_chat_error() {
        let script = r#"require('readline').createInterface({ input: process.stdin }).on('line', line => {
            const request = JSON.parse(line);
            console.log(JSON.stringify({ id: request.id, error: { code: -32601, message: 'Method not found' } }));
        });"#;
        let mut child = Command::new("node").arg("-e").arg(script)
            .stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
        let stdin = Arc::new(TokioMutex::new(child.stdin.take()));
        let mut server = AppServer::new(stdin, child.stdout.take().unwrap());
        assert_eq!(request_prediction(&mut server, "s1", "t1", &Arc::new(AtomicBool::new(false)), || true).await, None);
        teardown(&mut child).await;
    }

    #[tokio::test]
    async fn prompt_prediction_model_errors_do_not_trigger_another_model_call() {
        let script = r#"require('readline').createInterface({ input: process.stdin }).on('line', line => {
            const request = JSON.parse(line);
            if (request.method === 'thread/prediction/request') {
                console.log(JSON.stringify({ id: request.id, error: { code: -32000, message: 'model error' } }));
            } else {
                console.log(JSON.stringify({ id: request.id, result: { sourceTurnId: 't1', text: 'must not retry' } }));
            }
        });"#;
        let mut child = Command::new("node").arg("-e").arg(script)
            .stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
        let stdin = Arc::new(TokioMutex::new(child.stdin.take()));
        let mut server = AppServer::new(stdin, child.stdout.take().unwrap());
        assert_eq!(request_prediction(&mut server, "s1", "t1", &Arc::new(AtomicBool::new(false)), || true).await, None);
        teardown(&mut child).await;
    }

    #[tokio::test]
    async fn prompt_prediction_rechecks_settings_before_request_and_fallback() {
        let script = r#"require('readline').createInterface({ input: process.stdin }).on('line', line => {
            const request = JSON.parse(line);
            console.log(JSON.stringify({ id: request.id, error: { code: -32601, message: 'not implemented yet' } }));
        });"#;
        // 关闭发生在回复结束前，或发生在主请求与备用采样之间。
        for initially_enabled in [false, true] {
            let mut child = Command::new("node").arg("-e").arg(script)
                .stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
            let stdin = Arc::new(TokioMutex::new(child.stdin.take()));
            let mut server = AppServer::new(stdin, child.stdout.take().unwrap());
            let enabled = AtomicBool::new(initially_enabled);
            let killed = Arc::new(AtomicBool::new(false));
            let first_id = server.next_id;
            let text = request_prediction(&mut server, "s1", "t1", &killed, || {
                enabled.swap(false, Ordering::SeqCst)
            }).await;
            assert_eq!(server.next_id - first_id, u64::from(initially_enabled));
            assert_eq!(text, None);
            assert!(!killed.load(Ordering::SeqCst));
            teardown(&mut child).await;
        }
    }

    #[tokio::test]
    async fn prompt_prediction_fallback_requires_matching_source_turn() {
        let script = r#"require('readline').createInterface({ input: process.stdin }).on('line', line => {
            const request = JSON.parse(line);
            if (request.method === 'thread/prediction/request') {
                console.log(JSON.stringify({ id: request.id, error: { code: -32601, message: 'not implemented yet' } }));
            } else if (request.method === 'thread/sample' && request.params.threadId === 's1'
                && request.params.expectedTurnId === 't1' && request.params.disableMcp === true
                && request.params.interruptOnCancel === true && request.params.stream === false) {
                console.log(JSON.stringify({ id: request.id, result: {
                    sourceTurnId: process.argv[1] || undefined, text: 'next prompt'
                } }));
            } else {
                console.log(JSON.stringify({ id: request.id, error: { code: -32600, message: 'bad request' } }));
            }
        });"#;
        for (source, expected) in [("t1", Some("next prompt")), ("other", None), ("", None)] {
            let mut child = Command::new("node").arg("-e").arg(script).arg(source)
                .stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
            let stdin = Arc::new(TokioMutex::new(child.stdin.take()));
            let mut server = AppServer::new(stdin, child.stdout.take().unwrap());
            let killed = Arc::new(AtomicBool::new(false));
            let text = request_prediction(&mut server, "s1", "t1", &killed, || true).await;
            assert_eq!(text.as_deref(), expected);
            teardown(&mut child).await;
        }
    }

    #[tokio::test]
    async fn prediction_requires_completion_of_the_current_turn() {
        let (core, _, emitter) = test_core();
        let mut state = TurnState::new(Some("s".into()));
        let mut view = TurnView {
            thread_id: Some("s".into()),
            turn_id: Some("current".into()),
            ..Default::default()
        };
        for status in ["completed", "failed"] {
            let old = json!({"method":"turn/completed","params":{
                "threadId":"s","turn":{"id":"old","status":status}
            }});
            assert!(matches!(route(&core, &mut state, &mut view, &old), Handled::Ignore));
            assert!(!view.prediction_eligible);
        }
        assert!(flushed(&core, &emitter).is_empty());
        let missing_id = json!({"method":"turn/completed","params":{
            "threadId":"s","turn":{"status":"completed"}
        }});
        assert!(matches!(route(&core, &mut state, &mut view, &missing_id), Handled::Ended));
        assert!(!view.prediction_eligible);
        let current = json!({"method":"turn/completed","params":{
            "threadId":"s","turn":{"id":"current","status":"completed"}
        }});
        assert!(matches!(route(&core, &mut state, &mut view, &current), Handled::Ended));
        assert!(view.prediction_eligible);
    }

    #[tokio::test]
    async fn codex_prediction_revocation_is_final_for_an_active_turn() {
        let (mut core, registry, emitter) = test_core();
        core.prompt_suggestions = true;
        registry.allow_prompt_suggestions(&core.run_id, true);
        let mut state = TurnState::new(Some("s".into()));
        registry.cancel_predictions();
        // Opening the setting again must only affect later sends.
        registry.allow_prompt_suggestions("next", true);
        assert!(!core.complete_for_prediction(&mut state, None));
        assert!(state.saw_done);
        core.dispatch_event(&mut state, EngineEvent::PromptSuggestion(Some("late".into())));
        let events = flushed(&core, &emitter);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].0, "done");
    }

    #[tokio::test]
    async fn prediction_settles_pending_questions_before_done() {
        let (mut core, registry, emitter) = test_core();
        core.prompt_suggestions = true;
        registry.allow_prompt_suggestions(&core.run_id, true);
        let old = registry.get(&core.run_id).unwrap();
        old.questions.lock().unwrap().insert("card".into(), json!({}));
        let mut state = TurnState::new(Some("s".into()));
        assert!(core.complete_for_prediction(&mut state, None));
        assert!(old.questions.lock().unwrap().is_empty());
        let events = flushed(&core, &emitter);
        assert_eq!(events.iter().map(|e| e.0.as_str()).collect::<Vec<_>>(), ["question_settled", "done"]);
    }

    #[tokio::test]
    async fn prediction_cleanup_leaves_the_next_turn_questions_intact() {
        let (mut core, registry, _) = test_core();
        core.prompt_suggestions = true;
        registry.allow_prompt_suggestions(&core.run_id, true);
        let old = registry.get(&core.run_id).unwrap();
        let mut state = TurnState::new(Some("session".into()));
        assert!(core.complete_for_prediction(&mut state, None));
        let next = ChildEntry {
            run_id: "new-run".into(),
            pid: old.pid + 1,
            questions: Arc::new(Mutex::new(HashMap::new())),
            ..old.clone()
        };
        next.questions.lock().unwrap().insert("new-card".into(), json!({}));
        registry.insert("new-run".into(), next.clone());
        registry.insert_alias("session".into(), next);
        settle(
            &core, &mut state, &TurnView::default(), Ok(()), &old.killed,
            old.pid, Some("session".into()),
        ).await;
        assert_eq!(registry.take_questions("new-run"), ["new-card"]);
        assert!(registry.get(&core.run_id).is_none());
    }

    #[tokio::test]
    async fn prediction_sample_declines_server_requests_without_deadlocking() {
        let script = r#"
            let sampleId = null;
            require('readline').createInterface({ input: process.stdin }).on('line', line => {
                const msg = JSON.parse(line);
                if (msg.method === 'thread/prediction/request') {
                    console.log(JSON.stringify({ id: msg.id, error: { code: -32601, message: 'not implemented yet' } }));
                } else if (msg.method === 'thread/sample') {
                    sampleId = msg.id;
                    console.log(JSON.stringify({ id: 'srv-1', method: 'item/commandExecution/requestApproval', params: {} }));
                } else if (msg.id === 'srv-1' && msg.result && msg.result.decision === 'decline') {
                    console.log(JSON.stringify({ id: sampleId, result: { sourceTurnId: 't1', text: 'declined safely' } }));
                }
            });
        "#;
        let mut child = Command::new("node").arg("-e").arg(script)
            .stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
        let stdin = Arc::new(TokioMutex::new(child.stdin.take()));
        let mut server = AppServer::new(stdin, child.stdout.take().unwrap());
        assert_eq!(request_prediction(&mut server, "s1", "t1", &Arc::new(AtomicBool::new(false)), || true).await.as_deref(), Some("declined safely"));
        teardown(&mut child).await;
    }


    #[tokio::test]
    async fn file_changes_settle_each_file_once_even_when_batches_overlap() {
        let (core, _registry, emitter) = test_core();
        let mut state = TurnState::new(None);
        let mut view = TurnView::default();
        for (id, status, paths) in [
            ("a", "inProgress", vec!["a.md", "shared.md"]),
            ("b", "inProgress", vec!["shared.md", "b.md", "omitted.md"]),
            ("b", "completed", vec!["b.md", "shared.md"]),
            ("a", "failed", vec![]),
            ("a", "failed", vec![]),
        ] {
            let changes: Vec<_> = paths
                .iter()
                .map(|p| json!({ "path": p, "diff": "+x" }))
                .collect();
            handle_item(
                &core,
                &mut state,
                &mut view,
                &json!({
                    "type": "fileChange", "id": id, "changes": changes, "status": status,
                }),
                status != "inProgress",
                None,
            );
        }
        let rows = tool_rows(&core, &emitter);
        assert_eq!(rows.len(), 10);
        let (starts, receipts) = rows.split_at(5);
        let calls: HashSet<_> = starts.iter().map(|r| r.0.as_str().unwrap()).collect();
        assert_eq!(calls.len(), starts.len());
        for (id, args, _) in starts {
            let result = &receipts.iter().find(|row| &row.0 == id).unwrap().2;
            if id == &starts[0].0 || id == &starts[1].0 || args["path"] == "omitted.md" {
                assert!(result.get("details").is_none());
                assert_eq!(result["isError"], true);
            } else {
                assert_eq!(result["status"], "completed");
                assert_eq!(result["details"]["path"], args["path"]);
            }
        }
    }

    #[tokio::test]
    async fn identical_commands_keep_distinct_ids_and_exit_codes() {
        let (core, _registry, emitter) = test_core();
        let mut state = TurnState::new(None);
        let mut view = TurnView::default();
        for (id, code) in [("a", None), ("b", None), ("b", Some(1)), ("a", Some(2))] {
            handle_item(
                &core,
                &mut state,
                &mut view,
                &json!({
                    "type": "commandExecution", "command": "rg missing", "id": id,
                    "status": if code.is_some() { "completed" } else { "inProgress" }, "exitCode": code,
                }),
                code.is_some(),
                None,
            );
        }
        let rows = tool_rows(&core, &emitter);
        assert_eq!(
            rows.iter().map(|r| &r.0).collect::<Vec<_>>(),
            ["a", "b", "b", "a"]
        );
        assert!(rows[2].2.get("isError").is_none());
        assert_eq!(rows[2].2["exitCode"], 1);
        assert_eq!(rows[3].2["isError"], true);
    }

    #[test]
    fn settled_item_result_marks_failed_items() {
        // fileChange：failed / declined 标失败，completed 保持原样
        let failed = json!({ "status": "failed" });
        assert_eq!(
            settled_item_result(&failed, pick(&failed, &["status"])),
            json!({ "status": "failed", "isError": true })
        );
        let declined = json!({ "status": "declined" });
        assert_eq!(
            settled_item_result(&declined, pick(&declined, &["status"])),
            json!({ "status": "declined", "isError": true })
        );
        let ok_patch = json!({ "status": "completed" });
        assert_eq!(
            settled_item_result(&ok_patch, pick(&ok_patch, &["status"])),
            json!({ "status": "completed" })
        );

        // mcpToolCall：有效 error 对象标失败；error: null / false / "" / {} 不误标
        let mcp_error = json!({ "status": "failed", "error": { "message": "boom" } });
        let settled =
            settled_item_result(&mcp_error, pick(&mcp_error, &["result", "error", "status"]));
        assert_eq!(settled["isError"], json!(true));

        for benign_error in [
            json!(null),
            json!(false),
            json!(""),
            json!("   "),
            json!({}),
        ] {
            let item = json!({
                "status": "completed",
                "result": { "content": [] },
                "error": benign_error,
            });
            let settled = settled_item_result(&item, pick(&item, &["result", "error", "status"]));
            assert!(
                settled.get("isError").is_none(),
                "benign error must not fail: {settled}"
            );
        }

        // dynamicToolCall：success=false 标失败，success=true 不标
        let denied = json!({ "status": "completed", "success": false, "contentItems": [] });
        let settled = settled_item_result(&denied, pick(&denied, &["success", "contentItems"]));
        assert_eq!(settled["isError"], json!(true));

        let ok_dyn = json!({ "status": "completed", "success": true, "contentItems": [] });
        let settled = settled_item_result(&ok_dyn, pick(&ok_dyn, &["success", "contentItems"]));
        assert!(settled.get("isError").is_none());

        // imageGeneration：带 failure 载荷标失败
        let img_fail = json!({
            "status": "completed",
            "failure": { "type": "usageLimitExceeded", "limitId": "img" },
        });
        let settled = settled_item_result(
            &img_fail,
            pick(&img_fail, &["status", "savedPath", "failure"]),
        );
        assert_eq!(settled["isError"], json!(true));
    }

    #[test]
    fn settled_command_result_preserves_exit_1_for_no_match_and_marks_real_errors() {
        // 单条 rg 无匹配（status=failed, exitCode=1，无信号/无错误）不抢加 isError，
        // 让前端泳道按命令语义区分无匹配与普通失败（兼容 #1595）。
        let rg_no_match = json!({
            "command": "rg missing src",
            "status": "failed",
            "exitCode": 1,
            "aggregatedOutput": "",
        });
        assert_eq!(
            settled_command_result(&rg_no_match),
            json!({ "aggregatedOutput": "", "exitCode": 1 })
        );

        // 退出码 2（rg 语法错误等）属于明确失败
        let exit_2 = json!({
            "command": "rg --bad",
            "status": "failed",
            "exitCode": 2,
            "aggregatedOutput": "invalid flag",
        });
        assert_eq!(
            settled_command_result(&exit_2),
            json!({ "aggregatedOutput": "invalid flag", "exitCode": 2, "status": "failed", "isError": true })
        );

        // 启动失败（status=failed 但无 exitCode）属于明确失败
        let launch_fail = json!({
            "command": "missing-bin",
            "status": "failed",
            "exitCode": null,
            "aggregatedOutput": "",
        });
        assert_eq!(
            settled_command_result(&launch_fail),
            json!({ "aggregatedOutput": "", "status": "failed", "isError": true })
        );

        // 信号终止 / declined / 显式非空 error 即使 exitCode=1 也是明确失败
        for failing in [
            json!({ "status": "failed", "exitCode": 1, "signal": "SIGKILL" }),
            json!({ "status": "failed", "exitCode": 1, "exitSignal": "SIGTERM" }),
            json!({ "status": "failed", "exitCode": 1, "killed": true }),
            json!({ "status": "failed", "exitCode": 1, "error": "spawn failed" }),
            json!({ "status": "declined", "exitCode": null }),
        ] {
            let settled = settled_command_result(&failing);
            assert_eq!(
                settled["isError"],
                json!(true),
                "expected error for {failing}"
            );
        }

        // 正常完成 + 占位 error: false / "" 不误标
        for ok in [
            json!({ "status": "completed", "aggregatedOutput": "hi", "exitCode": 0 }),
            json!({ "status": "completed", "aggregatedOutput": "hi", "exitCode": 0, "error": false }),
            json!({ "status": "completed", "aggregatedOutput": "hi", "exitCode": 0, "error": "" }),
        ] {
            let settled = settled_command_result(&ok);
            assert!(
                settled.get("isError").is_none(),
                "unexpected error for {ok}"
            );
        }
    }
}
