//! Single-instance long-lived `omp --mode acp` daemon manager and turn driver.
//!
//! Instead of spawning a fresh `omp.exe` per send (paying a 5-20s native
//! addon + CLI + model registry + MCP cold start each time) or parking a
//! single-session `rpc-ui` process that breaks on every new chat, session
//! switch, or model switch, one host-owned `omp --mode acp` process serves
//! concurrent sessions across all local workspaces:
//! - `initialize` runs once per daemon lifetime (~1.4s on idle host).
//! - `session/new` / `session/resume` creates or attaches a session inside the
//!   running daemon (`resume` skips history replay; already-loaded sessions
//!   return immediately).
//! - `session/set_config_option` switches `model` and `thinking` in-place
//!   (~60-350ms) without respawning.
//! - `session/prompt` runs turns concurrently across distinct sessions; Stop
//!   sends `session/cancel` for only that session without tearing down the
//!   daemon or sibling turns.
//! - `session/close` releases per-session memory when a tab closes or before
//!   reloading an externally edited session file.
//! - Config/env drift (`models.yml`, `config.yml`, `settings.json`, `mcp.json`,
//!   `--auto-approve`, `--service-tier`, proxy or resolved env) rotates the
//!   daemon gracefully: the old instance enters draining state and exits once
//!   its in-flight turns settle; new sends immediately use a fresh daemon.
//! - `session/request_permission` asks become question cards unless the
//!   daemon runs with `--auto-approve` (bypass): the host never picks for the
//!   user.
//! - A daemon with no turn for [`DAEMON_IDLE_EXIT`] exits; the next send or
//!   prewarm starts a fresh one.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use serde_json::{json, Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::{mpsc, oneshot, Mutex as TokioMutex};
use tokio::time::timeout;

use crate::engine::pi_family::omp_acp::{
    elicitation_form_declared, extract_session_id, finalize_turn_usage, handle_session_update,
    omp_initialize_params, session_dir_name, TurnView,
};
use crate::engine::pi_family::CONFIRM_YES_LABEL;
use crate::engine::qoder_session::{
    acp_terminal_message as terminal_message, answer_agent_request, encode_ndjson,
    jsonrpc_error_response, jsonrpc_id_key, jsonrpc_notification, jsonrpc_request,
    jsonrpc_result_response, parse_acp_line, prompt_blocks, AcpLine, AcpRpcError,
    JSONRPC_INTERNAL_ERROR, KILL_POLL, SESSION_NEW_TIMEOUT,
};
use crate::engine::{
    command_for_binary, kill_process_group, spawn_stderr_capture, EngineEvent, SendRequest,
    TurnCore, TurnState, VirtualRunGuard,
};

mod client;
mod config;
mod pool;
mod questions;
mod rpc;
mod session;
mod turn;

use config::*;
pub(crate) use questions::{answer_frame, permission_answer_frame};
use questions::{elicitation_to_question, permission_cancelled, permission_to_question};
use rpc::run_daemon_reader;
use session::qualified_model;
#[cfg(test)]
use session::{append_model_change, missing_restore_model, resolve_model_value};
pub(crate) use turn::run_daemon_turn;

#[cfg(test)]
mod edit_release_tests;
#[cfg(test)]
mod regression;
#[cfg(test)]
mod stamp_tests;
#[cfg(test)]
mod tests;

const DAEMON_INIT_TIMEOUT: Duration = Duration::from_secs(45);
const SESSION_RESUME_TIMEOUT: Duration = Duration::from_secs(45);
const CONFIG_OPTION_TIMEOUT: Duration = Duration::from_secs(20);
const SESSION_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
const CANCEL_SETTLE_TIMEOUT: Duration = Duration::from_secs(2);
const ELICITATION_METHOD: &str = "elicitation/create";
const PERMISSION_METHOD: &str = "session/request_permission";
/// How long a send waits for the same session's cancelled prompt to end
/// before refusing with an explicit error.
const PREVIOUS_TURN_SETTLE_TIMEOUT: Duration = Duration::from_secs(15);
/// Upper bound on watching a prompt whose cancel OMP has not confirmed.
const CANCELLED_PROMPT_WATCH: Duration = Duration::from_secs(120);
/// OMP appends the aborted assistant line ~1 ms after it answers a cancel:
/// how long a Stop's re-stamp waits for that line, and how often it looks.
const CANCELLED_TRANSCRIPT_SETTLE: Duration = Duration::from_millis(1500);
const TRANSCRIPT_POLL: Duration = Duration::from_millis(20);
const DAEMON_IDLE_EXIT: Duration = Duration::from_secs(2 * 60 * 60);
const IDLE_CHECK_INTERVAL: Duration = Duration::from_secs(60);
const EXTERNAL_FILE_MODIFIED_ERR: &str =
    "该 OMP 会话文件已被外部修改，请稍后重试以重新加载磁盘上的最新会话";
const PROXY_ENV_KEYS: [&str; 8] = [
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
];

const CONFIG_STAMP_FILES: [&str; 4] = ["models.yml", "config.yml", "settings.json", "mcp.json"];

/// Content digest of a config file, ignoring trailing ASCII whitespace.
///
/// OMP rewrites `models.yml` from its model registry and appends a trailing
/// blank line each time. A size+mtime fingerprint therefore changes on every
/// run, which rotated the daemon on every send (a self-sustaining cold-start
/// loop). Hashing the trimmed content keeps real user edits detectable while
/// identical rewrites stay stable.
type FileStamp = [u8; 32];

/// Size + mtime for a session transcript: cheap, and transcripts can be far
/// too large to hash on every send.
type SessionFileStamp = (u64, Option<SystemTime>);

/// Eligibility gate: normal local OMP sends run on the shared ACP daemon.
/// `--extension` is a process flag. A workspace mount must run the prepared
/// rpc-ui command in its own process, even if ACP already prewarmed the session.
/// Plan approval keeps its isolated ACP transport.
///
/// Note: on-demand MCP (`mcp_launch_modes`) is handled directly inside the ACP
/// daemon by wrapping stdio `mcpServers` with `--mcp-lazy --`, so it does NOT
/// inject workspace `.omp/mcp.json` or disqualify the daemon.
pub(crate) fn should_use_daemon(engine: &str, req: &SendRequest, wsl: bool) -> bool {
    engine == "omp"
        && !wsl
        && !req.workspace_extensions
        && !super::pi_family::acp_plan_requested(req)
        && req.computer_use != Some(true)
        && req.memory_bot.is_none()
        && req.allowed_tools.is_none()
        && !req.no_tools
}
/// Launch specification & fingerprint for an `omp --mode acp` daemon instance.
/// Any change here triggers graceful rotation (draining old daemon, spawning
/// a fresh one for new sends).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OmpDaemonSpec {
    pub(crate) bin: String,
    pub(crate) auto_approve: bool,
    pub(crate) service_tier: Option<String>,
    pub(crate) extra_env: BTreeMap<String, String>,
    pub(crate) search_path: Option<OsString>,
    pub(crate) proxy_env: BTreeMap<String, String>,
    pub(crate) config_stamps: Vec<Option<FileStamp>>,
    pub(crate) omp_on_demand_servers: Vec<String>,
}

impl OmpDaemonSpec {
    pub(crate) fn from_launch(
        bin: String,
        req: &SendRequest,
        command: &tokio::process::Command,
        search_path: Option<OsString>,
    ) -> Result<Self, String> {
        let auto_approve = req.permission.as_deref() == Some("bypass");
        let service_tier = crate::engine::pi_family::omp_service_tier(req)?.map(str::to_string);
        let mut extra_env = BTreeMap::new();
        for (key, value) in command.as_std().get_envs() {
            let Some(key_str) = key.to_str() else {
                continue;
            };
            if key_str == "CCGUI_SERVED_MODEL_FILE" {
                continue;
            }
            if let Some(val) = value.and_then(|v| v.to_str()) {
                extra_env.insert(key_str.to_string(), val.to_string());
            }
        }
        Ok(Self {
            bin,
            auto_approve,
            service_tier,
            extra_env,
            search_path,
            proxy_env: current_proxy_env(),
            config_stamps: omp_config_stamps(),
            omp_on_demand_servers: omp_user_on_demand_names(),
        })
    }
}

// ==================== Daemon state & lifecycle ====================

#[derive(Default)]
struct DaemonHolder {
    current: Option<Arc<OmpDaemonClient>>,
    draining: Vec<Arc<OmpDaemonClient>>,
}

/// Host-wide state for the managed single-instance `omp --mode acp` daemon.
#[derive(Default)]
pub struct OmpDaemonState {
    holder: Mutex<DaemonHolder>,
    /// Serializes spawn/rotation so concurrent sends or prewarms share one
    /// daemon cold start. Never held while running turns or session RPCs.
    ensure: TokioMutex<()>,
    /// Sessions whose transcript is open for editing: background prewarm skips
    /// them so the daemon never re-caches the pre-edit tree underneath the
    /// editor. Cleared on save, explicit close, or the next real user send.
    editing_sessions: Mutex<HashSet<String>>,
    /// One entry per pending resume, including time spent preparing the launch.
    pending_prewarms: Mutex<Vec<Arc<str>>>,
}

pub(crate) struct PrewarmTicket<'a> {
    pending: &'a Mutex<Vec<Arc<str>>>,
    session: Arc<str>,
}

impl PrewarmTicket<'_> {
    fn cancelled(&self) -> bool {
        !lock_unpoisoned(self.pending)
            .iter()
            .any(|id| Arc::ptr_eq(id, &self.session))
    }
}

impl Drop for PrewarmTicket<'_> {
    fn drop(&mut self) {
        lock_unpoisoned(self.pending).retain(|id| !Arc::ptr_eq(id, &self.session));
    }
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ==================== Multiplexed ACP daemon client ====================

enum DaemonSessionEvent {
    Answer {
        run_id: String,
        request_id: String,
        frame: Value,
        answered: bool,
        reply: oneshot::Sender<Result<(), String>>,
    },
    Update(Value),
    AgentRequest {
        id: Value,
        method: String,
        params: Value,
    },
}

#[derive(Clone, Debug)]
struct LoadedSessionMeta {
    workspace: PathBuf,
    current_model: Option<String>,
    current_effort: Option<String>,
    available_models: Vec<String>,
    session_file: Option<PathBuf>,
    session_file_stamp: Option<SessionFileStamp>,
}

static NEXT_DAEMON_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) struct OmpDaemonClient {
    daemon_id: u64,
    spec: OmpDaemonSpec,
    stdin: Arc<TokioMutex<Option<ChildStdin>>>,
    child: Mutex<Option<Child>>,
    pid: u32,
    #[cfg(windows)]
    tree_guard: Mutex<Option<Arc<crate::engine::job::KillOnCloseJob>>>,
    stderr_buf: Arc<Mutex<String>>,
    next_id: AtomicU64,
    pending_rpcs: Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value, AcpRpcError>>>>>,
    active_turns: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<DaemonSessionEvent>>>>,
    loaded_sessions: Mutex<HashMap<String, LoadedSessionMeta>>,
    /// Per-session setup lock so concurrent prewarm + send on the same session
    /// share one `session/resume` instead of duplicating it.
    setup_locks: Mutex<HashMap<String, Arc<TokioMutex<()>>>>,
    active_turn_count: AtomicUsize,
    draining: AtomicBool,
    alive: Arc<AtomicBool>,
    reader_abort: Mutex<Option<tokio::task::AbortHandle>>,
    /// Sessions whose cancelled prompt OMP has not confirmed yet; they count
    /// as busy until it lands (see `watch_cancelled_prompt`).
    settling: Mutex<HashSet<String>>,
    /// Last time a caller used this daemon; drives the idle exit.
    last_activity: Mutex<std::time::Instant>,
}

/// Pin the daemon while still under the holder lock (or before publishing a
/// new one). Session setup and final question cleanup also need a live client,
/// even though there is no active prompt route during those phases.
struct DaemonLease {
    client: Arc<OmpDaemonClient>,
}

impl DaemonLease {
    fn new(client: &Arc<OmpDaemonClient>) -> Self {
        client.active_turn_count.fetch_add(1, Ordering::SeqCst);
        Self { client: Arc::clone(client) }
    }
}

impl Drop for DaemonLease {
    fn drop(&mut self) {
        self.client.touch();
        self.client.active_turn_count.fetch_sub(1, Ordering::SeqCst);
        self.client.shutdown_if_drained();
    }
}

/// Only the prompt loop owns the session's answer route.
struct ActiveTurnGuard {
    client: Arc<OmpDaemonClient>,
    session_id: String,
}

impl Drop for ActiveTurnGuard {
    fn drop(&mut self) {
        lock_unpoisoned(&self.client.active_turns).remove(&self.session_id);
    }
}
