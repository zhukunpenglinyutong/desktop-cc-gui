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
pub mod codex;
pub mod codebuddy;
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
pub mod wsl_transport;

pub(crate) use resolve::command_for_binary;
pub(crate) use codex_app::rename_codex_thread;

// Event types and tool-call/todo payload helpers (events.rs).
pub(crate) use events::{
    assistant_message, parse_todo_args, parse_todo_result, parse_tool_args_value, push_session_id, safe_prompt_arg,
    tool_call_identity, tool_call_message, tool_call_message_with_id, tool_call_patch_with_id,
    tool_path_arg, tool_result_patch, tool_result_patch_with_id, tool_settled,
};
pub use events::{EngineEvent, TodoItem, TodosPayload};
pub use plan_review::{PlanApproval, PlanReview, PlanReviewKind};
// Live child-process registry (registry.rs).
pub(crate) use registry::{kill_process_group, next_virtual_pid};
pub use registry::{ChildEntry, ProcessRegistry};
// Stdout reader / per-turn streaming plumbing (reader.rs).
pub use reader::sweep_staging_dirs;
pub(crate) use reader::{
    cleanup_staged_files, read_line_capped, run_process_reader,
    spawn_stderr_capture, spawn_stdin_writer,
    LineRead, RunContext, TurnCore, TurnState, VirtualRunGuard, MAX_LINE_BYTES,
};

use crate::event_sink;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::process::Command;
use tokio::sync::Mutex as TokioMutex;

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
pub struct SendRequest {
    pub session_id: Option<String>,
    pub workspace: PathBuf,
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
pub fn engine_by_id(id: &str) -> Option<Box<dyn Engine>> {
    match id {
        "claude" => Some(Box::new(claude::ClaudeEngine::new())),
        "kimi" => Some(Box::new(kimi::KimiEngine)),
        "minimax" => Some(Box::new(minimax::MiniMaxEngine)),
        "codebuddy" => Some(Box::new(codebuddy::CodeBuddyEngine::new())),
        "grok" => Some(Box::new(grok::GrokEngine)),
        "codex" => Some(Box::new(codex::CodexEngine)),
        "pi" => Some(Box::new(pi_family::pi())),
        "omp" => Some(Box::new(pi_family::omp())),
        "dsh" => Some(Box::new(dsh::DshEngine)),
        "agy" => Some(Box::new(agy::AgyEngine)),
        "opencode" => Some(Box::new(opencode::OpenCodeEngine)),
        "qoder" => Some(Box::new(qoder::QoderEngine::new(
            qoder::QoderDistribution::Global,
        ))),
        "qoder-cn" => Some(Box::new(qoder::QoderEngine::new(
            qoder::QoderDistribution::Cn,
        ))),
        _ => None,
    }
}
/// Engine home dir: `$ENV_KEY` (with `~` expansion, as the CLIs resolve it)
/// when set and non-empty, else `~/<default_dir>`.
pub(crate) fn engine_home(env_key: Option<&str>, default_dir: &str) -> PathBuf {
    if let Some(key) = env_key {
        if let Some(value) = std::env::var_os(key).filter(|v| !v.is_empty()) {
            let text = value.to_string_lossy();
            if let Ok(expanded) = crate::open_app::expand_user_path(&text) {
                return expanded;
            }
            return PathBuf::from(value);
        }
    }
    fallback_home().join(default_dir)
}
/// Codex config/session home. Settings override wins in production so CLI
/// 管理's directory is what history, official config, and `codex exec` all
/// read — not a leftover `~/.codex` default. Tests keep using `CODEX_HOME`
/// / `HOME/.codex` so HomeGuard scratch dirs stay isolated.
pub(crate) fn codex_home() -> PathBuf {
    #[cfg(not(test))]
    if let Some(path) = settings_codex_home() {
        return path;
    }
    engine_home(Some("CODEX_HOME"), ".codex")
}
#[cfg(not(test))]
fn settings_codex_home() -> Option<PathBuf> {
    let custom = crate::settings::read_settings().ok()?.codex_home?;
    let trimmed = custom.trim();
    if trimmed.is_empty() {
        return None;
    }
    crate::open_app::expand_user_path(trimmed).ok()
}
/// Home dir for the default engine path. Production uses `dirs` (Known
/// Folder API on Windows); tests steer the fallback through HOME /
/// USERPROFILE env instead, because `dirs` ignores env on Windows and would
/// scan the real profile.
fn fallback_home() -> PathBuf {
    #[cfg(test)]
    {
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(home);
        }
        #[cfg(windows)]
        if let Some(profile) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
            return PathBuf::from(profile);
        }
    }
    dirs::home_dir().unwrap_or_default()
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
fn codex_bin_from_home(settings: &crate::settings::AppSettings) -> Option<String> {
    let home = settings.codex_home.as_deref()?.trim();
    if home.is_empty() {
        return None;
    }
    let expanded = crate::open_app::expand_user_path(home).ok()?;
    let candidate = resolve::upgrade_executable_variant(expanded.join("bin").join("codex"));
    candidate
        .is_file()
        .then(|| resolve::resolve_launchable_cli_binary(&candidate.to_string_lossy()))
}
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
/// List and launch must agree even when a saved path disappeared in an upgrade.
fn resolved_engine_bin(settings: &crate::settings::AppSettings, engine_id: &str) -> Option<String> {
    if let Some(custom) = settings.bin_override(engine_id).filter(|s| !s.trim().is_empty()) {
        // Revalidate on read: settings may be edited outside the app.
        match crate::settings::validate_bin_override(custom) {
            Ok(path) => return Some(resolve::resolve_launchable_cli_binary(&path.to_string_lossy())),
            Err(reason) => eprintln!("[engine] ignoring invalid {engine_id} bin override: {reason}"),
        }
    }
    if engine_id == "codex" {
        if let Some(from_home) = codex_bin_from_home(settings) {
            return Some(from_home);
        }
    }
    resolve::find_cli_binary(cli_binary_name(engine_id), None)
        .map(|path| path.to_string_lossy().into_owned())
}

pub(crate) fn engine_bin(settings: &crate::settings::AppSettings, engine_id: &str) -> String {
    resolved_engine_bin(settings, engine_id).unwrap_or_else(|| cli_binary_name(engine_id).to_owned())
}
#[tauri::command]
pub async fn list_engines() -> Result<Vec<EngineInfo>, String> {
    tauri::async_runtime::spawn_blocking(list_engines_blocking)
        .await
        .map_err(|error| format!("engine detection task failed: {error}"))
}

fn list_engines_blocking() -> Vec<EngineInfo> {
    let settings = crate::settings::read_settings().unwrap_or_default();
    let config = crate::config::read_config().unwrap_or_default();
    crate::config::ENGINES
        .iter()
        .map(|id| {
            let engine = engine_by_id(id).expect("known engine");
            let available = resolved_engine_bin(&settings, id).is_some();
            EngineInfo {
                id: id.to_string(),
                available,
                enabled: config.section(id).and_then(|s| s.current.as_deref())
                    != Some(crate::config::DISABLED_PROVIDER_ID),
                supports_images: engine.supports_images(),
                supports_computer_use: engine.supports_computer_use(),
                supports_memory: engine.supports_memory(),
                supports_effort: engine.supports_effort(),
                supports_tool_constraints: engine.supports_tool_constraints(),
                permissions: engine
                    .supported_permissions()
                    .iter()
                    .map(|m| m.to_string())
                    .collect(),
                plan: engine.plan_approval(),
            }
        })
        .collect()
}
/// Concurrent engine runs; past this the machine thrashes and the registry
/// fan-out makes interrupts unreliable anyway.
/// Counted as distinct runs (run ids), not map entries: one run is keyed
/// under both its run id and its session alias, so an entry count would
/// halve the real ceiling.
const MAX_CONCURRENT_RUNS: usize = 64;
/// 显式计划请求的能力门禁:计划审批是用户决策,能力不足必须报错,禁止
/// 降级——auto/bypass、resolve_permission 的静默回退和自动批准参数
/// (如 --plan-yolo)都不能代替用户批准(PRD §1 原则 1/4、§3.1)。
/// prepare_launch 在构建命令与 spawn 之前调用;Typed/Legacy 路径放行。
fn ensure_plan_approval(
    engine: &str,
    engine_impl: &dyn Engine,
    permission: Option<&str>,
) -> Result<(), String> {
    if permission == Some("plan") {
        if let PlanApproval::Unavailable { reason } = engine_impl.plan_approval() {
            return Err(format!(
                "engine {engine} cannot run a human-approved plan: {reason}"
            ));
        }
    }
    Ok(())
}
/// Resolve once for both command construction and daemon selection. Never
/// inspect a WSL path on the host or attach a host directory to remote argv.
fn workspace_extensions_for_launch(
    db: &crate::db::Db,
    engine: &str,
    req: &mut SendRequest,
    wsl: bool,
) -> Result<bool, String> {
    if req.allowed_tools.is_some() || req.no_tools {
        return Ok(false);
    }
    match engine {
        "pi" if !wsl => Ok(crate::workspace_extensions::approve_pi_launch(db, req)),
        "omp" => omp_workspace_extensions_for_launch(db, &req.workspace, wsl),
        _ => Ok(false),
    }
}

fn omp_workspace_extensions_for_launch(
    db: &crate::db::Db,
    workspace: &std::path::Path,
    wsl: bool,
) -> Result<bool, String> {
    let path = workspace.to_str().ok_or("invalid workspace path")?;
    if !wsl && crate::workspace_extensions::remote_registration(db, path)? {
        return Err("WSL 工作区连接信息不完整，无法在本机启动 OMP。".into());
    }
    if !crate::workspace_extensions::omp_enabled(db)? {
        return Ok(false);
    }
    if wsl || crate::workspace_extensions::wsl_share(path) {
        return Err("OMP 工作区扩展仅支持本机。请在桌面端关闭 OMP 的工作区扩展后再使用 WSL。".into());
    }
    Ok(pi_family::omp_workspace_extension_dir(workspace).is_dir())
}

/// Engines that run the host's compact entry as a driver-level command instead
/// of a chat message: omp has a native `compact` rpc, and the codex app-server
/// has `thread/compact/start`. Every other engine still receives `/compact` as
/// a prompt and decides for itself what that means.
fn honors_native_compact(engine: &str) -> bool {
    matches!(engine, "omp" | "codex")
}

/// Resolved launch parameters for one send: request, binary, built command.
struct Launch {
    claude_signature: Option<[u8; 32]>,
    comparison_model: Option<Option<String>>,
    req: SendRequest,
    bin: String,
    built: BuiltCommand,
    engine_impl: Box<dyn Engine>,
}

enum LaunchPurpose<'a> {
    Send(&'a crate::db::Db),
    /// Already checked for a workspace mount before staging any files.
    OmpPrewarm,
}
fn prepare_launch(
    purpose: LaunchPurpose<'_>,
    engine: &str,
    workspace_path: &str,
    session_id: Option<String>,
    prompt: String,
    prompt_contributions: Vec<PromptContribution>,
    native_compact: Option<bool>,
    image_paths: Option<Vec<String>>,
    model: Option<String>,
    effort: Option<String>,
    permission: Option<String>,
    additional_dirs: Vec<String>,
    provider_id: Option<String>,
    computer_use: Option<bool>,
    memory_bot: Option<String>,
    allowed_tools: Option<Vec<String>>,
    no_tools: bool,
    wsl: bool,
) -> Result<Launch, String> {
    let engine_impl = engine_by_id(engine).ok_or_else(|| format!("unknown engine: {engine}"))?;
    // 停用 still gates sending. Channel settings apply to this child below;
    // native CLI files remain the official configuration.
    crate::config::ensure_engine_enabled(engine)?;
    ensure_plan_approval(engine, engine_impl.as_ref(), permission.as_deref())?;
    // 记忆工具注入的是本机 exe + 本机数据库,远端(WSL)CLI 拉不起来。
    // 发送时提示词快照已经冻结(里面写着「用 memory 工具」),所以这里显式
    // 拒绝,而不是挂一个起不来的服务器让模型自己发现工具不存在。
    if wsl && memory_bot.as_deref().is_some_and(|id| !id.trim().is_empty()) {
        return Err("记忆工具不支持远程工作区(WSL):注入的是本机程序".into());
    }
    // 工具白名单是硬约束：引擎不能兑现就直接拒绝启动（不降级为无约束）。
    let allowed_tools = match allowed_tools {
        Some(tools) if !tools.is_empty() => {
            if !engine_impl.supports_tool_constraints() {
                return Err(format!(
                    "engine {engine} does not support per-call tool constraints"
                ));
            }
            Some(
                tools
                    .into_iter()
                    .map(|tool| tool.trim().to_string())
                    .filter(|tool| !tool.is_empty())
                    .take(32)
                    .collect::<Vec<_>>(),
            )
        }
        Some(_) => return Err("tool constraints must not be empty".into()),
        None => None,
    };
    // 零工具轮次与白名单/电脑操控/记忆互斥：它们都会往进程里挂工具。
    if no_tools {
        if !engine_impl.supports_no_tools() {
            return Err(format!("engine {engine} does not support tool-less runs"));
        }
        if allowed_tools.is_some()
            || computer_use == Some(true)
            || memory_bot.as_deref().is_some_and(|id| !id.trim().is_empty())
        {
            return Err("tool-less runs cannot carry tools, computer use or memory".into());
        }
    }
    let provider_id = provider_id.filter(|s| !s.trim().is_empty());
    let provider = crate::config::resolve_provider(engine, provider_id.as_deref())?;
    let channel_env = provider
        .as_ref()
        .map(|p| crate::provider_files::channel_env(engine, p))
        .transpose()?
        .unwrap_or_default();
    let settings = crate::settings::read_settings().unwrap_or_default();
    let model = model
        .filter(|m| !m.trim().is_empty())
        .or_else(|| settings.default_models.get(engine).cloned())
        .filter(|m| !m.trim().is_empty());
    let model = if engine == "claude" {
        claude_channel::resolve_model(model.as_deref(), provider.as_ref(), &channel_env)
    } else {
        model
    };
    let effort = effort
        .filter(|e| !e.trim().is_empty())
        .or_else(|| settings.default_efforts.get(engine).cloned())
        .filter(|e| !e.trim().is_empty());
    let mut req = SendRequest {
        session_id: session_id.filter(|s| !s.trim().is_empty()),
        workspace: PathBuf::from(workspace_path),
        prompt: effective_prompt(&prompt, prompt_contributions),
        prompt_contributions: Vec::new(),
        native_compact: native_compact.unwrap_or(false) && honors_native_compact(engine),
        images: image_paths.unwrap_or_default(),
        model,
        effort,
        service_tier: match engine {
            "omp" => settings.omp_openai_service_tier.clone(),
            "codex" => settings.codex_service_tier.clone(),
            _ => None,
        },
        permission: permission.filter(|p| !p.trim().is_empty()),
        additional_dirs: additional_dirs
            .into_iter()
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty() && Path::new(d).is_absolute())
            .take(32)
            .collect(),
        provider_id,
        // Only honored by engines that can actually mount the driver.
        computer_use: computer_use.filter(|on| *on && engine_impl.supports_computer_use()),
        // Same rule for the memory tool: a bot id is only useful to an engine
        // that can mount the server. Shape-checked (it becomes argv/env on the
        // child) and capped like the run id.
        memory_bot: memory_bot
            .map(|id| id.trim().to_string())
            .filter(|id| {
                !id.is_empty()
                    && id.len() <= 128
                    && id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
            })
            .filter(|_| engine_impl.supports_memory()),
        allowed_tools,
        no_tools,
        workspace_extensions: false,
    };
    match purpose {
        LaunchPurpose::Send(db) => {
            req.workspace_extensions = workspace_extensions_for_launch(db, engine, &mut req, wsl)?;
        }
        LaunchPurpose::OmpPrewarm if !omp_daemon::should_use_daemon(engine, &req, wsl) => {
            return Err("ineligible OMP prewarm".into());
        }
        LaunchPurpose::OmpPrewarm => {}
    }
    // Remote Codex runs inside the distro. A local codex.exe or cmd wrapper
    // would otherwise become the command name on the other side of SSH.
    let bin = if wsl && engine == "codex" {
        "codex".to_owned()
    } else {
        engine_bin(&settings, engine)
    };
    // Host-transport engines spawn through their driver instead: codex/grok
    // hand back the real app-server / ACP command the driver spawns verbatim
    // (channel flags and env land on it below, as for any child), while the
    // session-only engines keep the placeholder their driver never touches.
    let mut built = if engine_impl.transport_for(wsl) == Transport::Own {
        let mut own = engine_impl.host_command(&req, &bin)?;
        // The driver spawns this command with the workspace as its cwd.
        own.command.current_dir(&req.workspace);
        own
    } else if engine == "kimi" && provider.is_some() {
        kimi::build_channel_command(&req, &bin)?
    } else {
        engine_impl.build_command(&req, &bin)?
    };
    // 按需启动的 MCP 条目：只对本机工作区、无工具白名单的普通发送生效
    // （远端 CLI 读不到本机 exe；只读/计划隔离要求零 MCP）。
    // 走常驻 OMP ACP 守护进程时，按需 MCP 直接在 ACP `mcpServers` 里包
    // `--mcp-lazy --`，不再写工作区 `.omp/mcp.json`。失败就保持随会话启动。
    if !wsl
        && req.allowed_tools.is_none()
        && !req.no_tools
        && !codex_read_only::requested(&req)
        && !omp_daemon::should_use_daemon(engine, &req, wsl)
    {
        let servers = crate::mcp::launch::on_demand_servers(engine, &req.workspace);
        if !servers.is_empty() {
            if let Err(error) = engine_impl.mount_on_demand(&mut built, &servers, &req.workspace) {
                eprintln!("[mcp-lazy] {engine}: on-demand mount skipped: {error}");
            }
        }
    }
    for (key, value) in &channel_env {
        built.command.env(key, value);
    }
    if engine == "codex" && codex_read_only::requested(&req) {
        codex_read_only::stage(
            &req,
            &mut built,
            &codex_home(),
            &crate::paths::app_home().join("codex-plan-staging"),
        )?;
    }
    let configured = match (engine, provider.as_ref()) {
        ("claude", Some(provider)) => {
            claude_channel::apply(&mut built, provider, &channel_env, &req)
        }
        ("codebuddy", Some(_)) => codebuddy::apply_channel(
            &mut built,
            &channel_env,
            req.model.as_deref(),
            &crate::paths::app_home().join("codebuddy-staging"),
        ),
        ("kimi", Some(_)) => kimi::apply_channel(&mut built.command, &channel_env, &req),
        ("codex", Some(provider)) => {
            codex::apply_channel(&mut built.command, provider, &channel_env, &req)
        }
        ("grok", Some(provider)) => grok::isolate_channel(&mut built, provider, &req),
        _ => Ok(()),
    };
    if let Err(error) = configured {
        cleanup_staged_files(&built.cleanup_files);
        if let Some(restore) = &built.mcp_restore {
            restore.restore();
        }
        return Err(error);
    }
    let comparison_model = (engine == "claude").then(|| {
        models::claude_comparison_model(
            req.model.as_deref().unwrap_or("default"),
            &bin,
            provider.as_ref().map(|_| &channel_env),
            &req.workspace,
            wsl,
        )
    });
    let claude_signature = if engine == "claude" && req.computer_use != Some(true) {
        let claude_home = engine_home(Some("CLAUDE_CONFIG_DIR"), ".claude");
        let claude_user_json = crate::mcp::config::claude_user_config_path();
        launch_signature::claude_digest(
            &built.command,
            &built.cleanup_files,
            &req.workspace,
            &claude_home,
            &claude_user_json,
        )
    } else {
        None
    };
    Ok(Launch {
        claude_signature,
        comparison_model,
        req,
        bin,
        built,
        engine_impl,
    })
}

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
/// 插件 agent 轮次入口（plugin_caps::plugin_agent_start 调用）：与聊天发送
/// 共用同一条 spawn/reader/registry 管线，但事件走独立的
/// `plugin-agent://event` 流（绝不进 engine://event——chat store 会把未知
/// runId 当孤儿会话收养）。effort/permission/computer_use/图片暂不开放，
/// provider_id 缺省 = 引擎当前渠道（与聊天发送同一解析）。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn plugin_agent_send(
    state: &crate::AppState,
    engine: String,
    workspace_path: String,
    session_id: Option<String>,
    prompt: String,
    model: Option<String>,
    provider_id: Option<String>,
    run_id: String,
    read_only: Option<bool>,
) -> Result<SendResult, String> {
    let allowed_tools = plugin_agent_tools(&engine, read_only)?;
    let session_id = codex_read_only::fresh_plugin_session(&engine, read_only, session_id);
    let permission = (engine == "codex" && read_only == Some(true))
        .then(|| codex_read_only::PERMISSION.to_string());
    send_message_inner_with_sink(
        state,
        Arc::clone(&state.plugin_sink),
        engine,
        workspace_path,
        session_id,
        prompt,
        Vec::new(),
        None,
        None,
        model,
        None,
        permission,
        provider_id,
        Some(run_id),
        None,
        None,
        allowed_tools,
        false,
    )
    .await
}

fn plugin_agent_tools(
    engine: &str,
    read_only: Option<bool>,
) -> Result<Option<Vec<String>>, String> {
    if read_only != Some(true) {
        return Ok(None);
    }
    if engine == "codex" {
        return Ok(None);
    }
    if engine != "pi" {
        return Err(format!(
            "engine {engine} does not support isolated plugin read-only runs; only Pi and audited local Codex planning are supported"
        ));
    }
    Ok(Some(
        ["read", "grep", "find", "ls"]
            .into_iter()
            .map(str::to_string)
            .collect(),
    ))
}

/// 任务工作台 agent 节点入口（mission::mission_agent_start 调用）：同一条
/// spawn/reader/registry 管线，事件走独立的 `mission-agent://event` 流。
/// `allowed_tools` 是逐节点工具白名单（只读约束）；引擎不能兑现时
/// prepare_launch 直接拒绝，而不是静默降级。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn mission_agent_send(
    state: &crate::AppState,
    engine: String,
    workspace_path: String,
    session_id: Option<String>,
    prompt: String,
    model: Option<String>,
    effort: Option<String>,
    provider_id: Option<String>,
    run_id: String,
    allowed_tools: Option<Vec<String>>,
) -> Result<SendResult, String> {
    send_message_inner_with_sink(
        state,
        Arc::clone(&state.mission_sink),
        engine,
        workspace_path,
        session_id,
        prompt,
        Vec::new(),
        None,
        None,
        model,
        effort,
        None,
        provider_id,
        Some(run_id),
        None,
        None,
        allowed_tools,
        false,
    )
    .await
}

/// 纯文本翻译轮次入口（translate::translate_text_start 调用）：同一条
/// spawn/reader/registry 管线，事件借用任务工作台的 `mission-agent://event`
/// 流（前端按 run id 路由，未登记的 run 被忽略）。`no_tools` 恒为真：
/// 输入是不可信的第三方文本，引擎不能兑现零工具时 prepare_launch 拒绝。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn translate_text_send(
    state: &crate::AppState,
    engine: String,
    workspace_path: String,
    prompt: String,
    model: Option<String>,
    effort: Option<String>,
    provider_id: Option<String>,
    run_id: String,
) -> Result<SendResult, String> {
    send_message_inner_with_sink(
        state,
        Arc::clone(&state.mission_sink),
        engine,
        workspace_path,
        None,
        prompt,
        Vec::new(),
        None,
        None,
        model,
        effort,
        None,
        provider_id,
        Some(run_id),
        None,
        None,
        None,
        true,
    )
    .await
}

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

#[allow(clippy::too_many_arguments)]
async fn send_message_inner_with_sink(
    state: &crate::AppState,
    sink: Arc<event_sink::EventSink>,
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
    allowed_tools: Option<Vec<String>>,
    no_tools: bool,
) -> Result<SendResult, String> {
    let run_id = run_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    if run_id.is_empty()
        || run_id.len() > 128
        || !run_id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    {
        return Err("invalid run id".into());
    }
    let session_id = if engine == "omp" {
        session_id.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
    } else {
        session_id
    };
    let claude_chat = engine == "claude" && Arc::ptr_eq(&sink, &state.sink);
    let parked = session_id
        .as_deref()
        .filter(|_| claude_chat)
        .and_then(|id| state.processes.awaiting_followup(id));
    let (killed, reader_abort) = reserve_chat_run(
        &state.processes,
        &engine,
        session_id.as_deref(),
        &run_id,
        claude_chat && parked.is_none(),
        parked.as_ref().map(|p| p.run_id.as_str()),
    )?;
    let reserved = run_id.clone();
    let result = send_reserved(
        state,
        parked,
        sink,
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
        killed,
        reader_abort,
        computer_use,
        memory_bot,
        allowed_tools,
        no_tools,
    )
    .await;
    if result.is_err() {
        state.processes.remove_reservation(&reserved);
    }
    result
}
/// Reserve a chat run id atomically before the first await: the placeholder
/// owns the run's killed/reader_abort handles so Stop landing during launch
/// still settles the turn; every error path drops the reservation.
fn reserve_chat_run(
    processes: &registry::ProcessRegistry,
    engine: &str,
    session_id: Option<&str>,
    run_id: &str,
    require_idle: bool,
    replacing: Option<&str>,
) -> Result<
    (
        Arc<std::sync::atomic::AtomicBool>,
        Arc<std::sync::OnceLock<tokio::task::AbortHandle>>,
    ),
    String,
> {
    let killed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reader_abort = Arc::new(std::sync::OnceLock::new());
    let mut map = processes.0.lock().map_err(|e| e.to_string())?;
    processes.ensure_session_not_editing(session_id)?;
    if require_idle && session_id.is_some_and(|id| map.contains_key(id)) {
        return Err("CCGUI_FOLLOWUP_CHANGED".into());
    }
    // The session alias spans launch, shared ACP and isolated processes.
    // Do not let another send acquire the transcript during a handoff.
    if engine == "omp" && session_id.is_some_and(|sid| map.contains_key(sid)) {
        return Err("该 OMP 会话正在运行或启动，请等待上一轮结束后重试".into());
    }
    if map.contains_key(run_id) {
        return Err("run id already active".into());
    }
    // The replacement borrows exactly one live slot, including a fallback
    // launch: switch_claude_turn retires the old process before spawning.
    let shares_slot = session_id
        .and_then(|id| map.get(id))
        .is_some_and(|entry| Some(entry.run_id.as_str()) == replacing && entry.pid != 0);
    if registry::active_run_count(&map) >= MAX_CONCURRENT_RUNS + usize::from(shares_slot) {
        return Err(format!(
            "too many concurrent runs ({MAX_CONCURRENT_RUNS}); wait for one to finish"
        ));
    }
    let entry = ChildEntry {
        child: None,
        pid: 0,
        run_id: run_id.to_string(),
        killed: Arc::clone(&killed),
        reader_abort: Arc::clone(&reader_abort),
        stdin: None,
        questions: Arc::new(Mutex::new(HashMap::new())),
        plans: Arc::new(Mutex::new(HashMap::new())),
    };
    if let Some(session_id) = session_id {
        map.entry(session_id.to_string()).or_insert_with(|| entry.clone());
    }
    map.insert(run_id.to_string(), entry);
    Ok((killed, reader_abort))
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
        || memory_bot.as_deref().is_some_and(|id| !id.trim().is_empty())
    {
        return Ok(());
    }
    // Register before checking the reservation. A concurrent isolated send
    // either sees and invalidates this ticket, or already owns the session.
    let ticket = state.omp_daemon.prewarm_ticket(session_id.as_deref());
    if session_id.as_deref().is_some_and(|sid| state.processes.get(sid.trim()).is_some()) {
        return Ok(());
    }
    let db = Arc::clone(&state.db);
    let prepared = tauri::async_runtime::spawn_blocking(move || -> Result<_, String> {
        // Decide once, before command construction can touch .omp/mcp.json.
        // A later settings change applies to the next real send.
        if wsl_transport::transport_for_workspace(&db, &workspace_path).is_some()
            || omp_workspace_extensions_for_launch(&db, std::path::Path::new(&workspace_path), false)?
        {
            return Ok(None);
        }
        let launch = prepare_launch(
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
        Ok(Some((launch, resolve::cli_search_path())))
    })
    .await
    .map_err(|e| format!("prepare omp prewarm failed: {e}"))??;
    let Some((mut launch, child_search_path)) = prepared else {
        return Ok(());
    };
    if let Some(restore) = &launch.built.mcp_restore {
        restore.restore();
    }
    cleanup_staged_files(&launch.built.cleanup_files);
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

// 图片和启动配置已经校验。等待 stdin 期间读取器仍可处理自动续答，领取后
// 交给同一个读取器裁决，不能由发送端直接向可能已经恢复的进程写入。
async fn deliver_to_idle_followup(
    registry: &Arc<ProcessRegistry>,
    parked: &Arc<registry::AwaitingFollowup>,
    run_id: &str,
    payload: Option<String>,
) -> Result<bool, String> {
    let stdin = match registry.get(&parked.run_id).and_then(|entry| entry.stdin) {
        Some(stdin) if payload.is_some() => Some(stdin.lock_owned().await),
        _ => None,
    };
    let (reply, result) = tokio::sync::oneshot::channel();
    let committed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sender = registry
        .take_awaiting_followup(parked)
        .ok_or("CCGUI_FOLLOWUP_CHANGED")?;
    sender
        .send(registry::FollowupRequest {
            run_id: run_id.to_string(),
            payload,
            stdin,
            committed: Arc::clone(&committed),
            reply,
        })
        .map_err(|_| "CCGUI_FOLLOWUP_CHANGED")?;
    let outcome = result
        .await
        .unwrap_or_else(|_| Err("CCGUI_FOLLOWUP_CHANGED".into()));
    if !matches!(outcome, Ok(true)) && committed.load(std::sync::atomic::Ordering::Acquire) {
        // Even an aborted reader cannot safely replay a committed frame.
        return Err("CCGUI_FOLLOWUP_DELIVERY_UNKNOWN".into());
    }
    outcome
}

/// Body of [`send_message_inner`] once the run id is reserved: the caller id
/// is used as-is (never regenerated — the frontend pre-routes events by it),
/// and the placeholder's killed/reader_abort handles carry into the real
/// registry entry so an interrupt from the launch window is honored.
#[allow(clippy::too_many_arguments)]
async fn send_reserved(
    state: &crate::AppState,
    parked: Option<Arc<registry::AwaitingFollowup>>,
    sink: Arc<event_sink::EventSink>,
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
    run_id: String,
    killed: Arc<std::sync::atomic::AtomicBool>,
    reader_abort: Arc<std::sync::OnceLock<tokio::task::AbortHandle>>,
    computer_use: Option<bool>,
    memory_bot: Option<String>,
    allowed_tools: Option<Vec<String>>,
    no_tools: bool,
) -> Result<SendResult, String> {
    // WSL 远程工作区:引擎进程经 ssh 在发行版内执行(见 wsl_transport)。
    // 工作区探测、路径解析、配置读取与临时文件落盘都是同步 I/O(Windows 上
    // 还有 npm prefix 探测与二进制元数据读取)，放进 blocking 池，避免卡住
    // Tokio 异步 worker 拖慢其他会话的发送与事件。
    let db = Arc::clone(&state.db);
    let engine_for_launch = engine.clone();
    let workspace_for_launch = workspace_path.clone();
    let parked_claude = parked.is_some();
    let (wsl_tp, mut launch, child_search_path, slash_catalog) =
        tauri::async_runtime::spawn_blocking(move || -> Result<_, String> {
            let wsl_tp = wsl_transport::transport_for_workspace(&db, &workspace_for_launch);
            // 授权目录通过启动参数传递。无工具轮次不挂载目录。
            let additional_dirs = if no_tools {
                Vec::new()
            } else if parked_claude {
                db.granted_roots()?
            } else {
                db.granted_roots().unwrap_or_default()
            };
            let launch = prepare_launch(
                LaunchPurpose::Send(&db),
                &engine_for_launch,
                &workspace_for_launch,
                session_id,
                prompt,
                prompt_contributions,
                native_compact,
                image_paths,
                model,
                effort,
                permission,
                additional_dirs,
                provider_id,
                computer_use,
                memory_bot,
                allowed_tools,
                no_tools,
                wsl_tp.is_some(),
            )?;
            // Capture the local registration before spawn. A late init must
            // never attach to a replacement workspace at the same path.
            let slash_catalog = if engine_for_launch == "claude" && wsl_tp.is_none() {
                crate::files::canonicalize_lenient(&launch.req.workspace)
                    .ok()
                    .and_then(|root| crate::slash_commands::snapshot::open(&db, &workspace_for_launch, &root))
            } else {
                None
            };
            Ok((wsl_tp, launch, resolve::cli_search_path(), slash_catalog))
        })
        .await
        .map_err(|e| format!("prepare launch task failed: {e}"))??;
    let followup =
        (engine == "claude" && Arc::ptr_eq(&sink, &state.sink)).then(|| registry::FollowupPrefs {
            workspace: launch.req.workspace.clone(),
            bin: launch.bin.clone(),
            signature: launch.claude_signature,
            provider_id: launch.req.provider_id.clone(),
        });
    if let Some(waiting) = parked {
        let compatible = followup
            .as_ref()
            .is_some_and(|prefs| waiting.prefs.can_reuse(prefs));
        let payload = if compatible {
            launch.built.stdin_payload.clone()
        } else {
            None
        };
        let sent = deliver_to_idle_followup(&state.processes, &waiting, &run_id, payload).await;
        if !matches!(sent, Ok(false)) {
            cleanup_staged_files(&launch.built.cleanup_files);
            if let Some(restore) = &launch.built.mcp_restore {
                restore.restore();
            }
            sent?;
            return Ok(SendResult {
                run_id,
                session_id: launch.req.session_id,
            });
        }
    }
    if wsl_tp.is_none() && matches!(engine.as_str(), "pi" | "omp") {
        // 只向登录 shell 查询当前引擎配置中的变量：PI 用 $VAR，OMP 用裸名字。
        // 只注入这次子进程；WSL 不带本机 env，跳过。
        pi_family_env::apply(&mut launch.built.command, &engine).await;
    }
    // Eligible local OMP turns run on the shared long-lived `omp --mode acp`
    // daemon: single process across sessions & workspaces, zero cold start on
    // new chat / session switch / model switch, concurrent sessions supported.
    if omp_daemon::should_use_daemon(&engine, &launch.req, wsl_tp.is_some()) {
        if let Some(restore) = &launch.built.mcp_restore {
            restore.restore();
        }
        cleanup_staged_files(&launch.built.cleanup_files);
        let spec = omp_daemon::OmpDaemonSpec::from_launch(
            launch.bin.clone(),
            &launch.req,
            &launch.built.command,
            Some(child_search_path),
        )?;
        return send_host_stream(
            state,
            sink,
            launch,
            engine,
            run_id,
            killed,
            reader_abort,
            Some(spec),
        )
        .await;
    }
    // Non-daemon OMP send (including workspace extensions): close any idle
    // handle in the resident daemon so `--resume` never collides with the
    // daemon's session lock file or cached state.
    if engine == "omp" {
        if let Some(sid) = launch.req.session_id.as_deref() {
            if let Err(error) = state.omp_daemon.release_for_send(sid, &killed).await {
                cleanup_staged_files(&launch.built.cleanup_files);
                if let Some(restore) = &launch.built.mcp_restore {
                    restore.restore();
                }
                return Err(error);
            }
        }
    }
    // pi/omp: the injected extension observes the provider response's own
    // `model` field and appends it to a per-run sidecar. The reader consults
    // that file when `message_end` has no `upstreamModel`. Remote workspaces
    // run the CLI inside WSL, which cannot write this host-side path; runs
    // without the extension have nothing to write it.
    if wsl_tp.is_none() && pi_family::loads_served_model_bridge(&engine, &launch.req) {
        if let Some(path) = pi_family::prepare_served_models_file(&run_id) {
            launch.engine_impl.set_served_models_file(&path);
            launch
                .built
                .command
                .env("CCGUI_SERVED_MODEL_FILE", path.as_os_str());
        }
    }
    // Host-stream engines drive their own transport: no child process — the
    // registry entry only routes interrupts to the transport task. Their
    // drivers spawn locally, so a remote workspace either keeps the CLI
    // transport (codex/grok) or has no path at all — 显式拒绝。
    // OMP 的显式计划会话固定走 ACP 传输(elicitation.form 握手 + 计划文件
    // 全文,见 omp_acp.rs);其余 omp/pi 请求保持既有子进程路径,不迁移。
    if launch.engine_impl.transport_for(wsl_tp.is_some()) == Transport::Own
        || (engine == "omp" && pi_family::acp_plan_requested(&launch.req))
    {
        // 本机驱动没有远端路径:远程工作区显式拒绝(与旧行为一致),而不是
        // 静默起一个连不上远端工作区的本地会话。codex/grok 在上面退回 child。
        if wsl_tp.is_some() {
            return Err(format!("引擎 {engine} 不支持远程工作区(WSL)"));
        }
        // The child path resolves codex's provider credentials further down;
        // the app-server driver owns its own process, so it needs them here.
        if engine == "codex" && !codex_read_only::requested(&launch.req) {
            codex_provider_env::apply(&mut launch.built.command).await;
        }
        if let Err(error) = limit_codex_rollout_if_needed(&engine, false, &launch.built.command, &launch.req).await {
            cleanup_staged_files(&launch.built.cleanup_files);
            return Err(error);
        }
        return send_host_stream(
            state,
            sink,
            launch,
            engine,
            run_id,
            killed,
            reader_abort,
            None,
        )
        .await;
    }
    let (mut command, extra_cleanup, skip_local_cwd) = match &wsl_tp {
        Some(tp) => {
            // 注入的是本机 .omp/mcp.json 与本机 exe:WSL 远端 omp 都用不上,
            // 先恢复再拒绝,不留下被改过的工作区文件。
            if let Some(restore) = &launch.built.mcp_restore {
                restore.restore();
                return Err("操作电脑/记忆工具不支持远程工作区(WSL):注入的是本机程序".into());
            }
            // 依赖本机 staging 文件的引擎(grok 等 cleanup_files 非空):
            // 远端 CLI 读不到本机文件,直接拒绝而非跑出莫名其妙的失败;
            // 已写盘的 staging 文件顺手清掉,不 strand。
            if !launch.built.cleanup_files.is_empty() {
                for path in &launch.built.cleanup_files {
                    let _ = std::fs::remove_file(path);
                }
                return Err(format!(
                    "引擎 {engine} 不支持远程工作区(WSL):依赖本机临时文件"
                ));
            }
            match wsl_transport::wrap(launch.built.command, tp).await {
                Ok(wrapped) => (
                    wrapped.command,
                    wrapped.cleanup_files,
                    wrapped.skip_local_cwd,
                ),
                Err(error) => {
                    // wrap 失败(ssh 上传失败等)同样不许 strand staging 文件。
                    for path in &launch.built.cleanup_files {
                        let _ = std::fs::remove_file(path);
                    }
                    return Err(error);
                }
            }
        }
        None => (launch.built.command, Vec::new(), false),
    };
    let mut cleanup_files = launch.built.cleanup_files;
    cleanup_files.extend(extra_cleanup);
    // 本地 env 不跨 ssh:WSL 分支的 command 是本地 ssh 进程,apply 无意义
    // (还白跑一次登录 shell 解析);远端 codex 用发行版自己的配置。
    if engine == "codex" && wsl_tp.is_none() {
        // v1.0.0 switched codex to `codex exec --json`: a CLI that predates
        // the exec transport exits 1 before any event, surfacing as a bare
        // "exit code: 1" banner. Fail fast with an actionable message.
        codex::check_exec_support(&launch.bin, launch.req.session_id.is_some()).await?;
        codex_provider_env::apply(&mut command).await;
        if let Err(error) = limit_codex_rollout_if_needed(&engine, false, &command, &launch.req).await {
            cleanup_staged_files(&cleanup_files);
            return Err(error);
        }
    }
    command
        .stdin(
            if launch.built.stdin_payload.is_some() || launch.built.keep_stdin_open {
                std::process::Stdio::piped()
            } else {
                std::process::Stdio::null()
            },
        )
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    // 远程工作区路径在本机不存在 → cwd 落本地当前目录(wsl.exe/ssh 不关心)。
    if skip_local_cwd {
        command.current_dir(wsl_transport::fallback_cwd());
    } else {
        command.current_dir(&launch.req.workspace);
    }
    // Own process group so interrupt can kill the whole tree (grandchildren
    // inherit the stdout pipe and would otherwise block EOF forever).
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    hide_console(&mut command);
    // Shebang shims (`#!/usr/bin/env node`) need the CLI search dirs in
    // PATH: when adopt_login_shell_path failed/timed out, the process PATH
    // is a stale launchd snapshot and an absolute shim path alone cannot
    // find the interpreter. Same dirs find_cli_binary searched; appended
    // after the process PATH, so normal resolution order is unchanged.
    // Harmless for the WSL/ssh-wrapped command (local env doesn't cross).
    command.env("PATH", child_search_path);

    let signature = (engine == "codebuddy"
        && wsl_tp.is_none()
        && Arc::ptr_eq(&sink, &state.sink)
        && computer_use != Some(true)
        && launch.req.memory_bot.is_none())
        .then(|| codebuddy::launch_signature(&command, &cleanup_files))
        .flatten();
    if engine == "codebuddy" {
        if let Some(session_id) = launch.req.session_id.as_deref() {
            let idle = state.processes.4.lock().ok().and_then(|mut pool| {
                let idle = pool.get_mut(session_id)?;
                let resume = idle.resume.take().filter(|_| signature == Some(idle.signature));
                Some((resume, idle.exited.clone()))
            });
            if let Some((resume, mut exited)) = idle {
                if let (Some(resume), Some(payload)) = (resume, launch.built.stdin_payload.as_ref()) {
                    let (accept, accepted) = tokio::sync::oneshot::channel();
                    let turn = codebuddy::ResumeTurn {
                        run_id: run_id.clone(),
                        session_id: session_id.to_string(),
                        // The launch payload starts with the one-time CLI handshake.
                        payload: payload.rsplit('\n').next().unwrap_or(payload).to_owned(),
                        killed: Arc::clone(&killed),
                        reader_abort: Arc::clone(&reader_abort),
                        comparison_model: launch.comparison_model.clone(),
                        accept,
                    };
                    if resume.send(turn).is_ok() && accepted.await.is_ok() {
                        cleanup_staged_files(&cleanup_files);
                        return Ok(SendResult {
                            run_id,
                            session_id: Some(session_id.to_string()),
                        });
                    }
                }
                // Reap a stale process before resuming from disk.
                if tokio::time::timeout(reader::READER_SETTLE_GRACE, exited.changed()).await.is_err() {
                    cleanup_staged_files(&cleanup_files);
                    return Err("Timed out waiting for the previous CodeBuddy process to exit".into());
                }
            }
        }
    }

    if parked_claude && killed.load(std::sync::atomic::Ordering::SeqCst) {
        cleanup_staged_files(&cleanup_files);
        if let Some(restore) = &launch.built.mcp_restore {
            restore.restore();
        }
        return Err("send cancelled".into());
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            // Never strand the staging files build_command wrote (grok).
            cleanup_staged_files(&cleanup_files);
            if let Some(restore) = &launch.built.mcp_restore {
                restore.restore();
            }
            return Err(format!("failed to spawn {}: {error}", launch.bin));
        }
    };

    let kept_stdin = spawn_stdin_writer(
        &mut child,
        launch.built.stdin_payload,
        launch.built.keep_stdin_open,
    );
    let questions: Arc<Mutex<HashMap<String, Value>>> = Arc::new(Mutex::new(HashMap::new()));
    let plans: Arc<Mutex<HashMap<String, Value>>> = Arc::new(Mutex::new(HashMap::new()));

    // The reserved caller id keys the real entry too: inserting under the
    // same run_id replaces the placeholder, and the shared killed/reader_abort
    // Arcs keep interrupts from the launch window routed to this child.
    // Join a kill-on-close job before the run can settle: an orphaned
    // grandchild (claude's pwsh.exe/conhost.exe) must die with the run's
    // context, not accumulate outside every tree taskkill can still walk.
    #[cfg(windows)]
    let tree_guard = job::assign_kill_on_close(&child);
    let pid = child.id().unwrap_or(0);
    // Detach both pipes while we still own the child outright. A missing pipe
    // after spawn is fatal: kill the child so it cannot run unobserved and
    // unregistered.
    let (stdout, stderr) = {
        let pipes = child.stdout.take().zip(child.stderr.take());
        match pipes {
            Some(pair) => pair,
            None => {
                let _ = child.start_kill();
                cleanup_staged_files(&cleanup_files);
                if let Some(restore) = &launch.built.mcp_restore {
                    restore.restore();
                }
                return Err("missing stdout/stderr pipe after spawn".to_string());
            }
        }
    };
    let child = Arc::new(TokioMutex::new(child));
    state.processes.insert(
        run_id.clone(),
        ChildEntry {
            child: Some(Arc::clone(&child)),
            pid,
            run_id: run_id.clone(),
            killed: Arc::clone(&killed),
            reader_abort: Arc::clone(&reader_abort),
            stdin: kept_stdin.clone(),
            questions: Arc::clone(&questions),
            plans: Arc::clone(&plans),
        },
    );
    if let Some(session_id) = launch.built.preassigned_session_id.as_deref() {
        state.processes.insert_alias(
            session_id.to_string(),
            ChildEntry {
                child: Some(Arc::clone(&child)),
                pid,
                run_id: run_id.clone(),
                killed: Arc::clone(&killed),
                reader_abort: Arc::clone(&reader_abort),
                stdin: kept_stdin.clone(),
                questions: Arc::clone(&questions),
                plans: Arc::clone(&plans),
            },
        );
    }

    let (stderr_buf, stderr_reset) = if signature.is_some() || followup.is_some() {
        let (buffer, reset) = reader::spawn_reusable_stderr_capture(stderr);
        (buffer, Some(reset))
    } else {
        (spawn_stderr_capture(stderr), None)
    };
    let initial_model = if engine == "claude" {
        launch
            .req
            .model
            .clone()
            .or_else(|| Some(models::resolve_claude_launch_model("default")))
            .filter(|m| !m.is_empty())
    } else {
        launch.req.model.clone()
    };
    let initial_effort = launch.req.effort.clone().filter(|e| !e.trim().is_empty());
    // MCP runtime snapshots are workspace-scoped; the event dispatcher only
    // has the run id, so remember the mapping for the run's lifetime.
    crate::mcp::register_run(&run_id, &launch.req.workspace.to_string_lossy());
    let ctx = RunContext {
        core: TurnCore {
            sink: Arc::clone(&sink),
            registry: Arc::clone(&state.processes),
            engine_id: engine.clone(),
            run_id: run_id.clone(),
            db: Some(Arc::clone(&state.db)),
            followup,
        },
        engine_impl: launch.engine_impl,
        pid,
        preassigned_session_id: launch.built.preassigned_session_id.clone(),
        initial_model,
        comparison_model: launch.comparison_model,
        initial_effort,
        child,
        killed,
        cleanup_files,
        mcp_restore: launch.built.mcp_restore,
        stderr_buf,
        stdout_plain_buf: Arc::new(Mutex::new(String::new())),
        #[cfg(windows)]
        _tree_guard: tree_guard,
    };
    let reader = tokio::spawn(run_process_reader(
        stdout,
        ctx,
        signature.map(|signature| (signature, workspace_path)),
        stderr_reset,
        slash_catalog,
        #[cfg(windows)]
        agy::creation_workspace(&engine, &launch.req, wsl_tp.is_some()),
    ));
    // Registration order is unchanged (entries land before the task can
    // settle); the OnceLock just hands kill()/kill_all() the handle.
    let _ = reader_abort.set(reader.abort_handle());

    Ok(SendResult {
        run_id,
        session_id: launch.built.preassigned_session_id,
    })
}

fn rollout_budget_session<'a>(
    engine: &str,
    local: bool,
    session_id: Option<&'a str>,
) -> Option<&'a str> {
    (engine == "codex" && local)
        .then_some(session_id)
        .flatten()
        .filter(|id| !id.trim().is_empty())
}

async fn limit_codex_rollout_if_needed(
    engine: &str,
    wsl: bool,
    command: &Command,
    req: &SendRequest,
) -> Result<(), String> {
    let Some(session_id) = rollout_budget_session(engine, !wsl, req.session_id.as_deref()) else {
        return Ok(());
    };
    let home = codex_home_for_command(command);
    let reserved = crate::history::codex_image_budget::current_attachment_chars(
        &req.images,
        &req.workspace,
    );
    crate::history::codex_image_budget::limit_rollout(&home, Some(session_id), reserved).await
}

fn codex_home_for_command(command: &Command) -> PathBuf {
    command
        .as_std()
        .get_envs()
        .find_map(|(key, value)| {
            key.to_string_lossy()
                .eq_ignore_ascii_case("CODEX_HOME")
                .then(|| value.map(PathBuf::from))
                .flatten()
        })
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(codex_home)
}

/// Virtual run path for engines that drive their own transport
/// ([`Engine::drives_own_transport`]): register a child-less entry whose
/// `killed` flag and abort handle route interrupts into the transport task,
/// then detach it. The task dispatches the same event kinds as `run_reader`
/// and settles the turn itself (done/error + registry cleanup).
async fn send_host_stream(
    state: &crate::AppState,
    sink: Arc<event_sink::EventSink>,
    launch: Launch,
    engine: String,
    run_id: String,
    killed: Arc<std::sync::atomic::AtomicBool>,
    reader_abort: Arc<std::sync::OnceLock<tokio::task::AbortHandle>>,
    omp_daemon_spec: Option<omp_daemon::OmpDaemonSpec>,
) -> Result<SendResult, String> {
    let pid = next_virtual_pid();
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
    state.processes.insert(run_id.clone(), entry.clone());
    if let Some(session_id) = launch.req.session_id.as_deref() {
        // A resumed host session is keyed up front (same contract as grok's
        // preassigned id): interrupt by conversation session id must route.
        state.processes.insert_alias(session_id.to_string(), entry);
    }

    let core = TurnCore {
        sink,
        registry: Arc::clone(&state.processes),
        engine_id: engine.clone(),
        run_id: run_id.clone(),
        db: Some(Arc::clone(&state.db)),
        // Host-stream engines never emit BackgroundTasks; no follow-up parking.
        followup: None,
    };
    let resume_session_id = launch.req.session_id.clone();
    let task = match engine.as_str() {
        "dsh" => tokio::spawn(dsh_session::run_host_turn(
            core,
            launch.req,
            state.dsh_host.clone(),
            killed,
            pid,
        )),
        "opencode" => tokio::spawn(opencode_session::run_server_turn(
            core,
            launch.req,
            launch.bin,
            state.opencode_server.clone(),
            killed,
            pid,
        )),
        "qoder" | "qoder-cn" => tokio::spawn(qoder_session::run_acp_turn(
            core, launch.req, launch.bin, killed, pid,
        )),
        "grok" | "kimi" => tokio::spawn(grok_acp::run_acp_turn(
            core,
            launch.req,
            launch.built,
            killed,
            pid,
        )),
        "minimax" => tokio::spawn(minimax_acp::run_acp_turn(
            core,
            launch.req,
            launch.built,
            killed,
            pid,
        )),
        "codex" => tokio::spawn(codex_app::run_app_server_turn(
            core,
            launch.req,
            launch.built,
            killed,
            pid,
        )),
        "omp" => match omp_daemon_spec {
            Some(spec) => tokio::spawn(omp_daemon::run_daemon_turn(
                core,
                launch.req,
                spec,
                Arc::clone(&state.omp_daemon),
                killed,
                pid,
            )),
            None => tokio::spawn(pi_family::omp_acp::run_acp_turn(
                core,
                launch.req,
                launch.built,
                killed,
                pid,
            )),
        },
        _ => unreachable!("send_host_stream only routes drives_own_transport engines: {engine}"),
    };
    let _ = reader_abort.set(task.abort_handle());
    Ok(SendResult {
        run_id,
        session_id: resume_session_id,
    })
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
    }
    impl Drop for PendingTask<'_> {
        fn drop(&mut self) {
            self.registry.remove_pending_rpc_reply(self.run, self.id);
        }
    }

    let entry = registry.get(session_id).ok_or("The CLI task has ended")?;
    if task_run_id.is_none() && tool_use_id.is_none()
        || [task_run_id, tool_use_id].into_iter().flatten().any(|id| id.trim().is_empty())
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
    let _pending = PendingTask { registry, run: &entry.run_id, id: &id };
    let subtype = if stop { "stop_task" } else { "get_task_output" };
    let line = serde_json::json!({
        "type": "control_request",
        "request_id": id,
        "request": { "subtype": subtype, "task_id": task_id },
    })
    .to_string();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        registry.write_claude_task_if_owned(session_id, &entry, &owner, line).await?;
        response
            .await
            .map_err(|_| "The CLI stopped accepting task requests".to_string())?
    })
    .await
    .unwrap_or_else(|_| Err("The CLI task did not respond".into()))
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
    let entry = state
        .processes
        .get(&session_id)
        .ok_or_else(|| "no running session for this answer".to_string())?;
    // Peek, don't remove: a failed write leaves the question parked so the
    // user can retry (or the EOF drain settles the card honestly).
    let input = entry
        .questions
        .lock()
        .map_err(|_| "question state is poisoned".to_string())?
        .get(&request_id)
        .cloned()
        .ok_or_else(|| "question is no longer pending".to_string())?;
    // OMP's shared ACP daemon parks elicitations and permission asks: the
    // reply goes to the daemon instance that issued it, never the registry
    // stdin (the daemon outlives every run).
    let omp_parked = if let Some(context) = input.get("ompAcpElicitation") {
        Some((context, omp_daemon::answer_frame(context, answers.as_ref())?))
    } else if let Some(context) = input.get("ompAcpPermission") {
        Some((context, omp_daemon::permission_answer_frame(context, answers.as_ref())?))
    } else {
        None
    };
    if let Some((context, frame)) = omp_parked {
        return state.omp_daemon.answer_parked_question(
            context, &entry.run_id, request_id, frame, answers.is_some(),
        ).await;
    }
    if input.get("claudePermission").is_some() || input.get("codexPermission").is_some() {
        return state.processes
            .answer_tool_permission(&entry.run_id, request_id, answers.as_ref())
            .await;
    }
    if let Some(context) = input.get("kimiAcp") {
        let frame = kimi_acp::answer_frame(context, answers.as_ref())?;
        state
            .processes
            .write_line(&session_id, frame.to_string())
            .await?;
        if let Ok(mut questions) = entry.questions.lock() {
            questions.remove(&request_id);
        }
        return Ok(());
    }
    // grok's ACP driver parks the server's `_x.ai/ask_user_question` request:
    // the answer is the JSON-RPC response line on the CLI's stdin.
    if let Some(acp) = input.get("grokAcp") {
        let frame = grok_acp::answer_frame(acp, answers.as_ref())?;
        state
            .processes
            .write_line(&session_id, frame.to_string())
            .await?;
        if let Ok(mut questions) = entry.questions.lock() {
            questions.remove(&request_id);
        }
        return Ok(());
    }
    // MiniMax's ACP driver parks `session/request_permission`: the answer is
    // the JSON-RPC response line on the CLI's stdin, selecting one of the
    // ask's advertised options.
    if let Some(acp) = input.get("minimaxAcp") {
        let frame = minimax_acp::answer_frame(acp, answers.as_ref())?;
        state
            .processes
            .write_line(&session_id, frame.to_string())
            .await?;
        if let Ok(mut questions) = entry.questions.lock() {
            questions.remove(&request_id);
        }
        return Ok(());
    }
    // Codex 异步提问附在 AgentMessage 上，不是挂起的 JSON-RPC 服务端请求。
    // 将选择发给当前回合，收到 Codex 确认后再收起提问卡。
    if let Some(app) = input.get("codexAppAsync") {
        let rpc_id = codex_app::next_async_question_rpc_id();
        let frame = codex_app::async_answer_request(app, &rpc_id, answers.as_ref())?;
        let response = state
            .processes
            .register_pending_rpc_reply(&entry.run_id, &rpc_id)?;
        if let Err(error) = state
            .processes
            .write_line(&session_id, frame.to_string())
            .await
        {
            state
                .processes
                .remove_pending_rpc_reply(&entry.run_id, &rpc_id);
            return Err(error);
        }
        let reply = tokio::time::timeout(codex_app::ASYNC_QUESTION_REPLY_TIMEOUT, response)
            .await
            .map_err(|_| {
                state
                    .processes
                    .remove_pending_rpc_reply(&entry.run_id, &rpc_id);
                "Codex did not acknowledge the question answer; it is still available to retry"
                    .to_string()
            })?
            .map_err(|_| "Codex app-server stopped before acknowledging the answer".to_string())??;
        if reply.get("turnId").and_then(Value::as_str).is_none() {
            return Err("Codex returned an invalid turn/steer response".to_string());
        }
        if let Ok(mut questions) = entry.questions.lock() {
            questions.remove(&request_id);
        }
        return Ok(());
    }
    // codex's app-server driver parks `item/tool/requestUserInput`: same stdin
    // response, but its answer map is keyed by the question ids the server
    // issued — the card answers by question text.
    if let Some(app) = input.get("codexApp") {
        let frame = codex_app::answer_frame(app, answers.as_ref())?;
        state
            .processes
            .write_line(&session_id, frame.to_string())
            .await?;
        if let Ok(mut questions) = entry.questions.lock() {
            questions.remove(&request_id);
        }
        return Ok(());
    }
    // pi/omp rpc sessions park the render input plus the dialog method: the
    // answer is an extension_ui_response frame on the CLI's stdin.
    if let Some(extui) = input.get("extui") {
        let method = extui.get("method").and_then(Value::as_str).unwrap_or("");
        let frame = pi_family::extension_ui_answer_frame(method, &request_id, answers.as_ref());
        // A failed write must surface: the frontend keeps the card pending on
        // Err instead of falsely marking the question answered.
        state
            .processes
            .write_line(&session_id, frame.to_string())
            .await?;
        if let Ok(mut questions) = entry.questions.lock() {
            questions.remove(&request_id);
        }
        return Ok(());
    }
    // opencode attached sessions park an answer context: the reply is an HTTP
    // POST to the managed server, not a stdin line.
    if let Some(opencode) = input.get("opencode") {
        let handle = opencode_server::ServerHandle::from_json(opencode)
            .ok_or_else(|| "question answer context is missing the server endpoint".to_string())?;
        let directory = opencode
            .get("directory")
            .and_then(Value::as_str)
            .unwrap_or("");
        // v2 asks through `form.created`, which is answered field-by-field
        // and cancelled with DELETE; v1 asks through the question routes.
        if let (Some(form), Some(form_id), Some(native_session_id)) = (
            opencode.get("form"),
            opencode.get("formId").and_then(Value::as_str),
            opencode.get("sessionID").and_then(Value::as_str),
        ) {
            let result = match answers.as_ref() {
                None => {
                    handle
                        .delete(
                            &format!("/api/session/{native_session_id}/form/{form_id}"),
                            directory,
                        )
                        .await
                }
                Some(answers) => {
                    let body = opencode_session::form_reply_body(form, answers)
                        .ok_or_else(|| "question answer context is malformed".to_string())?;
                    handle
                        .post(
                            &format!("/api/session/{native_session_id}/form/{form_id}/reply"),
                            directory,
                            Some(body),
                        )
                        .await
                }
            };
            result?;
            if let Ok(mut questions) = entry.questions.lock() {
                questions.remove(request_id.as_str());
            }
            return Ok(());
        }
        let request_id = opencode
            .get("requestId")
            .and_then(Value::as_str)
            .ok_or_else(|| "question answer context is missing the request id".to_string())?;
        let request = opencode.get("request").cloned().unwrap_or(Value::Null);
        // 忽略 = reject(工具侧抛 QuestionRejectedError,模型得到「用户拒绝
        // 回答」并继续);否则 reply,answers 与 questions 同序。
        let result = match answers.as_ref() {
            None => {
                handle
                    .post(&format!("/question/{request_id}/reject"), directory, None)
                    .await
            }
            Some(answers) => {
                let answers = opencode_session::reply_answers(&request, answers)
                    .ok_or_else(|| "question answer context is malformed".to_string())?;
                handle
                    .post(
                        &format!("/question/{request_id}/reply"),
                        directory,
                        Some(serde_json::json!({ "answers": answers })),
                    )
                    .await
            }
        };
        // A failed post must surface: the frontend keeps the card pending on
        // Err instead of falsely marking the question answered.
        result?;
        if let Ok(mut questions) = entry.questions.lock() {
            questions.remove(request_id);
        }
        return Ok(());
    }
    // dsh host sessions park an answer context instead of a tool input: the
    // answer is an HTTP outcome, not a stdin line.
    if let Some(dsh) = input.get("dsh") {
        let origin = dsh
            .get("origin")
            .and_then(Value::as_str)
            .ok_or_else(|| "question answer context is missing the host origin".to_string())?;
        let client_id = dsh
            .get("clientId")
            .and_then(Value::as_str)
            .ok_or_else(|| "question answer context is missing the events client id".to_string())?;
        let event_id = dsh
            .get("eventId")
            .and_then(Value::as_str)
            .ok_or_else(|| "question answer context is missing the event id".to_string())?;
        let request = dsh.get("request").cloned().unwrap_or(Value::Null);
        let outcome = dsh_session::question_outcome(&request, answers.as_ref());
        // A failed post must surface: the frontend keeps the card pending on
        // Err instead of falsely marking the question answered.
        crate::dsh_host::host_call(
            origin,
            "$events/result",
            serde_json::json!({
                "clientId": client_id,
                "eventId": event_id,
                "outcome": outcome,
            }),
        )
        .await?;
        // Delivered: drop the parked copy so the turn-end drain skips it.
        if let Ok(mut questions) = entry.questions.lock() {
            questions.remove(&request_id);
        }
        return Ok(());
    }
    if let Some(context) = input.get("codebuddyQuestion") {
        let frame = codebuddy::question_response(&request_id, context, answers)?;
        state
            .processes
            .write_line(&session_id, frame.to_string())
            .await?;
        if let Ok(mut questions) = entry.questions.lock() {
            questions.remove(&request_id);
        }
        return Ok(());
    }
    let input = input.get("claudeQuestion").cloned().unwrap_or(input);
    let mut updated = match input {
        Value::Object(map) => map,
        // Defensive: a non-object input cannot merge answers; rebuild the
        // minimal shape the question reader expects.
        questions => {
            let mut map = serde_json::Map::new();
            map.insert("questions".to_string(), questions);
            map
        }
    };
    if let Some(answers) = answers {
        updated.insert("answers".to_string(), answers);
    }
    let line = serde_json::json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": request_id,
            "response": { "behavior": "allow", "updatedInput": Value::Object(updated) },
        },
    })
    .to_string();
    // A failed write must surface: the frontend keeps the card pending on
    // Err instead of falsely marking the question answered.
    state.processes.write_line(&session_id, line).await?;
    // Delivered: drop the parked copy so the EOF drain skips it.
    if let Ok(mut questions) = entry.questions.lock() {
        questions.remove(&request_id);
    }
    Ok(())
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
    let claimed = match plan_review::submit_decision(
        &state.db,
        &plan_id,
        expected_revision,
        decision,
        feedback.as_deref(),
    )? {
        plan_review::SubmitOutcome::Conflict(review) => {
            return Ok(PlanRespondOutcome::Conflict { review: *review });
        }
        plan_review::SubmitOutcome::Claimed { previous } => previous,
    };
    let fail = |message: String| -> Result<PlanRespondOutcome, String> {
        // 提交权已抢占但路由/写入失败:退回待审,决策意图留存待恢复。
        plan_review::revert_submission(&state.db, &plan_id, expected_revision, claimed)?;
        Err(message)
    };
    let review = plan_review::get_review(&state.db, &plan_id, expected_revision)?
        .ok_or_else(|| "plan review vanished mid-decision".to_string())?;

    // 暂不执行:任何生命周期都不需要写原生回复;原生等待点保持停着,
    // 用户可回到同一会话继续审批(deferred 允许再次提交)。
    if decision == plan_review::PlanDecision::Defer {
        plan_review::mark_applied(&state.db, &plan_id, expected_revision, decision)?;
        let review = plan_review::get_review(&state.db, &plan_id, expected_revision)?
            .ok_or_else(|| "plan review vanished mid-decision".to_string())?;
        return Ok(PlanRespondOutcome::Applied { review });
    }

    if review.review_kind == plan_review::PlanReviewKind::NextTurn {
        // next_turn:计划轮次已正常结束,没有停着的原生请求;批准=原子创建
        // 一次 default 执行 turn,修改=新 plan turn 携反馈。执行器核对线程
        // 存在且最终 plan item 未变(stale 由其就地 expire)。今天只有 codex
        // 是 next_turn;其他引擎声明 next_turn 却没有执行器是编程错误,
        // fail-closed 而不是静默无事发生。
        if review.engine != "codex" {
            return fail(format!(
                "no next_turn plan executor is wired for engine {}",
                review.engine
            ));
        }
        if let Err(message) =
            codex_app::run_plan_decision(&state, &review, decision, feedback.as_deref()).await
        {
            return fail(format!("plan decision was NOT delivered: {message}"));
        }
        plan_review::mark_applied(&state.db, &plan_id, expected_revision, decision)?;
        if decision == plan_review::PlanDecision::Approve {
            // 执行 turn 已被服务端确认创建(原子一次);完成/失败由该 run 的
            // 后续事件推进,approved ≠ 执行成功。
            plan_review::mark_execution(
                &state.db,
                &plan_id,
                expected_revision,
                plan_review::PlanExecution::Starting,
            )?;
        }
        let review = plan_review::get_review(&state.db, &plan_id, expected_revision)?
            .ok_or_else(|| "plan review vanished mid-decision".to_string())?;
        return Ok(PlanRespondOutcome::Applied { review });
    }

    // native_request:取出停住的上下文,校验它属于同一版本、正文未变。
    let session_key = review.run_id.clone().unwrap_or_else(|| review.session_id.clone());
    let entry = state
        .processes
        .get(&session_key)
        .or_else(|| state.processes.get(&review.session_id))
        .ok_or_else(|| "no running session holds this plan's native request".to_string());
    let entry = match entry {
        Ok(entry) => entry,
        Err(message) => return fail(message),
    };
    let parked = entry
        .plans
        .lock()
        .map_err(|_| "plan state is poisoned".to_string())
        .ok()
        .and_then(|plans| plans.get(&plan_id).cloned());
    let Some(parked) = parked else {
        return fail("the native plan request is no longer parked for this session".to_string());
    };
    if parked.get("revision").and_then(Value::as_i64) != Some(expected_revision) {
        return fail("the parked native request belongs to a different plan revision".to_string());
    }
    if let Some(hash) = parked.get("contentHash").and_then(Value::as_str) {
        if hash != review.content_hash {
            // 正文在审批期间变化:不能让已抢占版本带着旧正文继续执行——
            // 先失效,要求重新审阅(PR §4.2 末条)。
            let _ = plan_review::expire_reviews(&state.db, &[(plan_id.clone(), expected_revision)]);
            return Err("plan content changed while awaiting review; the revision was expired"
                .to_string());
        }
    }

    let frame_key = match decision {
        plan_review::PlanDecision::Approve => "approve",
        plan_review::PlanDecision::RequestChanges => "changes",
        plan_review::PlanDecision::Defer => unreachable!("defer returned above"),
    };
    let frame = parked
        .get("frames")
        .and_then(|frames| frames.get(frame_key))
        .cloned()
        .ok_or_else(|| {
            "the parked native context carries no reply frame for this decision".to_string()
        });
    let frame = match frame {
        Ok(frame) => frame,
        Err(message) => return fail(message),
    };
    let frame = substitute_plan_feedback(frame, feedback.as_deref());

    let written = match parked.get("route").and_then(Value::as_str) {
        Some("stdin") => state.processes.write_line(&session_key, frame_to_line(&frame)).await,
        Some("http") => {
            let origin = parked.get("origin").and_then(Value::as_str).unwrap_or("");
            let path = parked.get("path").and_then(Value::as_str).unwrap_or("");
            if origin.is_empty() || path.is_empty() {
                Err("the parked native context is missing its http origin/path".to_string())
            } else {
                crate::dsh_host::host_call(origin, path, frame).await.map(|_| ())
            }
        }
        _ => Err("the parked native context does not declare a reply route".to_string()),
    };
    if let Err(message) = written {
        return fail(format!("plan decision was NOT delivered: {message}"));
    }

    plan_review::mark_applied(&state.db, &plan_id, expected_revision, decision)?;
    if decision == plan_review::PlanDecision::Approve {
        // 原生确认已收到,实施开始;approved ≠ 执行成功,完成/失败由后续
        // 运行事件推进。
        plan_review::mark_execution(
            &state.db,
            &plan_id,
            expected_revision,
            plan_review::PlanExecution::Starting,
        )?;
    }
    if let Ok(mut plans) = entry.plans.lock() {
        plans.remove(&plan_id);
    }
    let review = plan_review::get_review(&state.db, &plan_id, expected_revision)?
        .ok_or_else(|| "plan review vanished mid-decision".to_string())?;
    Ok(PlanRespondOutcome::Applied { review })
}

#[tauri::command]
pub async fn list_pending_plan_reviews(state: tauri::State<'_, crate::AppState>) -> Result<Vec<PlanReview>, String> {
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
fn substitute_plan_feedback(frame: Value, feedback: Option<&str>) -> Value {
    match frame {
        Value::String(text) if text.contains(PLAN_FEEDBACK_PLACEHOLDER) => {
            Value::String(text.replace(PLAN_FEEDBACK_PLACEHOLDER, feedback.unwrap_or("")))
        }
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| substitute_plan_feedback(item, feedback))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, value)| (key, substitute_plan_feedback(value, feedback)))
                .collect(),
        ),
        other => other,
    }
}
fn frame_to_line(frame: &Value) -> String {
    match frame {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}
#[cfg(test)]
mod prompt_contribution_tests {
    use super::*;

    #[test]
    fn internal_contributions_append_after_the_visible_prompt_in_stable_order() {
        let prompt = effective_prompt(
            "visible",
            vec![
                PromptContribution {
                    id: "system".into(),
                    content: "system context".into(),
                    placement: PromptPlacement::SystemTail,
                    visibility: "internal".into(),
                    persistence: "turn".into(),
                },
                PromptContribution {
                    id: "request".into(),
                    content: "request context".into(),
                    placement: PromptPlacement::RequestTail,
                    visibility: "internal".into(),
                    persistence: "turn".into(),
                },
            ],
        );

        assert_eq!(
            prompt,
            "visible\n\n[CCGUI internal system-tail]\nsystem context\n\n[CCGUI internal request-tail]\nrequest context"
        );
    }
}

#[cfg(test)]
mod launch_tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn pi_link_and_real_path_sessions_survive_index_and_resume() {
        let home = ScratchHome::new();
        crate::paths::ensure_dirs().unwrap();
        let db = crate::db::Db::open_at(&home.dir.join("app.db")).unwrap();
        let real = home.dir.canonicalize().unwrap().join("real");
        let alias = home.dir.join("link");
        std::fs::create_dir_all(&real).unwrap();
        assert!(crate::plugins::test_support::create_dir_link(&alias, &real));
        let sessions = home.dir.join(".pi/agent/sessions/test");
        std::fs::create_dir_all(&sessions).unwrap();

        for (name, ws) in [("link", &alias), ("real", &real)] {
            let path = ws.to_str().unwrap();
            db.0.lock()
                .execute(
                    "INSERT INTO workspaces(id,path,name) VALUES(?1,?2,?1)",
                    [name, path],
                )
                .unwrap();
            crate::workspace_extensions::save_pi(&db, name, path, true).unwrap();
            let launch = |id| {
                prepare_launch(
                    LaunchPurpose::Send(&db),
                    "pi",
                    path,
                    id,
                    String::new(),
                    Vec::new(),
                    None,
                    None,
                    None,
                    None,
                    None,
                    Vec::new(),
                    None,
                    None,
                    None,
                    None,
                    false,
                    false,
                )
                .unwrap()
            };
            let first = launch(None);
            assert!(first.req.workspace_extensions);
            let header = serde_json::json!({
                "type": "session", "version": 3, "id": name,
                "timestamp": "2026-12-10T00:00:00.000Z", "cwd": first.req.workspace,
            });
            let user = serde_json::json!({
                "type":"message", "id":"01",
                "message":{"role":"user","content":[{"type":"text","text":"smoke"}]},
            });
            let transcript = sessions.join(format!("2026-12-10_{name}.jsonl"));
            std::fs::write(&transcript, format!("{header}\n{user}\n")).unwrap();
            crate::history::scanner::scan_with(&db, || {}).unwrap();
            let indexed: String = db.read().query_row(
                "SELECT workspace_path FROM sessions WHERE engine='pi' AND session_id=?1",
                [name], |r| r.get(0),
            ).unwrap();
            assert_eq!(indexed, path);
            let next = launch(Some(name.to_string()));
            assert!(next.req.workspace_extensions);
            assert_eq!(next.req.workspace, real);
            assert_eq!(next.req.session_id.as_deref(), transcript.canonicalize().unwrap().to_str());
            if name == "real" {
                // An exact real-path registration takes precedence for new
                // transcripts. The authorized alias can still resume this one.
                let mut via_link = first.req;
                via_link.workspace = alias.clone();
                via_link.session_id = Some(name.to_owned());
                assert!(crate::workspace_extensions::approve_pi_launch(&db, &mut via_link));
                assert_eq!(via_link.session_id, next.req.session_id);
            }
        }
    }

    pub(super) struct ScratchHome {
        dir: PathBuf,
        previous_home: Option<std::ffi::OsString>,
        previous_profile: Option<std::ffi::OsString>,
        _lock: parking_lot::MutexGuard<'static, ()>,
    }

    impl ScratchHome {
        pub(super) fn new() -> Self {
            let lock = crate::paths::HOME_ENV_LOCK.lock();
            let dir = std::env::temp_dir().join(format!(
                "ccgui-launch-test-{}",
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let previous_home = std::env::var_os("HOME");
            let previous_profile = std::env::var_os("USERPROFILE");
            std::env::set_var("HOME", &dir);
            std::env::set_var("USERPROFILE", &dir);
            Self {
                dir,
                previous_home,
                previous_profile,
                _lock: lock,
            }
        }
    }

    impl Drop for ScratchHome {
        fn drop(&mut self) {
            match &self.previous_home {
                Some(value) => std::env::set_var("HOME", value),
                None => std::env::remove_var("HOME"),
            }
            match &self.previous_profile {
                Some(value) => std::env::set_var("USERPROFILE", value),
                None => std::env::remove_var("USERPROFILE"),
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn channel_model_reaches_overlay_when_request_has_no_model() {
        let home = ScratchHome::new();
        let mut config = crate::config::CliConfig::default();
        let section = config.section_mut("codebuddy").unwrap();
        section.providers.insert(
            "channel".into(),
            serde_json::json!({"model":"channel-model"}),
        );
        section.current = Some("channel".into());
        crate::paths::ensure_dirs().unwrap();
        crate::settings::atomic_write(
            &crate::paths::config_path(),
            &serde_json::to_string(&config).unwrap(),
        )
        .unwrap();

        let db = crate::db::Db::open_at(&home.dir.join("app.db")).unwrap();
        let launch = prepare_launch(
            LaunchPurpose::Send(&db),
            "codebuddy",
            home.dir.join("workspace").to_str().unwrap(),
            None,
            "hello".into(),
            Vec::new(),
            None,
            None,
            None,
            None,
            None,
            Vec::new(),
            None,
            None,
            None,
            None,
            false,
            false,
        )
        .unwrap();
        assert_eq!(launch.req.model, None);
        assert_eq!(launch.built.cleanup_files.len(), 1);
        let overlay: Value = serde_json::from_slice(
            &std::fs::read(&launch.built.cleanup_files[0]).unwrap(),
        )
        .unwrap();
        assert_eq!(overlay["model"], "channel-model");
        assert_eq!(overlay["env"]["CODEBUDDY_MODEL"], "channel-model");
        cleanup_staged_files(&launch.built.cleanup_files);
    }
}

#[cfg(test)]
mod permission_tests {
    use super::*;

    #[test]
    fn list_engines_ipc_runs_off_handler_thread() {
        let app = tauri::test::mock_builder()
            .invoke_handler(tauri::generate_handler![list_engines])
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let window = tauri::WebviewWindowBuilder::new(&app, "engine-test", Default::default())
            .build()
            .unwrap();
        let handler_thread = std::thread::current().id();
        let (sender, receiver) = std::sync::mpsc::channel();
        let webview: &tauri::Webview<tauri::test::MockRuntime> = window.as_ref();
        webview.clone().on_message(
            tauri::webview::InvokeRequest {
                cmd: "list_engines".into(),
                callback: tauri::ipc::CallbackFn(0),
                error: tauri::ipc::CallbackFn(1),
                url: if cfg!(windows) {
                    "http://tauri.localhost"
                } else {
                    "tauri://localhost"
                }
                .parse()
                .unwrap(),
                body: tauri::ipc::InvokeBody::default(),
                headers: Default::default(),
                invoke_key: tauri::test::INVOKE_KEY.to_string(),
            },
            Box::new(move |_, _, response, _, _| {
                sender
                    .send((std::thread::current().id(), response))
                    .unwrap();
            }),
        );
        let (response_thread, response) = receiver
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        assert!(matches!(response, tauri::ipc::InvokeResponse::Ok(_)));
        assert_ne!(
            handler_thread, response_thread,
            "engine detection ran inline on the IPC handler"
        );
    }

    #[test]
    fn every_registered_engine_has_an_adapter() {
        for id in crate::config::ENGINES {
            assert!(engine_by_id(id).is_some(), "{id}");
        }
    }

    /// 工具白名单是显式能力：只有实现了约束的引擎才允许被任务工作台
    /// 用于只读节点，其余引擎必须在启动时被拒绝。
    #[test]
    fn tool_constraint_support_is_explicit() {
        assert!(engine_by_id("claude").unwrap().supports_tool_constraints());
        assert!(engine_by_id("pi").unwrap().supports_tool_constraints());
        for id in ["codex", "omp", "grok", "kimi"] {
            assert!(
                !engine_by_id(id).unwrap().supports_tool_constraints(),
                "{id}"
            );
        }
    }

    fn req(permission: Option<&str>) -> SendRequest {
        SendRequest {
            session_id: None,
            workspace: PathBuf::from("/tmp"),
            prompt: "hi".to_string(),
            prompt_contributions: Vec::new(),
            native_compact: false,
            images: Vec::new(),
            model: None,
            effort: None,
            service_tier: None,
            permission: permission.map(str::to_string),
            additional_dirs: Vec::new(),
            provider_id: None,
            computer_use: None,
            memory_bot: None,
            allowed_tools: None,
            no_tools: false,
            workspace_extensions: false,
        }
    }

    #[test]
    fn workspace_extensions_require_local_unrestricted_launch_and_a_real_mount() {
        use crate::workspace_extensions::{save_omp, save_pi};
        let scratch = crate::plugins::test_support::Scratch::new();
        let db = crate::db::Db::open_at(&scratch.path("app.db")).unwrap();
        let workspace = scratch.path("project");
        std::fs::create_dir(&workspace).unwrap();
        let path = workspace.to_str().unwrap();
        db.0.lock().execute("INSERT INTO workspaces(id, path, name) VALUES ('w', ?1, 'local')", [path]).unwrap();
        let enabled = |engine: &str, remote, limited, no_tools| {
            let mut request = req(None);
            request.workspace = workspace.clone();
            if limited {
                request.allowed_tools = Some(vec!["read".into()]);
            }
            request.no_tools = no_tools;
            workspace_extensions_for_launch(&db, engine, &mut request, remote)
        };
        assert_eq!(enabled("pi", false, false, false), Ok(false));
        save_pi(&db, "w", path, true).unwrap();
        save_omp(&db, true).unwrap();
        let dir = pi_family::omp_workspace_extension_dir(&workspace);
        assert_eq!(enabled("omp", false, false, false), Ok(false));
        std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
        std::fs::write(&dir, b"not a directory").unwrap();
        assert_eq!(enabled("omp", false, false, false), Ok(false));
        std::fs::remove_file(&dir).unwrap();
        std::fs::create_dir(&dir).unwrap();
        for engine in ["pi", "omp", "codex"] {
            assert_eq!(enabled(engine, false, false, false), Ok(engine != "codex"));
            for remote in [true, false] {
                for (limited, no_tools) in [(true, false), (false, true), (true, true)] {
                    assert_eq!(enabled(engine, remote, limited, no_tools), Ok(false));
                }
            }
        }
        assert_eq!(enabled("pi", true, false, false), Ok(false));
        assert!(enabled("omp", true, false, false).unwrap_err().contains("WSL"));
        save_omp(&db, false).unwrap();
        assert_eq!(enabled("omp", true, false, false), Ok(false));
        assert_eq!(enabled("omp", false, false, false), Ok(false));
        assert_eq!(enabled("pi", false, false, false), Ok(true));
    }

    #[test]
    fn workspace_extensions_reject_partial_wsl_registrations_before_local_mount() {
        let scratch = crate::plugins::test_support::Scratch::new();
        let db = crate::db::Db::open_at(&scratch.path("app.db")).unwrap();
        let workspace = scratch.path("project");
        let path = workspace.to_str().unwrap();
        std::fs::create_dir_all(pi_family::omp_workspace_extension_dir(&workspace)).unwrap();
        db.0.lock().execute(
            "INSERT INTO workspaces(id, path, name, meta) VALUES ('w', ?1, 'remote', ?2)",
            [path, r#"{"wsl":{"distro":"Ubuntu"}}"#],
        ).unwrap();
        assert!(wsl_transport::transport_for_workspace(&db, path).is_none());
        let mut request = req(None);
        request.workspace = workspace;
        for enabled in [true, false] {
            crate::workspace_extensions::save_omp(&db, enabled).unwrap();
            let err = workspace_extensions_for_launch(&db, "omp", &mut request, false).unwrap_err();
            assert!(err.contains("WSL"));
        }
    }

    #[test]
    fn workspace_extensions_pin_the_verified_pi_transcript_and_recheck_its_cwd() {
        let _home = super::launch_tests::ScratchHome::new();
        let scratch = crate::plugins::test_support::Scratch::new();
        let db = crate::db::Db::open_at(&scratch.path("app.db")).unwrap();
        let workspace = scratch.path("A");
        let other = scratch.path("B");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::create_dir(&other).unwrap();
        let path = workspace.to_str().unwrap();
        let file = scratch.path("session.jsonl");
        let filename = file.to_str().unwrap();
        db.0.lock().execute("INSERT INTO workspaces(id, path, name) VALUES ('a', ?1, 'A')", [path]).unwrap();
        db.0.lock().execute(
            "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms)
             VALUES ('pi', 'sid', ?1, ?2, 0, 0)", [path, filename],
        ).unwrap();
        crate::workspace_extensions::save_pi(&db, "a", path, true).unwrap();
        let launch = |session: Option<&str>| {
            let mut request = req(None);
            request.workspace = workspace.clone();
            request.session_id = session.map(str::to_owned);
            request.workspace_extensions = workspace_extensions_for_launch(&db, "pi", &mut request, false).unwrap();
            argv(&pi_family::pi(), &request)
        };
        let approved = |session: Option<&str>| launch(session).iter().any(|arg| arg == "--approve");
        let header = |id: &str, cwd: &Path| {
            let line = serde_json::json!({"type":"session", "id":id, "cwd":cwd});
            std::fs::write(&file, format!("{line}\n")).unwrap();
        };
        assert!(approved(None));
        assert!(!approved(Some("sid")));
        assert!(!approved(Some("unknown")));
        header("sid", &workspace);
        db.0.lock().execute("UPDATE sessions SET workspace_path='unrelated'", []).unwrap();
        assert!(!approved(Some("sid")));
        assert!(!approved(Some(filename)));
        db.0.lock().execute("UPDATE sessions SET workspace_path=?1", [path]).unwrap();
        for selector in ["sid", filename] {
            header("sid", &workspace);
            let args = launch(Some(selector));
            assert!(args.iter().any(|arg| arg == "--approve"));
            assert!(args.windows(2).any(|pair| pair[0] == "--session" && pair[1] == filename));
            header("sid", &other);
            assert!(!approved(Some(selector)));
            header("other-id", &workspace);
            assert!(!approved(Some(selector)));
            std::fs::write(&file, "{}\n").unwrap();
            assert!(!approved(Some(selector)));
        }
    }

    #[test]
    fn pi_read_only_launch_disables_all_extensions_on_start_and_resume() {
        for session_id in [None, Some("existing-session".to_string())] {
            let mut request = req(None);
            request.session_id = session_id;
            request.workspace_extensions = true;
            request.allowed_tools = Some(vec![
                "read".into(),
                "grep".into(),
                "find".into(),
                "ls".into(),
            ]);
            let args = argv(&pi_family::pi(), &request);
            assert!(args
                .windows(2)
                .any(|args| args == ["--tools", "read,grep,find,ls"]));
            assert!(args.contains(&"--no-extensions".to_string()));
            assert!(!args.contains(&"--extension".to_string()));
            assert!(!args.contains(&"--approve".to_string()));
            assert!(!args.contains(&"--auto-approve".to_string()));
        }
    }

    #[test]
    fn pi_read_only_rejects_empty_writable_and_custom_tools() {
        for tools in [
            vec![],
            vec![""],
            vec!["read", "bash"],
            vec!["write"],
            vec!["edit"],
            vec!["custom"],
            vec!["read,bash"],
        ] {
            let mut request = req(None);
            request.allowed_tools = Some(tools.into_iter().map(str::to_string).collect());
            assert!(pi_family::pi().build_command(&request, "pi").is_err());
        }
    }

    #[test]
    fn pi_read_only_rejects_computer_use_and_omp_constraints() {
        let mut request = req(None);
        request.allowed_tools = Some(vec!["read".into()]);
        assert!(pi_family::omp().build_command(&request, "omp").is_err());
        request.computer_use = Some(true);
        assert!(pi_family::pi().build_command(&request, "pi").is_err());
    }

    /// 纯文本轮次（插件介绍翻译）：claude 必须卸掉全部内置工具、不连 MCP、
    /// 不预批任何工具、不落盘会话。
    #[test]
    fn claude_no_tools_launch_strips_tools_and_mcp() {
        let mut request = req(Some("bypass"));
        request.no_tools = true;
        let args = argv(&claude::ClaudeEngine::new(), &request);
        assert!(args.windows(2).any(|w| w == ["--tools", ""]));
        assert!(args.contains(&"--strict-mcp-config".to_string()));
        assert!(args.contains(&"--no-session-persistence".to_string()));
        assert!(args.windows(2).any(|w| w == ["--permission-mode", "default"]));
        for forbidden in [
            "--allowedTools",
            "--mcp-config",
            "--dangerously-skip-permissions",
            "--add-dir",
        ] {
            assert!(!args.contains(&forbidden.to_string()), "{forbidden} in {args:?}");
        }
    }

    #[test]
    fn pi_no_tools_launch_disables_tools_mcp_and_extensions() {
        let mut request = req(None);
        request.no_tools = true;
        request.workspace_extensions = true;
        let args = argv(&pi_family::pi(), &request);
        for flag in ["--no-tools", "--no-mcp", "--no-extensions", "--no-session"] {
            assert!(args.contains(&flag.to_string()), "{flag} missing from {args:?}");
        }
        assert!(!args.contains(&"--extension".to_string()));
        assert!(!args.contains(&"--approve".to_string()));
        assert!(!args.contains(&"--tools".to_string()));
        assert!(!pi_family::loads_served_model_bridge("pi", &request));
    }

    #[test]
    fn no_tools_is_refused_where_it_cannot_be_honored() {
        let mut request = req(None);
        request.no_tools = true;
        assert!(pi_family::omp().build_command(&request, "omp").is_err());
        request.allowed_tools = Some(vec!["read".into()]);
        assert!(pi_family::pi().build_command(&request, "pi").is_err());
        for engine in ["codex", "grok", "kimi", "opencode", "codebuddy", "omp", "agy"] {
            let engine_impl = engine_by_id(engine).unwrap();
            assert!(!engine_impl.supports_no_tools(), "{engine} claims tool-less support");
        }
        assert!(engine_by_id("claude").unwrap().supports_no_tools());
        assert!(engine_by_id("pi").unwrap().supports_no_tools());
    }

    #[test]
    fn pi_read_only_rejects_session_file_destinations() {
        for session in ["/tmp/plan.jsonl", "relative.jsonl", "../plan", "C:\\plan"] {
            let mut request = req(None);
            request.allowed_tools = Some(vec!["read".into()]);
            request.session_id = Some(session.into());
            assert!(
                pi_family::pi().build_command(&request, "pi").is_err(),
                "{session}"
            );
        }
    }

    #[test]
    fn pi_unrestricted_launch_keeps_the_ask_extension() {
        let args = argv(&pi_family::pi(), &req(None));
        assert!(args.contains(&"--extension".to_string()));
        assert!(!args.contains(&"--no-extensions".to_string()));
        assert!(!args.contains(&"--tools".to_string()));
    }

    #[test]
    fn plugin_read_only_is_opt_in_and_fails_closed() {
        for engine in crate::config::ENGINES {
            assert_eq!(plugin_agent_tools(engine, None).unwrap(), None);
            assert_eq!(plugin_agent_tools(engine, Some(false)).unwrap(), None);
            if !matches!(engine, "pi" | "codex") {
                assert!(plugin_agent_tools(engine, Some(true)).is_err(), "{engine}");
            }
        }
        assert_eq!(
            plugin_agent_tools("pi", Some(true)).unwrap(),
            Some(vec![
                "read".into(),
                "grep".into(),
                "find".into(),
                "ls".into()
            ])
        );
        assert!(plugin_agent_tools("unknown", Some(true)).is_err());
        assert_eq!(plugin_agent_tools("codex", Some(true)).unwrap(), None);
    }

    fn argv(engine: &dyn Engine, req: &SendRequest) -> Vec<String> {
        let built = engine.build_command(req, "fake-bin").unwrap();
        built
            .command
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect()
    }

    #[test]
    fn claude_computer_use_mounts_driver_mcp_and_preapproves_it() {
        let mut request = req(None);
        request.computer_use = Some(true);
        let args = argv(&claude::ClaudeEngine::new(), &request);
        let at = args
            .iter()
            .position(|a| a == "--mcp-config")
            .unwrap_or_else(|| panic!("{args:?}"));
        let config: Value =
            serde_json::from_str(&args[at + 1]).expect("mcp config must be inline JSON");
        let server = &config["mcpServers"]["ccgui-computer"];
        assert_eq!(server["args"], serde_json::json!([]));
        // The driver is the separate helper binary, never this executable.
        assert_eq!(
            std::path::Path::new(server["command"].as_str().unwrap_or_default())
                .file_stem()
                .and_then(|s| s.to_str()),
            Some(crate::computer_use::HELPER_BIN)
        );
        // Pre-approved: a click-per-approval loop would be unusable.
        let tools_at = args
            .iter()
            .position(|a| a == "--allowedTools")
            .unwrap_or_else(|| panic!("{args:?}"));
        assert!(
            args[tools_at + 1..].contains(&"mcp__ccgui-computer".to_string()),
            "{args:?}"
        );
        // Off by default: no driver, no pre-approval.
        let off = argv(&claude::ClaudeEngine::new(), &req(None));
        assert!(!off.contains(&"--mcp-config".to_string()));
        assert!(!off.contains(&"mcp__ccgui-computer".to_string()));
    }

    #[test]
    fn claude_memory_mounts_tool_mcp_and_preapproves_it() {
        let mut request = req(None);
        request.memory_bot = Some("bot-1".into());
        let args = argv(&claude::ClaudeEngine::new(), &request);
        let at = args
            .iter()
            .position(|a| a == "--mcp-config")
            .unwrap_or_else(|| panic!("{args:?}"));
        let config: Value =
            serde_json::from_str(&args[at + 1]).expect("mcp config must be inline JSON");
        let server = &config["mcpServers"]["ccgui-memory"];
        assert_eq!(
            server["args"],
            serde_json::json!(["--memory-mcp", "--bot-id", "bot-1"])
        );
        // 单条 --allowedTools 前缀覆盖该服务器的全部工具。
        let tools_at = args
            .iter()
            .position(|a| a == "--allowedTools")
            .unwrap_or_else(|| panic!("{args:?}"));
        assert!(
            args[tools_at + 1..].contains(&"mcp__ccgui-memory".to_string()),
            "{args:?}"
        );
        // 两个工具同时开启时合并进同一个 --mcp-config。
        let mut both = request.clone();
        both.computer_use = Some(true);
        let args = argv(&claude::ClaudeEngine::new(), &both);
        assert_eq!(
            args.iter().filter(|a| *a == "--mcp-config").count(),
            1,
            "{args:?}"
        );
        let at = args.iter().position(|a| a == "--mcp-config").unwrap();
        let config: Value = serde_json::from_str(&args[at + 1]).unwrap();
        assert!(config["mcpServers"]["ccgui-memory"].is_object());
        assert!(config["mcpServers"]["ccgui-computer"].is_object());
        // 默认不挂：也没有任何 mcp__ 前缀被预批准。
        let off = argv(&claude::ClaudeEngine::new(), &req(None));
        assert!(!off.contains(&"--mcp-config".to_string()));
        assert!(!off.iter().any(|a| a.starts_with("mcp__")));
    }

    #[test]
    fn codex_memory_mounts_tool_mcp_through_process_overrides() {
        let mut request = req(None);
        request.memory_bot = Some("bot-1".into());
        let built = codex::CodexEngine
            .host_command(&request, "fake-bin")
            .unwrap();
        let args: Vec<String> = built
            .command
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(
            args.iter()
                .any(|a| a.starts_with("mcp_servers.ccgui-memory.command=")),
            "{args:?}"
        );
        let args_value = args
            .iter()
            .find(|a| a.starts_with("mcp_servers.ccgui-memory.args="))
            .unwrap_or_else(|| panic!("{args:?}"));
        assert!(args_value.contains("--memory-mcp"), "{args_value}");
        assert!(args_value.contains("\"bot-1\""), "{args_value}");
        // 默认不挂。
        let off = codex::CodexEngine.host_command(&req(None), "fake-bin").unwrap();
        assert!(!off.command.as_std().get_args().any(|a| a
            .to_string_lossy()
            .contains("ccgui-memory")));
    }

    #[test]
    fn engine_info_exposes_computer_use_support_under_its_camel_case_key() {
        // The composer's /ccgui-cua gate reads `supportsComputerUse` off
        // list_engines; a rename (or a lost rename_all) would make the field
        // read undefined and refuse every engine. Pin the wire name.
        let info = EngineInfo {
            id: "claude".into(),
            available: true,
            enabled: true,
            plan: PlanApproval::Legacy,
            supports_images: true,
            supports_computer_use: true,
            supports_memory: true,
            supports_effort: true,
            supports_tool_constraints: false,
            permissions: vec!["auto".into()],
        };
        let json = serde_json::to_value(&info).expect("EngineInfo serializes");
        assert_eq!(json["supportsComputerUse"], serde_json::json!(true));
        assert_eq!(json["supportsMemory"], serde_json::json!(true));
        assert!(json.get("supports_computer_use").is_none());
    }

    #[test]
    fn pi_prompt_rides_the_rpc_prompt_command() {
        // pi 也走 rpc 模式(提问桥扩展需要):prompt 是 stdin NDJSON 命令的
        // message 字段,多行文本不再被 Windows 的 cmd.exe shim 截断。
        let mut request = req(None);
        request.prompt = "first line\nsecond line\n%PATH%".to_string();
        let built = pi_family::pi().build_command(&request, "fake-bin").unwrap();
        let args: Vec<String> = built
            .command
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(args.windows(2).any(|w| w == ["--mode", "rpc"]), "{args:?}");
        // The ask bridge extension rides along via --extension.
        let at = args
            .iter()
            .position(|a| a == "--extension")
            .expect("{args:?}");
        assert!(args[at + 1].ends_with("ccgui-ask-bridge.ts"), "{args:?}");
        assert!(!args.iter().any(|a| a.contains("first line")), "{args:?}");
        let payload = built.stdin_payload.expect("rpc prompt must ride stdin");
        let mut lines = payload.lines();
        // pi 只有 v1:没有 negotiate_protocol 前导。
        let state: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
        assert_eq!(state["type"], "get_state");
        let prompt: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
        assert_eq!(prompt["type"], "prompt");
        assert_eq!(prompt["message"], request.prompt);
        assert!(
            lines.next().is_none(),
            "unexpected extra command: {payload}"
        );
        // 末尾不得自带换行:writer 统一补 `\n`,自带会在 rpc stdin 上产生
        // 空行,pi 回一帧 `command:"parse"` 失败响应(parse 错误警告横幅)。
        assert!(
            !payload.ends_with('\n'),
            "writer appends the terminator: {payload:?}"
        );
        assert!(built.keep_stdin_open);
    }

    #[test]
    fn omp_prompt_rides_the_rpc_prompt_command() {
        // rpc-ui 模式拒绝位置参数与 @file:prompt 是 stdin NDJSON 命令里的
        // message 字段,图片是命令里的 base64 payload,argv 只带协议 flags。
        // 图片走 prompt 命令的 base64 字段(load_image 覆盖),这里纯文本即可。
        let mut request = req(None);
        request.prompt = "first line\nsecond line".to_string();
        let built = pi_family::omp()
            .build_command(&request, "fake-bin")
            .unwrap();
        let args: Vec<String> = built
            .command
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(
            args.windows(2).any(|w| w == ["--mode", "rpc-ui"]),
            "{args:?}"
        );
        assert!(!args.contains(&"--print".to_string()), "{args:?}");
        assert!(!args.iter().any(|a| a.contains("first line")), "{args:?}");
        let payload = built.stdin_payload.expect("rpc prompt must ride stdin");
        let mut lines = payload.lines();
        assert!(lines.next().unwrap().contains("negotiate_protocol"));
        assert!(lines.next().unwrap().contains("get_state"));
        let prompt: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
        assert_eq!(prompt["type"], "prompt");
        assert_eq!(prompt["message"], "first line\nsecond line");
        assert!(
            lines.next().is_none(),
            "unexpected extra command: {payload}"
        );
        // The question answer frames write back over this same stdin.
        assert!(built.keep_stdin_open);
    }

    #[test]
    fn omp_fast_tier_is_explicit_and_independent_of_effort() {
        let mut request = req(None);
        request.model = Some("openai-codex/gpt-5.4".into());
        request.effort = Some("high".into());
        for tier in [None, Some("priority"), Some("default")] {
            request.service_tier = tier.map(str::to_string);
            let args = argv(&pi_family::omp(), &request);
            let actual = args
                .iter()
                .position(|a| a == "--service-tier")
                .map(|i| args[i + 1].as_str());
            assert_eq!(actual, tier);
            assert!(args.windows(2).any(|a| a == ["--thinking", "high"]));
        }
    }

    #[test]
    fn omp_fast_tier_does_not_leak_to_other_models_or_pi() {
        let mut request = req(None);
        request.service_tier = Some("priority".into());
        for model in [
            None,
            Some("anthropic/claude"),
            Some("google/gemini"),
            Some("gpt-5.4"),
            Some("openai/"),
            Some("openai/gpt-5.4"),
            Some("openai-codex/"),
            Some("custom/gpt-5.4"),
        ] {
            request.model = model.map(str::to_string);
            assert!(!argv(&pi_family::omp(), &request)
                .iter()
                .any(|a| a == "--service-tier"));
        }
        request.model = Some("openai-codex/gpt-5.4".into());
        assert!(!argv(&pi_family::pi(), &request)
            .iter()
            .any(|a| a == "--service-tier"));
        assert!(argv(&pi_family::omp(), &request)
            .iter()
            .any(|a| a == "--service-tier"));
        request.service_tier = Some("invalid".into());
        assert!(pi_family::omp()
            .build_command(&request, "fake-bin")
            .is_err());
    }

    #[test]
    fn omp_tier_settings_are_backward_compatible_and_roundtrip() {
        let mut settings: crate::settings::AppSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.omp_openai_service_tier, None);
        for tier in [Some("priority"), Some("default"), None] {
            settings.omp_openai_service_tier = tier.map(str::to_string);
            let encoded = serde_json::to_string(&settings).unwrap();
            let decoded: crate::settings::AppSettings = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded.omp_openai_service_tier.as_deref(), tier);
        }
    }

    #[test]
    fn unsupported_mode_falls_back_to_first_supported() {
        // codex/omp/dsh 的 typed 计划适配器已接通:plan 不再回退 auto。
        let codex = codex::CodexEngine;
        assert_eq!(codex.resolve_permission(Some("plan")), "plan");
        assert_eq!(codex.resolve_permission(Some("manual")), "manual");
        assert_eq!(codex.resolve_permission(None), "auto");
        assert_eq!(pi_family::omp().resolve_permission(Some("plan")), "plan");
        assert_eq!(dsh::DshEngine.resolve_permission(Some("plan")), "plan");
        // 未接通引擎保持回退(门禁 ensure_plan_approval 先拒绝显式 plan,
        // 回退只是防御层)。
        assert_eq!(pi_family::pi().resolve_permission(Some("plan")), "auto");
        let grok = grok::GrokEngine;
        assert_eq!(grok.resolve_permission(Some("auto")), "bypass");
        assert_eq!(grok.resolve_permission(Some("plan")), "bypass");
    }

    #[test]
    fn claude_maps_modes_to_permission_flags() {
        let e = claude::ClaudeEngine::new();
        let auto = argv(&e, &req(Some("auto")));
        assert!(auto.contains(&"--permission-mode".to_string()));
        assert!(auto.contains(&"acceptEdits".to_string()));
        assert!(!auto.contains(&"--dangerously-skip-permissions".to_string()));
        // Headless cannot prompt: auto pre-approves the read-only network
        // tools acceptEdits does not cover, or every web call is denied.
        assert!(auto
            .windows(3)
            .any(|w| w == ["--allowedTools", "WebSearch", "WebFetch"]));

        let manual = argv(&e, &req(Some("manual")));
        assert!(manual.contains(&"default".to_string()));
        assert!(!manual.contains(&"--allowedTools".to_string()));

        let plan = argv(&e, &req(Some("plan")));
        assert!(plan.contains(&"plan".to_string()));

        let bypass = argv(&e, &req(Some("bypass")));
        assert!(bypass.contains(&"--dangerously-skip-permissions".to_string()));
        assert!(!bypass.contains(&"--permission-mode".to_string()));
    }

    #[test]
    fn codex_maps_modes_to_sandbox_flags() {
        let e = codex::CodexEngine;
        let auto = argv(&e, &req(Some("auto")));
        assert!(auto.contains(&"sandbox_mode=\"workspace-write\"".to_string()));
        assert!(!auto.contains(&"--dangerously-bypass-approvals-and-sandbox".to_string()));

        let manual = argv(&e, &req(Some("manual")));
        assert!(manual.contains(&"sandbox_mode=\"read-only\"".to_string()));

        let bypass = argv(&e, &req(Some("bypass")));
        assert!(bypass.contains(&"--dangerously-bypass-approvals-and-sandbox".to_string()));
    }

    #[test]
    fn codex_resume_avoids_unsupported_sandbox_flag() {
        // `codex exec resume` rejects --sandbox (clap exit 2); the sandbox must
        // travel via -c sandbox_mode on both fresh and resumed sessions.
        let e = codex::CodexEngine;
        let mut resume = req(Some("manual"));
        resume.session_id = Some("00000000-0000-0000-0000-000000000000".to_string());
        let args = argv(&e, &resume);
        assert!(args.contains(&"resume".to_string()));
        assert!(!args.contains(&"--sandbox".to_string()));
        assert!(args.contains(&"sandbox_mode=\"read-only\"".to_string()));

        let fresh = argv(&e, &req(Some("auto")));
        assert!(!fresh.contains(&"--sandbox".to_string()));
        assert!(fresh.contains(&"sandbox_mode=\"workspace-write\"".to_string()));
    }

    #[test]
    fn codex_prompt_goes_through_stdin_not_argv() {
        // Windows resolves npm codex to a `.cmd` shim spawned via `cmd /c`;
        // cmd.exe cuts a multiline argument at the first newline, so only line
        // 1 ever reached the model. The prompt must ride stdin (`-`) verbatim.
        let e = codex::CodexEngine;
        let mut request = req(Some("auto"));
        request.prompt = "first line\nmodel = \"gpt-5\"\n%PATH%".to_string();
        let built = e.build_command(&request, "fake-bin").unwrap();
        let args: Vec<String> = built
            .command
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(args.contains(&"-".to_string()));
        assert!(!args.iter().any(|a| a.contains("first line")));
        assert_eq!(
            built.stdin_payload.as_deref(),
            Some(request.prompt.as_str())
        );

        let mut resume = req(Some("auto"));
        resume.session_id = Some("00000000-0000-0000-0000-000000000000".to_string());
        let built = e.build_command(&resume, "fake-bin").unwrap();
        let args: Vec<String> = built
            .command
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(args.contains(&"-".to_string()));
        assert_eq!(built.stdin_payload.as_deref(), Some("hi"));
    }

    #[test]
    fn kimi_prompt_mode_never_combines_interactive_permission_flags() {
        let e = kimi::KimiEngine;
        let auto = argv(&e, &req(Some("auto")));
        assert!(!auto.contains(&"--yolo".to_string()));
        assert!(!auto.contains(&"--plan".to_string()));

        assert!(e.build_command(&req(Some("plan")), "kimi").is_err());

        let bypass = argv(&e, &req(Some("bypass")));
        assert!(!bypass.contains(&"--yolo".to_string()));
        assert!(!bypass.contains(&"--auto".to_string()));

        // Manual is unsupported: falls back to auto (no flags).
        let manual = argv(&e, &req(Some("manual")));
        assert!(!manual.contains(&"--yolo".to_string()));
        assert!(!manual.contains(&"--plan".to_string()));
    }

    #[test]
    fn plan_capability_matrix_matches_the_adapter_evidence() {
        // 能力矩阵(验收规格 §2 末行断言的新形态):适配器已接通的引擎声明
        // Typed(reviewKind 与协议生命周期一致),门禁放行 plan;未接通的
        // 保持 fail-closed,显式 plan 请求在构建命令与 spawn 之前受控拒绝,
        // 禁止降级 auto/bypass。各引擎适配器的细节断言(命令行/帧/正文)
        // 在各自模块的测试里,这里只锁矩阵与门禁。
        let typed: Vec<(Box<dyn Engine>, plan_review::PlanReviewKind)> = vec![
            (
                Box::new(pi_family::omp()),
                plan_review::PlanReviewKind::NativeRequest,
            ),
            (
                Box::new(codex::CodexEngine),
                plan_review::PlanReviewKind::NextTurn,
            ),
            (
                Box::new(dsh::DshEngine),
                plan_review::PlanReviewKind::NativeRequest,
            ),
        ];
        for (engine, kind) in typed {
            let id = engine.id().to_string();
            match engine.plan_approval() {
                PlanApproval::Typed { review_kind, .. } => assert_eq!(review_kind, kind, "{id}"),
                other => panic!("{id} must be Typed, got {other:?}"),
            }
            assert!(
                engine.supported_permissions().contains(&"plan"),
                "{id} picker must offer plan"
            );
            assert!(
                ensure_plan_approval(&id, engine.as_ref(), Some("plan")).is_ok(),
                "{id} plan request must pass the gate"
            );
            assert!(ensure_plan_approval(&id, engine.as_ref(), Some("auto")).is_ok());
        }

        let unavailable: Vec<Box<dyn Engine>> = vec![
            Box::new(pi_family::pi()),
            Box::new(grok::GrokEngine),
            Box::new(qoder::QoderEngine::new(qoder::QoderDistribution::Global)),
            Box::new(qoder::QoderEngine::new(qoder::QoderDistribution::Cn)),
        ];
        for engine in unavailable {
            let id = engine.id().to_string();
            assert!(
                matches!(engine.plan_approval(), PlanApproval::Unavailable { .. }),
                "{id} must stay fail-closed until its adapter is proven"
            );
            assert!(
                !engine.supported_permissions().contains(&"plan"),
                "{id} picker must not offer plan"
            );
            let refusal = ensure_plan_approval(&id, engine.as_ref(), Some("plan"));
            let Err(message) = refusal else {
                panic!("{id} plan request must be refused before spawn");
            };
            assert!(message.contains("cannot run a human-approved plan"), "{message}");
            assert!(ensure_plan_approval(&id, engine.as_ref(), Some("auto")).is_ok());
        }

        // omp 计划会话的真实入口是 ACP 传输(--mode acp),不是自动批准的
        // --plan-yolo;细节断言见 pi_family::tests。
        let mut plan_req = req(Some("plan"));
        plan_req.model = Some("openai-codex/gpt-5.4".into());
        let plan = argv(&pi_family::omp(), &plan_req);
        assert!(plan.contains(&"--mode".to_string()));
        assert!(!plan.contains(&"--plan-yolo".to_string()));
        assert!(!plan.contains(&"--plan-yolo-into".to_string()));
        assert!(!plan.contains(&"--auto-approve".to_string()));

        // auto/bypass 路径不受计划门禁影响:模型原样传递,不强制降级。
        let mut auto_req = req(Some("auto"));
        auto_req.model = Some("openai-codex/gpt-5.4".into());
        let auto = argv(&pi_family::omp(), &auto_req);
        let pin = auto.iter().position(|a| a == "--model").expect("model flag");
        assert_eq!(auto[pin + 1], "openai-codex/gpt-5.4");
        assert!(!auto.contains(&"--auto-approve".to_string()));
        let bypass = argv(&pi_family::omp(), &req(Some("bypass")));
        assert!(bypass.contains(&"--auto-approve".to_string()));
        assert!(!bypass.contains(&"--plan-yolo".to_string()));

        // pi never receives approval flags either, whatever it is asked for.
        for mode in [Some("plan"), Some("bypass"), Some("manual")] {
            let args = argv(&pi_family::pi(), &req(mode));
            assert!(!args.contains(&"--plan-yolo".to_string()), "{args:?}");
            assert!(!args.contains(&"--auto-approve".to_string()), "{args:?}");
        }
    }

    #[test]
    fn claude_passes_granted_dirs_as_add_dir() {
        let e = claude::ClaudeEngine::new();
        let mut r = req(Some("auto"));
        // Workspace itself, blanks and duplicates must not reach argv.
        r.additional_dirs = vec![
            "/data/shared".to_string(),
            "/tmp".to_string(),
            "   ".to_string(),
            "/data/shared".to_string(),
        ];
        let args = argv(&e, &r);
        let pairs: Vec<&[String]> = args.windows(2).filter(|w| w[0] == "--add-dir").collect();
        assert_eq!(pairs.len(), 1, "{args:?}");
        assert_eq!(pairs[0][1], "/data/shared");

        // Other engines have no equivalent flag: the field stays inert.
        let codex_args = argv(&codex::CodexEngine, &r);
        assert!(!codex_args.iter().any(|a| a == "--add-dir"));
    }

    #[test]
    fn grok_always_approves_regardless_of_request() {
        let e = grok::GrokEngine;
        for mode in [
            Some("auto"),
            Some("manual"),
            Some("plan"),
            Some("bypass"),
            None,
        ] {
            assert!(argv(&e, &req(mode)).contains(&"--always-approve".to_string()));
        }
    }
}
#[cfg(test)]
mod retry_lifecycle_tests {
    use super::*;

    #[derive(Default)]
    struct CollectingEmitter(Mutex<Vec<Value>>);

    impl event_sink::Emit for CollectingEmitter {
        fn emit_json(&self, _name: &str, raw_json: &str) {
            self.0
                .lock()
                .unwrap()
                .extend(serde_json::from_str::<Vec<Value>>(raw_json).unwrap());
        }
    }

    fn test_followup_prefs() -> registry::FollowupPrefs {
        registry::FollowupPrefs {
            workspace: Default::default(),
            bin: "claude".into(),
            signature: Some([0; 32]),
            provider_id: None,
        }
    }

    #[test]
    fn rollout_budget_targets_only_a_local_codex_session() {
        let id = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
        assert_eq!(rollout_budget_session("codex", true, Some(id)), Some(id));
        assert_eq!(rollout_budget_session("codex", false, Some(id)), None);
        assert_eq!(rollout_budget_session("claude", true, Some(id)), None);
        assert_eq!(rollout_budget_session("codex", true, None), None);
        assert_eq!(rollout_budget_session("codex", true, Some("  ")), None);
    }

    #[test]
    fn rollout_budget_uses_the_launches_codex_home() {
        let home = PathBuf::from("E:/tmp/channel-codex-home");
        let mut command = Command::new("codex");
        command.env("CODEX_HOME", &home);
        assert_eq!(codex_home_for_command(&command), home);
    }

    /// Done with a background task pending settles the turn but parks the run
    /// as idle-for-follow-up; the follow-up's first content reopens it, and a
    /// done with nothing pending closes it for good.
    #[tokio::test]
    async fn done_with_pending_background_task_parks_and_resumes_the_run() {
        let emitter = Arc::new(CollectingEmitter::default());
        let registry = Arc::new(ProcessRegistry::default());
        let core = TurnCore {
            sink: event_sink::EventSink::new(emitter.clone()),
            registry: Arc::clone(&registry),
            engine_id: "claude".to_string(),
            run_id: "bg-run".to_string(),
            db: None,
            followup: Some(test_followup_prefs()),
        };
        let mut state = TurnState::new(Some("s-1".to_string()));
        let done = || EngineEvent::Done {
            session_id: None,
            usage: None,
        };

        core.dispatch_event(&mut state, EngineEvent::BackgroundTasks { pending: 1 });
        core.dispatch_event(&mut state, done());
        assert!(!state.saw_done, "the run must stay open for the follow-up turn");
        assert_eq!(
            registry
                .awaiting_followup("s-1")
                .as_ref()
                .map(|a| a.run_id.as_str()),
            Some("bg-run")
        );

        let parked = registry.awaiting_followup("s-1").unwrap();
        core.dispatch_event(&mut state, EngineEvent::BackgroundTasks { pending: 0 });
        assert!(
            registry.is_awaiting_followup("bg-run"),
            "MCP still awaits the final answer"
        );
        assert!(registry.awaiting_followup("s-1").is_none());
        assert!(registry.take_awaiting_followup(&parked).is_none());
        core.dispatch_event(&mut state, EngineEvent::Delta("later".to_string()));
        assert!(state.followup_deadline.is_none());
        let send = deliver_to_idle_followup(&registry, &parked, "new", Some("late".into())).await;
        assert_eq!(send.unwrap_err(), "CCGUI_FOLLOWUP_CHANGED");
        assert!(
            registry.awaiting_followup("s-1").is_none(),
            "resumed run is no longer idle"
        );

        core.dispatch_event(&mut state, done());
        assert!(state.saw_done);
        core.sink.flush();
        let kinds: Vec<_> = emitter
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|event| event["kind"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(kinds, ["done", "turn_resumed", "delta", "done"]);
    }

    #[tokio::test]
    async fn terminal_error_cannot_be_followed_by_live_retry_events() {
        let emitter = Arc::new(CollectingEmitter::default());
        let core = TurnCore {
            sink: event_sink::EventSink::new(emitter.clone()),
            registry: Arc::new(ProcessRegistry::default()),
            engine_id: "omp".to_string(),
            run_id: "settled-run".to_string(),
            db: None,
            followup: None,
        };
        let mut state = TurnState::new(Some("session".to_string()));
        for event in [
            EngineEvent::Error("retry exhausted".to_string()),
            EngineEvent::Retry {
                attempt: 1,
                max: 50,
                message: "socket closed".to_string(),
            },
            EngineEvent::Warn("late request error".to_string()),
            EngineEvent::Done {
                session_id: None,
                usage: None,
            },
        ] {
            core.dispatch_event(&mut state, event);
        }
        core.sink.flush();
        let events = emitter.0.lock().unwrap();
        let kinds: Vec<_> = events
            .iter()
            .map(|event| event["kind"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["error"], "a settled run must not send live events");
    }

    async fn replay_cli_output(lines: &[Value]) -> Vec<Value> {
        replay_engine_output("omp", Box::new(pi_family::omp()), lines).await
    }

    async fn replay_engine_output(
        engine_id: &str,
        engine_impl: Box<dyn Engine>,
        lines: &[Value],
    ) -> Vec<Value> {
        let path = std::env::temp_dir().join(format!("ccgui-retry-{}.jsonl", uuid::Uuid::new_v4()));
        let mut text = lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        text.push('\n');
        std::fs::write(&path, text).unwrap();
        let mut command = tokio::process::Command::new(if cfg!(windows) { "cmd" } else { "cat" });
        if cfg!(windows) {
            command.args(["/d", "/c", "type"]);
        }
        let mut child = command
            .arg(&path)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let emitter = Arc::new(CollectingEmitter::default());
        let ctx = RunContext {
            core: TurnCore {
                sink: event_sink::EventSink::new(emitter.clone()),
                registry: Arc::new(ProcessRegistry::default()),
                engine_id: engine_id.to_string(),
                run_id: "pipe-retry-run".to_string(),
                db: None,
                // Chat-eligible so claude replays exercise follow-up parking.
                followup: Some(test_followup_prefs()),
            },
            engine_impl,
            pid: child.id().unwrap(),
            preassigned_session_id: Some("session".to_string()),
            initial_model: None,
            comparison_model: None,
            initial_effort: None,
            child: Arc::new(TokioMutex::new(child)),
            killed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            cleanup_files: vec![path],
            mcp_restore: None,
            stderr_buf: Arc::new(Mutex::new(String::new())),
            stdout_plain_buf: Arc::new(Mutex::new(String::new())),
            // Windows-only guard field the production constructor fills; this
            // test spawns a plain child, so there is no job object to hold.
            #[cfg(windows)]
            _tree_guard: None,
        };
        reader::run_reader(stdout, ctx).await;
        let events = std::mem::take(&mut *emitter.0.lock().unwrap());
        events
    }

    /// Old CLIs print startup failures (usage/config errors, node crashes)
    /// to stdout as plain text: parse_line drops non-JSON lines, so the
    /// settle path must fall back to the captured plain tail when stderr
    /// is empty — otherwise the banner is a bare exit code.
    #[tokio::test]
    async fn plain_stdout_tail_surfaces_on_failed_exit_without_stderr() {
        let mut command = tokio::process::Command::new(if cfg!(windows) { "cmd" } else { "sh" });
        if cfg!(windows) {
            command.args(["/c", "echo error: unrecognized arguments: --json & exit 1"]);
        } else {
            command.args(["-c", "echo 'error: unrecognized arguments: --json'; exit 1"]);
        }
        let mut child = command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let emitter = Arc::new(CollectingEmitter::default());
        let ctx = RunContext {
            core: TurnCore {
                sink: event_sink::EventSink::new(emitter.clone()),
                registry: Arc::new(ProcessRegistry::default()),
                engine_id: "codex".to_string(),
                run_id: "plain-stdout-run".to_string(),
                db: None,
                followup: None,
            },
            engine_impl: Box::new(codex::CodexEngine),
            pid: child.id().unwrap(),
            preassigned_session_id: None,
            initial_model: None,
            comparison_model: None,
            initial_effort: None,
            child: Arc::new(TokioMutex::new(child)),
            killed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            cleanup_files: Vec::new(),
            mcp_restore: None,
            stderr_buf: Arc::new(Mutex::new(String::new())),
            stdout_plain_buf: Arc::new(Mutex::new(String::new())),
            // See the pipe-retry constructor above.
            #[cfg(windows)]
            _tree_guard: None,
        };
        reader::run_reader(stdout, ctx).await;
        let events = std::mem::take(&mut *emitter.0.lock().unwrap());
        let last = events.last().unwrap();
        assert_eq!(last["kind"], "error");
        let data = last["data"].as_str().unwrap();
        assert!(data.contains("codex exited with status"), "{data}");
        assert!(data.contains("unrecognized arguments"), "{data}");
    }

    fn claude_text_delta(text: &str) -> Value {
        serde_json::json!({"type":"stream_event","event":{
            "type":"content_block_delta","index":0,
            "delta":{"type":"text_delta","text":text}}})
    }

    fn claude_result() -> Value {
        serde_json::json!({"type":"result","subtype":"success","is_error":false,
            "usage":{"input_tokens":10,"output_tokens":1,"total_tokens":11}})
    }

    fn claude_tasks_changed(task_ids: &[&str]) -> Value {
        let tasks: Vec<Value> = task_ids
            .iter()
            .map(|id| serde_json::json!({"task_id":id,"task_type":"local_bash"}))
            .collect();
        serde_json::json!({"type":"system","subtype":"background_tasks_changed","tasks":tasks})
    }

    #[tokio::test]
    async fn claude_background_subagent_does_not_resume_parent_turn() {
        use serde_json::json;

        let mut followup = claude_text_delta("parent reply");
        followup["parent_tool_use_id"] = Value::Null;
        let events = replay_engine_output(
            "claude",
            Box::new(claude::ClaudeEngine::new()),
            &[
                json!({"type":"system","subtype":"background_tasks_changed",
                    "tasks":[{"task_id":"bg1","task_type":"local_agent"}]}),
                claude_text_delta("parent started"),
                claude_result(),
                // CLI 2.1.346 sends child tool results as full user messages.
                json!({"type":"assistant","parent_tool_use_id":"agent1",
                    "message":{"model":"child-model","content":[{"type":"tool_use","id":"read1","name":"Read"}]}}),
                json!({"type":"user","parent_tool_use_id":"agent1","message":{"content":[
                    {"type":"tool_result","tool_use_id":"read1","content":"child output"}]}}),
                json!({"type":"stream_event","parent_tool_use_id":"agent1","event":{
                    "type":"content_block_delta","index":0,
                    "delta":{"type":"text_delta","text":"child output"}}}),
                json!({"type":"system","subtype":"task_notification","task_id":"bg1","status":"completed"}),
                claude_tasks_changed(&[]),
                followup,
                claude_result(),
            ],
        )
        .await;
        let kinds: Vec<_> = events.iter().map(|e| e["kind"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["message", "delta", "done", "message", "turn_resumed", "delta", "done"]);
        assert_eq!(events[1]["data"], "parent started");
        assert_eq!(events[5]["data"], "parent reply");
        let output = json!(events).to_string();
        assert!(!output.contains("read1") && !output.contains("child output"));
    }

    /// Event order captured from the real CLI (`run_in_background` Bash):
    /// result #1 lands while the task still runs, the CLI then starts a
    /// second turn on its own when the task completes and reports there.
    #[tokio::test]
    async fn claude_background_task_followup_turn_is_not_dropped() {
        let events = replay_engine_output(
            "claude",
            Box::new(claude::ClaudeEngine::new()),
            &[
                serde_json::json!({"type":"system","subtype":"init"}),
                claude_tasks_changed(&["bg1"]),
                serde_json::json!({"type":"system","subtype":"task_started","task_id":"bg1"}),
                claude_text_delta("started"),
                claude_result(),
                serde_json::json!({"type":"system","subtype":"task_notification","task_id":"bg1","status":"completed"}),
                claude_tasks_changed(&[]),
                serde_json::json!({"type":"system","subtype":"init"}),
                claude_text_delta("background task finished"),
                claude_result(),
            ],
        )
        .await;
        let kinds: Vec<_> = events
            .iter()
            .map(|event| event["kind"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            ["message", "message", "delta", "done", "message", "turn_resumed", "delta", "done"],
            "{events:?}"
        );
        assert_eq!(events[4]["data"]["result"]["claudeTask"]["status"], "completed");
        assert_eq!(events[6]["data"], "background task finished");
    }

    #[tokio::test]
    async fn claude_stopped_resident_task_settles_without_a_turn_result() {
        let events = replay_engine_output(
            "claude",
            Box::new(claude::ClaudeEngine::new()),
            &[
                claude_tasks_changed(&["bg1"]),
                claude_text_delta("started"),
                claude_result(),
                serde_json::json!({"type":"system","subtype":"task_progress","task_id":"bg1","last_tool_name":"Bash"}),
                serde_json::json!({"type":"control_response","response":{"request_id":"ccgui-task-stop","subtype":"success"}}),
                serde_json::json!({"type":"system","subtype":"task_notification","task_id":"bg1","status":"stopped"}),
                claude_tasks_changed(&[]),
            ],
        )
        .await;
        let kinds: Vec<_> = events.iter().map(|event| event["kind"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["message", "delta", "done", "message", "message"], "{events:?}");
        assert_eq!(events[3]["data"]["result"]["claudeTask"]["status"], "running");
        assert_eq!(events[4]["data"]["result"]["claudeTask"], serde_json::json!({
            "id": "bg1", "status": "stopped",
        }));
    }

    #[tokio::test]
    async fn claude_stop_reply_keeps_the_resident_process_eligible_for_followup() {
        let emitter = Arc::new(CollectingEmitter::default());
        let registry = Arc::new(ProcessRegistry::default());
        let core = TurnCore {
            sink: event_sink::EventSink::new(emitter.clone()),
            registry: Arc::clone(&registry),
            engine_id: "claude".into(),
            run_id: "claude-task-control".into(),
            db: None,
            followup: Some(test_followup_prefs()),
        };
        let engine = claude::ClaudeEngine::new();
        let mut state = TurnState::new(Some("claude-task-session".into()));
        let mut feed = |frame: Value| {
            let mut events = Vec::new();
            engine.parse_line(&frame.to_string(), &mut events);
            for event in events {
                core.dispatch_event(&mut state, event);
            }
        };
        feed(claude_tasks_changed(&["bg1", "bg2"]));
        feed(claude_result());
        assert!(activity::owns_claude_task(&core.run_id, "bg1", None));
        let mut reply = registry
            .register_pending_rpc_reply(&core.run_id, "ccgui-task-stop")
            .unwrap();
        feed(serde_json::json!({"type":"control_response","response":{
            "request_id":"ccgui-task-stop","subtype":"success","response":{}
        }}));
        feed(serde_json::json!({"type":"system","subtype":"task_notification","task_id":"bg1","status":"stopped"}));
        feed(claude_tasks_changed(&["bg2"]));
        assert!(reply.try_recv().expect("stop request was acknowledged").is_ok());
        assert!(!activity::owns_claude_task(&core.run_id, "bg1", None));
        assert!(activity::owns_claude_task(&core.run_id, "bg2", None));
        let parked = registry
            .awaiting_followup("claude-task-session")
            .expect("stopped sibling keeps the parked process eligible for follow-up");
        assert_eq!(parked.run_id, core.run_id);
        assert!(registry.take_awaiting_followup(&parked).is_some());

        feed(serde_json::json!({"type":"system","subtype":"task_notification","task_id":"bg2","status":"completed"}));
        feed(claude_tasks_changed(&[]));
        feed(claude_text_delta("sibling finished"));
        feed(claude_result());
        core.sink.flush();
        let events = emitter.0.lock().unwrap();
        let resumed: Vec<_> = events.iter().enumerate()
            .filter(|(_, event)| event["kind"] == "turn_resumed")
            .map(|(index, _)| index).collect();
        assert_eq!(resumed, [events.len() - 3], "{events:?}");
        assert_eq!(events[resumed[0] + 1]["data"], "sibling finished");
        assert_eq!(events.last().unwrap()["kind"], "done");
        activity::end(&core.run_id);
    }

    #[tokio::test]
    async fn claude_control_rechecks_both_requests_at_the_pipe_and_keeps_tasks_across_turns() {
        use std::future::Future;
        use tokio::io::AsyncBufReadExt;

        let engine = claude::ClaudeEngine::new();
        let activity_run = "claude-task-registry-run";
        let feed = |frame: Value| {
            let mut events = Vec::new();
            engine.parse_line(&frame.to_string(), &mut events);
            for event in &events {
                activity::observe(activity_run, "claude", event);
            }
        };
        let mut command = if cfg!(windows) {
            let mut command = tokio::process::Command::new("cmd");
            command.args(["/C", "more"]);
            command
        } else {
            tokio::process::Command::new("cat")
        };
        let mut child = command
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pid = child.id().unwrap();
        let stdout = child.stdout.take().unwrap();
        let registry = Arc::new(ProcessRegistry::default());
        let entry = ChildEntry {
            child: None,
            pid,
            run_id: activity_run.into(),
            killed: Arc::default(),
            reader_abort: Arc::default(),
            stdin: Some(Arc::new(TokioMutex::new(child.stdin.take()))),
            questions: Arc::default(),
            plans: Arc::default(),
        };
        registry.insert("claude-task-session".into(), entry.clone());
        registry.insert(activity_run.into(), entry.clone());
        activity::begin(activity_run, "claude", pid);
        let control = |stop, run, call| control_claude_task_in_registry(
            &registry, "claude-task-session", "task1", run, stop, call,
        );
        feed(serde_json::json!({"type":"system","subtype":"task_started","task_id":"task1",
            "tool_use_id":"legacy","is_backgrounded":true}));
        let permit = entry.stdin.as_ref().unwrap().lock().await;
        let mut call_only = Box::pin(control(false, None, Some("legacy")));
        std::future::poll_fn(|cx| {
            assert!(call_only.as_mut().poll(cx).is_pending());
            std::task::Poll::Ready(())
        }).await;
        feed(serde_json::json!({"type":"system","subtype":"task_started","task_id":"task1",
            "run_id":"runA","tool_use_id":"callA","is_backgrounded":true}));
        let mut read = Box::pin(control(false, Some("runA"), Some("callA")));
        let mut stop = Box::pin(control(true, Some("runA"), Some("callA")));
        let mut run_only = Box::pin(control(true, Some("runA"), None));
        std::future::poll_fn(|cx| {
            assert!(read.as_mut().poll(cx).is_pending());
            assert!(stop.as_mut().poll(cx).is_pending());
            assert!(run_only.as_mut().poll(cx).is_pending());
            std::task::Poll::Ready(())
        }).await;
        feed(serde_json::json!({"type":"system","subtype":"task_notification","task_id":"task1",
            "tool_use_id":"callA","status":"failed"}));
        feed(serde_json::json!({"type":"system","subtype":"task_started","task_id":"task1",
            "run_id":"runB","tool_use_id":"callA","is_backgrounded":true}));
        feed(serde_json::json!({"type":"system","subtype":"task_progress","task_id":"task1","run_id":"runA"}));
        assert!(!activity::owns_claude_task(activity_run, "task1", Some("runA")));
        assert!(activity::owns_claude_task(activity_run, "task1", Some("runB")));
        drop(permit);
        let (legacy, read, stop, run_only) = tokio::join!(call_only, read, stop, run_only);
        for result in [legacy, read, stop, run_only] {
            assert_eq!(result.unwrap_err(), "The CLI task has ended");
        }

        // The same call id now denotes a different run. Even a request
        // submitted after the switch must not target it by call alone.
        for (run, call) in [
            (None, None), (Some(" "), Some("")), (None, Some("callA")),
            (Some(""), Some("callA")), (Some("runB"), Some(" ")),
            (Some("runA"), Some("callA")), (Some("runB"), Some("callB")),
        ] {
            assert_eq!(control(true, run, call).await.unwrap_err(), "The CLI task has ended");
        }

        // A stale frame in the pipe would have an unresolvable request id.
        let next = "claude-task-registry-next";
        let mut lines = tokio::io::BufReader::new(stdout).lines();
        for (turn, stop) in [(activity_run, false), (next, false), (next, true)] {
            if turn == next && !stop {
                let pending = registry.register_pending_rpc_reply(activity_run, "outstanding").unwrap();
                registry.insert(next.into(), ChildEntry {
                    run_id: next.into(), pid: 0, killed: Arc::default(), stdin: None, ..entry.clone()
                });
                registry.switch_claude_turn("claude-task-session", activity_run, next, true).unwrap();
                assert_eq!(pending.await.unwrap().unwrap_err(), "The CLI stopped accepting task requests");
                assert!(!registry.resolve_pending_rpc_reply(activity_run, "outstanding", Ok(Value::Null)));
            }
            let reply = if stop { serde_json::json!({"stopped":true}) } else { serde_json::json!({"output":"OK"}) };
            let mut request = Box::pin(control(stop, Some("runB"), (turn == next).then_some("callA")));
            let line = tokio::select! {
                result = &mut request => panic!("control failed before frame: {result:?}"),
                line = lines.next_line() => line.unwrap().expect("control request line"),
            };
            let frame: Value = serde_json::from_str(&line).unwrap();
            let subtype = if stop { "stop_task" } else { "get_task_output" };
            assert_eq!(frame["request"], serde_json::json!({"subtype":subtype,"task_id":"task1"}));
            assert!(registry.resolve_pending_rpc_reply(turn, frame["request_id"].as_str().unwrap(), Ok(reply.clone())));
            assert_eq!(request.await.unwrap(), reply);
        }
        activity::end(next);
    }

    /// 后台 subagent 的输出（带 `parent_tool_use_id`）在主轮次 result 之后
    /// 到达时，不得被当成主轮次 follow-up 补发 `turn_resumed`，也不得把它
    /// 的工具行混进主时间线；只有真正的主轮次 follow-up 才重新打开 run
    /// （issue #1641）。
    #[tokio::test]
    async fn claude_background_subagent_stream_does_not_resume_main_turn() {
        let sub = |line: Value| {
            let mut line = line;
            line["parent_tool_use_id"] = serde_json::json!("toolu_bg_agent");
            line
        };
        let events = replay_engine_output(
            "claude",
            Box::new(claude::ClaudeEngine::new()),
            &[
                serde_json::json!({"type":"system","subtype":"init"}),
                claude_tasks_changed(&["bg-agent"]),
                claude_text_delta("main started"),
                claude_result(),
                sub(serde_json::json!({
                    "type":"stream_event",
                    "event":{"type":"message_start","message":{"id":"msg_sub"}}
                })),
                sub(serde_json::json!({
                    "type":"stream_event",
                    "event":{"type":"content_block_start","index":0,"content_block":{
                        "type":"tool_use","id":"toolu_sub_bash","name":"Bash"
                    }}
                })),
                sub(serde_json::json!({
                    "type":"stream_event",
                    "event":{"type":"content_block_delta","index":0,"delta":{
                        "type":"input_json_delta",
                        "partial_json":"{\"command\":\"echo sub\"}"
                    }}
                })),
                sub(serde_json::json!({
                    "type":"stream_event",
                    "event":{"type":"content_block_stop","index":0}
                })),
                sub(serde_json::json!({
                    "type":"user",
                    "message":{"role":"user","content":[{
                        "type":"tool_result","tool_use_id":"toolu_sub_bash","content":"sub output"
                    }]}
                })),
                sub(serde_json::json!({
                    "type":"stream_event",
                    "event":{"type":"content_block_delta","index":1,"delta":{
                        "type":"text_delta","text":"subagent working"
                    }}
                })),
                serde_json::json!({
                    "type":"system","subtype":"task_notification",
                    "task_id":"bg-agent","status":"completed"
                }),
                claude_tasks_changed(&[]),
                serde_json::json!({"type":"system","subtype":"init"}),
                claude_text_delta("background agent finished"),
                claude_result(),
            ],
        )
        .await;
        let kinds: Vec<_> = events
            .iter()
            .map(|event| event["kind"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            ["message", "delta", "done", "message", "turn_resumed", "delta", "done"],
            "{events:?}"
        );
        let text: String = events
            .iter()
            .filter(|event| event["kind"] == "delta")
            .filter_map(|event| event["data"].as_str())
            .collect();
        assert_eq!(text, "main startedbackground agent finished", "{events:?}");
        assert!(
            !events
                .iter()
                .any(|event| event.to_string().contains("toolu_sub_bash")
                    || event.to_string().contains("subagent working")),
            "subagent activity leaked into the main timeline: {events:?}"
        );
    }

    /// CodeBuddy 2.179.2 的真实样本（脱敏）：前台 `Agent`
    /// （`run_in_background: false`）在子代理里 `Write` 建 child.txt。CodeBuddy
    /// 与 Claude 共用同一份解析逻辑，但只有 Claude 过滤 `parent_tool_use_id`；
    /// 过滤一旦漏到 CodeBuddy，子代理的写文件会连同行记录、`file-changed`
    /// 通知和会话归属一起消失（#1647）。
    #[tokio::test]
    async fn codebuddy_foreground_subagent_write_stays_in_the_main_timeline() {
        let lines: Vec<Value> = include_str!("testdata/codebuddy_foreground_subagent.jsonl")
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let events = replay_engine_output(
            "codebuddy",
            Box::new(codebuddy::CodeBuddyEngine::new()),
            &lines,
        )
        .await;

        // 文件记录：Write 的开始 / 参数更新 / 结果三行都要落在主时间线。
        let write_rows: Vec<&Value> = events
            .iter()
            .filter(|event| event["kind"] == "message" && event["data"]["text"] == "Write")
            .collect();
        assert_eq!(write_rows.len(), 3, "Write 开始/参数/结果缺行: {events:?}");
        // 前端把带 path 的参数行挂到 toolCallId 上，再用同 id 的结果行结算，
        // 所以这两行各出现一次 = 插件只收到一次 `file-changed`。
        let pending: Vec<&Value> = write_rows
            .iter()
            .copied()
            .filter(|event| event["data"]["path"] == "/tmp/ws/child.txt")
            .collect();
        assert_eq!(pending.len(), 1, "child.txt 只应记录一次: {events:?}");
        assert_eq!(pending[0]["data"]["toolCallId"], "toolu_child");
        let settled: Vec<&Value> = write_rows
            .iter()
            .copied()
            .filter(|event| event["data"].get("result").is_some())
            .collect();
        assert_eq!(settled.len(), 1, "file-changed 只能触发一次: {events:?}");
        assert_eq!(settled[0]["data"]["toolCallId"], "toolu_child");

        // 会话归属：子代理 init 把当前会话切到 child，父工具结束（`user`
        // tool_result）和主回复首个增量都必须已经切回 main。若过滤误用在这里，
        // main 只在结尾的完整 assistant 快照上才回来，中途一直是 child。
        fn session_of(event: &Value) -> Option<&str> {
            event["sessionId"].as_str()
        }
        let parent_result = events
            .iter()
            .find(|event| event.to_string().contains("Agent completed"))
            .expect("父工具结束缺失");
        assert_eq!(session_of(parent_result), Some("main"), "父工具结束归属错误: {events:?}");
        let followup_delta = events
            .iter()
            .find(|event| event["kind"] == "delta" && event["data"] == "MAIN_FOLLOWUP")
            .expect("主回复首个增量缺失");
        assert_eq!(session_of(followup_delta), Some("main"), "主回复增量归属错误: {events:?}");
        let sessions: Vec<&str> = events
            .iter()
            .filter(|event| event["kind"] == "session")
            .filter_map(session_of)
            .collect();
        assert_eq!(sessions, ["main", "child", "main"], "{events:?}");
    }

    /// Raw stream captured from the real CLI (`run_in_background` Bash,
    /// `sleep 8`): the first result fires while the task runs, the follow-up
    /// turn arrives after `task_notification` and must reach the user.
    #[tokio::test]
    async fn claude_real_cli_background_capture_delivers_followup_text() {
        let lines: Vec<Value> = include_str!("testdata/claude_background_task.jsonl")
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let events =
            replay_engine_output("claude", Box::new(claude::ClaudeEngine::new()), &lines).await;
        let kinds: Vec<_> = events
            .iter()
            .map(|event| event["kind"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds.iter().filter(|kind| **kind == "done").count(),
            2,
            "{events:?}"
        );
        assert_eq!(
            kinds.iter().filter(|kind| **kind == "turn_resumed").count(),
            1,
            "{events:?}"
        );
        assert_eq!(kinds.last(), Some(&"done"), "{events:?}");
        let first_done = kinds.iter().position(|kind| *kind == "done").unwrap();
        let resumed = kinds
            .iter()
            .position(|kind| *kind == "turn_resumed")
            .unwrap();
        assert!(first_done < resumed, "{events:?}");
        let text: String = events
            .iter()
            .filter(|event| event["kind"] == "delta")
            .filter_map(|event| event["data"].as_str())
            .collect();
        assert!(
            text.contains("BGFINISHED"),
            "follow-up turn text lost: {text:?}"
        );
    }

    /// Raw stream captured from a real `--resume` process started while a
    /// background task of the previous process was still pending: the CLI
    /// stops that task and emits an empty `num_turns: 0` result before it
    /// answers the new message. That result is not the end of the user's turn.
    #[tokio::test]
    async fn claude_resume_after_background_task_keeps_the_reply() {
        let lines: Vec<Value> = include_str!("testdata/claude_resume_after_background.jsonl")
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let events =
            replay_engine_output("claude", Box::new(claude::ClaudeEngine::new()), &lines).await;
        let kinds: Vec<_> = events
            .iter()
            .map(|event| event["kind"].as_str().unwrap())
            .collect();
        let text: String = events
            .iter()
            .filter(|event| event["kind"] == "delta")
            .filter_map(|event| event["data"].as_str())
            .collect();
        assert_eq!(text, "PONG2", "{events:?}");
        assert_eq!(
            kinds.iter().filter(|kind| **kind == "done").count(),
            1,
            "{events:?}"
        );
        assert_eq!(kinds.last(), Some(&"done"), "{events:?}");
    }

    /// Raw stream captured from one real process that got a second user
    /// message while its background task was still running: both replies
    /// arrive in order, the task is never stopped, and the run is reopened for
    /// each turn that follows a settled one.
    #[tokio::test]
    async fn claude_message_during_background_task_gets_its_own_reply() {
        let lines: Vec<Value> = include_str!("testdata/claude_message_during_background.jsonl")
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let events =
            replay_engine_output("claude", Box::new(claude::ClaudeEngine::new()), &lines).await;
        let kinds: Vec<_> = events
            .iter()
            .map(|event| event["kind"].as_str().unwrap())
            .collect();
        let replies: Vec<String> = events
            .iter()
            .fold(vec![String::new()], |mut replies, event| {
                match event["kind"].as_str().unwrap() {
                    "delta" => replies
                        .last_mut()
                        .unwrap()
                        .push_str(event["data"].as_str().unwrap()),
                    "done" => replies.push(String::new()),
                    _ => {}
                }
                replies
            })
            .into_iter()
            .filter(|reply| !reply.is_empty())
            .collect();
        assert_eq!(replies, ["started", "PONG2", "BGFINISHED"], "{events:?}");
        assert_eq!(
            kinds.iter().filter(|kind| **kind == "done").count(),
            3,
            "{events:?}"
        );
        assert_eq!(
            kinds.iter().filter(|kind| **kind == "turn_resumed").count(),
            2,
            "{events:?}"
        );
        assert_eq!(kinds.last(), Some(&"done"), "{events:?}");
    }

    async fn parked_claude() -> (RunContext, TurnState) {
        parked_claude_with_runs("old", "new").await
    }

    async fn parked_claude_with_runs(old: &str, new: &str) -> (RunContext, TurnState) {
        let registry = Arc::new(ProcessRegistry::default());
        let mut child = tokio::process::Command::new(if cfg!(windows) { "sort" } else { "cat" })
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pid = child.id().unwrap();
        let mut entry = ChildEntry {
            child: None,
            pid,
            run_id: old.into(),
            killed: Arc::default(),
            reader_abort: Arc::default(),
            stdin: Some(Arc::new(TokioMutex::new(child.stdin.take()))),
            questions: Arc::default(),
            plans: Arc::default(),
        };
        let killed = Arc::clone(&entry.killed);
        registry.insert(old.into(), entry.clone());
        registry.rekey(old, "session".into());
        entry.run_id = new.into();
        entry.killed = Arc::default();
        entry.pid = 0;
        entry.stdin = None;
        registry.insert(new.into(), entry);
        let ctx = RunContext {
            core: TurnCore {
                sink: event_sink::EventSink::new(Arc::new(CollectingEmitter::default())),
                registry,
                engine_id: "claude".into(),
                run_id: old.into(),
                db: None,
                followup: Some(test_followup_prefs()),
            },
            engine_impl: Box::new(claude::ClaudeEngine::new()),
            pid,
            preassigned_session_id: Some("session".into()),
            initial_model: None,
            comparison_model: None,
            initial_effort: None,
            child: Arc::new(TokioMutex::new(child)),
            killed,
            cleanup_files: Vec::new(),
            mcp_restore: None,
            stderr_buf: Arc::default(),
            stdout_plain_buf: Arc::default(),
            #[cfg(windows)]
            _tree_guard: None,
        };
        activity::begin(old, "claude", pid);
        let mut state = TurnState::new(Some("session".into()));
        ctx.core
            .dispatch_event(&mut state, EngineEvent::BackgroundTasks { pending: 1 });
        ctx.core.dispatch_event(
            &mut state,
            EngineEvent::Done {
                session_id: None,
                usage: None,
            },
        );
        (ctx, state)
    }

    async fn submit_parked(
        ctx: &mut RunContext,
        state: &mut TurnState,
        payload: Option<String>,
    ) -> Result<bool, String> {
        submit_parked_as(ctx, state, "new", payload).await
    }

    async fn submit_parked_as(
        ctx: &mut RunContext,
        state: &mut TurnState,
        new: &str,
        payload: Option<String>,
    ) -> Result<bool, String> {
        let registry = Arc::clone(&ctx.core.registry);
        let parked = registry.awaiting_followup("session").unwrap();
        let send = deliver_to_idle_followup(&registry, &parked, new, payload);
        let accept = async {
            let request = state.followup_rx.take().unwrap().await.unwrap();
            let mut request = reader::stage_claude_frame(request).await;
            let result = reader::accept_claude_turn(ctx, state, &mut request, false).await;
            request.reply.send(result).unwrap();
        };
        tokio::join!(send, accept).0
    }

    #[tokio::test]
    async fn claude_handoff_settles_each_unfinished_task_once_on_confirmed_exit() {
        let (old, new) = ("claude-exit-old", "claude-exit-new");
        let (mut ctx, mut state) = parked_claude_with_runs(old, new).await;
        let emitter = Arc::new(CollectingEmitter::default());
        ctx.core.sink = event_sink::EventSink::new(emitter.clone());
        for (id, status) in [("a", "running"), ("b", "paused"), ("c", "running"), ("c", "completed")] {
            ctx.core.dispatch_event(&mut state, EngineEvent::ClaudeTask {
                id: id.into(), status: status.into(),
                details: serde_json::json!({"tool_use_id":format!("call-{id}"),"run_id":format!("run-{id}")})
                    .as_object().unwrap().clone(),
            });
        }
        let owner = activity::claude_task_owner(old, "a").unwrap();
        assert!(submit_parked_as(&mut ctx, &mut state, new, Some("{}".into())).await.unwrap());
        assert_eq!(activity::claude_task_owner(new, "a"), Some(owner));
        assert!(activity::claude_task_owner(new, "b").is_none());
        ctx.core.registry.close_stdin(new);
        ctx.child.lock().await.wait().await.unwrap();
        ctx.settle_claude_tasks_on_exit(&mut state);
        ctx.settle_claude_tasks_on_exit(&mut state);
        ctx.core.sink.flush();
        let events = emitter.0.lock().unwrap();
        let stopped: Vec<_> = events.iter().filter(|event| {
            event["data"]["result"]["claudeTask"]["status"] == "stopped"
        }).collect();
        assert_eq!(stopped.len(), 2);
        for id in ["a", "b"] {
            assert!(stopped.iter().any(|event| event["runId"] == new &&
                event["data"]["result"]["claudeTask"] == serde_json::json!({
                    "id":id,"status":"stopped","tool_use_id":format!("call-{id}"),"run_id":format!("run-{id}")
                })));
        }
    }

    #[tokio::test]
    async fn send_during_idle_followup_is_written_to_the_live_process() {
        use tokio::io::AsyncReadExt;
        let (mut ctx, mut state) = parked_claude().await;
        let payload = r#"{"type":"user"}"#;
        assert!(submit_parked(&mut ctx, &mut state, Some(payload.into()))
            .await
            .unwrap());
        assert_eq!(ctx.core.run_id, "new");
        assert!(!ctx.core.registry.is_awaiting_followup("old"));
        assert!(!ctx.core.registry.kill("old"));
        assert_eq!(ctx.core.registry.get("session").unwrap().run_id, "new");
        ctx.core.registry.close_stdin("new");
        let mut echoed = String::new();
        let mut stdout = ctx.child.lock().await.stdout.take().unwrap();
        tokio::time::timeout(
            std::time::Duration::from_secs(20),
            stdout.read_to_string(&mut echoed),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(echoed.trim(), payload);
    }

    #[tokio::test]
    async fn send_with_drifted_settings_kills_the_idle_process_and_falls_back() {
        let (mut ctx, mut state) = parked_claude().await;
        let mut prefs = test_followup_prefs();
        prefs.signature = Some([1; 32]);
        assert!(!ctx.core.followup.as_ref().unwrap().can_reuse(&prefs));
        assert!(!submit_parked(&mut ctx, &mut state, None).await.unwrap());
        assert!(ctx.killed.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn different_resolved_claude_program_requires_restart() {
        let original = test_followup_prefs();
        let mut next = original.clone();
        next.bin = "/opt/other/claude".into();
        assert!(!original.can_reuse(&next));
    }

    #[test]
    fn plain_send_never_reuses_a_parked_computer_use_process() {
        let mut prefs = test_followup_prefs();
        prefs.signature = None;
        assert!(!prefs.can_reuse(&test_followup_prefs()));
        assert!(!prefs.can_reuse(&prefs));
    }

    #[tokio::test]
    async fn send_without_a_writable_idle_process_falls_back_to_launch() {
        let (mut ctx, mut state) = parked_claude().await;
        let registry = Arc::clone(&ctx.core.registry);
        assert!(registry.awaiting_followup("missing").is_none());
        registry
            .get("old")
            .unwrap()
            .stdin
            .unwrap()
            .lock()
            .await
            .take();
        assert!(!submit_parked(&mut ctx, &mut state, Some("{}".into()))
            .await
            .unwrap());
        assert!(registry.awaiting_followup("session").is_none());
        assert!(ctx.killed.load(std::sync::atomic::Ordering::SeqCst));
        assert!(!registry
            .get("new")
            .unwrap()
            .killed
            .load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test]
    async fn delayed_stdin_does_not_write_after_automatic_resume_or_repark() {
        for repark in [false, true] {
            let (ctx, mut state) = parked_claude().await;
            let registry = &ctx.core.registry;
            let parked = registry.awaiting_followup("session").unwrap();
            let lock = registry
                .get("old")
                .unwrap()
                .stdin
                .unwrap()
                .lock_owned()
                .await;
            let send = deliver_to_idle_followup(registry, &parked, "new", Some("stale".into()));
            tokio::pin!(send);
            tokio::select! {
                biased;
                result = &mut send => panic!("should wait for stdin: {result:?}"),
                _ = tokio::task::yield_now() => {}
            }
            ctx.core
                .dispatch_event(&mut state, EngineEvent::Delta("auto".into()));
            if repark {
                ctx.core.dispatch_event(
                    &mut state,
                    EngineEvent::Done {
                        session_id: None,
                        usage: None,
                    },
                );
            }
            drop(lock);
            assert_eq!(send.await.unwrap_err(), "CCGUI_FOLLOWUP_CHANGED");
            assert_eq!(registry.is_awaiting_followup("old"), repark);
            assert_eq!(registry.get("session").unwrap().run_id, "old");
        }
    }

    #[tokio::test]
    async fn stopped_request_never_falls_back_after_a_broken_pipe() {
        let (mut ctx, mut state) = parked_claude().await;
        ctx.core
            .registry
            .get("old")
            .unwrap()
            .stdin
            .unwrap()
            .lock()
            .await
            .take();
        assert!(ctx.core.registry.kill("new"));
        assert!(
            submit_parked(&mut ctx, &mut state, Some("cancelled".into()))
                .await
                .is_err()
        );
    }

    /// The first turn settles at its result while the task stays live. EOF
    /// then stops only still-running native tasks without starting a turn.
    #[tokio::test]
    async fn claude_pending_background_task_still_settles_on_eof() {
        let events = replay_engine_output(
            "claude",
            Box::new(claude::ClaudeEngine::new()),
            &[
                claude_tasks_changed(&["bg1", "bg2"]),
                serde_json::json!({"type":"system","subtype":"task_notification","task_id":"bg2","status":"completed"}),
                claude_text_delta("started"),
                claude_result(),
            ],
        )
        .await;
        let kinds: Vec<_> = events
            .iter()
            .map(|event| event["kind"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["message", "message", "message", "delta", "done", "message"], "{events:?}");
        assert_eq!(events[0]["data"]["result"]["claudeTask"]["status"], "running");
        assert_eq!(events[2]["data"]["result"]["claudeTask"]["status"], "completed");
        assert_eq!(events[5]["data"]["result"]["claudeTask"], serde_json::json!({
            "id": "bg1", "status": "stopped",
        }));
    }

    /// No background task: the first result is the end of the turn, exactly
    /// as before.
    #[tokio::test]
    async fn claude_plain_turn_still_settles_on_first_result() {
        let events = replay_engine_output(
            "claude",
            Box::new(claude::ClaudeEngine::new()),
            &[claude_text_delta("hi"), claude_result()],
        )
        .await;
        let kinds: Vec<_> = events
            .iter()
            .map(|event| event["kind"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["delta", "done"], "{events:?}");
    }

    #[tokio::test]
    async fn legacy_agent_end_can_retry_and_recover_before_eof() {
        let events = replay_cli_output(&[
            serde_json::json!({"type":"turn_end","message":{"role":"assistant","stopReason":"error","errorMessage":"socket closed"}}),
            serde_json::json!({"type":"agent_end","messages":[{"role":"assistant","stopReason":"error","errorMessage":"socket closed"}]}),
            serde_json::json!({"type":"auto_retry_start","attempt":1,"maxAttempts":50}),
            serde_json::json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"recovered"}}),
            serde_json::json!({"type":"turn_end","message":{"role":"assistant","stopReason":"stop"}}),
            serde_json::json!({"type":"agent_end","messages":[{"role":"assistant","stopReason":"stop"}]}),
        ]).await;
        let kinds: Vec<_> = events
            .iter()
            .map(|event| event["kind"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["retry", "delta", "done"]);
        assert_eq!(events[1]["data"], "recovered");
    }

    #[tokio::test]
    async fn clean_eof_preserves_a_final_model_failure() {
        for failure in [
            serde_json::json!({"type":"turn_end","message":{"role":"assistant","stopReason":"error","errorMessage":"401 Invalid token"}}),
            serde_json::json!({"type":"auto_retry_end","success":false,"finalError":"socket closed"}),
        ] {
            let events = replay_cli_output(&[failure]).await;
            let last = events.last().unwrap();
            assert_eq!(
                last["kind"], "error",
                "clean process exit must not turn a failed request into success"
            );
            assert!(matches!(
                last["data"].as_str(),
                Some("401 Invalid token" | "socket closed")
            ));
            assert!(!events.iter().any(|event| event["kind"] == "done"));
        }
    }
    /// A background grandchild inheriting stdout keeps the pipe open after
    /// the CLI exits, so EOF never comes. The child-exit watch must settle
    /// the run anyway — drain the buffered lines, emit done, drain the
    /// registry — instead of parking the reader (and the run's concurrency
    /// slots) on the held pipe forever.
    #[cfg(unix)]
    #[tokio::test]
    async fn child_exit_settles_run_despite_pipe_holding_grandchild() {
        let done_lines = [
            serde_json::json!({"type":"turn_end","message":{"role":"assistant","stopReason":"stop"}}),
            serde_json::json!({"type":"agent_end","messages":[{"role":"assistant","stopReason":"stop"}]}),
        ];
        let script = format!(
            "printf '%s\\n' {}; sleep 600 & exit 0",
            done_lines
                .iter()
                .map(|line| format!("'{line}'"))
                .collect::<Vec<_>>()
                .join(" ")
        );
        let mut command = tokio::process::Command::new("sh");
        command
            .arg("-c")
            .arg(script)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        // Match production: own process group, so the settle path's group
        // sweep also reaps the pipe-holding grandchild.
        command.process_group(0);
        let mut child = command.spawn().unwrap();
        let pid = child.id().unwrap();
        let stdout = child.stdout.take().unwrap();
        let child = Arc::new(TokioMutex::new(child));
        let emitter = Arc::new(CollectingEmitter::default());
        let registry = Arc::new(ProcessRegistry::default());
        let killed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        for key in ["pipe-held-run", "session-held"] {
            registry.insert(
                key.to_string(),
                ChildEntry {
                    child: Some(Arc::clone(&child)),
                    pid,
                    run_id: "pipe-held-run".to_string(),
                    killed: Arc::clone(&killed),
                    reader_abort: Arc::new(std::sync::OnceLock::new()),
                    stdin: None,
                    questions: Arc::new(Mutex::new(HashMap::new())),
                    plans: Arc::new(Mutex::new(HashMap::new())),
                },
            );
        }
        let ctx = RunContext {
            core: TurnCore {
                sink: event_sink::EventSink::new(emitter.clone()),
                registry: Arc::clone(&registry),
                engine_id: "omp".to_string(),
                run_id: "pipe-held-run".to_string(),
                db: None,
                followup: None,
            },
            engine_impl: Box::new(pi_family::omp()),
            pid,
            preassigned_session_id: Some("session-held".to_string()),
            initial_model: None,
            comparison_model: None,
            initial_effort: None,
            child,
            killed,
            cleanup_files: Vec::new(),
            mcp_restore: None,
            stderr_buf: Arc::new(Mutex::new(String::new())),
            stdout_plain_buf: Arc::new(Mutex::new(String::new())),
            // See the pipe-retry constructor above.
            #[cfg(windows)]
            _tree_guard: None,
        };
        // Unbounded on the old EOF-only reader: the sleep holds the pipe
        // for 600s. POST_EXIT_DRAIN settles this in well under a second.
        tokio::time::timeout(std::time::Duration::from_secs(5), reader::run_reader(stdout, ctx))
            .await
            .expect("reader must settle after child exit, not park on the held pipe");
        let events = std::mem::take(&mut *emitter.0.lock().unwrap());
        let kinds: Vec<_> = events
            .iter()
            .map(|event| event["kind"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            ["done"],
            "buffered turn events must survive the drain"
        );
        assert_eq!(
            registry.0.lock().unwrap().len(),
            0,
            "settled run must drain its registry entries"
        );
    }
}
#[cfg(test)]
mod native_compact_tests {
    use super::*;

    /// Off #1623: the host's compact entry is a driver command only where the
    /// engine has one. Everything else must keep receiving the user's prompt.
    #[test]
    fn only_engines_with_a_native_compact_command_take_the_flag() {
        assert!(honors_native_compact("omp"));
        assert!(honors_native_compact("codex"));
        for engine in ["claude", "pi", "grok", "kimi", "opencode", "qoder"] {
            assert!(!honors_native_compact(engine), "{engine}");
        }
    }
}

#[cfg(test)]
mod codex_home_bin_tests {
    use super::*;

    #[test]
    fn engine_bin_prefers_codex_home_bin() {
        let dir =
            std::env::temp_dir().join(format!("ccgui-codex-home-bin-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        let candidate = dir.join("bin").join("codex");
        std::fs::write(&candidate, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&candidate, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut settings = crate::settings::AppSettings::default();
        settings.codex_home = Some(dir.to_string_lossy().into_owned());
        let resolved = engine_bin(&settings, "codex");
        assert_eq!(PathBuf::from(&resolved), candidate);

        // A vanished override must not hide the newly detected binary.
        settings.bin_overrides.insert(
            "codexBin".to_string(),
            serde_json::Value::String(dir.join("gone.exe").to_string_lossy().into_owned()),
        );
        assert_eq!(resolved_engine_bin(&settings, "codex"), Some(resolved));
        // An explicit codexBin override still wins over $home/bin/codex.
        #[cfg(unix)]
        {
            settings.bin_overrides.insert(
                "codexBin".to_string(),
                serde_json::Value::String("/bin/sh".to_string()),
            );
            assert_eq!(engine_bin(&settings, "codex"), "/bin/sh");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
#[cfg(test)]
mod plan_respond_tests {
    //! respond_plan_review 的交付路径测试:批准/修改帧真实写进子进程
    //! stdin、写失败退回待审、重复提交冲突。停车上下文需要 pub(crate)
    //! 的 registry insert,故在 crate 内;IPC 形状与 fail-closed 见
    //! tests/plan_review.rs。
    use super::*;
    use crate::engine::plan_review::{self, PlanDecision, PlanReview};
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    use tauri::Manager;

    fn build_state(tag: &str) -> (tauri::App<tauri::test::MockRuntime>, Arc<crate::db::Db>) {
        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let dir = std::env::temp_dir().join(format!(
            "ccgui-plan-respond-{tag}-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(crate::db::Db::open_at(&dir.join("app.db")).unwrap());
        app.manage(crate::AppState {
            db: Arc::clone(&db),
            sink: crate::event_sink::EventSink::new(Arc::new(app.handle().clone())),
            terminal_sink: crate::event_sink::EventSink::with_name(
                Arc::new(app.handle().clone()),
                crate::terminal::TERMINAL_OUTPUT_EVENT,
            ),
            plugin_sink: crate::event_sink::EventSink::with_name(
                Arc::new(app.handle().clone()),
                crate::event_sink::PLUGIN_AGENT_EVENT_NAME,
            ),
            mission_sink: crate::event_sink::EventSink::with_name(
                Arc::new(app.handle().clone()),
                crate::event_sink::MISSION_AGENT_EVENT_NAME,
            ),
            terminals: crate::terminal::TerminalRegistry::default(),
            processes: Arc::new(registry::ProcessRegistry::default()),
            emitters: crate::event_sink::BroadcastEmit::new(Arc::new(app.handle().clone())),
            web: crate::web::WebAccessState::default(),
            relay: crate::relay::RelayState::default(),
            dsh_host: Arc::new(crate::dsh_host::DshHostState::default()),
            opencode_server: Arc::new(opencode_server::OpencodeServerState::default()),
            omp_daemon: Arc::new(omp_daemon::OmpDaemonState::default()),
            worktree_creations: crate::git_worktree::CreationRegistry::default(),
        });
        (app, db)
    }

    fn review(plan_id: &str, session_id: &str) -> PlanReview {
        PlanReview {
            plan_id: plan_id.into(),
            engine: "dsh".into(),
            session_id: session_id.into(),
            workspace_path: "/tmp/ccgui-plan-respond-ws".into(),
            run_id: None,
            revision: 0,
            title: "Test plan".into(),
            content: "# Plan\n\ndo the thing".into(),
            content_hash: plan_review::content_hash("# Plan\n\ndo the thing"),
            complete: true,
            review_kind: plan_review::PlanReviewKind::NativeRequest,
            native_plan_id: Some(format!("native-{plan_id}")),
            exec_permission: "auto".into(),
            status: plan_review::PlanStatus::AwaitingReview,
            execution: plan_review::PlanExecution::NotStarted,
            decision: None,
            decision_intent_at: None,
            applied_at: None,
            created_at: 0,
            updated_at: 0,
            superseded_by: None,
        }
    }

    /// 停车一个 native_request 上下文并(可选)接一根真实 stdin。
    fn park(
        app: &tauri::App<tauri::test::MockRuntime>,
        key: &str,
        plan_id: &str,
        stdin: Option<Arc<tokio::sync::Mutex<Option<tokio::process::ChildStdin>>>>,
        extra: serde_json::Value,
    ) {
        let state = app.state::<crate::AppState>();
        let mut parked = json!({
            "revision": 1,
            "route": "stdin",
            "frames": {
                "approve": {"jsonrpc": "2.0", "id": 9, "result": {"outcome": "approved"}},
                "changes": {"jsonrpc": "2.0", "id": 9, "result": {"outcome": "changes", "custom": PLAN_FEEDBACK_PLACEHOLDER}},
            },
        });
        if let Some(obj) = extra.as_object() {
            for (k, v) in obj {
                parked[k] = v.clone();
            }
        }
        let mut plans = std::collections::HashMap::new();
        plans.insert(plan_id.to_string(), parked);
        state.processes.insert(
            key.to_string(),
            registry::ChildEntry {
                child: None,
                pid: 4242,
                run_id: key.to_string(),
                killed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                reader_abort: Arc::new(std::sync::OnceLock::new()),
                stdin,
                questions: Arc::new(Mutex::new(std::collections::HashMap::new())),
                plans: Arc::new(Mutex::new(plans)),
            },
        );
    }

    /// 一个把 stdin 原样转到 stdout 的子进程；stdout 落进文件，返回
    /// (child, stdin, 输出路径)。Unix 用 `cat`；Windows 没有 `cat`，而 `more`
    /// 会分页并把制表符展开——这三个用例断言的是应用写进原生进程的帧，任何改写
    /// 都会让断言失去意义，所以让 PowerShell 逐字节复制标准流。
    fn frame_sink_command() -> tokio::process::Command {
        if cfg!(windows) {
            let mut command = tokio::process::Command::new("powershell");
            command.args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "[Console]::OpenStandardInput().CopyTo([Console]::OpenStandardOutput())",
            ]);
            command
        } else {
            tokio::process::Command::new("cat")
        }
    }

    fn spawn_frame_sink(
        tag: &str,
    ) -> (
        tokio::process::Child,
        Arc<tokio::sync::Mutex<Option<tokio::process::ChildStdin>>>,
        std::path::PathBuf,
    ) {
        let out_path = std::env::temp_dir().join(format!(
            "ccgui-plan-frames-{tag}-{}",
            std::process::id()
        ));
        let out_file = std::fs::File::create(&out_path).unwrap();
        let mut child = frame_sink_command()
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::from(out_file))
            .spawn()
            .unwrap();
        let stdin = Arc::new(tokio::sync::Mutex::new(child.stdin.take()));
        (child, stdin, out_path)
    }

    async fn drain_frames(
        app: &tauri::App<tauri::test::MockRuntime>,
        key: &str,
        mut child: tokio::process::Child,
        out_path: &std::path::Path,
    ) -> String {
        let entry = app.state::<crate::AppState>().processes.get(key).unwrap();
        if let Some(stdin) = entry.stdin {
            *stdin.lock().await = None;
        }
        child.wait().await.unwrap();
        std::fs::read_to_string(out_path).unwrap()
    }

    #[tokio::test]
    async fn approve_delivers_the_native_frame_then_conflicts_on_repeat() {
        let (app, db) = build_state("approve");
        plan_review::record_review(&db, &review("plan-a", "sess-a")).unwrap();
        let (child, stdin, out_path) = spawn_frame_sink("approve");
        park(&app, "sess-a", "plan-a", Some(stdin), json!({}));

        let outcome = respond_plan_review(
            app.state::<crate::AppState>(),
            "plan-a".to_string(),
            1,
            PlanDecision::Approve,
            None,
        )
        .await
        .expect("approve must apply");
        let PlanRespondOutcome::Applied { review } = outcome else {
            panic!("approve must apply, got {outcome:?}");
        };
        assert_eq!(review.status, plan_review::PlanStatus::Approved);
        assert_eq!(review.execution, plan_review::PlanExecution::Starting);

        let written = drain_frames(&app, "sess-a", child, &out_path).await;
        assert!(written.contains("\"outcome\":\"approved\""), "{written}");

        // 停住的上下文已移除;重复提交同一 revision 返回冲突而非重复执行。
        let entry = app.state::<crate::AppState>().processes.get("sess-a").unwrap();
        assert!(entry.plans.lock().unwrap().is_empty());
        let again = respond_plan_review(
            app.state::<crate::AppState>(),
            "plan-a".to_string(),
            1,
            PlanDecision::Approve,
            None,
        )
        .await
        .expect("repeat respond must not error");
        assert!(
            matches!(again, PlanRespondOutcome::Conflict { .. }),
            "double submit must conflict: {again:?}"
        );
    }

    #[tokio::test]
    async fn request_changes_substitutes_feedback_into_the_frame() {
        let (app, db) = build_state("changes");
        plan_review::record_review(&db, &review("plan-b", "sess-b")).unwrap();
        let (child, stdin, out_path) = spawn_frame_sink("changes");
        park(&app, "sess-b", "plan-b", Some(stdin), json!({}));

        let outcome = respond_plan_review(
            app.state::<crate::AppState>(),
            "plan-b".to_string(),
            1,
            PlanDecision::RequestChanges,
            Some("收紧范围,别动鉴权模块".to_string()),
        )
        .await
        .expect("changes must apply");
        let PlanRespondOutcome::Applied { review } = outcome else {
            panic!("changes must apply, got {outcome:?}");
        };
        assert_eq!(review.status, plan_review::PlanStatus::ChangesRequested);

        let written = drain_frames(&app, "sess-b", child, &out_path).await;
        assert!(written.contains("收紧范围,别动鉴权模块"), "{written}");
        assert!(!written.contains(PLAN_FEEDBACK_PLACEHOLDER), "{written}");
    }

    #[tokio::test]
    async fn a_closed_stdin_reverts_to_pending_and_keeps_the_intent() {
        let (app, db) = build_state("revert");
        plan_review::record_review(&db, &review("plan-c", "sess-c")).unwrap();
        // stdin 已关闭:写管道失败,批准绝不显示成功。
        park(
            &app,
            "sess-c",
            "plan-c",
            Some(Arc::new(tokio::sync::Mutex::new(None))),
            json!({}),
        );

        let result = respond_plan_review(
            app.state::<crate::AppState>(),
            "plan-c".to_string(),
            1,
            PlanDecision::Approve,
            None,
        )
        .await;
        let Err(message) = result else {
            panic!("a closed stdin must fail the respond");
        };
        assert!(message.contains("NOT delivered"), "{message}");

        let reverted = plan_review::get_review(&db, "plan-c", 1).unwrap().unwrap();
        assert_eq!(reverted.status, plan_review::PlanStatus::AwaitingReview);
        assert_eq!(reverted.execution, plan_review::PlanExecution::NotStarted);
        assert!(reverted.decision_intent_at.is_some());
        assert!(reverted.applied_at.is_none());
        // 停住的上下文保留,用户可重试。
        let entry = app.state::<crate::AppState>().processes.get("sess-c").unwrap();
        assert!(entry.plans.lock().unwrap().contains_key("plan-c"));
    }

    #[tokio::test]
    async fn a_changed_body_expires_the_revision_instead_of_executing() {
        let (app, db) = build_state("stale-body");
        plan_review::record_review(&db, &review("plan-d", "sess-d")).unwrap();
        let (_child, stdin, _out) = spawn_frame_sink("stale-body");
        // 停车上下文记录的正文哈希与落盘记录不一致:审批期间正文已变,
        // 先失效再要求重新审阅,绝不带着旧正文执行(PRD §4.2 末条)。
        park(
            &app,
            "sess-d",
            "plan-d",
            Some(stdin),
            json!({"contentHash": "different-hash"}),
        );

        let result = respond_plan_review(
            app.state::<crate::AppState>(),
            "plan-d".to_string(),
            1,
            PlanDecision::Approve,
            None,
        )
        .await;
        let Err(message) = result else {
            panic!("a changed body must not execute");
        };
        assert!(message.contains("expired"), "{message}");
        let expired = plan_review::get_review(&db, "plan-d", 1).unwrap().unwrap();
        assert_eq!(expired.status, plan_review::PlanStatus::Expired);
    }
}
