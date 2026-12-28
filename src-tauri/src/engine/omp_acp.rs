//! OMP 18.0.11 的 ACP 计划会话驱动（PRD §5-OMP 主方案，最高优先级引擎）。
//!
//! 协议事实全部来自本机安装源码
//! （/Users/zhukunpeng/node_modules/@oh-my-pi/pi-coding-agent）与
//! p0-evidence-plan-approval-2026-09-24.md §OMP：
//! - 入口：`omp --mode acp`（src/cli/flag-tables.ts:123-127；`omp acp`
//!   子命令等价，src/commands/acp.ts:30-33）。裸 `--plan <value>` 是计划
//!   **模型角色**标志，不是模式开关（args.ts:187-217 注释）。
//! - initialize 的 clientCapabilities **必须声明 elicitation.form**
//!   （pi-utils/src/acp/protocol.ts:150）：OMP 在审批前检查该声明，
//!   **未声明时静默自动批准**（acp-agent.ts:2006-2007
//!   `if (!supportsForm) return true;`）。启动前自检，缺失即 fail-closed。
//! - session/new {cwd, mcpServers} → session/set_mode {modeId:"plan"}
//!   （acp-agent.ts:95；plan.enabled 默认 true，
//!   settings-schema.ts:4766-4770；set_mode 失败会返回 rpc 错误）。
//! - 模型/effort 经 ACP 配置协议传入：session/set_config_option
//!   {configId:"model"|"thinking", value}（acp-agent.ts:763-813），
//!   保持用户选择，不强制降级。
//! - 模型 write xd://propose 后，proposal handler 阻塞在
//!   `unstable_createElicitation` 的 Promise 上（线上方法
//!   `elicitation/create`，pi-utils/src/acp/connection.ts:109-111；
//!   阻塞点 acp-agent.ts:360-377、resolve.ts:297-311）。elicitation 只带
//!   **前 12 行预览**（acp-agent.ts:2009-2013），绝不当正文；正文=磁盘
//!   计划文件 local://<slug>-plan.md（approved-plan.ts:156-187）。
//! - 批准帧：elicitation select 的应答严格相等 "Approve and execute" 才
//!   批准（acp-agent.ts:97-98,2021）；取消/dismiss/超时一律落入 refine
//!   语义，**永不授权**（acp-agent.ts:2018-2021）。批准后同一 prompt
//!   turn 内返回工具结果继续执行（acp-agent.ts:1918-1941）。
//! - 恢复：planModeState/proposal handler 是纯内存，session/load 不重注册
//!   （acp-agent.ts:670-736 vs 1844-1866），审批点跨重启不可恢复——恢复
//!   请求直接拒绝。
//!
//! 计划文件白名单读取：限定 OMP 会话 artifacts 目录
//! （~/.omp/agent/sessions/<编码cwd>/<时间戳>_<sessionId>/local/，
//! session-manager.ts:109-112 + session-paths.ts:62-95 + dirs.ts:567-574,
//! 871-874），拒绝符号链接逃逸，大小上限 1 MiB，读后算 content_hash。
//! 计划文件的最终选择以「文件前 12 行 == elicitation 预览」绑定本次提案
//! 与正文版本，对不上就 fail-closed（PRD §5-OMP.3）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use serde_json::{json, Map, Value};

use crate::engine::plan_review::{self, PlanExecution, PlanReview, PlanReviewKind, PlanStatus};
use crate::engine::qoder_session::{
    answer_agent_request, initialize_params, jsonrpc_id_key, jsonrpc_result_response,
    session_update_from_notification, spawn_piped_acp, teardown, AcpLine, AcpProcess,
    QoderSessionUpdate, PROMPT_TIMEOUT, RPC_HANDSHAKE_TIMEOUT, SESSION_NEW_TIMEOUT,
};
use crate::engine::{BuiltCommand, EngineEvent, SendRequest, TurnCore, TurnState, VirtualRunGuard};

/// elicitation select 的批准选项标签；OMP 严格相等判定
/// （acp-agent.ts:97 `const APPROVE_OPTION = "Approve and execute";`、
/// :2021 `return value === APPROVE_OPTION;`）。逐字漂移 = 落入 refine。
const APPROVE_OPTION: &str = "Approve and execute";
/// 修改选项标签（acp-agent.ts:98）。ACP 反馈只有这个二值信号，没有文本
/// 载体；用户反馈文本留存于审批记录，无法写进回复帧。
const REFINE_OPTION: &str = "Refine plan";
/// OMP 计划提案到达的线上方法（pi-utils/src/acp/connection.ts:109-111）。
const ELICITATION_METHOD: &str = "elicitation/create";
/// ACP plan 模式 id（acp-agent.ts:95 `const ACP_PLAN_MODE_ID = "plan";`）。
const PLAN_MODE_ID: &str = "plan";
/// 计划文件全文读取上限（适配器自设安全边界；OMP 本身无长度限制）。
const MAX_PLAN_BYTES: usize = 1024 * 1024;

/// 恢复请求的受控拒绝理由（build_command 与驱动双重把关共用）。
pub(crate) const RESUME_REFUSAL: &str = "OMP ACP 计划会话必须从全新会话开始：审批点（planModeState 与 proposal handler）是纯内存状态，session/load 不会重新注册（acp-agent.ts:670-736 vs 1844-1866），恢复的会话没有可核验的人工等待点。请开新会话发起计划请求。";

#[path = "omp_acp/approval.rs"]
mod approval;
#[path = "omp_acp/projection.rs"]
mod projection;
#[path = "omp_acp/session_paths.rs"]
mod session_paths;
#[cfg(test)]
#[path = "omp_acp/tests.rs"]
mod tests;

use approval::{is_plan_approval_elicitation, park_plan_review};
pub(crate) use projection::{finalize_turn_usage, handle_session_update};
pub(crate) use session_paths::session_dir_name;

/// Per-turn projection state: prompt 结果里的整轮计费 usage、`usage_update`
/// 推送的当前上下文真实占用与窗口、以及 tool_call 名称补丁表。
#[derive(Default)]
pub(crate) struct TurnView {
    pub(crate) last_usage: Option<Value>,
    pub(crate) context_usage: Option<Value>,
    pub(crate) tool_names: HashMap<String, String>,
    pub(crate) context_window: Option<i64>,
}

/// Drive one send as an OMP ACP plan-mode turn. Settle contract mirrors
/// grok_acp::run_acp_turn：停住的提问卡片与计划审批先落定/过期，再发终态
/// 事件，最后按 run/session 键清理注册表。interrupt 语义与 grok 一致：
/// killed 时 partial output 按正常 turn end 提交。
pub(crate) async fn run_acp_turn(
    core: TurnCore,
    req: SendRequest,
    mut built: BuiltCommand,
    killed: Arc<AtomicBool>,
    virtual_pid: u32,
) {
    // Restore shared workspace injections even if the driver is aborted
    // between ACP frames, before normal settlement can run.
    let _artifacts = crate::engine::send::LaunchArtifacts::take(&mut built);
    let mut command = built.command;
    let mut state = TurnState::new(None);
    let mut view = TurnView::default();
    // Abort-safe backstop（同 grok）：任务被 abort/panic 时不让注册键泄漏。
    let _registry_guard =
        VirtualRunGuard::new(Arc::clone(&core.registry), core.run_id.clone(), virtual_pid);
    let result = if req.session_id.is_some() {
        // 双保险：build_command 已在 spawn 前拒绝；防御层被绕过同样不许
        // 在一个没有人工等待点的恢复会话里跑计划。
        Err(RESUME_REFUSAL.to_string())
    } else {
        turn_inner(&core, &mut state, &mut view, &req, &mut command, &killed).await
    };
    // Dispatch settlements before terminal events close the turn.
    crate::engine::reader::settle_pending_cards(&core, &mut state, virtual_pid);
    if let Err(error) = result {
        if !killed.load(Ordering::SeqCst) {
            core.dispatch_event(&mut state, EngineEvent::Error(error));
        }
    }
    if !state.saw_done && !state.saw_error {
        let usage = if killed.load(Ordering::SeqCst) {
            None
        } else {
            view.last_usage.clone()
        };
        let session_id = state.native_session_id.clone();
        core.dispatch_event(&mut state, EngineEvent::Done { session_id, usage });
    }
    core.registry.remove_run_if_pid(&core.run_id, virtual_pid);
    core.sink.flush();
}

async fn turn_inner(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    req: &SendRequest,
    command: &mut tokio::process::Command,
    killed: &Arc<AtomicBool>,
) -> Result<(), String> {
    let mut spawned = spawn_piped_acp(command, &core.engine_id, &req.workspace)?;
    // 审批帧经注册表里的这根 stdin 回写（respond_plan_review 的
    // route:"stdin" 路径），必须在握手前挂上。
    core.registry
        .set_stdin(&core.run_id, Arc::clone(&spawned.acp.stdin));
    let result = handshake_and_prompt(&mut spawned.acp, core, state, view, req, killed).await;
    // ACP 是驻留会话协议：prompt 应答后 CLI 仍在，每条退出路径都拆树。
    teardown(&mut spawned.child).await;
    match result {
        Ok(()) => Ok(()),
        Err(error) => Err(terminal_message(error, &spawned.stderr_buf)),
    }
}

async fn open_plan_session(
    acp: &mut AcpProcess,
    req: &SendRequest,
    killed: &AtomicBool,
) -> Result<String, String> {
    // P0 关键安全事实：OMP 只在客户端声明 elicitation.form 时才把计划审批
    // 交给客户端，否则静默自动批准（acp-agent.ts:2006-2007）。构造后自检，
    // 缺失即在任何会话动作之前 fail-closed。
    let init = omp_initialize_params();
    if !elicitation_form_declared(&init) {
        return Err(
            "OMP ACP 握手缺少 clientCapabilities.elicitation.form 声明：OMP 未收到声明时会静默自动批准计划（acp-agent.ts:2006-2007），按失败关闭拒绝启动"
                .to_string(),
        );
    }
    acp.routed(
        "initialize",
        init,
        RPC_HANDSHAKE_TIMEOUT,
        killed,
        None,
        &mut |_| None,
    )
    .await?;
    let cwd = req.workspace.to_string_lossy().to_string();
    let session_result = acp
        .routed(
            "session/new",
            json!({ "cwd": cwd, "mcpServers": [] }),
            SESSION_NEW_TIMEOUT,
            killed,
            None,
            &mut |_| None,
        )
        .await?;
    let session_id = extract_session_id(&session_result)
        .ok_or_else(|| "OMP session/new 未返回 sessionId".to_string())?;
    if !plan_mode_advertised(&session_result) {
        return Err(
            "OMP 会话未提供 plan 模式（plan.enabled 被关闭），无法进入人工计划审批".to_string(),
        );
    }

    Ok(session_id)
}

async fn configure_plan_session(
    acp: &mut AcpProcess,
    req: &SendRequest,
    killed: &AtomicBool,
    session_id: &str,
) -> Result<(), String> {
    // 模型/effort 走 ACP 配置协议（acp-agent.ts:763-813
    // setSessionConfigOption 的 MODEL/THINKING_CONFIG_ID），保持用户选择
    // 原样传入——不强制降级 smol，未知值由 CLI 报错并在 prompt 前失败。

    for (id, selected, label) in [
        ("model", req.model.as_deref(), "选定模型"),
        ("thinking", req.effort.as_deref(), "推理强度"),
    ] {
        let Some(value) = selected.map(str::trim).filter(|value| !value.is_empty()) else {
            continue;
        };
        acp.routed(
            "session/set_config_option",
            json!({ "sessionId": session_id, "configId": id, "value": value }),
            RPC_HANDSHAKE_TIMEOUT,
            killed,
            None,
            &mut |_| None,
        )
        .await
        .map_err(|error| format!("OMP 应用{label} `{value}` 失败: {error}"))?;
    }
    // set_mode 成功才 prompt（P0：plan.enabled 默认 true；被关闭时这里返回
    // "Unsupported ACP mode" 错误，直接失败而不是退回普通会话）。
    acp.routed(
        "session/set_mode",
        json!({ "sessionId": session_id, "modeId": PLAN_MODE_ID }),
        RPC_HANDSHAKE_TIMEOUT,
        killed,
        None,
        &mut |_| None,
    )
    .await
    .map_err(|error| format!("OMP 进入 plan 模式失败: {error}"))?;

    Ok(())
}

async fn handshake_and_prompt(
    acp: &mut AcpProcess,
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    req: &SendRequest,
    killed: &AtomicBool,
) -> Result<(), String> {
    let session_id = open_plan_session(acp, req, killed).await?;
    core.dispatch_event(state, EngineEvent::SessionId(session_id.clone()));
    configure_plan_session(acp, req, killed, &session_id).await?;

    let blocks = prompt_blocks(&req.prompt, &req.images, &req.workspace)?;
    let workspace = req.workspace.clone();
    let result = {
        let mut router = |line: &AcpLine| match line {
            AcpLine::Notification { method, params } if method == "session/update" => {
                handle_session_update(core, state, view, params);
                None
            }
            // 计划提案的 elicitation 是审批主干的事：停住，等
            // respond_plan_review 经注册表 stdin 写回帧。这里绝不代答——
            // 取消/超时/dismiss 都不是批准（acp-agent.ts:2018-2021）。
            AcpLine::AgentRequest { id, method, params }
                if method == ELICITATION_METHOD && is_plan_approval_elicitation(params) =>
            {
                park_plan_review(core, state, &workspace, &session_id, id, params)
            }
            // 计划会话内的其他 elicitation（ask 工具的 select/confirm/
            // input）没有审批语义；ACP 计划传输暂未接普通提问通道，用取消
            // 语义关闭对话框，CLI 按「用户忽略」继续（同 dismiss，永不构成
            // 批准）。
            AcpLine::AgentRequest { id, method, .. } if method == ELICITATION_METHOD => {
                Some(jsonrpc_result_response(id, json!({ "action": "cancel" })))
            }
            AcpLine::AgentRequest { id, method, params } => {
                Some(answer_agent_request(&workspace, id, method, params))
            }
            _ => None,
        };
        acp.routed(
            "session/prompt",
            json!({ "sessionId": session_id, "prompt": blocks }),
            PROMPT_TIMEOUT,
            killed,
            Some(&session_id),
            &mut router,
        )
        .await?
    };
    finalize_turn_usage(core, state, view, &result);
    Ok(())
}

// ==================== 握手与能力自检 ====================

/// OMP 的 initialize 参数：共享管线参数 + elicitation.form 声明
/// （protocol.ts:150 的 ClientCapabilities.elicitation.form）。
pub(crate) fn omp_initialize_params() -> Value {
    let mut params = initialize_params();
    params["clientCapabilities"]["elicitation"] = json!({ "form": {} });
    params
}

/// 启动前自检：OMP 未收到 form 声明会静默自动批准，声明缺失必须 fail。
pub(crate) fn elicitation_form_declared(params: &Value) -> bool {
    params
        .get("clientCapabilities")
        .and_then(|caps| caps.get("elicitation"))
        .and_then(|elic| elic.get("form"))
        .is_some_and(Value::is_object)
}

/// session/new 响应的 modes.availableModes 是否含 plan（acp-agent.ts:
/// 1827-1837：plan.enabled 时才提供）。modes 缺失时交给 set_mode 的真实
/// 结果裁决（不编造字段）。
fn plan_mode_advertised(session_result: &Value) -> bool {
    session_result
        .get("modes")
        .and_then(|modes| modes.get("availableModes"))
        .and_then(Value::as_array)
        .map(|modes| {
            modes
                .iter()
                .any(|mode| mode.get("id").and_then(Value::as_str) == Some(PLAN_MODE_ID))
        })
        .unwrap_or(true)
}

pub(crate) fn extract_session_id(value: &Value) -> Option<String> {
    value
        .get("sessionId")
        .or_else(|| value.get("session_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// ACP prompt content blocks: text plus base64 image blocks（OMP 声明
/// promptCapabilities.image=true，acp-agent.ts:668-673）。
pub(crate) fn prompt_blocks(
    text: &str,
    images: &[String],
    workspace: &Path,
) -> Result<Vec<Value>, String> {
    let mut blocks = vec![json!({ "type": "text", "text": text })];
    for raw in images {
        let (mime, base64) = crate::engine::images::load_image(raw, workspace)?;
        blocks.push(json!({
            "type": "image",
            "data": base64,
            "mimeType": mime,
        }));
    }
    Ok(blocks)
}

/// Terminal message precedence（同 grok）：rpc error 的 message 部分 →
/// CLI 的 stderr 尾巴 → 原始错误。
pub(crate) fn terminal_message(raw: String, stderr_buf: &Arc<Mutex<String>>) -> String {
    let bare = raw
        .strip_prefix("rpc:")
        .and_then(|rest| rest.split_once(':'))
        .map(|(_, message)| message.trim())
        .filter(|message| !message.is_empty());
    if let Some(message) = bare {
        return message.to_string();
    }
    let stderr_tail = stderr_buf
        .lock()
        .map(|tail| tail.trim().to_string())
        .unwrap_or_default();
    if !stderr_tail.is_empty() {
        return stderr_tail;
    }
    raw
}
