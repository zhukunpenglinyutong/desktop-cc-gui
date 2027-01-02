use super::*;

/// OpenCode 2.x event projection. The v2 stream is typed per part
/// (`session.text.delta`, `session.tool.success`, …) instead of v1's generic
/// part snapshots, but the engine event surface is the same.
pub(super) async fn handle_event(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    kind: &str,
    data: &Value,
    server: &ServerHandle,
    directory: &str,
) {
    match kind {
        "session.text.delta" | "session.reasoning.delta" => {
            if let Some(text) = data
                .get("delta")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                view.saw_content = true;
                let event = if kind == "session.reasoning.delta" {
                    EngineEvent::Thinking(text.to_string())
                } else {
                    EngineEvent::Delta(text.to_string())
                };
                core.dispatch_event(state, event);
            }
        }
        "session.tool.input.started"
        | "session.tool.called"
        | "session.tool.success"
        | "session.tool.failed" => {
            tool_update(core, state, view, kind, data);
        }
        "session.step.started" | "session.step.ended" | "session.step.failed" => {
            step_update(core, state, view, kind, data);
        }
        "session.retry.scheduled" => {
            core.dispatch_event(
                state,
                EngineEvent::Retry {
                    attempt: data.get("attempt").and_then(Value::as_u64).unwrap_or(0),
                    max: 0,
                    message: extract_error_message(data).unwrap_or_default(),
                },
            );
        }
        "session.execution.succeeded" | "session.execution.interrupted" => {
            view.turn_ended = true;
        }
        // Fired when the session stops being busy. It backs up
        // `execution.succeeded` for paths that never emit it.
        "session.idle" => {
            view.turn_ended = true;
        }
        "session.execution.failed" => {
            let message =
                extract_error_message(data).unwrap_or_else(|| "opencode 会话错误".to_string());
            view.turn_ended = true;
            core.dispatch_event(state, EngineEvent::Error(message));
        }
        "form.created" => {
            if let Some(form) = data.get("form") {
                if let Err(error) = park_form(core, state, form, server, directory).await {
                    fail_waiting_request(core, state, view, server, directory, error).await;
                }
            }
        }
        "form.replied" | "form.cancelled" => {
            if let Some(request_id) = data.get("id").and_then(Value::as_str) {
                core.dispatch_event(
                    state,
                    EngineEvent::QuestionSettled {
                        request_id: request_id.to_string(),
                    },
                );
            }
        }
        _ => {}
    }
}

fn step_update(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    kind: &str,
    data: &Value,
) {
    match kind {
        "session.step.started" => {
            if let Some(model) = data.get("model") {
                let provider = model
                    .get("providerID")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let id = model.get("id").and_then(Value::as_str).unwrap_or("");
                if !provider.is_empty() && !id.is_empty() {
                    view.last_model = Some((provider.to_string(), id.to_string()));
                }
            }
        }
        "session.step.ended" => {
            if let Some(tokens) = data.get("tokens").filter(|tokens| !tokens.is_null()) {
                let usage = attach_v2_context(v2_usage(tokens), view, &view.context_windows);
                view.last_usage = Some(usage.clone());
                core.dispatch_event(state, EngineEvent::Usage(usage));
            }
        }
        "session.step.failed" => {
            if let Some(message) = extract_error_message(data) {
                core.dispatch_event(state, EngineEvent::Warn(message));
            }
        }
        _ => {}
    }
}

fn tool_update(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    kind: &str,
    data: &Value,
) {
    let Some(id) = data.get("id").and_then(Value::as_str) else {
        return;
    };
    if kind == "session.tool.input.started" {
        let name = data.get("name").and_then(Value::as_str).unwrap_or("tool");
        view.tool_names.insert(id.to_string(), name.to_string());
        core.dispatch_event(
            state,
            crate::engine::tool_call_message_with_id(name, None, Some(id)),
        );
        return;
    }

    let name = view
        .tool_names
        .get(id)
        .map(String::as_str)
        .unwrap_or("tool");
    let event = if kind == "session.tool.called" {
        crate::engine::tool_call_patch_with_id(name, data.get("input"), Some(id))
    } else {
        let result = v2_tool_result(data, kind == "session.tool.failed");
        crate::engine::tool_result_patch_with_id(name, Some(&result), Some(id))
    };
    core.dispatch_event(state, event);
}

pub(crate) fn v2_usage(tokens: &Value) -> Value {
    // The schema types token counts as `number`; accept integer-valued floats.
    fn count(value: Option<&Value>) -> u64 {
        value
            .and_then(|value| {
                value
                    .as_u64()
                    .or_else(|| value.as_f64().map(|number| number.max(0.0) as u64))
            })
            .unwrap_or(0)
    }
    let input = count(tokens.get("input"));
    let output = count(tokens.get("output"));
    let reasoning = count(tokens.get("reasoning"));
    let cache_read = count(tokens.pointer("/cache/read"));
    let cache_write = count(tokens.pointer("/cache/write"));
    json!({
        "input_tokens": input,
        "output_tokens": output,
        "reasoning_tokens": reasoning,
        "cache_read_input_tokens": cache_read,
        "cache_creation_input_tokens": cache_write,
        "total_tokens": input + output + reasoning + cache_read + cache_write,
    })
}

fn attach_v2_context(usage: Value, view: &TurnView, windows: &HashMap<String, u64>) -> Value {
    let Some((provider, model)) = view.last_model.as_ref() else {
        return usage;
    };
    attach_context_window(
        usage,
        &json!({ "providerID": provider, "modelID": model }),
        windows,
    )
}

pub(crate) fn v2_tool_result(data: &Value, failed: bool) -> Value {
    let text = data
        .get("content")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    if failed {
        let error = data
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("");
        let text = if !text.is_empty() {
            text
        } else if !error.is_empty() {
            error.to_string()
        } else {
            "tool error".to_string()
        };
        json!({ "text": text, "isError": true })
    } else if !text.is_empty() {
        json!({ "text": text })
    } else {
        data.get("content").cloned().unwrap_or(Value::Null)
    }
}
