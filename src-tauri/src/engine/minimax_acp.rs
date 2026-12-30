//! MiniMax-specific model catalog, configuration and permissions for
//! the single-turn ACP driver in `acp_turn.rs`.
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

use super::acp_turn::Handshake;
use super::qoder_session::{
    initialize_params, jsonrpc_id_key, jsonrpc_result_response, spawn_piped_acp, teardown,
    AcpProcess, JSONRPC_INVALID_PARAMS, JSONRPC_METHOD_NOT_FOUND,
};
use super::{Engine, EngineEvent, SendRequest, TurnCore, TurnState};
use serde_json::{json, Map, Value};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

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

/// Grant only the additional roots that still exist: a stale grant must not
/// fail the whole handshake.
pub(super) async fn existing_dirs(dirs: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for dir in dirs {
        match tokio::fs::metadata(dir).await {
            Ok(metadata) if metadata.is_dir() => out.push(dir.clone()),
            _ => eprintln!("[minimax] skipping a granted root that is not a directory"),
        }
    }
    out
}

mod config;
pub(super) use config::apply_session_config;
use config::parse_model_option_value;

/// ACP prompt content blocks. mcode advertises `promptCapabilities.image:
/// false` (live 0.5.1), so pictures ride as absolute paths inside the text
/// block for the agent's own file tools to read — no image blocks.
pub(super) fn prompt_blocks(text: &str, images: &[String], workspace: &Path) -> Vec<Value> {
    let prompt = super::images::minimax_prompt_with_images(text, images, workspace);
    vec![json!({ "type": "text", "text": prompt })]
}

pub(super) fn usage_update(params: &Value) -> Option<Value> {
    let update = &params["update"];
    if update["sessionUpdate"] != "usage_update" {
        return None;
    }
    let size = update["size"].as_u64()?;
    Some(json!({
        "model_context_window": size,
        "context_usage": {"input_tokens": update["used"].as_u64()?, "model_context_window": size}
    }))
}

/// Only the ACP update knows how much context is still occupied.
pub(super) fn prompt_usage_with_context(result: &Value, update: Option<&Value>) -> Option<Value> {
    let mut usage = prompt_usage(result)?;
    if let Some(context) = update.and_then(|u| u.get("context_usage")) {
        usage["context_usage"] = context.clone();
        usage["model_context_window"] = context["model_context_window"].clone();
    }
    Some(usage)
}

/// The prompt result's `_meta` token totals, projected onto the names the
/// frontend's usage parser reads (same convention as grok).
pub(super) fn prompt_usage(result: &Value) -> Option<Value> {
    let meta = result.get("_meta").filter(|meta| meta.is_object())?;
    let mut usage = super::minimax::normalize_exec_usage(Some(meta))?;
    if let (None, Some(input), Some(output)) = (
        usage.get("totalTokens"), usage["inputTokens"].as_u64(), usage["outputTokens"].as_u64(),
    ) {
        let mut total = input.checked_add(output)?;
        for name in ["cacheRead", "cacheWrite"] {
            total = total.checked_add(usage[name].as_u64().unwrap_or(0))?;
        }
        usage["totalTokens"] = json!(total);
    }
    Some(usage)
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
    let mut setup = Handshake::new(acp, killed);
    setup.initialize(initialize_params()).await?;
    let session_result = setup
        .call(
            "session/new",
            json!({"cwd":std::env::temp_dir().to_string_lossy(),"mcpServers":[]}),
            MODEL_PROBE_TIMEOUT,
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
pub(super) fn park_permission(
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

#[cfg(test)]
mod tests;
