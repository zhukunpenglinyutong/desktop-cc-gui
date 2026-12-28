//! MiniMax Code ACP turn driver (`mcode acp`). Same settle contract as the
//! shared grok/kimi driver (`grok_acp.rs`): events until a terminal
//! done/error, pending question cards settled first, then this run's
//! registry entries drained. Framing and read loop come from the qoder
//! driver's primitives (`qoder_session.rs`); only the handshake, the
//! config surface and the permission channel are MiniMax's own.
//!
//! Wire notes (live-verified against mcode 0.5.1):
//! - `initialize` → `session/new {cwd, mcpServers}` (or `session/load` to
//!   re-attach; `agentCapabilities.loadSession` is on). session/new
//!   advertises `modes` (default/plan) and `configOptions`:
//!   `permissionMode` (`default`=Ask / `auto` / `bypassPermissions`=Full
//!   access) and `model` (values are internal `m:<provider>:<model>:v:
//!   <variant>` selectors — friendly ids are rejected with -32602).
//! - Thinking effort has no standalone knob: it rides the model variant
//!   (`v:thinking` vs none), so a model pick folds the requested effort in.
//! - `session/prompt` streams `session/update` notifications
//!   (`agent_message_chunk`, `agent_thought_chunk`, `tool_call`,
//!   `tool_call_update`, `usage_update` {used, size}) and resolves
//!   `{stopReason}` with no `_meta` — end-of-turn usage comes from
//!   `usage_update`, not the prompt result.
//! - `promptCapabilities.image` is false: images travel as absolute paths
//!   inside the text block for the agent's own file tools.
//! - Interactive permission asks are standard ACP
//!   `session/request_permission` requests from the CLI: the read loop
//!   parks them as question cards and `answer_question` releases them
//!   through the registry-held stdin, exactly like grok's ask channel.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Map, Value};

use super::qoder_session::{
    answer_agent_request, initialize_params, jsonrpc_id_key, jsonrpc_result_response,
    session_update_from_notification, spawn_piped_acp, teardown, AcpLine, AcpProcess,
    JSONRPC_INVALID_PARAMS, JSONRPC_METHOD_NOT_FOUND, PROMPT_TIMEOUT, RPC_HANDSHAKE_TIMEOUT,
    SESSION_NEW_TIMEOUT, SESSION_RESUME_TIMEOUT,
};
use super::{BuiltCommand, Engine, EngineEvent, SendRequest, TurnCore, TurnState, VirtualRunGuard};

/// Model catalog probe budget: a temp-dir session/new skips any workspace
/// scan, so the handshake lands in seconds; the cap is pure slow-machine
/// headroom (same convention as the qoder probe).
const MODEL_PROBE_TIMEOUT: Duration = Duration::from_secs(15);
const MODEL_PROBE_TOTAL: Duration = Duration::from_secs(20);

/// One model row from the session's own `model` config option, resolved to
/// the picker's `provider/model` id. `is_default` marks the option the
/// session booted with (the CLI's configured default), which leads the list.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ProbeModel {
    pub id: String,
    pub name: Option<String>,
    pub is_default: bool,
}

/// Per-turn projection state: usage from the prompt result (the Done payload)
/// and the tool names seen at tool_call start, so a later name-less
/// tool_call_update can patch the row it belongs to.
#[derive(Default)]
struct TurnView {
    last_usage: Option<Value>,
    tool_names: HashMap<String, String>,
}

/// Drive one send as a MiniMax ACP turn.
pub(super) async fn run_acp_turn(
    core: TurnCore,
    req: SendRequest,
    mut built: BuiltCommand,
    killed: Arc<AtomicBool>,
    virtual_pid: u32,
) {
    // Keep ownership across every await. A forced abort drops the driver
    // without running the normal turn-end code.
    let _artifacts = super::send::LaunchArtifacts::take(&mut built);
    let mut command = built.command;
    let mut state = TurnState::new(req.session_id.clone());
    let mut view = TurnView::default();
    // Alias cleanup is keyed by both run and pid, including on forced abort.
    let registry_guard =
        VirtualRunGuard::new(Arc::clone(&core.registry), core.run_id.clone(), virtual_pid);
    let result = turn_inner(&core, &mut state, &mut view, &req, &mut command, &killed).await;
    // Settle this turn's questions and reviews before its terminal event.
    super::reader::settle_pending_cards(&core, &mut state, virtual_pid);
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
    drop(registry_guard);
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
    // The registry entry exists before this task runs, so a parked question's
    // answer always finds this child's stdin (and the session-id alias clones
    // it later, making `answer_question` work by either key).
    core.registry
        .set_stdin(&core.run_id, Arc::clone(&spawned.acp.stdin));
    let result = handshake_and_prompt(&mut spawned.acp, core, state, view, req, killed).await;
    // ACP is a session protocol: the CLI stays resident after the prompt
    // response, so every exit path tears the tree down.
    teardown(&mut spawned.child).await;
    match result {
        Ok(()) => Ok(()),
        Err(error) => Err(terminal_message(error, &spawned.stderr_buf)),
    }
}

async fn handshake_and_prompt(
    acp: &mut AcpProcess,
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    req: &SendRequest,
    killed: &AtomicBool,
) -> Result<(), String> {
    acp.routed(
        "initialize",
        initialize_params(),
        RPC_HANDSHAKE_TIMEOUT,
        killed,
        None,
        &mut |_| None,
    )
    .await?;
    let (session_id, session_result) = attach_session(acp, req, killed).await?;
    core.dispatch_event(state, EngineEvent::SessionId(session_id.clone()));

    apply_session_config(acp, &session_id, &session_result, req, core, state, killed).await?;

    let blocks = prompt_blocks(&req.prompt, &req.images, &req.workspace);
    let workspace = req.workspace.clone();
    // One router for the whole prompt: updates, agent requests and the
    // permission ask all mutate the same turn state, so they cannot live in
    // separate callbacks.
    let mut router = |line: &AcpLine| match line {
        AcpLine::Notification { method, params } if method == "session/update" => {
            if let Some(usage) = usage_update(params) {
                view.last_usage = Some(usage.clone());
                core.dispatch_event(state, EngineEvent::Usage(usage));
            }
            handle_session_update(core, state, view, params);
            None
        }
        // The permission ask is the user's line to answer: return None so the
        // frame is written by `answer_question` (via the registry-held
        // stdin), not by the read loop.
        AcpLine::AgentRequest { id, method, params } if method == "session/request_permission" => {
            park_permission(core, state, id, params)
        }
        // Forms this client cannot render release the CLI instead of holding
        // it parked until the prompt times out.
        AcpLine::AgentRequest { id, method, .. } if method == "elicitation/create" => {
            Some(jsonrpc_result_response(id, json!({ "action": "decline" })))
        }
        AcpLine::AgentRequest { id, method, params } => {
            Some(answer_agent_request(&workspace, id, method, params))
        }
        _ => None,
    };
    let result = acp
        .routed(
            "session/prompt",
            json!({ "sessionId": session_id, "prompt": blocks }),
            PROMPT_TIMEOUT,
            killed,
            Some(&session_id),
            &mut router,
        )
        .await?;
    if let Some(usage) = prompt_usage(&result) {
        view.last_usage = Some(usage.clone());
        core.dispatch_event(state, EngineEvent::Usage(usage));
    }
    Ok(())
}

/// Re-attach the conversation's session, or open a fresh one. An unknown or
/// expired resume id is the normal failure, and a fresh session keeps the
/// user's message alive instead of failing the whole send.
async fn attach_session(
    acp: &mut AcpProcess,
    req: &SendRequest,
    killed: &AtomicBool,
) -> Result<(String, Value), String> {
    let cwd = req.workspace.to_string_lossy().to_string();
    let mut loaded = None;
    if let Some(session_id) = req.session_id.as_deref() {
        let load = acp
            .routed(
                "session/load",
                json!({ "cwd": cwd, "mcpServers": [], "sessionId": session_id }),
                SESSION_RESUME_TIMEOUT,
                killed,
                None,
                &mut |_| None,
            )
            .await;
        match load {
            Ok(result) => loaded = Some(result),
            // An interrupt is not a failed resume: retrying it as a new
            // session would spawn work the user just cancelled.
            Err(error) => {
                if killed.load(Ordering::SeqCst) {
                    return Err(error);
                }
            }
        }
    }
    let session_result = match loaded {
        Some(result) => result,
        None => {
            let mut params = json!({ "cwd": cwd, "mcpServers": [] });
            let additional = existing_dirs(&req.additional_dirs).await;
            if !additional.is_empty() {
                params["additionalDirectories"] = json!(additional);
            }
            acp.routed(
                "session/new",
                params,
                SESSION_NEW_TIMEOUT,
                killed,
                None,
                &mut |_| None,
            )
            .await?
        }
    };
    let session_id = extract_session_id(&session_result)
        .or_else(|| req.session_id.clone())
        .ok_or_else(|| "MiniMax session handshake returned no sessionId".to_string())?;
    Ok((session_id, session_result))
}

/// Grant only the additional roots that still exist: a stale grant must not
/// fail the whole handshake.
async fn existing_dirs(dirs: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for dir in dirs {
        match tokio::fs::metadata(dir).await {
            Ok(metadata) if metadata.is_dir() => out.push(dir.clone()),
            _ => eprintln!("[minimax] skipping a granted root that is not a directory"),
        }
    }
    out
}

/// The session id from a handshake result: `session/new` returns it at the
/// top level; `session/load` may report it only under `_meta.sessionId`.
fn extract_session_id(value: &Value) -> Option<String> {
    value
        .get("sessionId")
        .or_else(|| value.get("session_id"))
        .or_else(|| value.get("_meta").and_then(|meta| meta.get("sessionId")))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

mod config;
use config::{apply_session_config, parse_model_option_value};

/// ACP prompt content blocks. mcode advertises `promptCapabilities.image:
/// false` (live 0.5.1), so pictures ride as absolute paths inside the text
/// block for the agent's own file tools to read — no image blocks.
fn prompt_blocks(text: &str, images: &[String], workspace: &Path) -> Vec<Value> {
    let prompt = super::images::minimax_prompt_with_images(text, images, workspace);
    vec![json!({ "type": "text", "text": prompt })]
}

/// One `session/update` notification projected to engine events. mcode
/// speaks the shared ACP update vocabulary, so the mapping matches the
/// grok/qoder drivers'.
fn handle_session_update(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    params: &Value,
) {
    match session_update_from_notification(params) {
        super::qoder_session::QoderSessionUpdate::AgentMessageChunk { text } => {
            core.dispatch_event(state, EngineEvent::Delta(text));
        }
        super::qoder_session::QoderSessionUpdate::AgentThoughtChunk { text } => {
            core.dispatch_event(state, EngineEvent::Thinking(text));
        }
        super::qoder_session::QoderSessionUpdate::ToolStarted {
            tool_id,
            tool_name,
            input,
        } => {
            view.tool_names.insert(tool_id.clone(), tool_name.clone());
            core.dispatch_event(
                state,
                super::tool_call_message_with_id(tool_name, input.as_ref(), Some(&tool_id)),
            );
        }
        super::qoder_session::QoderSessionUpdate::ToolCompleted {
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
            let result = super::qoder_session::tool_completed_result(output, error, failed);
            core.dispatch_event(
                state,
                super::tool_result_patch_with_id(name, Some(&result), Some(&tool_id)),
            );
        }
        super::qoder_session::QoderSessionUpdate::Ignore => {}
    }
}

/// Kimi-style mid-turn usage notifications (`usage_update` with the
/// window's used/size); absent on builds that only report end-of-turn
/// totals.
fn usage_update(params: &Value) -> Option<Value> {
    let update = &params["update"];
    if update["sessionUpdate"] != "usage_update" {
        return None;
    }
    Some(
        json!({"input_tokens": update["used"].as_u64()?, "model_context_window": update["size"].as_u64()?}),
    )
}

/// The prompt result's `_meta` token totals, projected onto the names the
/// frontend's usage parser reads (same convention as grok).
fn prompt_usage(result: &Value) -> Option<Value> {
    let meta = result.get("_meta").filter(|meta| meta.is_object())?;
    let input = meta.get("inputTokens").and_then(Value::as_u64);
    let output = meta.get("outputTokens").and_then(Value::as_u64);
    let total = match meta.get("totalTokens").and_then(Value::as_u64) {
        Some(total) => total,
        None => input? + output?,
    };
    let mut usage = Map::new();
    usage.insert("totalTokens".to_string(), json!(total));
    if let Some(input) = input {
        usage.insert("inputTokens".to_string(), json!(input));
    }
    if let Some(output) = output {
        usage.insert("outputTokens".to_string(), json!(output));
    }
    Some(Value::Object(usage))
}

/// Live model catalog via a throwaway `mcode acp` handshake in the temp
/// dir (session/new there skips any workspace scan). The caller caches the
/// last success; failures degrade to an error so it can fall back.
pub(crate) async fn probe_models(bin: &str) -> Result<Vec<ProbeModel>, String> {
    let cwd = std::env::temp_dir();
    let killed = AtomicBool::new(false);
    let probe = async {
        let mut command = super::command_for_binary(bin);
        command.arg("acp");
        let mut spawned = spawn_piped_acp(&mut command, "minimax", &cwd)?;
        let inner = probe_handshake(&mut spawned.acp, &killed).await;
        teardown(&mut spawned.child).await;
        inner
    };
    tokio::time::timeout(MODEL_PROBE_TOTAL, probe)
        .await
        .map_err(|_| "minimax model probe timed out".to_string())?
}

async fn probe_handshake(
    acp: &mut AcpProcess,
    killed: &AtomicBool,
) -> Result<Vec<ProbeModel>, String> {
    acp.routed(
        "initialize",
        initialize_params(),
        RPC_HANDSHAKE_TIMEOUT,
        killed,
        None,
        &mut |_| None,
    )
    .await?;
    let session_result = acp
        .routed(
            "session/new",
            json!({ "cwd": std::env::temp_dir().to_string_lossy(), "mcpServers": [] }),
            MODEL_PROBE_TIMEOUT,
            killed,
            None,
            &mut |_| None,
        )
        .await?;
    Ok(models_from_config_options(&session_result))
}

/// Group the session's `model` config options into picker rows: variant
/// entries (`m:<provider>:<model>:v:<variant>`) collapse to one
/// `provider/model` row each in the CLI's own menu order (thinking effort
/// folds in at send time), and the option matching the session's current
/// value — the CLI's configured default — leads the list.
pub(crate) fn models_from_config_options(session_result: &Value) -> Vec<ProbeModel> {
    let model_option = session_result["configOptions"]
        .as_array()
        .and_then(|options| options.iter().find(|option| option["id"] == "model"));
    let Some(options) = model_option
        .and_then(|model| model["options"].as_array())
        .filter(|options| !options.is_empty())
    else {
        return Vec::new();
    };
    let current_base = model_option
        .and_then(|model| model["currentValue"].as_str())
        .and_then(parse_model_option_value)
        .map(|(base, _)| base);
    let mut rows: Vec<ProbeModel> = Vec::new();
    for option in options {
        let Some((base, _variant)) = option["value"].as_str().and_then(parse_model_option_value)
        else {
            continue;
        };
        if rows.iter().any(|row| row.id == base) {
            continue;
        }
        // The CLI's own label carries the variant suffix ("MiniMax-M3 ·
        // thinking"); strip it and fall back to the id.
        let name = option["name"]
            .as_str()
            .map(|name| name.split(" · ").next().unwrap_or(name).trim().to_string())
            .filter(|name| !name.is_empty());
        rows.push(ProbeModel {
            is_default: current_base.as_deref() == Some(base.as_str()),
            id: base,
            name,
        });
    }
    if let Some(index) = rows
        .iter()
        .position(|row| row.is_default)
        .filter(|i| *i > 0)
    {
        let row = rows.remove(index);
        rows.insert(0, row);
    }
    rows
}

/// Park one permission ask as a question card. `dispatch_event` stores the
/// very `input` payload it emits, so the parked value carries both what the
/// card renders (`questions`) and the context `answer_frame` needs to
/// rebuild the response (`minimaxAcp.rpcId` + option map). Returns `Some`
/// when there is nothing to ask: a card with no option can never be
/// answered, and parking it would hold the CLI until the prompt times out.
fn park_permission(
    core: &TurnCore,
    state: &mut TurnState,
    rpc_id: &Value,
    params: &Value,
) -> Option<Value> {
    let cancel =
        || jsonrpc_result_response(rpc_id, json!({ "outcome": { "outcome": "cancelled" } }));
    // A malformed ask (no options array) must release the CLI inline — a
    // `None` here means "parked", and nothing would ever answer it.
    let Some(options) = params["options"].as_array() else {
        return Some(cancel());
    };
    let mut choices = Vec::new();
    let mut option_ids = Map::new();
    for option in options {
        let Some(id) = option["optionId"].as_str().or(option["id"].as_str()) else {
            continue;
        };
        let label = option["name"]
            .as_str()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| option["kind"].as_str().unwrap_or(id).to_string());
        let description = option["kind"].as_str().unwrap_or_default();
        option_ids.insert(label.clone(), json!(id));
        choices.push(json!({"label": label, "description": description}));
    }
    if choices.is_empty() {
        return Some(cancel());
    }
    let tool_call = &params["toolCall"];
    let question = tool_call["title"]
        .as_str()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| "MiniMax 请求执行一个操作".to_string());
    let questions = vec![json!({
        "question": question,
        "header": "MiniMax",
        "multiSelect": false,
        "options": choices,
    })];
    let request_id = jsonrpc_id_key(rpc_id).unwrap_or_else(|| rpc_id.to_string());
    core.dispatch_event(
        state,
        EngineEvent::Question {
            request_id,
            tool_use_id: tool_call["toolCallId"].as_str().map(str::to_string),
            input: json!({
                "questions": questions,
                "minimaxAcp": { "rpcId": rpc_id, "options": option_ids },
            }),
        },
    );
    None
}

/// Build the JSON-RPC response frame that releases one parked permission
/// ask. `parked` is the `minimaxAcp` context stored with the question,
/// `answers` the frontend's map (question text → option label). Dismissing
/// the card answers `cancelled`, which the CLI turns into "don't run it".
pub(super) fn answer_frame(parked: &Value, answers: Option<&Value>) -> Result<Value, String> {
    let id = parked
        .get("rpcId")
        .filter(|id| !id.is_null())
        .ok_or_else(|| "MiniMax permission context is missing the request id".to_string())?;
    let Some(answers) = answers else {
        return Ok(jsonrpc_result_response(
            id,
            json!({ "outcome": { "outcome": "cancelled" } }),
        ));
    };
    let map = answers.as_object().ok_or_else(|| {
        "MiniMax answers must be an object keyed by the question text".to_string()
    })?;
    let option_ids = parked
        .get("options")
        .and_then(Value::as_object)
        .ok_or_else(|| "MiniMax permission context is missing its option map".to_string())?;
    let label = map
        .values()
        .filter_map(Value::as_str)
        .next()
        .ok_or_else(|| "MiniMax answer must carry the chosen option label".to_string())?;
    let Some(option_id) = option_ids.get(label).and_then(Value::as_str) else {
        return Err(format!(
            "MiniMax only accepts the declared options for this ask (unknown `{label}`)"
        ));
    };
    Ok(jsonrpc_result_response(
        id,
        json!({ "outcome": { "outcome": "selected", "optionId": option_id } }),
    ))
}

/// Terminal message precedence (mirrors qoder/grok): the rpc error's message
/// part, then the CLI's stderr tail, then the raw error.
fn terminal_message(raw: String, stderr_buf: &Arc<Mutex<String>>) -> String {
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

#[cfg(test)]
mod tests;
