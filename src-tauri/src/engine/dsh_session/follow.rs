use super::*;

/// 提取并规范化上下文窗口字段。DSH 的 `TokenUsage` 不带窗口，窗口只在
/// `request/context` 事件里（`RequestContext.contextWindow`），所以调用方把
/// 该事件缓存下来的值作为 `fallback` 传进来：usage 报告自带窗口时以它为准，
/// 否则补上 host 声明的真实窗口——缺了它前端只剩 200k 假定值。
pub(super) fn attach_context_window(mut usage: Value, fallback: Option<i64>) -> Value {
    if usage.get("model_context_window").is_some() {
        return usage;
    }

    let window = usage
        .get("context_window")
        .or_else(|| usage.get("contextWindow"))
        .or_else(|| usage.get("model_context_window"))
        .and_then(|v| match v {
            Value::Number(n) => n.as_i64(),
            Value::String(s) => s.parse().ok(),
            _ => None,
        })
        .filter(|&w| w > 0)
        .or(fallback.filter(|&w| w > 0));

    if let Some(w) = window {
        if let Some(obj) = usage.as_object_mut() {
            obj.insert("model_context_window".to_string(), Value::Number(w.into()));
        }
    }

    usage
}

/// `request/context` 的窗口通告（`RequestContext { provider, model,
/// contextWindow? }`）：DSH 已发布事件里唯一的窗口来源。读出来缓存到 view，
/// 供本轮的 usage 事件与 done 载荷补窗口。
fn context_window_of(data: &Value) -> Option<i64> {
    data.get("contextWindow")
        .or_else(|| data.get("context_window"))
        .and_then(|v| match v {
            Value::Number(n) => n.as_i64(),
            Value::String(s) => s.parse().ok(),
            _ => None,
        })
        .filter(|&w| w > 0)
}

/// One follow-stream item: durable session events + the opted-in
/// `assistant-stream` live frames.
pub(super) fn handle_follow(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    value: &Value,
) {
    match value.get("type").and_then(Value::as_str) {
        // History replay is codemoss's own log. A snapshot landing here came
        // after the prompt, so this turn may have started inside it.
        Some("snapshot") => view.turn_started = true,
        Some("event") => {
            let event = value.get("event").cloned().unwrap_or(Value::Null);
            let event_type = event.get("type").and_then(Value::as_str).unwrap_or("");
            if event_type == "turn/start" {
                view.turn_started = true;
            } else if !view.turn_started {
                // Tail of a turn still open at subscribe time.
                if event_type == "turn/end" {
                    view.stale_turn_ended_at
                        .get_or_insert_with(std::time::Instant::now);
                }
                return;
            }
            let data = event.get("data").cloned().unwrap_or(Value::Null);
            handle_session_event(core, state, view, event_type, &data);
        }
        // Same queue as the durable events, so this turn's `turn/start` always
        // precedes its live frames; earlier ones belong to the closing turn.
        Some("assistant-stream") if view.turn_started => {
            handle_assistant_stream(core, state, view, value)
        }
        _ => {}
    }
}

pub(super) fn handle_session_event(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    event_type: &str,
    data: &Value,
) {
    match event_type {
        "tool/call" => {
            let name = data.get("name").and_then(Value::as_str).unwrap_or("tool");
            if let Some(call_id) = data.get("callId").and_then(Value::as_str) {
                view.tool_names
                    .insert(call_id.to_string(), name.to_string());
            }
            let args = data
                .get("arguments")
                .and_then(Value::as_str)
                .and_then(|text| serde_json::from_str::<Value>(text).ok())
                .or_else(|| data.get("arguments").cloned());
            core.dispatch_event(
                state,
                crate::engine::tool_call_message_with_id(
                    name,
                    args.as_ref(),
                    data.get("callId").and_then(Value::as_str),
                ),
            );
        }
        "tool/result" => {
            let call_id = data
                .pointer("/message/source/callId")
                .and_then(Value::as_str)
                .unwrap_or("");
            let name = view
                .tool_names
                .get(call_id)
                .cloned()
                .unwrap_or_else(|| "tool".to_string());
            let content = data
                .pointer("/message/content")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let text = content
                .iter()
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n");
            let is_error = content
                .iter()
                .any(|block| block.get("isError").and_then(Value::as_bool) == Some(true));
            core.dispatch_event(
                state,
                crate::engine::tool_result_patch_with_id(
                    &name,
                    Some(&json!({ "text": text, "isError": is_error })),
                    (!call_id.is_empty()).then_some(call_id),
                ),
            );
        }
        "assistant/message" => {
            // Settlement of the streamed attempt: render only when the live
            // deltas never flowed, else the message would appear twice.
            if !view.attempt_streamed_text {
                let text = message_text(data);
                if !text.is_empty() {
                    core.dispatch_event(state, EngineEvent::Delta(format!("{text}\n\n")));
                }
            }
            view.attempt_streamed_text = false;
        }
        "turn/end" => {
            view.turn_ended = true;
            let kind = data
                .pointer("/reason/kind")
                .and_then(Value::as_str)
                .unwrap_or("completed");
            if kind != "completed" {
                core.dispatch_event(state, EngineEvent::Warn(format!("本轮结束（{kind}）")));
            }
        }
        // 计划审批的配套状态事件：批准后的 plan/mode:false 与 pending
        // inactive 投影都是正常会话日志事件（PRD §5-DSH.6/7）——既不是
        // 审批退出路径（/plan off 不实现为退出捷径），也不是错误。
        "plan/mode" => {}
        // 请求上下文：DSH 在这里通告本次请求的真实窗口（provider/model/
        // contextWindow），是已发布事件里唯一的窗口来源——TokenUsage 与
        // session/modelCatalog 都不带窗口。按请求配对：每个通告都覆盖缓存
        // （不带窗口的通告清掉上一请求的值，窗口不会错配给下一个请求），
        // 供本轮 usage/done 补窗口；丢掉它前端就只剩 200k 假定值（mify 的
        // 1M 模型因此显示成 200k）。
        "request/context" => {
            view.context_window = context_window_of(data);
        }
        _ => {} // user/message / step/* / system/message / title: UI noise here
    }
}

/// `assistant-stream` live frames: start / chunk / end. Chunks carry the
/// model's raw deltas (text-delta, reasoning-delta, usage, finish, …).
pub(super) fn handle_assistant_stream(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    value: &Value,
) {
    let frame = value.get("frame").cloned().unwrap_or(Value::Null);
    match frame.get("type").and_then(Value::as_str) {
        Some("start") => view.attempt_streamed_text = false,
        Some("chunk") => {
            let chunk = frame.get("chunk").cloned().unwrap_or(Value::Null);
            match chunk.get("type").and_then(Value::as_str) {
                Some("text-delta") => {
                    let text = chunk.get("text").and_then(Value::as_str).unwrap_or("");
                    if !text.is_empty() {
                        view.attempt_streamed_text = true;
                        core.dispatch_event(state, EngineEvent::Delta(text.to_string()));
                    }
                }
                Some("reasoning-delta") => {
                    let text = chunk.get("text").and_then(Value::as_str).unwrap_or("");
                    if !text.is_empty() {
                        core.dispatch_event(state, EngineEvent::Thinking(text.to_string()));
                    }
                }
                Some("usage") => {
                    if let Some(usage) = chunk.get("usage") {
                        let usage = attach_context_window(usage.clone(), view.context_window);
                        view.last_usage = Some(usage.clone());
                        core.dispatch_event(state, EngineEvent::Usage(usage));
                    }
                }
                _ => {} // block-start / block-end / tool-call-delta / finish
            }
        }
        _ => {} // end frames: the durable events settle the turn
    }
}

fn message_text(data: &Value) -> String {
    data.pointer("/message/content")
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default()
}
