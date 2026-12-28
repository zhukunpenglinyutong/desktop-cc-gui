use super::*;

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
        super::ChatInput::Private,
    )
    .await
}

pub(super) fn plugin_agent_tools(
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
        super::ChatInput::Private,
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
        super::ChatInput::Private,
    )
    .await
}
