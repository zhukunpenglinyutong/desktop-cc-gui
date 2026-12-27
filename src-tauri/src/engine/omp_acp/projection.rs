use super::*;

/// One `session/update` notification projected to engine events. OMP 的
/// 增量词汇与 qoder/grok 相同，复用共享映射；`usage_update` 同时记录上下文
/// 窗口（`size`）与真实占用（`used`），在回合收尾时与 `session/prompt`
/// 的整轮计费总和分开下发（acp-agent.ts `#emitEndOfTurnUpdates`）。
pub(crate) fn handle_session_update(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    params: &Value,
) {
    let update_kind = params
        .get("update")
        .and_then(|update| update.get("sessionUpdate"))
        .and_then(Value::as_str);
    if update_kind == Some("usage_update") {
        if let Some(update) = params.get("update") {
            let size = update
                .get("size")
                .and_then(Value::as_i64)
                .filter(|size| *size > 0);
            if let Some(size) = size {
                view.context_window = Some(size);
            }
            if let Some(used) = update
                .get("used")
                .and_then(Value::as_u64)
                .filter(|used| *used > 0)
            {
                let mut occ = Map::new();
                occ.insert("input_tokens".to_string(), json!(used));
                occ.insert("total_tokens".to_string(), json!(used));
                if let Some(window) = size.or(view.context_window) {
                    occ.insert("model_context_window".to_string(), json!(window));
                }
                view.context_usage = Some(Value::Object(occ));
            }
        }
        return;
    }
    match session_update_from_notification(params) {
        QoderSessionUpdate::AgentMessageChunk { text } => {
            core.dispatch_event(state, EngineEvent::Delta(text));
        }
        QoderSessionUpdate::AgentThoughtChunk { text } => {
            core.dispatch_event(state, EngineEvent::Thinking(text));
        }
        QoderSessionUpdate::ToolStarted {
            tool_id,
            tool_name,
            input,
        } => {
            view.tool_names.insert(tool_id.clone(), tool_name.clone());
            core.dispatch_event(
                state,
                crate::engine::tool_call_message_with_id(tool_name, input.as_ref(), Some(&tool_id)),
            );
        }
        QoderSessionUpdate::ToolCompleted {
            tool_id,
            tool_name,
            output,
            error,
            failed,
        } => {
            let name = view
                .tool_names
                .remove(&tool_id)
                .or(tool_name)
                .unwrap_or_else(|| "tool".to_string());
            let result = crate::engine::qoder_session::tool_completed_result(output, error, failed);
            core.dispatch_event(
                state,
                crate::engine::tool_result_patch_with_id(name, Some(&result), Some(&tool_id)),
            );
        }
        QoderSessionUpdate::Ignore => {}
    }
}

/// prompt 应答的 usage（acp-agent.ts:2187-2206 buildTurnUsage：
/// 顶层 `usage.{input,output,total}Tokens(+cached*)`）。
pub(crate) fn prompt_usage(result: &Value, context_window: Option<i64>) -> Option<Value> {
    let usage = result.get("usage").filter(|usage| usage.is_object())?;
    let total = usage.get("totalTokens").and_then(Value::as_u64)?;
    if total == 0 {
        return None;
    }
    let mut out = Map::new();
    out.insert("totalTokens".to_string(), json!(total));
    if let Some(input) = usage.get("inputTokens").and_then(Value::as_u64) {
        out.insert("inputTokens".to_string(), json!(input));
    }
    if let Some(output) = usage.get("outputTokens").and_then(Value::as_u64) {
        out.insert("outputTokens".to_string(), json!(output));
    }
    if let Some(cached) = usage.get("cachedReadTokens").and_then(Value::as_u64) {
        out.insert("cacheRead".to_string(), json!(cached));
    }
    if let Some(cached) = usage.get("cachedWriteTokens").and_then(Value::as_u64) {
        out.insert("cacheWrite".to_string(), json!(cached));
    }
    if let Some(window) = context_window.filter(|window| *window > 0) {
        out.insert("model_context_window".to_string(), json!(window));
    }
    Some(Value::Object(out))
}

/// 回合收尾用量合并与派发（`omp_acp` 与 `omp_daemon` 共用）：
/// - 顶层保留 `session/prompt` 返回的整轮计费总和（供助手消息行与插件 `usage://updated` / `usage://done` 读取真实 `outputTokens` 与 `genMs`）；
/// - 若本轮收到过 `usage_update { used, size }`，将当前上下文真实占用挂在 `context_usage`，
///   防止多步工具调用的累加总和覆盖底部上下文用量条或误触发自动压缩；
/// - 若 `result.usage` 缺失/为 0 但收到过 `usage_update`，回退到真实占用本身。
pub(crate) fn finalize_turn_usage(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    result: &Value,
) {
    let occupancy = view.context_usage.clone().map(|mut occ| {
        if let (Some(window), Some(obj)) = (view.context_window, occ.as_object_mut()) {
            obj.entry("model_context_window".to_string())
                .or_insert_with(|| json!(window));
        }
        occ
    });
    let combined = match prompt_usage(result, view.context_window) {
        Some(mut billing) => {
            if let (Some(occ), Some(obj)) = (occupancy, billing.as_object_mut()) {
                obj.insert("context_usage".to_string(), occ);
            }
            Some(billing)
        }
        None => occupancy,
    };
    if let Some(usage) = combined {
        view.last_usage = Some(usage.clone());
        core.dispatch_event(state, EngineEvent::Usage(usage));
    }
}
