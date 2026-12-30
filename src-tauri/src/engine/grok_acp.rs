//! Grok-specific questions for the shared single-turn ACP driver.
//! See `acp_turn.rs` for session attach and the prompt router.
//!
//! Live-verified against grok 1.0.40:
//! - `initialize`, then `session/new {cwd, mcpServers}` (or `session/load` to
//!   re-attach). The CLI assigns the session id, so the id adopted from the
//!   handshake is what a later resume must send back.
//! - `session/prompt {sessionId, prompt}` streams `session/update`
//!   notifications (`agent_message_chunk`, `agent_thought_chunk`, `tool_call`,
//!   `tool_call_update`) and resolves `{stopReason, _meta}` when the turn ends;
//!   `_meta` carries the turn's token totals.
//! - The CLI calls BACK for file access (`fs/read_text_file` and
//!   `fs/write_text_file`) while the prompt is running and stalls the whole
//!   turn until the client answers, so the router must serve those methods
//!   (workspace-confined) instead of dropping them.
//! - Asking the user is a JSON-RPC **request from the CLI**
//!   (`_x.ai/ask_user_question`), not a tool-call payload: only a response
//!   frame written back on this child's stdin releases it. The read loop
//!   therefore hands that line to `answer_question` through the registry
//!   instead of answering it inline, exactly like claude's control protocol.
//! - The release frame is `{outcome:"accepted", answers:{<question text>:
//!   <label|[labels]>}}`, or `{outcome:"cancelled"}` to dismiss.

use super::qoder_session::{jsonrpc_id_key, jsonrpc_result_response};
use super::{EngineEvent, TurnCore, TurnState};
use serde_json::{json, Value};

/// The agent-initiated request that asks the user to choose. `session/update`
/// notifications never carry it; it is the only method this driver parks.
pub(super) const ASK_METHOD: &str = "_x.ai/ask_user_question";
/// grok's answer outcomes (`accepted | chat_about_this | skip_interview |
/// cancelled`). A dismissal maps to `cancelled`, which the CLI turns into
/// "carry on with your best judgment".
const ACCEPTED_OUTCOME: &str = "accepted";
const DISMISS_OUTCOME: &str = "cancelled";

/// Park one ask as a question card. `dispatch_event` stores the very `input`
/// payload it emits, so the parked value carries both what the card renders
/// (`questions`) and the context `answer_frame` needs to rebuild the response
/// (`grokAcp.rpcId`). Returns `Some` when there is nothing to ask: a card with
/// no question can never be answered, and parking it would hold the CLI until
/// the prompt times out.
pub(super) fn park_question(
    core: &TurnCore,
    state: &mut TurnState,
    rpc_id: &Value,
    params: &Value,
) -> Option<Value> {
    let questions = normalize_questions(params);
    if questions.is_empty() {
        return Some(jsonrpc_result_response(
            rpc_id,
            json!({ "outcome": DISMISS_OUTCOME }),
        ));
    }
    let request_id = jsonrpc_id_key(rpc_id).unwrap_or_else(|| rpc_id.to_string());
    core.dispatch_event(
        state,
        EngineEvent::Question {
            request_id,
            tool_use_id: params
                .get("toolCallId")
                .and_then(Value::as_str)
                .map(str::to_string),
            input: json!({
                "questions": questions,
                "grokAcp": { "rpcId": rpc_id },
            }),
        },
    );
    None
}

/// Build the JSON-RPC response frame that releases one parked grok ask.
/// `parked` is the `grokAcp` context stored with the question, `answers` the
/// frontend's map (question text → label, or labels for a multi-select).
/// Rejecting a malformed answer beats dropping it: the card stays answerable
/// instead of silently releasing the CLI with nothing.
pub(super) fn answer_frame(parked: &Value, answers: Option<&Value>) -> Result<Value, String> {
    let id = parked
        .get("rpcId")
        .filter(|id| !id.is_null())
        .ok_or_else(|| "grok question answer context is missing the request id".to_string())?;
    Ok(jsonrpc_result_response(id, answer_outcome(answers)?))
}

/// The answer payload grok's protocol expects. `None` is the user dismissing
/// the card — the CLI is told to continue without answers, never left parked.
fn answer_outcome(answers: Option<&Value>) -> Result<Value, String> {
    let Some(answers) = answers else {
        return Ok(json!({ "outcome": DISMISS_OUTCOME }));
    };
    let map = answers.as_object().ok_or_else(|| {
        "grok question answers must be an object keyed by the question text".to_string()
    })?;
    for (question, choice) in map {
        let is_label = matches!(choice, Value::String(_));
        let is_labels =
            matches!(choice, Value::Array(labels) if labels.iter().all(Value::is_string));
        if !is_label && !is_labels {
            return Err(format!(
                "grok answer for question `{question}` must be a label or an array of labels"
            ));
        }
    }
    Ok(json!({ "outcome": ACCEPTED_OUTCOME, "answers": Value::Object(map.clone()) }))
}

/// Project grok's `questions` array onto the card contract (`QuestionSpec`):
/// `header` is a required short chip and grok sends none, so synthesise
/// `Q{n}`; `multiSelect` arrives as an explicit `null` for single-select asks
/// and must not reach the card as null. Options pass through untouched — their
/// `label`/`description`/`preview` are exactly what the card renders.
fn normalize_questions(params: &Value) -> Vec<Value> {
    params
        .get("questions")
        .and_then(Value::as_array)
        .map(|questions| {
            questions
                .iter()
                .enumerate()
                .map(|(index, question)| {
                    let header = question
                        .get("header")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|header| !header.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("Q{}", index + 1));
                    json!({
                        "question": question
                            .get("question")
                            .and_then(Value::as_str)
                            .unwrap_or_default(),
                        "header": header,
                        "multiSelect": question
                            .get("multiSelect")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        "options": question
                            .get("options")
                            .filter(|options| options.is_array())
                            .cloned()
                            .unwrap_or_else(|| json!([])),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests;
