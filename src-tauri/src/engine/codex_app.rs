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
//! source of truth here): `initialize {clientInfo}` → [`config/read` for a
//! non-isolated resume] → `thread/start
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

mod decision;
mod handshake;
mod items;
mod notifications;
mod plan;
mod pump;
mod questions;
mod rename;

pub(crate) use decision::run_plan_decision;
pub(super) use questions::{answer_frame, async_answer_request, next_async_question_rpc_id};
pub(crate) use rename::rename_codex_thread;

use handshake::{handshake_and_start, initialize_params};

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::BufReader;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex as TokioMutex;
use tokio::time::Instant;

use super::codex_read_only;
use super::qoder_session::{teardown, PROMPT_TIMEOUT, RPC_HANDSHAKE_TIMEOUT};
use super::{
    spawn_stderr_capture, BuiltCommand, EngineEvent, SendRequest, TurnCore, TurnState,
    VirtualRunGuard,
};

/// Terminal marker for a kill-interrupted turn. The driver swallows it (the
/// killed flag already said why) and lets the turn settle as an interruption,
/// the same contract as the sibling drivers.
const CANCELLED: &str = "codex turn cancelled";
const PROVIDER_MISSING: &str = "CCGUI_CODEX_PROVIDER_MISSING:";
const PROVIDER_CONFLICT: &str = "CCGUI_CODEX_PROVIDER_CONFLICT:";
const PROVIDER_CHECK_FAILED: &str = "CCGUI_CODEX_PROVIDER_CHECK_FAILED";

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

/// What a pump call is waiting for.
#[derive(Clone, Copy)]
enum Expect<'a> {
    /// The reply to the request whose id key is carried here.
    Reply(&'a str),
    /// A turn may identify itself and begin streaming before this reply.
    StartReply(&'a str),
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
            Self::Chat(core, state, view) => notifications::route(core, state, view, value),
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
    /// Turn id from the start reply or an earlier `turn/started` notification.
    turn_id: Option<String>,
    prediction_eligible: bool,
    /// The thread this run drives, set once `thread/start`/`thread/resume`
    /// answers. Sub-agents the turn spawns are threads of their own on the
    /// same app-server; see [`notifications::is_foreign_thread`].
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

fn non_blank(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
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
    crate::engine::detach_from_terminal(command);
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
    // The run id can be in use again after a cancelled reader was removed.
    // Do not release a successor's replies, close its stdin or emit stale Done.
    if let Some(entry) = core.registry.entry_for_run(
        &core.run_id,
        virtual_pid,
        state.native_session_id.as_deref(),
    ) {
        super::reader::settle_entry_cards(core, state, &entry);
    } else if core.registry.get(&core.run_id).is_some() {
        return;
    }
    // Removal without a successor must still release outstanding answers
    // and confirm the plugin's deferred terminal after process exit.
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
    let result = handshake_and_turn(
        &mut spawned.server,
        core,
        state,
        view,
        req,
        killed,
        decision,
    )
    .await;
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
    let started = handshake_and_start(
        server,
        core,
        state,
        view,
        req,
        killed,
        decision,
        PROMPT_TIMEOUT,
    )
    .await?;
    // 快速回合可能在启动回执前就已结束。两条路径都从同一组已校验的通知取归属。
    if let Some(started) = started {
        pump_turn_to_end(server, core, state, view, &started, killed).await?;
    }
    // No approval decisions can be consumed by the prediction pump.
    view.approvals.take();
    if !core.prompt_suggestions
        || !view.prediction_eligible
        || state.saw_error
        || killed.load(Ordering::SeqCst)
    {
        return Ok(());
    }
    let (Some(thread), Some(turn)) = (view.thread_id.as_deref(), view.turn_id.as_deref()) else {
        return Ok(());
    };
    if core.complete_for_prediction(state, view.last_usage.clone(), killed) {
        let text = request_prediction(
            server,
            thread,
            turn,
            killed,
            super::prompt_suggestions::enabled,
        )
        .await;
        core.dispatch_event(
            state,
            EngineEvent::PromptSuggestion {
                text,
                session_id: None,
            },
        );
    }
    Ok(())
}

/// 预测辅助阶段不授予任何权限；若服务端发来带 id 的 JSON-RPC 请求，
/// 按既有拒绝/空应答契约立即回复，避免 app-server 阻塞到预测超时。
fn settle_prediction_request(value: &Value) -> Handled {
    match (value.get("method").and_then(Value::as_str), value.get("id")) {
        (Some(method), Some(id)) if !id.is_null() => {
            notifications::decline_server_request(method, id)
        }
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
    let key = server
        .request_checked(
            "thread/prediction/request",
            json!({"threadId": thread, "sourceTurnId": turn}),
            Some(killed),
        )
        .await
        .ok()?;
    let mut result = None;
    let mut receive = |value: &Value| {
        if let Some(text) = super::prompt_suggestions::codex_result(value, thread, turn) {
            result = Some(text);
            Handled::Ignore
        } else {
            settle_prediction_request(value)
        }
    };
    match server
        .pump_to(
            "prompt prediction",
            Expect::Reply(&key),
            Some(deadline),
            killed,
            None,
            PumpTarget::Prediction(&mut receive),
        )
        .await
    {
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
        server
            .pump_to(
                "prompt prediction",
                Expect::Turn,
                Some(deadline),
                killed,
                None,
                PumpTarget::Prediction(&mut receive),
            )
            .await
            .ok()?;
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
    let key = server
        .request_checked("thread/sample", params, Some(killed))
        .await
        .ok()?;
    match server
        .pump_to(
            "prompt sample",
            Expect::Reply(&key),
            Some(deadline),
            killed,
            None,
            PumpTarget::Prediction(&mut settle_prediction_request),
        )
        .await
    {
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
    fn interrupt_target(&self) -> Option<(&str, &str)> {
        Some((&self.thread_id, self.turn_id.as_deref()?))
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

/// Reduce a failure to what the user should read: the CLI's own rpc message,
/// else its stderr tail (a crash or a rejected launch speaks there), else the
/// driver's own words.
fn terminal_message(raw: String, stderr_buf: &Mutex<String>) -> String {
    // Keep the recovery payload parseable. Config diagnostics and stderr
    // can contain literal credentials and must not travel with these errors.
    if raw.starts_with(PROVIDER_CONFLICT)
        || raw.starts_with(PROVIDER_MISSING)
        || raw == PROVIDER_CHECK_FAILED
    {
        return raw;
    }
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
mod tests;
