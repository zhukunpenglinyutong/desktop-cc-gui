//! Qoder ACP turn driver: one send = one `qodercli --acp` child speaking
//! JSON-RPC over stdio, settled like [`super::dsh_session::run_host_turn`].
//!
//! Wire (reference-verified against qodercli 1.1.28; mode handling against
//! the 1.1.79 bundle):
//! - Spawn: `--acp --permission-mode bypass_permissions`, plus `--model` and
//!   `--reasoning-effort` when the send requests them (see model_launch_args /
//!   effort_launch_args). Both are startup flags: session/set_model would
//!   restore that model's own saved effort, and session/set_config_option can
//!   be deferred while the CLI initializes its MCP servers.
//! - Handshake: initialize → session/new | session/resume (req.session_id)
//!   → session/set_mode bypassPermissions (only when not already bypass)
//!   → session/prompt. The session result's model/effort config is validated
//!   before prompting.
//! - The turn streams as session/update notifications and settles on the
//!   typed prompt response — which qodercli slips BETWEEN notifications
//!   (first user chunk → result → thought/tool/final text), so after the
//!   response lands the reader keeps draining until idle (trailing drain),
//!   or the turn loses its tail.
//! - Interrupt writes session/cancel; the CLI usually answers with a typed
//!   cancelled response within ~2s, then the child is killed.
//! - Agent-initiated requests are answered by this client: permission
//!   requests auto-allow (headless, bypassPermissions mode), fs/* is served
//!   confined to the workspace root.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(test)]
use serde_json::json;
use serde_json::Value;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex as TokioMutex;
use tokio::time::timeout;

use super::{EngineEvent, SendRequest, TurnCore, TurnState, VirtualRunGuard};

mod agent_requests;
mod framing;
mod handshake;
mod model_probe;
mod routing;
mod updates;

pub(crate) use agent_requests::*;
pub(crate) use framing::*;
use handshake::handshake_and_prompt;
pub(super) use handshake::prompt_blocks;
pub(crate) use model_probe::*;
pub(crate) use updates::*;

const ACP_PROTOCOL_VERSION: u32 = 1;
pub(crate) const RPC_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
/// session/new scans the workspace on first contact (measured 30s+ in a
/// large repo), so the setup call needs far more headroom than a plain RPC.
pub(crate) const SESSION_NEW_TIMEOUT: Duration = Duration::from_secs(90);
/// session/resume re-attaches without the workspace scan.
pub(crate) const SESSION_RESUME_TIMEOUT: Duration = Duration::from_secs(30);
/// The bypass session/set_mode request can take longer than a plain RPC while
/// the CLI starts its MCP context; a 15s handshake budget was not enough in
/// practice. It runs once per session, so give it a generous budget instead
/// of failing the turn.
const SESSION_SETTINGS_TIMEOUT: Duration = Duration::from_secs(60);
/// A prompt turn has no wall-clock cap: it ends on its own response, the
/// CLI's EOF, or the user's stop. Long agentic tasks outrun any fixed cap (a
/// 30-minute one cut them off mid-run as "timed out"), and a hung CLI is
/// still one Stop away. Shared by every ACP driver's session/prompt and the
/// codex turn (its turn/start ack and turn pump).
pub(crate) const PROMPT_TIMEOUT: Option<Duration> = None;
/// An MCP OAuth consent prompt on stdout can steal ACP stdin and leave later
/// requests undelivered. When that prompt was seen, bound the prompt wait so
/// the turn ends with a login instruction instead of staying in "响应中"
/// forever. Normal turns stay uncapped (PROMPT_TIMEOUT).
const OAUTH_LOGIN_TIMEOUT: Duration = Duration::from_secs(90);
const OAUTH_LOGIN_TIMEOUT_MESSAGE: &str = "CCGUI_QODER_MCP_LOGIN_INCOMPLETE";
const UNSUPPORTED_MODEL_ID: &str = "CCGUI_QODER_MODEL_ID_UNSUPPORTED";
/// qodercli interleaves the prompt response into the session/update stream:
/// keep reading after it until the stream goes idle, else the tail is lost.
const PROMPT_TRAILING_IDLE: Duration = Duration::from_millis(400);
const PROMPT_TRAILING_CAP: Duration = Duration::from_secs(2);
/// Grace for the typed cancelled response after session/cancel before the
/// child is killed anyway.
const CANCEL_SETTLE_TIMEOUT: Duration = Duration::from_secs(2);
/// Killed-flag poll cadence inside the read loop.
pub(crate) const KILL_POLL: Duration = Duration::from_millis(150);
const POST_TERMINAL_DRAIN: Duration = Duration::from_millis(250);
pub(crate) const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
pub(crate) const JSONRPC_INVALID_PARAMS: i64 = -32602;
pub(crate) const JSONRPC_INTERNAL_ERROR: i64 = -32603;
/// Terminal marker for a kill-interrupted request; the driver swallows it
/// via the killed flag (interrupted runs settle as normal turn ends).
pub(crate) const CANCELLED: &str = "qoder turn cancelled";

fn parse_rpc_error_message(message: &str) -> String {
    if let Some(rest) = message.strip_prefix("rpc:") {
        if let Some((_, text)) = rest.split_once(':') {
            return text.to_string();
        }
    }
    message.to_string()
}

// ==================== ACP process ====================

pub(crate) struct AcpProcess {
    /// Shared with the registry: a parked question is answered by writing
    /// this child's stdin from `answer_question`, not from the read loop.
    pub(crate) stdin: Arc<TokioMutex<Option<ChildStdin>>>,
    reader: BufReader<ChildStdout>,
    /// Partial-line bytes survive a cancelled read (KILL_POLL ticks land
    /// mid-line); read_line_capped only ever appends to it.
    line_buf: Vec<u8>,
    next_id: u64,
    workspace_root: PathBuf,
    qoder_login: QoderLoginWatch,
    #[cfg(test)]
    oauth_login_timeout: Duration,
}

#[derive(PartialEq)]
enum QoderLoginWatch {
    Inactive,
    Watching,
    NoticeSeen,
}

impl QoderLoginWatch {
    fn observe_stdout(&mut self, bytes: &[u8]) {
        if *self != Self::Watching {
            return;
        }
        // Only terminal text preceding an ACP frame can be a login notice.
        let prefix = bytes.split(|&b| b == b'{').next().unwrap_or_default();
        if is_oauth_prompt(&String::from_utf8_lossy(prefix)) {
            *self = Self::NoticeSeen;
        }
    }
}

impl AcpProcess {
    pub(crate) fn new(
        stdin: Arc<TokioMutex<Option<ChildStdin>>>,
        stdout: ChildStdout,
        workspace_root: PathBuf,
    ) -> Self {
        Self {
            stdin,
            reader: BufReader::new(stdout),
            line_buf: Vec::new(),
            next_id: 1,
            workspace_root,
            qoder_login: QoderLoginWatch::Inactive,
            #[cfg(test)]
            oauth_login_timeout: OAUTH_LOGIN_TIMEOUT,
        }
    }

    fn oauth_login_timeout(&self) -> Duration {
        #[cfg(test)]
        {
            self.oauth_login_timeout
        }
        #[cfg(not(test))]
        {
            OAUTH_LOGIN_TIMEOUT
        }
    }

    pub(crate) async fn write_line(&mut self, value: &Value) -> Result<(), String> {
        self.write_frame(value, None).await
    }

    async fn write_frame(
        &mut self,
        value: &Value,
        killed: Option<&AtomicBool>,
    ) -> Result<(), String> {
        let stopped = || killed.is_some_and(|flag| flag.load(Ordering::SeqCst));
        if stopped() {
            return Err(CANCELLED.to_string());
        }
        let bytes = encode_ndjson(value)?;
        let mut stdin = self.stdin.lock().await;
        // The answer path may have held stdin while the user pressed Stop.
        if stopped() {
            return Err(CANCELLED.to_string());
        }
        let handle = stdin
            .as_mut()
            .ok_or_else(|| "the ACP session's stdin is already closed".to_string())?;
        handle
            .write_all(&bytes)
            .await
            .map_err(|error| format!("failed to write ACP request: {error}"))?;
        handle
            .flush()
            .await
            .map_err(|error| format!("failed to flush ACP request: {error}"))?;
        Ok(())
    }

    /// One JSON-RPC request → its result, with agent-initiated requests
    /// settled inline (the ACP permission and fs surface): the qoder CLI
    /// never asks the user anything this client has to park.
    async fn request(
        &mut self,
        method: &str,
        params: Value,
        timeout_dur: impl Into<Option<Duration>>,
        killed: &AtomicBool,
        cancel_session_id: Option<&str>,
        on_update: &mut (dyn FnMut(&Value) + Send),
    ) -> Result<Value, String> {
        let workspace = self.workspace_root.clone();
        let mut router = |line: &AcpLine| match line {
            AcpLine::Notification { method, params } if method == "session/update" => {
                on_update(params);
                None
            }
            AcpLine::AgentRequest { id, method, params } => {
                Some(answer_agent_request(&workspace, id, method, params))
            }
            _ => None,
        };
        self.routed(
            method,
            params,
            timeout_dur,
            killed,
            cancel_session_id,
            &mut router,
        )
        .await
    }

    async fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        self.write_line(&jsonrpc_notification(method, params)).await
    }
}

/// The CLI's MCP OAuth consent prompt. qodercli prints it to stdout without a
/// newline; the same prompt can steal ACP stdin with its readline.
fn is_oauth_prompt(line: &str) -> bool {
    line.contains("Opening authentication page in your browser")
        || line.contains("Do you want to continue? [Y/n]")
}

fn is_session_progress(line: &AcpLine, session_id: &str) -> bool {
    if let AcpLine::AgentRequest { method, params, .. } = line {
        return matches!(
            method.as_str(),
            "session/request_permission" | "fs/read_text_file" | "fs/write_text_file"
        ) && params["sessionId"].as_str() == Some(session_id);
    }
    let AcpLine::Notification { method, params } = line else {
        return false;
    };
    if method != "session/update" || params["sessionId"].as_str() != Some(session_id) {
        return false;
    }
    let update = params.get("update").unwrap_or(params);
    matches!(
        update.get("sessionUpdate").and_then(Value::as_str),
        Some(
            "user_message_chunk"
                | "agent_message_chunk"
                | "agent_thought_chunk"
                | "tool_call"
                | "tool_call_update"
                | "plan"
        )
    )
}

/// One stdout line as JSON. A CLI prompt printed without a newline (qodercli's
/// MCP OAuth "Do you want to continue? [Y/n]:") glues the next JSON-RPC message
/// onto its line, so a line that fails whole is retried from that message.
fn parse_jsonrpc_line(line: &str) -> Option<Value> {
    serde_json::from_str(line).ok().or_else(|| {
        let start = line.find(r#"{"jsonrpc""#).filter(|start| *start > 0)?;
        serde_json::from_str(&line[start..]).ok()
    })
}

pub(crate) struct SpawnedAcp {
    pub(crate) child: Child,
    pub(crate) acp: AcpProcess,
    pub(crate) stderr_buf: Arc<Mutex<String>>,
    /// Kill-on-close job guard (Windows): drops after teardown, sweeping any
    /// grandchild the CLI orphaned before `taskkill /T` could see a tree.
    #[cfg(windows)]
    pub(crate) _tree_guard: Option<Arc<super::job::KillOnCloseJob>>,
}

/// Spawn a prepared ACP command as this driver's own child: piped stdio, own
/// process group (so teardown sweeps the tree), and a drop backstop — a
/// dropped driver future must never orphan the CLI.
pub(crate) fn spawn_piped_acp(
    command: &mut Command,
    label: &str,
    workspace: &Path,
) -> Result<SpawnedAcp, String> {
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
    let mut child = command
        .spawn()
        .map_err(|error| format!("failed to spawn {label}: {error}"))?;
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
    Ok(SpawnedAcp {
        child,
        acp: AcpProcess::new(
            Arc::new(TokioMutex::new(Some(stdin))),
            stdout,
            workspace.to_path_buf(),
        ),
        stderr_buf: super::spawn_stderr_capture(stderr),
        #[cfg(windows)]
        _tree_guard: tree_guard,
    })
}

/// Start every session in bypass mode via the documented startup flag
/// (accepted by 1.1.28 through 1.1.79): qodercli 1.1.78/1.1.79 map the ACP
/// `bypassPermissions` mode to their internal `yolo` id, which their own
/// set_permission_mode then rejects ("unknown permission_mode: yolo"), so
/// session/set_mode can no longer switch into bypass after the fact.
const ACP_LAUNCH_ARGS: [&str; 3] = ["--acp", "--permission-mode", "bypass_permissions"];

/// qodercli accepts these effort ids; `ultra` is a UI-only level mapped to
/// the CLI's highest (`max`). Unknown values are not put on the command line
/// (the CLI exits with `Invalid reasoning effort` on them).
fn normalized_effort(effort: Option<&str>) -> Option<&'static str> {
    let effort = effort.map(str::trim).filter(|value| !value.is_empty())?;
    match effort.to_ascii_lowercase().as_str() {
        "ultra" | "max" => Some("max"),
        "high" => Some("high"),
        "medium" => Some("medium"),
        "low" => Some("low"),
        "xhigh" => Some("xhigh"),
        "auto" => Some("auto"),
        "none" | "off" | "disabled" => Some("none"),
        _ => None,
    }
}

fn effort_launch_args(effort: Option<&str>) -> Vec<&'static str> {
    normalized_effort(effort)
        .map(|effort| vec!["--reasoning-effort", effort])
        .unwrap_or_default()
}

/// Put the model on the command line too, so `--reasoning-effort` applies to
/// the model that answers. Switching models via session/set_model afterwards
/// would restore that model's own saved effort instead.
fn model_launch_args(model: Option<&str>) -> Vec<&str> {
    model
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|model| vec!["--model", model])
        .unwrap_or_default()
}

/// Model ids are passed through `cmd /c` when the Windows CLI is a batch
/// wrapper. Reject shell syntax and controls before they become command text.
fn is_batch_model_id(model: &str) -> bool {
    model
        .chars()
        .all(|c| c.is_alphanumeric() || "._-/:@+".contains(c))
}

fn acp_command(bin: &str, extra_args: &[&str]) -> Command {
    let mut command = super::command_for_binary(bin);
    command.args(ACP_LAUNCH_ARGS).args(extra_args);
    command
}

/// The CLI stays resident after the response (ACP is a session protocol);
/// every exit path tears the tree down so no run orphans a qodercli.
pub(crate) async fn teardown(child: &mut Child) {
    if let Some(pid) = child.id() {
        super::kill_process_group(pid);
    }
    let _ = child.kill().await;
    let _ = timeout(POST_TERMINAL_DRAIN, child.wait()).await;
}

// ==================== turn driver ====================

/// Per-turn projection state.
#[derive(Default)]
struct TurnView {
    /// [Error]-prefixed chunks held back from the text stream; they become
    /// the terminal error message when the turn fails.
    pending_error_chunks: Vec<String>,
    last_usage: Option<Value>,
    /// toolCallId → tool name from tool_call starts, so the matching
    /// tool_call_update patch can find the row it belongs to.
    tool_names: HashMap<String, String>,
}

/// Most ACP drivers prefer a structured `CCGUI_*` error code, then a nonempty
/// RPC message, then stderr, then the raw transport error. Qoder keeps its own
/// held-message handling. Always redact secret-like tokens before exposing
/// diagnostics to the UI.
pub(super) fn acp_terminal_message(raw: String, stderr_buf: &Mutex<String>) -> String {
    if raw.starts_with("CCGUI_") {
        return super::reader::redact_secrets(&raw);
    }
    let bare = raw
        .strip_prefix("rpc:")
        .and_then(|rest| rest.split_once(':'))
        .map(|(_, message)| message.trim())
        .filter(|message| !message.is_empty());
    if let Some(message) = bare {
        return super::reader::redact_secrets(message);
    }
    let stderr_tail = stderr_buf
        .lock()
        .map(|tail| tail.trim().to_string())
        .unwrap_or_default();
    if !stderr_tail.is_empty() {
        return super::reader::redact_secrets(&stderr_tail);
    }
    super::reader::redact_secrets(&raw)
}

/// Called after any pending cards are settled, before registry cleanup.
/// Interrupts commit partial output without reporting an error or usage.
pub(super) fn finish_acp_turn(
    core: &TurnCore,
    state: &mut TurnState,
    killed: &AtomicBool,
    result: Result<(), String>,
    last_usage: Option<Value>,
) {
    if let Err(error) = result {
        if !killed.load(Ordering::SeqCst) {
            core.dispatch_event(
                state,
                EngineEvent::Error(super::reader::redact_secrets(&error)),
            );
        }
    }
    if !state.saw_done && !state.saw_error {
        let usage = if killed.load(Ordering::SeqCst) {
            None
        } else {
            last_usage
        };
        let session_id = state.native_session_id.clone();
        core.dispatch_event(state, EngineEvent::Done { session_id, usage });
    }
}

/// Drive one send as a qoder ACP turn. Mirrors run_host_turn's settle
/// contract: dispatch events until a terminal done/error, then drain this
/// run's registry entries. Transport/rpc failures surface as
/// EngineEvent::Error — except on interrupt, which commits partial output
/// as a normal turn end (the same contract as the SIGKILL'd process path).
pub(crate) async fn run_acp_turn(
    core: TurnCore,
    req: SendRequest,
    bin: String,
    killed: Arc<AtomicBool>,
    virtual_pid: u32,
) {
    let mut state = TurnState::new(req.session_id.clone());
    let mut view = TurnView::default();
    let preassigned_session_id = req.session_id.clone();
    // Abort-safe backstop: the by-name removals below only run when the task
    // finishes normally. An abort or a panic would otherwise leave this run's
    // keys pinning a concurrency slot until app exit.
    let _registry_guard =
        VirtualRunGuard::new(Arc::clone(&core.registry), core.run_id.clone(), virtual_pid);
    let result = turn_inner(&core, &mut state, &mut view, &req, &bin, &killed).await;
    finish_acp_turn(&core, &mut state, &killed, result, view.last_usage);
    core.registry.remove_if_pid(&core.run_id, virtual_pid);
    // Clean up both the native session id (if the engine reported one) and
    // the preassigned session id (if we resumed an existing conversation).
    // A resumed session was keyed at spawn under req.session_id, so we must
    // remove that alias even if the native id differs or never arrived.
    if let Some(session_id) = state.native_session_id.clone() {
        core.registry.remove_if_pid(&session_id, virtual_pid);
    }
    if let Some(session_id) = preassigned_session_id {
        core.registry.remove_if_pid(&session_id, virtual_pid);
    }
    core.sink.flush();
}

async fn turn_inner(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    req: &SendRequest,
    bin: &str,
    killed: &Arc<AtomicBool>,
) -> Result<(), String> {
    if super::qoder::is_qoder_ide_launcher_bin(bin) {
        return Err(
            "qoderBin must point to qodercli, not the Qoder IDE launcher (`qoder`)".to_string(),
        );
    }
    let mut command = acp_command(bin, &[]);
    let requested_model = req.model.as_deref().map(str::trim);
    if cfg!(windows)
        && command.as_std().get_program() == "cmd"
        && requested_model.is_some_and(|model| !is_batch_model_id(model))
    {
        return Err(UNSUPPORTED_MODEL_ID.to_string());
    }
    command
        .args(model_launch_args(requested_model))
        .args(effort_launch_args(req.effort.as_deref()));
    let mut spawned = spawn_piped_acp(&mut command, bin, &req.workspace)?;
    spawned.acp.qoder_login = QoderLoginWatch::Watching;
    let result = handshake_and_prompt(&mut spawned.acp, core, state, view, req, killed).await;
    teardown(&mut spawned.child).await;
    match result {
        Ok(()) => Ok(()),
        Err(error) => Err(terminal_message(error, view, &spawned.stderr_buf)),
    }
}

/// Terminal message precedence (reference-proven): held-back [Error] chunks
/// → the rpc error's message part → the stderr tail → the raw error.
fn terminal_message(raw: String, view: &TurnView, stderr_buf: &Arc<Mutex<String>>) -> String {
    if !view.pending_error_chunks.is_empty() {
        return view.pending_error_chunks.join("\n");
    }
    let parsed = parse_rpc_error_message(&raw);
    if !parsed.trim().is_empty() {
        return parsed;
    }
    let stderr_tail = stderr_buf
        .lock()
        .map(|tail| tail.trim().to_string())
        .unwrap_or_default();
    if !stderr_tail.is_empty() {
        stderr_tail
    } else {
        raw
    }
}

#[cfg(test)]
mod tests;
