mod acp_turn;
mod activity;
pub mod agy;
pub mod claude;
mod claude_channel;
mod launch_signature;

/// Claude 渠道下的实际模型名（opus/sonnet/haiku/fable 别名 → 渠道的槽位模型，
/// `default` → 渠道默认）。后台复盘直接对渠道发 HTTP，需要和 spawn 用同一份
/// 解析结果，否则会话里正常的别名到了复盘调用就成了未知模型。
pub(crate) fn resolve_claude_channel_model(
    selected: Option<&str>,
    provider: &serde_json::Value,
    env: &std::collections::HashMap<String, String>,
) -> Option<String> {
    claude_channel::resolve_model(selected, Some(provider), env)
}
pub mod codebuddy;
pub mod codex;
mod codex_app;
mod codex_approval;
mod codex_provider_env;
mod codex_read_only;
pub(crate) mod codex_usage;
pub mod dsh;
mod dsh_images;
mod dsh_session;
mod events;
pub mod fork;
mod fork_dsh;
pub mod grok;
mod grok_acp;
pub mod images;
#[cfg(windows)]
pub(crate) mod job;
pub mod kimi;
mod kimi_acp;
pub mod minimax;
mod minimax_acp;
pub mod models;
pub mod omp_daemon;
pub mod opencode;
pub mod opencode_server;
mod opencode_session;
pub mod pi_family;
pub mod pi_family_auth;
mod pi_family_env;
pub mod plan_review;
pub mod qoder;
mod qoder_session;
mod reader;
mod registry;
pub mod resolve;
mod shell_env;
mod usage;
pub mod wsl_transport;

pub(crate) use codex_app::rename_codex_thread;
pub(crate) use resolve::command_for_binary;

// Event types and tool-call/todo payload helpers (events.rs).
pub(crate) use events::{
    assistant_message, parse_todo_args, parse_todo_result, parse_tool_args_value, push_session_id,
    safe_prompt_arg, tool_call_identity, tool_call_message, tool_call_message_with_id,
    tool_call_patch_with_id, tool_path_arg, tool_result_patch, tool_result_patch_with_id,
    tool_settled,
};
pub use events::{EngineEvent, TodoItem, TodosPayload};
pub use plan_review::{PlanApproval, PlanReview, PlanReviewKind};
// Live child-process registry (registry.rs).
pub(crate) use registry::{kill_process_group, next_virtual_pid};
pub use registry::{ChildEntry, ProcessRegistry};
// Stdout reader / per-turn streaming plumbing (reader.rs).
pub use reader::sweep_staging_dirs;
pub(crate) use reader::{
    cleanup_staged_files, read_line_capped, run_process_reader, spawn_stderr_capture,
    spawn_stdin_writer, LineRead, RunContext, TurnCore, TurnState, VirtualRunGuard, MAX_LINE_BYTES,
};

use crate::event_sink;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::process::Command;
use tokio::sync::Mutex as TokioMutex;

mod agent_send;
mod discovery;
mod launch;
mod plan_reply;
mod question_reply;
mod send;

pub(crate) use agent_send::{mission_agent_send, plugin_agent_send, translate_text_send};
pub use discovery::engine_by_id;
use discovery::list_engines_blocking;
pub(crate) use discovery::{codex_home, engine_bin, engine_home};
use launch::{omp_workspace_extensions_for_launch, prepare_launch, Launch, LaunchPurpose};
use send::{codex_home_for_command, send_message_inner_with_sink};

#[cfg(test)]
use agent_send::plugin_agent_tools;
#[cfg(test)]
use discovery::resolved_engine_bin;
#[cfg(test)]
use launch::{ensure_plan_approval, honors_native_compact, workspace_extensions_for_launch};
#[cfg(test)]
use send::{deliver_to_idle_followup, reserve_chat_run, rollout_budget_session};

/// CLI binary name behind an engine id, when they differ: qoder's engine ids
/// name the product/distribution, but only the `qodercli*` binaries speak
/// ACP (the `qoder` binary is the IDE launcher and is rejected at spawn).
pub(crate) fn cli_binary_name(engine_id: &str) -> &str {
    match engine_id {
        "qoder" => qoder::QoderDistribution::Global.cli_name(),
        "qoder-cn" => qoder::QoderDistribution::Cn.cli_name(),
        // MiniMax Code ships its CLI under the product-independent `mcode`
        // command, not the engine id.
        "minimax" => "mcode",
        _ => engine_id,
    }
}

/// Windows pops a visible console window for every console-subsystem child a
/// GUI process spawns (engine CLIs are node/.cmd shims, so every probe and
/// run flashes one). Suppress it — the child's stdio is piped, the console
/// would be useless anyway.
#[cfg(windows)]
pub(crate) fn hide_console(command: &mut Command) {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PromptPlacement {
    SystemTail,
    RequestTail,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptContribution {
    pub id: String,
    pub content: String,
    pub placement: PromptPlacement,
    pub visibility: String,
    pub persistence: String,
}

fn effective_prompt(prompt: &str, contributions: Vec<PromptContribution>) -> String {
    let mut effective = prompt.to_string();
    for (placement, label) in [
        (PromptPlacement::SystemTail, "system-tail"),
        (PromptPlacement::RequestTail, "request-tail"),
    ] {
        for contribution in contributions.iter().filter(|contribution| {
            matches!(
                (&contribution.placement, &placement),
                (PromptPlacement::SystemTail, PromptPlacement::SystemTail)
                    | (PromptPlacement::RequestTail, PromptPlacement::RequestTail)
            )
        }) {
            if contribution.visibility != "internal" || contribution.content.trim().is_empty() {
                continue;
            }
            effective.push_str("\n\n[CCGUI internal ");
            effective.push_str(label);
            effective.push_str("]\n");
            effective.push_str(&contribution.content);
        }
    }
    effective
}

#[derive(Clone)]
#[cfg_attr(test, derive(Default))]
pub struct SendRequest {
    pub session_id: Option<String>,
    pub workspace: PathBuf,
    /// The engine process runs inside the registered WSL distro, via SSH.
    pub wsl: bool,
    pub prompt: String,
    pub prompt_contributions: Vec<PromptContribution>,
    /// True only for ccgui's intercepted `/compact`; a user-defined catalog
    /// command with the same text remains an ordinary CLI prompt.
    pub native_compact: bool,
    pub images: Vec<String>,
    pub model: Option<String>,
    /// Reasoning effort ("low" | "medium" | "high" | "xhigh" | "max" | "ultra"); engines without an
    /// effort knob ignore it. Engines that accept a level pass the requested string through.
    pub effort: Option<String>,
    /// OpenAI service tier override (OMP `--service-tier` / Codex `-c service_tier`),
    /// independent of reasoning effort.
    pub service_tier: Option<String>,
    /// Permission mode ("auto" | "manual" | "plan" | "bypass"); each engine
    /// resolves it against the modes it can actually honor at spawn (see
    /// `Engine::resolve_permission`).
    pub permission: Option<String>,
    /// User-granted extra directories (db `granted_roots`); claude launches
    /// pass them as `--add-dir` so reads outside the workspace stop hitting
    /// headless permission denials. Engines without an equivalent flag
    /// ignore them.
    pub additional_dirs: Vec<String>,
    /// Session-scoped channel id. Official / empty injects nothing; spawn
    /// falls back to the engine's `current` when this is None.
    pub provider_id: Option<String>,
    /// Computer use: expose the app's screenshot/input driver to the agent
    /// as an MCP server (see computer_use.rs). Engines without an
    /// MCP-config launch flag ignore it.
    pub computer_use: Option<bool>,
    /// 记忆：把 `memory` MCP 工具（memory/mcp.rs）挂给本次会话，并绑定到这
    /// 个 Bot 的账本。只在选中的 Bot 开启记忆、且引擎能挂 MCP 时由发送路径
    /// 传入；引擎不能兑现时 prepare_launch 过滤掉（提示词里的记忆区块仍然
    /// 注入，只是模型拿不到写入工具）。
    pub memory_bot: Option<String>,
    /// 逐次调用的工具白名单（任务工作台只读节点）：引擎必须真正把它兑现
    /// 为运行时约束，否则 prepare_launch 直接拒绝——不允许用节点名假装。
    pub allowed_tools: Option<Vec<String>>,
    /// 纯文本轮次（插件介绍翻译，translate.rs）：不给模型任何工具、不挂
    /// MCP、不加载扩展。输入是不可信的第三方文本，必须真正零工具；引擎
    /// 不能兑现（`Engine::supports_no_tools`）时 prepare_launch 直接拒绝。
    pub no_tools: bool,
    /// Load project-local `.pi` extensions/resources for `pi` (`--approve`) or
    /// `omp` (`-e <workspace>/.pi/extensions`). Ignored when `no_tools` or
    /// `allowed_tools` restricts extensions.
    pub workspace_extensions: bool,
}
pub struct BuiltCommand {
    pub command: Command,
    /// Written to stdin after spawn; stdin is then closed.
    pub stdin_payload: Option<String>,
    /// Keep the child's stdin open after the payload instead of closing it:
    /// claude answers control-protocol requests (permission asks, the
    /// AskUserQuestion dialog) on the same pipe via `control_response` lines.
    pub keep_stdin_open: bool,
    /// Private staging files/directories to remove once the process exits.
    pub cleanup_files: Vec<PathBuf>,
    /// omp computer-use injection into the workspace's `.omp/mcp.json`;
    /// restored once the process exits (same funnel as cleanup_files).
    pub mcp_restore: Option<crate::computer_use::McpRestore>,
    /// Session id assigned before spawn (grok `-s <uuid>`).
    pub preassigned_session_id: Option<String>,
}
/// Which transport one send uses. On `Own` the app spawns no engine child:
/// the host driver task owns the process (or the connection) and settles the
/// turn itself.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    /// The app spawns the CLI and reads its stdout.
    Child,
    /// The engine drives its own transport (host session, ACP, app-server).
    Own,
}

pub trait Engine: Send + Sync {
    fn id(&self) -> &'static str;
    fn build_command(&self, req: &SendRequest, bin: &str) -> Result<BuiltCommand, String>;
    /// The command a host-transport driver spawns, for engines whose `Own`
    /// transport is a process of their own (codex app-server, grok ACP). The
    /// driver spawns it verbatim, so channel flags/env land here exactly as
    /// they do for a child command.
    ///
    /// Default: the placeholder a driver that spawns no local child (qoder,
    /// dsh, opencode) never touches.
    fn host_command(&self, _req: &SendRequest, _bin: &str) -> Result<BuiltCommand, String> {
        Ok(BuiltCommand {
            command: Command::new("unused-virtual-engine"),
            stdin_payload: None,
            keep_stdin_open: false,
            cleanup_files: Vec::new(),
            mcp_restore: None,
            preassigned_session_id: None,
        })
    }
    /// Parse one NDJSON stdout line into zero or more events.
    fn parse_line(&self, line: &str, out: &mut Vec<EngineEvent>);
    /// Attach this run's served-model sidecar before the reader starts.
    /// Engines whose injected extension records the provider's own `model`
    /// read it back; the default is a no-op.
    fn set_served_models_file(&self, _path: &std::path::Path) {}
    /// True when this run's stream can report what served it (`Served`).
    /// The response check keeps its badge while that report is pending;
    /// a run that can never report shows nothing until evidence arrives,
    /// instead of an "unreported" badge on every turn.
    fn reports_served(&self) -> bool {
        false
    }
    /// True when the engine drives its own transport (e.g. a host WS session)
    /// instead of spawning a child process. send_message routes these to a
    /// virtual run: no spawn, no pid — the registry entry carries only the
    /// abort handle, and the transport task settles the turn itself.
    fn drives_own_transport(&self) -> bool {
        false
    }
    /// Transport for one send. Default: an engine that drives its own
    /// transport keeps it for every workspace, so a WSL one has to be
    /// rejected — the driver spawns locally and its session has no remote
    /// path. codex and grok override this: their native harness protocol
    /// carries the question channel for a local workspace, while a remote one
    /// keeps today's one-shot CLI child, which the ssh wrapper owns.
    fn transport_for(&self, _wsl: bool) -> Transport {
        if self.drives_own_transport() {
            Transport::Own
        } else {
            Transport::Child
        }
    }
    /// Whether this engine accepts image attachments.
    fn supports_images(&self) -> bool;
    /// Whether the engine can hand the agent the app's computer-use driver
    /// (requires an MCP-server launch flag the CLI honors).
    fn supports_computer_use(&self) -> bool {
        false
    }
    /// Whether the engine can mount the app's per-bot `memory` MCP server for
    /// one launch. Same mechanism as computer use; a false answer means the
    /// prompt block still carries MEMORY/USER but no tool claims to write.
    fn supports_memory(&self) -> bool {
        false
    }
    /// Mount the user's「按需启动」MCP entries for this launch: re-point each
    /// winning definition at `--mcp-lazy` through the engine's own per-launch
    /// channel (see mcp/launch.rs). Default: no channel, nothing to do.
    fn mount_on_demand(
        &self,
        _built: &mut BuiltCommand,
        _servers: &[crate::mcp::launch::OnDemandServer],
        _workspace: &std::path::Path,
    ) -> Result<(), String> {
        Ok(())
    }
    /// Whether this engine supports reasoning effort configuration.
    fn supports_effort(&self) -> bool {
        false
    }
    /// Whether this engine can enforce a per-call tool whitelist (mission
    /// read-only nodes). Engines that return false are rejected before
    /// spawn rather than silently running without the constraint.
    fn supports_tool_constraints(&self) -> bool {
        false
    }
    /// Whether this engine can run a turn with zero tools and zero MCP
    /// servers (`SendRequest::no_tools`). Engines that return false are
    /// rejected before spawn: a text-only turn fed untrusted input must not
    /// silently fall back to the default tool set.
    fn supports_no_tools(&self) -> bool {
        false
    }
    /// Permission modes this engine can honor at spawn ("auto" | "manual" |
    /// "plan" | "bypass"). These are one-shot headless launches that cannot
    /// ask mid-turn, so most engines support only a subset; the UI greys out
    /// the rest rather than promising a mode the CLI would silently ignore.
    fn supported_permissions(&self) -> &'static [&'static str] {
        &["auto"]
    }
    /// Effective mode for one send: the requested mode when this engine
    /// supports it, otherwise the engine's first supported mode.
    fn resolve_permission(&self, requested: Option<&str>) -> &'static str {
        let supported = self.supported_permissions();
        requested
            .and_then(|mode| supported.iter().copied().find(|m| *m == mode))
            .unwrap_or(supported[0])
    }
    /// 计划预览与人工审批能力(engine/plan_review.rs)。默认 Legacy:引擎
    /// 自身的原生计划入口保持既有行为。返回 Unavailable 时,显式 plan 请求
    /// 必须在发送前受控拒绝——计划审批是用户决策,auto/bypass、静默回退
    /// 和自动批准参数都不能代替(OMP/Codex/DSH/Grok/Qoder 在各自适配器
    /// 接通前都是 Unavailable;PRD §1 原则 1/4)。
    fn plan_approval(&self) -> PlanApproval {
        PlanApproval::Legacy
    }
}
// ==================== Commands ====================

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SendResult {
    pub run_id: String,
    pub session_id: Option<String>,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineInfo {
    pub id: String,
    pub available: bool,
    /// False when the user disabled this CLI in settings; the UI hides it
    /// from pickers and history lists rather than erroring on launch.
    pub enabled: bool,
    pub supports_images: bool,
    /// Drives the composer's computer-use toggle: engines without an
    /// MCP-config launch flag cannot receive the driver.
    pub supports_computer_use: bool,
    /// Whether the engine can mount the per-bot memory tool. The send path
    /// reads it so a bot's memory guide only promises a tool that exists.
    pub supports_memory: bool,
    /// Whether this engine supports reasoning effort configuration.
    pub supports_effort: bool,
    /// Whether this engine can enforce a per-call tool whitelist (mission
    /// read-only nodes); the workbench blocks read-only nodes otherwise.
    pub supports_tool_constraints: bool,
    /// Permission modes the engine honors at spawn; drives the composer
    /// picker's disabled options.
    pub permissions: Vec<String>,
    /// 计划预览与人工审批能力(engine/plan_review.rs):typed = 审批主干已
    /// 接通;legacy = 引擎原生计划入口(不经主干);unavailable + reason =
    /// 显式计划请求将被受控拒绝,UI 不得提供可点的计划入口。
    pub plan: PlanApproval,
}
#[tauri::command]
pub async fn list_engines() -> Result<Vec<EngineInfo>, String> {
    tauri::async_runtime::spawn_blocking(list_engines_blocking)
        .await
        .map_err(|error| format!("engine detection task failed: {error}"))
}

/// Concurrent engine runs; past this the machine thrashes and the registry
/// fan-out makes interrupts unreliable anyway.
/// Counted as distinct runs (run ids), not map entries: one run is keyed
/// under both its run id and its session alias, so an entry count would
/// halve the real ceiling.
const MAX_CONCURRENT_RUNS: usize = 64;
#[tauri::command]
pub async fn send_message(
    state: tauri::State<'_, crate::AppState>,
    engine: String,
    workspace_path: String,
    session_id: Option<String>,
    prompt: String,
    prompt_contributions: Vec<PromptContribution>,
    native_compact: Option<bool>,
    image_paths: Option<Vec<String>>,
    model: Option<String>,
    effort: Option<String>,
    permission: Option<String>,
    provider_id: Option<String>,
    run_id: Option<String>,
    computer_use: Option<bool>,
    memory_bot: Option<String>,
) -> Result<SendResult, String> {
    send_message_inner(
        &state,
        engine,
        workspace_path,
        session_id,
        prompt,
        prompt_contributions,
        native_compact,
        image_paths,
        model,
        effort,
        permission,
        provider_id,
        run_id,
        computer_use,
        memory_bot,
    )
    .await
}
/// Body of the `send_message` command, taking the state directly: integration
/// tests drive the real spawn/read pipeline without a Tauri app (the mock
/// runtime links the GUI crates into the test exe, which then cannot load
/// without a comctl32 v6 manifest).
#[allow(clippy::too_many_arguments)]
pub async fn send_message_inner(
    state: &crate::AppState,
    engine: String,
    workspace_path: String,
    session_id: Option<String>,
    prompt: String,
    prompt_contributions: Vec<PromptContribution>,
    native_compact: Option<bool>,
    image_paths: Option<Vec<String>>,
    model: Option<String>,
    effort: Option<String>,
    permission: Option<String>,
    provider_id: Option<String>,
    run_id: Option<String>,
    computer_use: Option<bool>,
    memory_bot: Option<String>,
) -> Result<SendResult, String> {
    send_message_inner_with_sink(
        state,
        Arc::clone(&state.sink),
        engine,
        workspace_path,
        session_id,
        prompt,
        prompt_contributions,
        native_compact,
        image_paths,
        model,
        effort,
        permission,
        provider_id,
        run_id,
        computer_use,
        memory_bot,
        None,
        false,
    )
    .await
}

/// Pre-warm the single-instance `omp --mode acp` daemon (and optionally load
/// an existing session via `session/resume`) while the user reads or composes.
/// Never creates a user turn; safe to call on pending tabs, existing tabs, or
/// workspace switch.
#[tauri::command]
pub async fn prewarm_omp_session(
    state: tauri::State<'_, crate::AppState>,
    workspace_path: String,
    session_id: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    permission: Option<String>,
    provider_id: Option<String>,
    memory_bot: Option<String>,
) -> Result<(), String> {
    if permission.as_deref() == Some("plan")
        || memory_bot
            .as_deref()
            .is_some_and(|id| !id.trim().is_empty())
    {
        return Ok(());
    }
    // Register before checking the reservation. A concurrent isolated send
    // either sees and invalidates this ticket, or already owns the session.
    let ticket = state.omp_daemon.prewarm_ticket(session_id.as_deref());
    if session_id
        .as_deref()
        .is_some_and(|sid| state.processes.get(sid.trim()).is_some())
    {
        return Ok(());
    }
    let db = Arc::clone(&state.db);
    let prepared = tauri::async_runtime::spawn_blocking(move || -> Result<_, String> {
        // Decide once, before command construction can touch .omp/mcp.json.
        // A later settings change applies to the next real send.
        if wsl_transport::transport_for_workspace(&db, &workspace_path).is_some()
            || omp_workspace_extensions_for_launch(
                &db,
                std::path::Path::new(&workspace_path),
                false,
            )?
        {
            return Ok(None);
        }
        let mut launch = prepare_launch(
            LaunchPurpose::OmpPrewarm,
            "omp",
            &workspace_path,
            session_id,
            String::new(),
            Vec::new(),
            None,
            None,
            model,
            effort,
            permission,
            Vec::new(),
            provider_id,
            None,
            None,
            None,
            false,
            false,
        )?;
        let artifacts = send::LaunchArtifacts::take(&mut launch.built);
        Ok(Some((launch, resolve::cli_search_path(), artifacts)))
    })
    .await
    .map_err(|e| format!("prepare omp prewarm failed: {e}"))??;
    let Some((mut launch, child_search_path, artifacts)) = prepared else {
        return Ok(());
    };
    drop(artifacts);
    pi_family_env::apply(&mut launch.built.command, "omp").await;
    let spec = omp_daemon::OmpDaemonSpec::from_launch(
        launch.bin,
        &launch.req,
        &launch.built.command,
        Some(child_search_path),
    )?;
    state
        .omp_daemon
        .prewarm(&spec, &launch.req.workspace, ticket)
        .await
}

/// Close an idle OMP session inside the shared ACP daemon (e.g. tab closed)
/// to free its memory without touching the daemon or any active sibling turns.
#[tauri::command]
pub async fn close_omp_session(
    state: tauri::State<'_, crate::AppState>,
    session_id: String,
) -> Result<(), String> {
    state.omp_daemon.close_session(&session_id).await;
    Ok(())
}

#[tauri::command]
pub async fn close_idle_codebuddy(
    state: tauri::State<'_, crate::AppState>,
    session_id: String,
) -> Result<(), String> {
    state.processes.close_idle_codebuddy(&session_id);
    Ok(())
}

/// Async + spawn_blocking: the kill waits for the Windows tree walk to
/// finish (see `kill_process_group`), and a synchronous command would hold
/// that wait on the UI thread — the app would visibly hitch on every Stop.
/// Stops a run without needing an app handle, so tests with a mock runtime
/// can drive the same path.
pub async fn interrupt_run(
    state: tauri::State<'_, crate::AppState>,
    session_id: String,
) -> Result<bool, String> {
    let registry = Arc::clone(&state.processes);
    tauri::async_runtime::spawn_blocking(move || registry.kill(&session_id))
        .await
        .map_err(|e| e.to_string())
}
#[tauri::command]
pub async fn interrupt_session(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    session_id: String,
) -> Result<bool, String> {
    // A client waiting over MCP must hear "stopped", not a plain done.
    crate::mcp_server::note_interrupted(&app, &session_id);
    interrupt_run(state, session_id).await
}
/// Send a typed request to the exact Claude process that reported this task.
#[tauri::command]
pub async fn control_claude_task(
    state: tauri::State<'_, crate::AppState>,
    session_id: String,
    task_id: String,
    task_run_id: Option<String>,
    stop: bool,
    tool_use_id: Option<String>,
) -> Result<Value, String> {
    control_claude_task_in_registry(
        &state.processes, &session_id, &task_id, task_run_id.as_deref(), stop, tool_use_id.as_deref(),
    ).await
}

async fn control_claude_task_in_registry(
    registry: &ProcessRegistry,
    session_id: &str,
    task_id: &str,
    task_run_id: Option<&str>,
    stop: bool,
    tool_use_id: Option<&str>,
) -> Result<Value, String> {
    // A request may be dropped while queued on the pipe or awaiting its reply.
    struct PendingTask<'a> {
        registry: &'a ProcessRegistry,
        run: &'a str,
        id: &'a str,
        cancel_stop: bool,
    }
    impl Drop for PendingTask<'_> {
        fn drop(&mut self) {
            self.registry.remove_pending_rpc_reply(self.run, self.id);
            if self.cancel_stop {
                activity::cancel_claude_stop(self.run, self.id);
            }
        }
    }

    let entry = registry.get(session_id).ok_or("The CLI task has ended")?;
    if task_run_id.is_none() && tool_use_id.is_none()
        || [task_run_id, tool_use_id]
            .into_iter()
            .flatten()
            .any(|id| id.trim().is_empty())
    {
        return Err("The CLI task has ended".into());
    }
    let owner = activity::claude_task_owner(&entry.run_id, task_id)
        .filter(|o| {
            // A call can be reused across runs. Require the run when known,
            // and accept a call alone only for a runless owner. The pipe
            // rechecks the captured generation after waiting for stdin.
            o.task_run_id.as_deref() == task_run_id
                && tool_use_id.is_none_or(|call| o.tool_use_id.as_deref() == Some(call))
        })
        .ok_or("The CLI task has ended")?;
    let id = format!("ccgui-task-{}", uuid::Uuid::new_v4());
    let response = registry.register_pending_rpc_reply(&entry.run_id, &id)?;
    let mut pending = PendingTask {
        registry,
        run: &entry.run_id,
        id: &id,
        cancel_stop: stop,
    };
    if stop && !activity::register_claude_stop(&entry.run_id, &id, &owner) {
        return Err("The CLI task has ended".into());
    }
    let subtype = if stop { "stop_task" } else { "get_task_output" };
    let line = serde_json::json!({
        "type": "control_request",
        "request_id": id,
        "request": { "subtype": subtype, "task_id": task_id },
    })
    .to_string();
    let result = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        registry
            .write_claude_task_if_owned(session_id, &entry, &owner, line)
            .await?;
        response
            .await
            .map_err(|_| "The CLI stopped accepting task requests".to_string())?
    })
    .await
    .unwrap_or_else(|_| Err("The CLI task did not respond".into()));
    if result.is_ok() {
        pending.cancel_stop = false;
    }
    result
}

/// Which of `run_ids` the host still runs. The frontend's orphan sweep asks
/// before settling a run that went silent: a long command or a question
/// waiting on the user emits nothing, and silence alone is not a dead run.
#[tauri::command]
pub async fn live_runs(
    state: tauri::State<'_, crate::AppState>,
    run_ids: Vec<String>,
) -> Result<Vec<String>, String> {
    Ok(state.processes.live_run_ids(&run_ids))
}
/// Live activity facts for the given runs (see `engine/activity.rs`): when
/// the CLI last wrote output, whether a model response is open, which tools
/// are running and the retry history. The run-status panel polls this only
/// while it is open; runs the host no longer tracks are simply absent.
#[tauri::command]
pub async fn run_activity(run_ids: Vec<String>) -> Result<Vec<activity::RunActivity>, String> {
    Ok(activity::snapshot(&run_ids))
}
/// Answer a pending question card. Multiple transports share this command:
/// - claude / codebuddy (control protocol): the answers merge into the parked tool input
///   and ride stdin as a `control_response`.
/// - omp (rpc-ui): the parked value carries the dialog method; the answer is
///   an `extension_ui_response` frame on the CLI's stdin.
/// - dsh (host session): the parked value is an answer context (origin +
///   clientId + eventId + original request); the answer is an HTTP
///   `$events/result` outcome.
/// - grok (ACP) and codex (app-server): the parked value carries the server
///   request's JSON-RPC id — codex additionally the question-text→id map its
///   protocol answers by; the answer is the response frame on the CLI's stdin.
/// - Codex 异步提问：app-server item id 是原始 call id；回答通过 `turn/steer`
///   发送，并由正在运行的 app-server pump 确认。
/// `answers` maps each question's text to the chosen option label — an array
/// of labels for multiSelect questions. `None` means the user
/// skipped/dismissed. Accepts either the run id or the conversation session
/// id, like `interrupt_session`.
#[tauri::command]
pub async fn answer_question(
    state: tauri::State<'_, crate::AppState>,
    session_id: String,
    request_id: String,
    answers: Option<Value>,
) -> Result<(), String> {
    question_reply::answer_question(&state, session_id, request_id, answers).await
}
/// respond_plan_review 的结果:决策已生效,或冲突(当前状态原样返回,供
/// UI 呈现"已被另一窗口/新版本取代"而不是重复执行)。重复点击返回相同
/// 结果或明确冲突——PRD §4.2。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase", tag = "outcome")]
pub enum PlanRespondOutcome {
    Applied { review: PlanReview },
    Conflict { review: PlanReview },
}

/// 计划审批决策入口。前端只提交 planId + expectedRevision + decision +
/// 可选反馈;原生回复上下文从不离开后端。流程:
/// 1. expectedRevision + 状态条件原子抢占(plan_review::submit_decision),
///    决策意图先落盘;
/// 2. 按停住的原生上下文构造回复并写出——写管道失败退回待审、意图留存,
///    批准绝不显示成功;
/// 3. 原生确认后 mark_applied 落账。写成功 ≠ 远端已执行:失联只能标
///    unknown 并核对上游,本客户端保证不重复提交同一批准。
#[tauri::command]
pub async fn respond_plan_review(
    state: tauri::State<'_, crate::AppState>,
    plan_id: String,
    expected_revision: i64,
    decision: plan_review::PlanDecision,
    feedback: Option<String>,
) -> Result<PlanRespondOutcome, String> {
    plan_reply::respond(&state, plan_id, expected_revision, decision, feedback).await
}
#[tauri::command]
pub async fn list_pending_plan_reviews(
    state: tauri::State<'_, crate::AppState>,
) -> Result<Vec<PlanReview>, String> {
    plan_review::list_pending_reviews(&state.db)
}

/// 计划审批历史(重启后历史页加载):按 planId/revision 主键去重,随会话
/// 删除清理。前端 localStorage 不是审批权威。
#[tauri::command]
pub async fn list_plan_reviews(
    state: tauri::State<'_, crate::AppState>,
    engine: String,
    session_id: String,
) -> Result<Vec<PlanReview>, String> {
    plan_review::list_reviews(&state.db, &engine, &session_id)
}

/// 反馈文本注入原生回复帧:适配器在停车时把帧里需要携带用户反馈的字符串
/// 叶子写成该占位符,发送时替换(如 DSH 的 custom 字段)。无占位符的帧原样
/// 通过;无反馈时占位符替换为空对象 null 语义由适配器决定——DSH 规则是
/// 反馈答案 selected:[] + custom 文本,批准答案绝不携带 custom。
pub(crate) const PLAN_FEEDBACK_PLACEHOLDER: &str = "__CCGUI_PLAN_FEEDBACK__";

#[cfg(test)]
mod codex_home_bin_tests;
#[cfg(test)]
mod launch_tests;
#[cfg(test)]
mod native_compact_tests;
#[cfg(test)]
mod permission_tests;
#[cfg(test)]
mod plan_respond_tests;
#[cfg(test)]
mod prompt_contribution_tests;
#[cfg(test)]
mod retry_lifecycle_tests;
