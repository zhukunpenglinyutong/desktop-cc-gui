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
        handle_tool_part(core, state, view, part);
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
    view.saw_content = true;
    match view.part_types.get(&key).map(String::as_str) {
        Some("reasoning") => core.dispatch_event(state, EngineEvent::Thinking(delta.to_string())),
        // Unknown parts default to text: part.updated normally lands
        // before the first delta, and text is the common case.
        _ => core.dispatch_event(state, EngineEvent::Delta(delta.to_string())),
    }
}

fn assistant_message(core: &TurnCore, state: &mut TurnState, view: &mut TurnView, info: &Value) {
    if info.get("role").and_then(Value::as_str) != Some("assistant") {
        return;
    }
    // Finished assistant messages carry the authoritative token usage.
    if let Some(tokens) = info.get("tokens").filter(|t| !t.is_null()) {
        let usage = attach_context_window(tokens.clone(), info, &view.context_windows);
        view.last_usage = Some(usage.clone());
        core.dispatch_event(state, EngineEvent::Usage(usage));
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

fn handle_tool_part(core: &TurnCore, state: &mut TurnState, view: &mut TurnView, part: &Value) {
    let name = part.get("tool").and_then(Value::as_str).unwrap_or("tool");
    let snapshot = &part["state"];
    let terminal = match snapshot["status"].as_str() {
        Some("pending" | "running") => false,
        Some("completed" | "error") => true,
        _ => return,
    };
    let id = crate::engine::tool_call_identity(part["callID"].as_str()).or_else(|| {
        // Older parts only have an id scoped to their assistant message.
        let part_id = part["id"].as_str().filter(|s| !s.trim().is_empty())?;
        let message = part["messageID"].as_str().unwrap_or_default();
        Some(format!("opencode:{message}:{part_id}"))
    });
    if let Some(id) = id.as_deref() {
        if let Some(event) = crate::engine::events::tool_snapshot(
            &mut view.tool_names,
            id,
            name,
            snapshot.get("input"),
        ) {
            core.dispatch_event(state, event);
        }
    } else if !terminal {
        core.dispatch_event(
            state,
            crate::engine::tool_call_message(name, snapshot.get("input")),
        );
    }
    if terminal {
        let result = crate::engine::opencode::tool_part_result(snapshot);
        core.dispatch_event(
            state,
            crate::engine::tool_result_patch_with_id(name, result.as_ref(), id.as_deref()),
        );
    }
}
