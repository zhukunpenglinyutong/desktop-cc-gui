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
                .and_then(crate::engine::usage::token_count)
                .filter(|size| *size > 0)
                .map(|size| size as i64);
            if let Some(size) = size {
                view.context_window = Some(size);
            }
            if let Some(used) = update.get("used").and_then(crate::engine::usage::token_count) {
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
    dispatch_update(
        core,
        state,
        &mut view.tool_names,
        session_update_from_notification(params),
    );
}

/// 回合收尾用量合并与派发（`omp_acp` 与 `omp_daemon` 共用）：
/// - 顶层保留 `session/prompt` 返回的整轮计费总和（供助手消息行与插件 `usage://updated` / `usage://done` 读取真实 `outputTokens` 与 `genMs`）；
/// - 若本轮收到过 `usage_update { used, size }`，将当前上下文真实占用挂在 `context_usage`，
///   防止多步工具调用的累加总和覆盖底部上下文用量条或误触发自动压缩；
/// - 缺少计费数据时只更新上下文，不把整窗占用计入本轮。
pub(crate) fn finalize_turn_usage(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    result: &Value,
) {
    let mut usage = crate::engine::usage::disjoint_usage(&result["usage"]).unwrap_or_else(|| json!({}));
    if let Some(window) = view.context_window {
        usage["model_context_window"] = json!(window);
    }
    if let Some(mut occupancy) = view.context_usage.take() {
        if let Some(window) = view.context_window {
            occupancy["model_context_window"] = json!(window);
        }
        usage["context_usage"] = occupancy;
    }
    if usage.as_object().is_some_and(|fields| !fields.is_empty()) {
        view.last_usage = Some(usage.clone());
        core.dispatch_event(state, EngineEvent::Usage(usage));
    }
}
