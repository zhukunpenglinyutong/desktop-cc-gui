//! Route matched notifications, server requests, and deferred answer replies.
use super::items::handle_item;
use super::plan::plan_id_for;
use super::questions::{park_question, question_cards};
use super::{non_blank, Handled, TurnView};
use crate::engine::qoder_session::jsonrpc_result_response;
use crate::engine::{codex_approval, EngineEvent, TurnCore, TurnState};
use serde_json::{json, Map, Value};

/// Classify and project one decoded frame.
pub(super) fn route(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    value: &Value,
) -> Handled {
    let Some(method) = value.get("method").and_then(Value::as_str) else {
        if let Some(request_id) = value.get("id").and_then(Value::as_str) {
            let result = if let Some(error) = value.get("error") {
                let message = error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("Codex rejected the question answer");
                Err(format!(
                    "Codex did not accept the question answer: {}",
                    crate::engine::reader::redact_secrets(message)
                ))
            } else {
                Ok(value.get("result").cloned().unwrap_or(Value::Null))
            };
            core.registry
                .resolve_pending_rpc_reply(&core.run_id, request_id, result);
        }
        return Handled::Ignore;
    };
    let params = value.get("params").unwrap_or(&Value::Null);
    match value.get("id").filter(|id| !id.is_null()) {
        Some(id) => handle_server_request(core, state, view, method, id, params),
        None => handle_notification(core, state, view, method, params),
    }
}

/// A server→client request: the CLI is blocked until this is answered.
fn handle_server_request(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    method: &str,
    id: &Value,
    params: &Value,
) -> Handled {
    match method {
        // The reason this transport exists: the model's own multiple-choice
        // question becomes an app card and the turn stays parked until the user
        // picks. `answer_frame` writes the response later, on this same pipe.
        "item/tool/requestUserInput" => {
            let (cards, ids) = question_cards(params);
            if cards.is_empty() || is_foreign_thread(view, params) || is_foreign_turn(view, params)
            {
                // A stale or unrenderable card cannot be answered from this
                // turn. Reply explicitly so the peer can continue.
                return Handled::Answer(jsonrpc_result_response(id, json!({ "answers": {} })));
            }
            park_question(core, state, id, params, cards, ids);
            Handled::Parked
        }
        "item/commandExecution/requestApproval"
        | "item/fileChange/requestApproval"
        | "item/permissions/requestApproval" => {
            if owns_turn(view, params) {
                if let Some(handled) = view
                    .approvals
                    .as_mut()
                    .and_then(|a| a.request(core, state, method, id, params))
                {
                    return handled;
                }
            }
            Handled::Answer(jsonrpc_result_response(id, codex_approval::decline(method)))
        }
        "mcpServer/elicitation/request" => {
            Handled::Answer(jsonrpc_result_response(id, json!({ "action": "decline" })))
        }
        // Unknown ask: only the peer knows the shape. An empty result still
        // settles its request — silence is what would deadlock the turn.
        _ => Handled::Answer(jsonrpc_result_response(id, json!({}))),
    }
}

/// A notification scoped to a thread other than the one this run drives.
///
/// A `spawn_agent` sub-agent runs as its own thread on this app-server, and
/// its items, usage and `turn/completed` stream through this same pump.
/// Measured on 0.170.0: the sub-agent's `turn/completed` arrives while the
/// parent turn is still working. Read as this run's terminal frame, it tore
/// the tree down mid-tool-call: the parent turn died without a completion or
/// abort record, and every process it had started died with the job. The
/// parent learns the sub-agent's result through its own items, so foreign
/// frames are not projected at all.
///
/// Frames that name no thread (account, MCP startup) and frames that arrive
/// before the run's thread is known are not foreign.
pub(super) fn is_foreign_thread(view: &TurnView, params: &Value) -> bool {
    let Some(own) = view.thread_id.as_deref() else {
        return false;
    };
    params
        .get("threadId")
        .or_else(|| params.pointer("/thread/id"))
        .and_then(Value::as_str)
        .is_some_and(|thread_id| thread_id != own)
}

/// Unlike ordinary notifications, an approval must identify *both* the
/// thread and turn. Child threads share the same app-server connection.
fn owns_turn(view: &TurnView, params: &Value) -> bool {
    view.thread_id
        .as_deref()
        .is_some_and(|id| !id.is_empty() && params["threadId"] == id)
        && view
            .turn_id
            .as_deref()
            .is_some_and(|id| !id.is_empty() && params["turnId"] == id)
}

/// Multiple turns can share a thread. Once its active turn is known, a
/// delayed item or terminal frame from an earlier turn cannot belong to it.
/// Older notices with no turn id still follow the thread-level filter.
fn is_foreign_turn(view: &TurnView, params: &Value) -> bool {
    let active = view
        .turn_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let reported =
        non_blank(params.get("turnId")).or_else(|| non_blank(params.pointer("/turn/id")));
    matches!((active, reported), (Some(active), Some(reported)) if active != reported)
}

/// A notification: no reply is expected, so anything unknown is ignorable.
fn handle_notification(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    method: &str,
    params: &Value,
) -> Handled {
    if is_foreign_thread(view, params) || is_foreign_turn(view, params) {
        return Handled::Ignore;
    }

    observe_approvals(core, state, view, method, params);
    match method {
        "item/agentMessage/delta" => {
            project_delta(
                core,
                state,
                params,
                &mut view.streamed_message,
                EngineEvent::Delta,
            );
        }
        "item/reasoning/textDelta" | "item/reasoning/summaryTextDelta" => {
            project_delta(
                core,
                state,
                params,
                &mut view.streamed_reasoning,
                EngineEvent::Thinking,
            );
        }
        "item/commandExecution/outputDelta" => {
            if let (Some(id), Some(delta)) = (params["itemId"].as_str(), params["delta"].as_str()) {
                if let Some(output) = view.command_output.get_mut(id) {
                    output.push_str(delta);
                    let mut trim = output.len().saturating_sub(64 * 1024);
                    while !output.is_char_boundary(trim) {
                        trim += 1;
                    }
                    output.drain(..trim);
                    core.dispatch_event(
                        state,
                        EngineEvent::ToolOutput {
                            tool_call_id: id.to_string(),
                            output: output.clone(),
                        },
                    );
                }
            }
        }
        "item/started" | "item/completed" => {
            if let Some(item) = params.get("item") {
                let thread_id = params.get("threadId").and_then(Value::as_str);
                handle_item(
                    core,
                    state,
                    view,
                    item,
                    method == "item/completed",
                    thread_id,
                );
            }
        }
        // Plan body streaming (EXPERIMENTAL): draft preview only. The schema
        // warns the concatenated deltas need not match the completed plan
        // item, so the review text below comes from the item, never from
        // accumulating these.
        "item/plan/delta" if view.plan_mode => project_plan_draft(core, state, params),
        // The server moved this turn to another model (safety reroute): the
        // response's own account of what is answering, so the check flags it
        // instead of leaving the launch selection looking confirmed.
        "model/rerouted" => {
            if let Some(to) = non_blank(params.get("toModel")) {
                core.dispatch_event(
                    state,
                    EngineEvent::Served {
                        model: Some(to.to_string()),
                        effort: None,
                    },
                );
            }
        }
        // Terminal. A failed turn arrives here as a completion whose status is
        // `failed` with an explanatory message, so both shapes are read the
        // same; `turn/failed` is handled defensively in case a newer CLI emits
        // a notification this schema does not know.
        "turn/completed" | "turn/failed" => {
            return finish_turn(core, state, method, params);
        }
        // Non-terminal by contract (`willRetry`): the CLI is retrying an
        // upstream call, so the turn keeps running and the UI shows a notice.
        "error" => {
            let message = params
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("codex reported an error");
            core.dispatch_event(state, EngineEvent::Warn(message.to_string()));
        }
        // `turn/plan/updated` carries a task checklist, not plan content.
        // Unknown notices must never open a plan review.
        _ => project_thread_update(core, state, view, method, params),
    }
    Handled::Ignore
}

fn observe_approvals(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    method: &str,
    params: &Value,
) {
    if view.approvals.is_some() {
        if owns_turn(view, params)
            || (method == "serverRequest/resolved"
                && view
                    .thread_id
                    .as_deref()
                    .is_some_and(|id| params["threadId"] == id))
        {
            if let Some(approvals) = view.approvals.as_mut() {
                approvals.observe(core, state, method, params);
            }
        }
    }
}

fn project_delta(
    core: &TurnCore,
    state: &mut TurnState,
    params: &Value,
    streamed_item: &mut Option<String>,
    event: fn(String) -> EngineEvent,
) {
    let Some(delta) = params
        .get("delta")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
    else {
        return;
    };
    // A completed item repeats streamed text. Remember its id so we do
    // not append the settled snapshot on top of the live row.
    if let Some(item_id) = params.get("itemId").and_then(Value::as_str) {
        *streamed_item = Some(item_id.to_string());
    }
    core.dispatch_event(state, event(delta.to_string()));
}

fn project_plan_draft(core: &TurnCore, state: &mut TurnState, params: &Value) {
    if let (Some(thread_id), Some(delta)) = (
        params.get("threadId").and_then(Value::as_str),
        params.get("delta").and_then(Value::as_str),
    ) {
        if !delta.is_empty() {
            core.dispatch_event(
                state,
                EngineEvent::PlanDraft {
                    plan_id: plan_id_for(thread_id),
                    text: delta.to_string(),
                    replace: false,
                },
            );
        }
    }
}

fn finish_turn(core: &TurnCore, state: &mut TurnState, method: &str, params: &Value) -> Handled {
    let turn = params.get("turn");
    let failed = method == "turn/failed"
        || turn
            .and_then(|turn| turn.get("status"))
            .and_then(Value::as_str)
            == Some("failed");
    let message = turn
        .and_then(|turn| turn.pointer("/error/message"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if failed || !message.is_empty() {
        core.dispatch_event(
            state,
            EngineEvent::Error(if message.is_empty() {
                "codex reported a failed turn".to_string()
            } else {
                message.to_string()
            }),
        );
    }

    Handled::Ended
}

/// Project token usage onto the shape the app's usage panel parses. `last` is
/// the most recent response's occupancy — what the context meter shows — while
/// `total` is the billed-session cumulative. Returns None when the report
/// carries nothing usable, so a bare Done keeps its previous numbers.
pub(super) fn usage_payload(usage: &Value, context_window: Option<&Value>) -> Option<Value> {
    let last = usage.get("last")?;
    let mut out = Map::new();
    for (from, to) in [
        ("inputTokens", "input_tokens"),
        ("cachedInputTokens", "cached_input_tokens"),
        ("cacheWriteInputTokens", "cache_write_input_tokens"),
        ("outputTokens", "output_tokens"),
        ("reasoningOutputTokens", "reasoning_output_tokens"),
        ("totalTokens", "total_tokens"),
    ] {
        if let Some(field) = last.get(from).filter(|field| !field.is_null()) {
            out.insert(to.to_string(), field.clone());
        }
    }
    if let Some(window) = context_window.filter(|window| !window.is_null()) {
        out.insert("model_context_window".to_string(), window.clone());
    }
    if out.is_empty() {
        return None;
    }
    Some(Value::Object(out))
}

fn project_thread_update(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    method: &str,
    params: &Value,
) {
    match method {
        "thread/tokenUsage/updated" => {
            if let Some(usage) = params.get("tokenUsage") {
                if let Some(payload) = usage_payload(usage, params.get("modelContextWindow")) {
                    view.last_usage = Some(payload);
                }
            }
        }
        "thread/name/updated" => {
            // Notifications are scoped to this connection and may be late.
            // Wake the same reader that watches external edits so the latest
            // persisted name wins, without blocking the streaming turn.
            if view.isolated_home.is_none()
                && view
                    .thread_id
                    .as_deref()
                    .is_some_and(|id| params["threadId"] == id)
            {
                crate::history::codex_titles::request_sync();
            }
        }
        "thread/started" => {
            if let Some(thread_id) = params.pointer("/thread/id").and_then(Value::as_str) {
                core.dispatch_event(state, EngineEvent::SessionId(thread_id.to_string()));
            }
        }
        _ => {}
    }
}
