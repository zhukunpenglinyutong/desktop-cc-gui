use super::*;

pub(super) fn handle_event(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    kind: &str,
    properties: &Value,
    server: &ServerHandle,
    directory: &str,
) {
    match kind {
        "message.part.updated" => part_updated(core, state, view, &properties["part"]),
        "message.part.delta" => part_delta(core, state, view, properties),
        "message.updated" => assistant_message(core, state, view, &properties["info"]),
        "session.status" => session_status(core, state, view, properties),
        "session.error" => {
            let message = extract_error_message(properties)
                .unwrap_or_else(|| "opencode 会话错误".to_string());
            view.turn_ended = true;
            core.dispatch_event(state, EngineEvent::Error(message));
        }
        "question.asked" => park_question(core, state, properties, server, directory),
        "question.replied" | "question.rejected" => {
            if let Some(request_id) = properties
                .get("requestID")
                .and_then(Value::as_str)
                .map(str::to_string)
            {
                core.dispatch_event(state, EngineEvent::QuestionSettled { request_id });
            }
        }
        _ => {}
    }
}

fn part_updated(core: &TurnCore, state: &mut TurnState, view: &mut TurnView, part: &Value) {
    let part_type = part.get("type").and_then(Value::as_str).unwrap_or("");
    let key = (
        part.get("messageID")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        part.get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    );
    view.part_types.insert(key, part_type.to_string());
    if part_type == "tool" {
        handle_tool_part(core, state, part);
    }
}

fn part_delta(core: &TurnCore, state: &mut TurnState, view: &mut TurnView, properties: &Value) {
    let key = (
        properties
            .get("messageID")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        properties
            .get("partID")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    );
    let delta = properties
        .get("delta")
        .and_then(Value::as_str)
        .unwrap_or("");
    if delta.is_empty() {
        return;
    }
    let event = match view.part_types.get(&key).map(String::as_str) {
        // Tool state is projected by handle_tool_part, never as reply text.
        Some("tool") => return,
        Some("reasoning") => EngineEvent::Thinking(delta.to_string()),
        // Unknown parts default to text: part.updated normally lands
        // before the first delta, and text is the common case.
        _ => EngineEvent::Delta(delta.to_string()),
    };
    view.saw_content = true;
    core.dispatch_event(state, event);
}

fn assistant_message(core: &TurnCore, state: &mut TurnState, view: &mut TurnView, info: &Value) {
    if info.get("role").and_then(Value::as_str) != Some("assistant") {
        return;
    }
    // Finished assistant messages carry the authoritative token usage.
    // A finished v1 step may lack counters. Emit that boundary once
    // unless we already received the message's measured snapshot.
    let message_id = info.get("id").and_then(Value::as_str).filter(|id| !id.is_empty());
    let finished = info["time"]["completed"].is_number() || info["finish"].is_string();
    let known = message_id.is_some_and(|id| view.usage_message_snapshots.contains_key(id));
    let tokens = &info["tokens"];
    if tokens.is_object() || (finished && !known) {
        let mut usage =
            attach_context_window(normalize_usage(tokens), info, &view.context_windows);
        if let Some(id) = message_id {
            if let Some(object) = usage.as_object_mut() {
                object.insert("usage_step_id".to_string(), Value::from(id));
            }
        }
        let should_emit = message_id.is_none_or(|id| {
            if view.usage_message_snapshots.get(id) == Some(&usage) {
                false
            } else {
                view.usage_message_snapshots
                    .insert(id.to_string(), usage.clone());
                true
            }
        });
        if should_emit {
            if usage.get("total_tokens").is_some() {
                view.last_usage = Some(usage.clone());
            }
            core.dispatch_event(state, EngineEvent::Usage(usage));
        }
    }
    // A model/API error embedded in the assistant message fails the
    // turn when nothing else recovers it.
    if let Some(message) = extract_error_message(info) {
        core.dispatch_event(state, EngineEvent::Warn(message));
    }
}

fn session_status(core: &TurnCore, state: &mut TurnState, view: &mut TurnView, properties: &Value) {
    let status = properties.pointer("/status/type").and_then(Value::as_str);
    match status {
        Some("idle") => {
            view.turn_ended = true;
            // Done is dispatched by the caller after the question
            // drain, with the usage snapshot attached.
        }
        Some("retry") => {
            core.dispatch_event(
                state,
                EngineEvent::Retry {
                    attempt: properties
                        .pointer("/status/attempt")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    max: 0,
                    message: properties
                        .pointer("/status/message")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                },
            );
        }
        Some("busy") => {
            // Clears any retry indicator on the run status line.
            core.dispatch_event(
                state,
                EngineEvent::Retry {
                    attempt: 0,
                    max: 0,
                    message: String::new(),
                },
            );
        }
        _ => {}
    }
}

/// One tool part's state transition: "running" opens the row,
/// completed/error patches its result (the pi row convention).
fn handle_tool_part(core: &TurnCore, state: &mut TurnState, part: &Value) {
    let name = part.get("tool").and_then(Value::as_str).unwrap_or("tool");
    let tool_state = part.get("state").cloned().unwrap_or(Value::Null);
    let status = tool_state
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("");
    match status {
        "completed" | "error" => {
            let result = if status == "error" {
                json!({
                    "text": tool_state.get("error").and_then(Value::as_str).unwrap_or("tool error"),
                    "isError": true,
                })
            } else {
                tool_state.get("output").cloned().unwrap_or(Value::Null)
            };
            core.dispatch_event(state, crate::engine::tool_result_patch(name, Some(&result)));
        }
        "running" | "pending" => {
            core.dispatch_event(
                state,
                crate::engine::tool_call_message(name, tool_state.get("input")),
            );
        }
        _ => {}
    }
}
