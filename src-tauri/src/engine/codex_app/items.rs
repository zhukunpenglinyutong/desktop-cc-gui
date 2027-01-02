//! Translate the app-server's item lifecycle into stable timeline rows.
use super::plan::{plan_id_for, plan_title};
use super::questions::{async_question_cards, park_async_question};
use super::{non_blank, CodexAssistantMetadata, TurnView};
use crate::engine::plan_review::{self, PlanReview, PlanReviewKind};
use crate::engine::{
    tool_call_message_with_id, tool_result_patch_with_id, EngineEvent, TurnCore, TurnState,
};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};

/// Project one item lifecycle event. Tool work opens a row on start (the
/// app-server reports the command up front, unlike exec) and the same row is
/// patched with its result on completion; assistant and reasoning text comes
/// from deltas, with the completed item as the fallback for a CLI that streams
/// none.
pub(super) fn handle_item(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    item: &Value,
    completed: bool,
    thread_id: Option<&str>,
) {
    let Some(kind) = item.get("type").and_then(Value::as_str) else {
        return;
    };
    let item_id = item.get("id").and_then(Value::as_str);

    match kind {
        "agentMessage" if !completed => {
            if let (Some(id), Some(phase)) = (item_id, item.get("phase").and_then(Value::as_str)) {
                view.message_phases.insert(id.to_owned(), phase.to_owned());
            }
        }
        "agentMessage" if completed => {
            completed_message(core, state, view, item, item_id, thread_id);
        }
        "plan" if completed && view.plan_mode => {
            completed_plan(core, state, view, item, thread_id);
        }
        "reasoning" if completed && view.streamed_reasoning.as_deref() != item_id => {
            completed_reasoning(core, state, item);
        }
        "fileChange" => {
            handle_file_change(core, state, view, item, completed);
        }
        // A sub-agent runs as a thread of its own (see [`super::notifications::is_foreign_thread`]),
        // so its state comes from what the parent thread reports about it.
        // Both frames of one item carry the same report: read it once.
        "subAgentActivity" => {
            if completed {
                sub_agent_activity(core, state, view, item);
            }
        }
        "collabAgentToolCall" => {
            if completed {
                collab_agent_call(core, state, view, item);
            }
        }
        // A compaction item is the summary swap itself: `item/started` opens
        // the tail indicator and `item/completed` closes it, whether the
        // compaction was host-initiated (`thread/compact/start`) or the CLI's
        // own mid-turn threshold. The post-compaction occupancy arrives as the
        // thread's next `thread/tokenUsage/updated`, so nothing is read here.
        "contextCompaction" => {
            core.dispatch_event(
                state,
                EngineEvent::Compaction {
                    active: !completed,
                    reason: None,
                },
            );
        }
        // Review mode and the collab calls themselves (a wait, a message to an
        // agent) have no row of their own in this client's timeline; what they
        // contain is outside what the app renders, not lost by a missing arm.
        _ => {
            if let Some(event) = tool_event(kind, item, item_id, completed) {
                core.dispatch_event(state, event);
            }
        }
    }
}

fn completed_message(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    item: &Value,
    item_id: Option<&str>,
    thread_id: Option<&str>,
) {
    let mut metadata = CodexAssistantMetadata::from_item(item);
    let previous = item_id.and_then(|id| view.completed_messages.get(id));
    metadata.phase = metadata
        .phase
        .or_else(|| item_id.and_then(|id| view.message_phases.get(id).cloned()));
    metadata.memory_citation = metadata
        .memory_citation
        .or_else(|| previous.and_then(|previous| previous.memory_citation.clone()));
    let text = item.get("text").and_then(Value::as_str).unwrap_or("");
    let streamed = item_id.is_some_and(|id| view.streamed_messages.contains(id));
    if !streamed && previous.is_none() {
        if !text.trim().is_empty() || metadata.memory_citation.is_some() {
            core.dispatch_event(
                state,
                EngineEvent::CodexMessage {
                    text: text.to_owned(),
                    item_id: item_id.map(str::to_owned),
                    metadata: metadata.clone(),
                },
            );
        }
    } else if let Some(id) = item_id {
        if previous != Some(&metadata) && metadata != CodexAssistantMetadata::default() {
            core.dispatch_event(
                state,
                EngineEvent::CodexItemMetadata {
                    item_id: id.to_owned(),
                    metadata: metadata.clone(),
                },
            );
        }
    }
    if let Some(id) = item_id {
        view.completed_messages.insert(id.to_owned(), metadata);
    }
    let cards = async_question_cards(item);
    if !cards.is_empty() {
        let thread_id = thread_id
            .map(str::to_string)
            .or_else(|| state.native_session_id.clone());
        if let (Some(request_id), Some(thread_id), Some(turn_id)) = (
            item_id.map(str::trim).filter(|id| !id.is_empty()),
            thread_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty()),
            view.turn_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty()),
        ) {
            park_async_question(core, state, request_id, thread_id, turn_id, cards);
        }
    }
}

// The completed plan item is the AUTHORITATIVE plan body (the schema
// says so verbatim) — it replaces, never extends, the streamed
// deltas. In a plan run it becomes the review the user approves; the
// turn then ends normally and the thread idles until the decision.
fn completed_plan(
    core: &TurnCore,
    state: &mut TurnState,
    view: &TurnView,
    item: &Value,
    thread_id: Option<&str>,
) {
    let (Some(plan_item_id), Some(text)) = (
        item.get("id").and_then(Value::as_str),
        item.get("text").and_then(Value::as_str),
    ) else {
        return;
    };
    if text.trim().is_empty() {
        return;
    }
    // No stable thread id, no approvable identity: fail closed.
    let Some(thread_id) = thread_id
        .map(str::to_string)
        .or_else(|| state.native_session_id.clone())
    else {
        return;
    };
    let record = PlanReview {
        plan_id: plan_id_for(&thread_id),
        engine: core.engine_id.clone(),
        session_id: thread_id.clone(),
        workspace_path: view.workspace.clone(),
        run_id: Some(core.run_id.clone()),
        // Assigned by record_review on dispatch.
        revision: 0,
        title: plan_title(text),
        content: text.to_string(),
        content_hash: plan_review::content_hash(text),
        complete: true,
        review_kind: PlanReviewKind::NextTurn,
        native_plan_id: Some(plan_item_id.to_string()),
        // The execution turn inherits the thread's sandbox, which the
        // plan run derived exactly like an "auto" run (workspace-write).
        exec_permission: "auto".to_string(),
        status: plan_review::PlanStatus::AwaitingReview,
        execution: plan_review::PlanExecution::NotStarted,
        decision: None,
        decision_intent_at: None,
        applied_at: None,
        created_at: 0,
        updated_at: 0,
        superseded_by: None,
    };
    // next_turn does not park: the plan turn ended on its own, and
    // approval means starting a fresh execution turn. The context is
    // Null — the backbone only parks native_request reviews.
    core.dispatch_event(
        state,
        EngineEvent::PlanReviewReady {
            record: Box::new(record),
            context: Value::Null,
        },
    );
}

fn completed_reasoning(core: &TurnCore, state: &mut TurnState, item: &Value) {
    // Both arrays are optional, and often only one is populated: the
    // summary is the model's rendering, the content the raw trace.
    let mut parts: Vec<String> = Vec::new();
    for key in ["summary", "content"] {
        if let Some(entries) = item.get(key).and_then(Value::as_array) {
            parts.extend(
                entries
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .filter(|part| !part.trim().is_empty()),
            );
        }
    }
    let text = parts.join("\n");
    if !text.is_empty() {
        core.dispatch_event(state, EngineEvent::Thinking(text));
    }
}

fn tool_event(
    kind: &str,
    item: &Value,
    item_id: Option<&str>,
    completed: bool,
) -> Option<EngineEvent> {
    let tool_name = |fallback| {
        item.get("tool")
            .and_then(Value::as_str)
            .unwrap_or(fallback)
            .to_string()
    };
    let settled = |keys: &[&str]| settled_item_result(item, pick(item, keys));
    // Only materialize inputs on start, or the receipt on completion.
    let project = |label: String, arguments: &[&str], receipt: Option<Value>| match receipt {
        Some(result) => tool_result_patch_with_id(label, Some(&result), item_id),
        None => tool_call_message_with_id(label, Some(&pick(item, arguments)), item_id),
    };
    Some(match kind {
        "commandExecution" => {
            let command = item.get("command").and_then(Value::as_str).unwrap_or("");
            project(
                row_name(command),
                &["command", "cwd"],
                completed.then(|| settled_command_result(item)),
            )
        }
        "mcpToolCall" => project(
            tool_name("mcp"),
            &["server", "tool", "arguments"],
            completed.then(|| settled(&["result", "error", "status"])),
        ),
        "dynamicToolCall" => project(
            tool_name("tool"),
            &["namespace", "tool", "arguments"],
            completed.then(|| settled(&["success", "contentItems"])),
        ),
        "webSearch" => project(
            "web_search".into(),
            &["query", "action"],
            completed.then(|| pick(item, &["results"])),
        ),
        "imageGeneration" => project(
            "image_generation".into(),
            &["revisedPrompt"],
            completed.then(|| settled(&["status", "savedPath", "failure"])),
        ),
        _ => return None,
    })
}

/// Row name of a sub-agent: one of the spawn labels the sub-agent panel
/// recognizes.
const SUB_AGENT_ROW: &str = "spawn_agent";

/// A `subAgentActivity` report. Measured on 0.170.0: a spawn reports
/// `started` with the model of the agent, and the end of the sub-agent turn
/// reports `completed`. The schema lists two more kinds, `interacted` and
/// `interrupted`, read as the agent running again and stopping.
fn sub_agent_activity(core: &TurnCore, state: &mut TurnState, view: &mut TurnView, item: &Value) {
    let Some(agent) = non_blank(item.get("agentThreadId")) else {
        return;
    };
    let status = match item.get("kind").and_then(Value::as_str) {
        Some("started" | "interacted") => "running",
        Some("completed") => "completed",
        Some("interrupted") => "stopped",
        _ => return,
    };
    // `agentPath` places the agent in the spawn tree (`/root/alpha`); its last
    // segment is the name the parent gave it.
    let name = item
        .get("agentPath")
        .and_then(Value::as_str)
        .and_then(|path| {
            path.rsplit('/')
                .map(str::trim)
                .find(|part| !part.is_empty())
        });
    let task = sub_agent_task(agent, name, non_blank(item.get("model")), None);
    report_sub_agent(core, state, view, agent, task, status);
}

/// A completed collab tool call (the `collabAgentToolCall` item, read from
/// the schema: 0.170.0 spawns through `subAgentActivity`, and its waits carry
/// no states). A spawn opens rows for the agents it created; any other call
/// updates the agents it reports a state for. A state alone names no
/// assignment, so it only updates an agent that already has a row.
fn collab_agent_call(core: &TurnCore, state: &mut TurnState, view: &mut TurnView, item: &Value) {
    let states = item.get("agentsStates").and_then(Value::as_object);
    let reported = |agent: &str| {
        states
            .and_then(|states| states.get(agent))
            .and_then(|entry| entry.get("status"))
            .and_then(Value::as_str)
            .and_then(collab_status)
    };
    if item.get("tool").and_then(Value::as_str) == Some("spawnAgent") {
        let failed = item.get("status").and_then(Value::as_str) == Some("failed");
        let prompt = non_blank(item.get("prompt"));
        let name: Option<String> = prompt
            .and_then(|prompt| prompt.lines().map(str::trim).find(|line| !line.is_empty()))
            .map(|line| line.chars().take(80).collect());
        let model = non_blank(item.get("model"));
        let receivers = item.get("receiverThreadIds").and_then(Value::as_array);
        for agent in receivers
            .into_iter()
            .flatten()
            .filter_map(|id| non_blank(Some(id)))
        {
            let status = reported(agent).unwrap_or(if failed { "errored" } else { "running" });
            let task = sub_agent_task(agent, name.as_deref(), model, prompt);
            report_sub_agent(core, state, view, agent, task, status);
        }
        return;
    }
    for (agent, status) in states
        .into_iter()
        .flatten()
        .filter_map(|(agent, _)| Some((agent.as_str(), reported(agent)?)))
    {
        if view.sub_agents.contains(agent) {
            report_sub_agent(core, state, view, agent, Value::Null, status);
        }
    }
}

/// `CollabAgentStatus` as a status word the sub-agent panel reads. `notFound`
/// says nothing about the state of the agent.
fn collab_status(status: &str) -> Option<&'static str> {
    match status {
        "pendingInit" | "running" => Some("running"),
        "completed" => Some("completed"),
        "errored" => Some("errored"),
        "interrupted" | "shutdown" => Some("stopped"),
        _ => None,
    }
}

/// The `tasks[]` entry a sub-agent row names its agent with. The id is the
/// agent thread id, which its status reports also carry; the panel shows the
/// description as the name of the agent.
fn sub_agent_task(
    agent: &str,
    name: Option<&str>,
    model: Option<&str>,
    prompt: Option<&str>,
) -> Value {
    let mut task = Map::new();
    task.insert("id".to_string(), json!(agent));
    if let Some(name) = name {
        task.insert("description".to_string(), json!(name));
    }
    if let Some(model) = model {
        task.insert("agent".to_string(), json!(model));
    }
    if let Some(prompt) = prompt {
        task.insert("task".to_string(), json!(prompt));
    }
    Value::Object(task)
}

/// Report the state of one sub-agent. The first report opens a `spawn_agent`
/// row in the dispatch shape the sub-agent panel reads (`tasks[]` names the
/// agent); every report then replaces the result of that row with the current
/// state under `details.progress`. Without the row the agent is invisible:
/// the app-server streams its turn on a thread this run does not project.
fn report_sub_agent(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    agent: &str,
    task: Value,
    status: &str,
) {
    let row = format!("subagent-{agent}");
    if view.sub_agents.insert(agent.to_string()) {
        core.dispatch_event(
            state,
            tool_call_message_with_id(SUB_AGENT_ROW, Some(&json!({ "tasks": [task] })), Some(&row)),
        );
    }
    core.dispatch_event(
        state,
        tool_result_patch_with_id(
            SUB_AGENT_ROW,
            Some(&json!({
                "details": { "progress": [{ "index": 0, "id": agent, "status": status }] },
            })),
            Some(&row),
        ),
    );
}

/// An item id identifies a batch, not an individual file. Pair the starts
/// and receipts by that id plus the original index, never by completion order.
fn handle_file_change(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    item: &Value,
    completed: bool,
) {
    let Some(id) = item["id"].as_str().filter(|id| !id.trim().is_empty()) else {
        return;
    };
    let row_id = |index: usize| format!("codex:file:{id}:{index}");
    if completed {
        let Some(paths) = view.file_changes.remove(id) else {
            return;
        };
        let result = settled_item_result(item, pick(item, &["status"]));
        // The final list may be reordered or omit a proposed path. Older
        // status-only receipts apply to all the rows opened by this item.
        let final_changes = item["changes"].as_array().map(|changes| {
            changes
                .iter()
                .filter_map(|change| Some((change["path"].as_str()?, change)))
                .collect::<HashMap<_, _>>()
        });
        for (index, path) in paths.into_iter().enumerate() {
            let mut receipt = result.clone();
            let change = final_changes
                .as_ref()
                .and_then(|files| files.get(path.as_str()));
            if item["status"] == "completed"
                && receipt["isError"] != true
                && (final_changes.is_none() || change.is_some())
            {
                receipt["details"] = match change {
                    Some(file) => pick(file, &["path", "diff"]),
                    None => json!({ "path": path }),
                };
            } else {
                // Don't let a missing path fall back to the proposed edit.
                receipt["isError"] = json!(true);
            }
            core.dispatch_event(
                state,
                tool_result_patch_with_id("apply_patch", Some(&receipt), Some(&row_id(index))),
            );
        }
        return;
    }
    let Some(changes) = item["changes"].as_array() else {
        return;
    };
    if view.file_changes.contains_key(id) {
        return;
    }
    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    for change in changes {
        let Some(path) = change["path"].as_str().filter(|p| !p.trim().is_empty()) else {
            continue;
        };
        if !seen.insert(path) {
            continue;
        }
        core.dispatch_event(
            state,
            tool_call_message_with_id(
                "apply_patch",
                Some(&pick(change, &["path", "kind", "diff"])),
                Some(&row_id(paths.len())),
            ),
        );
        paths.push(path.to_owned());
    }
    view.file_changes.insert(id.to_owned(), paths);
}

/// Keep the command label bounded. Pairing uses the item's original id.
fn row_name(command: &str) -> String {
    let name = command.trim();
    if name.is_empty() {
        return "tool".to_string();
    }
    name.chars().take(120).collect()
}

/// Copy the named keys of `value` into a fresh object, dropping absent and null
/// ones so a tool row's args or result panel never shows empty slots.
pub(super) fn pick(value: &Value, keys: &[&str]) -> Value {
    let mut out = Map::new();
    for key in keys {
        if let Some(field) = value.get(*key).filter(|field| !field.is_null()) {
            out.insert((*key).to_string(), field.clone());
        }
    }
    Value::Object(out)
}

/// 按 Codex app-server 协议判断 `error` / `failure` 字段是否真的表示失败：
/// `null`、`false`、空/空白字符串与空容器都不算失败，避免正常完成态里携带
/// 占位字段被误标成错误。
fn is_failure_payload(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => !text.trim().is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        _ => false,
    }
}

fn has_signal_value(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Number(num)) => num.as_i64() != Some(0),
        other => is_failure_payload(other),
    }
}

fn mark_result_error(mut result: Value) -> Value {
    if let Value::Object(fields) = &mut result {
        fields.insert("isError".to_string(), Value::Bool(true));
    }
    result
}

/// 非命令类完成态 item（`fileChange` / `mcpToolCall` / `dynamicToolCall` /
/// `imageGeneration`）的工具结果。失败状态（`failed` / `declined`）、
/// `success: false` 或有效 `error` / `failure` 载荷统一在顶层标 `isError: true`
/// （覆盖已有的 `false`），正常结果原样透传。
pub(super) fn settled_item_result(item: &Value, picked: Value) -> Value {
    let failed = matches!(
        item.get("status").and_then(Value::as_str),
        Some("failed" | "declined")
    ) || item.get("success").and_then(Value::as_bool) == Some(false)
        || is_failure_payload(item.get("error"))
        || is_failure_payload(item.get("failure"));
    if failed {
        mark_result_error(picked)
    } else {
        picked
    }
}

/// `commandExecution` 完成态结果：保留启动失败（无退出码）、大于 1 或负的退出码
/// （如 `rg` 语法错误退出码 2）、被拒（`declined`）、信号终止与显式错误的
/// `isError: true`；对 `status: "failed"` 且 `exitCode: 1`（无信号/错误）不抢加
/// `isError: true`，让前端泳道按命令语义区分单条 `rg` 无匹配与普通命令失败。
pub(super) fn settled_command_result(item: &Value) -> Value {
    let mut picked = pick(item, &["aggregatedOutput", "signal", "exitSignal"]);
    let status = item.get("status").and_then(Value::as_str);
    let exit_code = item
        .get("exitCode")
        .and_then(Value::as_i64)
        .or_else(|| item.get("exit_code").and_then(Value::as_i64));
    if let Some(code) = exit_code {
        picked["exitCode"] = json!(code);
    }
    let signaled = item.get("killed").and_then(Value::as_bool) == Some(true)
        || has_signal_value(item.get("signal"))
        || has_signal_value(item.get("exitSignal"))
        || has_signal_value(item.get("signal_code"));
    if is_failure_payload(item.get("error")) {
        picked["error"] = item["error"].clone();
    }
    let definite_failure = status == Some("declined")
        || signaled
        || picked.get("error").is_some()
        || matches!(exit_code, Some(code) if code != 0 && code != 1)
        || (status == Some("failed") && exit_code != Some(1));
    if definite_failure {
        if let Some(status) = status {
            picked["status"] = json!(status);
        }
        mark_result_error(picked)
    } else {
        picked
    }
}
