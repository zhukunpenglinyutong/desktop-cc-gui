//! Qoder ACP turn driver: one send = one `qodercli --acp` child speaking
//! JSON-RPC over stdio, settled like [`super::dsh_session::run_host_turn`].
//!
//! Wire (reference-verified against qodercli 1.1.28; mode handling against
//! the 1.1.79 bundle):
//! - Spawn: `--acp --permission-mode bypass_permissions`, plus `--model` and
//!   `--reasoning-effort` when the send requests them (see model_launch_args /
//!   effort_launch_args). Both are startup flags: session/set_model would
//!   restore that model's own saved effort, and session/set_config_option can
//!   be deferred while the CLI initializes its MCP servers.
//! - Handshake: initialize → session/new | session/resume (req.session_id)
//!   → session/set_mode bypassPermissions (only when not already bypass)
//!   → session/prompt. The session result's model/effort config is validated
//!   before prompting.
//! - The turn streams as session/update notifications and settles on the
//!   typed prompt response — which qodercli slips BETWEEN notifications
//!   (first user chunk → result → thought/tool/final text), so after the
//!   response lands the reader keeps draining until idle (trailing drain),
//!   or the turn loses its tail.
//! - Interrupt writes session/cancel; the CLI usually answers with a typed
//!   cancelled response within ~2s, then the child is killed.
//! - Agent-initiated requests are answered by this client: permission
//!   requests auto-allow (headless, bypassPermissions mode), fs/* is served
//!   confined to the workspace root.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex as TokioMutex;
use tokio::time::{timeout, Instant};

/// 提取并规范化上下文窗口字段
fn attach_context_window(mut usage: Value) -> Value {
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
        .filter(|&w| w > 0);

    if let Some(w) = window {
        if let Some(obj) = usage.as_object_mut() {
            obj.insert("model_context_window".to_string(), Value::Number(w.into()));
        }
    }

    usage
}

use super::{EngineEvent, SendRequest, TurnCore, TurnState, VirtualRunGuard};

const ACP_PROTOCOL_VERSION: u32 = 1;
pub(crate) const RPC_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
/// session/new scans the workspace on first contact (measured 30s+ in a
/// large repo), so the setup call needs far more headroom than a plain RPC.
pub(crate) const SESSION_NEW_TIMEOUT: Duration = Duration::from_secs(90);
/// session/resume re-attaches without the workspace scan.
pub(crate) const SESSION_RESUME_TIMEOUT: Duration = Duration::from_secs(30);
/// The bypass session/set_mode request can take longer than a plain RPC while
/// the CLI starts its MCP context; a 15s handshake budget was not enough in
/// practice. It runs once per session, so give it a generous budget instead
/// of failing the turn.
const SESSION_SETTINGS_TIMEOUT: Duration = Duration::from_secs(60);
/// A prompt turn has no wall-clock cap: it ends on its own response, the
/// CLI's EOF, or the user's stop. Long agentic tasks outrun any fixed cap (a
/// 30-minute one cut them off mid-run as "timed out"), and a hung CLI is
/// still one Stop away. Shared by every ACP driver's session/prompt and the
/// codex turn (its turn/start ack and turn pump).
pub(crate) const PROMPT_TIMEOUT: Option<Duration> = None;
/// An MCP OAuth consent prompt on stdout can steal ACP stdin and leave later
/// requests undelivered. When that prompt was seen, bound the prompt wait so
/// the turn ends with a login instruction instead of staying in "响应中"
/// forever. Normal turns stay uncapped (PROMPT_TIMEOUT).
const OAUTH_LOGIN_TIMEOUT: Duration = Duration::from_secs(90);
const OAUTH_LOGIN_TIMEOUT_MESSAGE: &str = "CCGUI_QODER_MCP_LOGIN_INCOMPLETE";
const UNSUPPORTED_MODEL_ID: &str = "CCGUI_QODER_MODEL_ID_UNSUPPORTED";
/// qodercli interleaves the prompt response into the session/update stream:
/// keep reading after it until the stream goes idle, else the tail is lost.
const PROMPT_TRAILING_IDLE: Duration = Duration::from_millis(400);
const PROMPT_TRAILING_CAP: Duration = Duration::from_secs(2);
/// Grace for the typed cancelled response after session/cancel before the
/// child is killed anyway.
const CANCEL_SETTLE_TIMEOUT: Duration = Duration::from_secs(2);
/// Killed-flag poll cadence inside the read loop.
pub(crate) const KILL_POLL: Duration = Duration::from_millis(150);
const POST_TERMINAL_DRAIN: Duration = Duration::from_millis(250);
/// Catalog probe budget: session/new in the temp dir skips the workspace
/// scan, so the whole handshake fits in seconds.
const MODEL_PROBE_TIMEOUT: Duration = Duration::from_secs(15);
const MODEL_PROBE_TOTAL: Duration = Duration::from_secs(20);

pub(crate) const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
pub(crate) const JSONRPC_INVALID_PARAMS: i64 = -32602;
pub(crate) const JSONRPC_INTERNAL_ERROR: i64 = -32603;
/// Terminal marker for a kill-interrupted request; the driver swallows it
/// via the killed flag (interrupted runs settle as normal turn ends).
pub(crate) const CANCELLED: &str = "qoder turn cancelled";

// ==================== ACP framing ====================

/// Routes the lines of one in-flight request that are not its response:
/// `session/update` notifications and agent-initiated requests. Returning
/// `Some` writes that frame back to the CLI; `None` means the driver has
/// taken the line over — a question parked for the user must stay
/// unanswered until the answer command posts its response.
pub(crate) type LineRouter<'a> = dyn FnMut(&AcpLine) -> Option<Value> + Send + 'a;

#[derive(Debug)]
pub(crate) enum AcpLine {
    Response {
        id: Value,
        result: Option<Value>,
        error: Option<AcpRpcError>,
    },
    Notification {
        method: String,
        params: Value,
    },
    AgentRequest {
        id: Value,
        method: String,
        params: Value,
    },
    Other,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AcpRpcError {
    pub code: i64,
    pub message: String,
}

pub(crate) fn jsonrpc_id_key(id: &Value) -> Option<String> {
    match id {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) => Some(s.clone()),
        _ => None,
    }
}

pub(crate) fn parse_acp_line(value: &Value) -> AcpLine {
    if value.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        && value.get("method").is_none()
        && value.get("id").is_none()
    {
        return AcpLine::Other;
    }
    let method = value.get("method").and_then(Value::as_str);
    let id = value.get("id").cloned().filter(|id| !id.is_null());
    let params = value.get("params").cloned().unwrap_or(Value::Null);
    if let Some(method) = method {
        if let Some(id) = id {
            return AcpLine::AgentRequest {
                id,
                method: method.to_string(),
                params,
            };
        }
        return AcpLine::Notification {
            method: method.to_string(),
            params,
        };
    }
    if let Some(id) = id {
        let error = value.get("error").map(|err| {
            let code = err
                .get("code")
                .and_then(Value::as_i64)
                .unwrap_or(JSONRPC_INTERNAL_ERROR);
            let mut message = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("JSON-RPC error")
                .to_string();
            if let Some(detail) = err
                .get("data")
                .and_then(|data| data.get("details").or_else(|| data.get("message")))
                .and_then(Value::as_str)
                .and_then(|detail| detail.lines().next())
                .map(str::trim)
                .filter(|detail| !detail.is_empty() && !message.contains(detail))
            {
                message.push_str(": ");
                message.extend(detail.chars().take(512));
            }
            let message = super::reader::redact_secrets(&message);
            AcpRpcError { code, message }
        });
        return AcpLine::Response {
            id,
            result: value.get("result").cloned(),
            error,
        };
    }
    AcpLine::Other
}

pub(crate) fn jsonrpc_request(id: u64, method: &str, params: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    })
}

pub(crate) fn jsonrpc_notification(method: &str, params: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": method,
        "params": params,
    })
}

pub(crate) fn jsonrpc_error_response(id: &Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message },
    })
}

pub(crate) fn jsonrpc_result_response(id: &Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

pub(crate) fn encode_ndjson(value: &Value) -> Result<Vec<u8>, String> {
    let mut bytes = serde_json::to_vec(value).map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    Ok(bytes)
}

// ==================== session/update mapping ====================

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum QoderSessionUpdate {
    AgentMessageChunk {
        text: String,
    },
    AgentThoughtChunk {
        text: String,
    },
    ToolStarted {
        tool_id: String,
        tool_name: String,
        input: Option<Value>,
    },
    ToolCompleted {
        tool_id: String,
        tool_name: Option<String>,
        output: Option<Value>,
        error: Option<String>,
        failed: bool,
    },
    Ignore,
}

pub(crate) fn extract_content_text(content: Option<&Value>) -> String {
    let Some(content) = content else {
        return String::new();
    };
    if let Some(text) = content.as_str() {
        return text.to_string();
    }
    if let Some(text) = content.get("text").and_then(Value::as_str) {
        return text.to_string();
    }
    if let Some(thinking) = content.get("thinking").and_then(Value::as_str) {
        return thinking.to_string();
    }
    if let Some(parts) = content.as_array() {
        return parts
            .iter()
            .filter_map(|part| {
                part.as_str()
                    .map(str::to_string)
                    .or_else(|| part.get("text").and_then(Value::as_str).map(str::to_string))
                    .or_else(|| {
                        part.get("thinking")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .or_else(|| {
                        let nested = extract_content_text(part.get("content"));
                        if nested.is_empty() {
                            None
                        } else {
                            Some(nested)
                        }
                    })
            })
            .collect::<Vec<_>>()
            .join("");
    }
    String::new()
}

fn extract_tool_call_id(update: &Value) -> Option<String> {
    update
        .get("toolCallId")
        .or_else(|| update.get("toolCallID"))
        .or_else(|| update.get("tool_call_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn extract_tool_name(update: &Value) -> Option<String> {
    // Prefer a vendor-provided concrete tool id over `title`: OMP's ACP
    // `tool_call` carries `name` (e.g. "bash") and a human `title` (often the
    // command or file it touches). Using the title as the row name leaked the
    // tool's actual content into the collapsed process chip.
    let meta_name = update
        .get("_meta")
        .and_then(Value::as_object)
        .and_then(|meta| {
            meta.values()
                .find_map(|vendor| vendor.get("toolName").and_then(Value::as_str))
        });
    meta_name
        .or_else(|| update.get("name").and_then(Value::as_str))
        .or_else(|| update.get("title").and_then(Value::as_str))
        .or_else(|| update.get("kind").and_then(Value::as_str))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn extract_tool_content_text(update: &Value) -> String {
    let from_blocks = extract_content_text(update.get("content"));
    if !from_blocks.trim().is_empty() {
        return from_blocks;
    }
    let from_raw = extract_content_text(update.get("rawOutput"));
    if !from_raw.trim().is_empty() {
        return from_raw;
    }
    extract_content_text(update.get("output"))
}

/// qodercli prefixes model-level failures it could not map to an RPC error
/// ("[Error] Network attempt failed") into the text stream; the driver
/// holds such chunks back and joins them into the terminal error message
/// instead of rendering them as assistant text.
pub(crate) fn is_error_prefixed_text(text: &str) -> bool {
    text.trim_start().starts_with("[Error]")
}

pub(crate) fn map_session_update(update: &Value) -> QoderSessionUpdate {
    let kind = update
        .get("sessionUpdate")
        .and_then(Value::as_str)
        .unwrap_or("");
    match kind {
        "agent_message_chunk" => {
            let text = extract_content_text(update.get("content"));
            if text.is_empty() {
                QoderSessionUpdate::Ignore
            } else {
                QoderSessionUpdate::AgentMessageChunk { text }
            }
        }
        "agent_thought_chunk" => {
            let text = extract_content_text(update.get("content"));
            if text.is_empty() {
                QoderSessionUpdate::Ignore
            } else {
                QoderSessionUpdate::AgentThoughtChunk { text }
            }
        }
        "tool_call" => {
            let status = update
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("pending");
            let Some(tool_id) = extract_tool_call_id(update) else {
                return QoderSessionUpdate::Ignore;
            };
            let tool_name = extract_tool_name(update).unwrap_or_else(|| "tool".to_string());
            let input = update
                .get("rawInput")
                .cloned()
                .or_else(|| update.get("input").cloned());
            // Replay compresses a tool into one status=completed tool_call
            // snapshot; accepting only pending would drop the block whole.
            if status == "completed" || status == "failed" {
                let failed = status == "failed";
                let output = update
                    .get("rawOutput")
                    .cloned()
                    .or_else(|| update.get("output").cloned())
                    .or_else(|| update.get("content").cloned());
                let error = failed
                    .then(|| extract_tool_content_text(update).trim().to_string())
                    .filter(|value| !value.is_empty());
                return QoderSessionUpdate::ToolCompleted {
                    tool_id,
                    tool_name: Some(tool_name),
                    output,
                    error,
                    failed,
                };
            }
            if status != "pending" && status != "in_progress" {
                return QoderSessionUpdate::Ignore;
            }
            QoderSessionUpdate::ToolStarted {
                tool_id,
                tool_name,
                input,
            }
        }
        "tool_call_update" => {
            let status = update.get("status").and_then(Value::as_str).unwrap_or("");
            if status != "completed" && status != "failed" {
                return QoderSessionUpdate::Ignore;
            }
            let Some(tool_id) = extract_tool_call_id(update) else {
                return QoderSessionUpdate::Ignore;
            };
            let failed = status == "failed";
            let output = update
                .get("rawOutput")
                .cloned()
                .or_else(|| update.get("output").cloned())
                .or_else(|| update.get("content").cloned());
            let error = failed
                .then(|| extract_tool_content_text(update).trim().to_string())
                .filter(|value| !value.is_empty());
            QoderSessionUpdate::ToolCompleted {
                tool_id,
                tool_name: extract_tool_name(update),
                output,
                error,
                failed,
            }
        }
        // plan / available_commands_update / config_option_update /
        // user_message_chunk: UI noise here.
        _ => QoderSessionUpdate::Ignore,
    }
}

pub(crate) fn session_update_from_notification(params: &Value) -> QoderSessionUpdate {
    let update = params.get("update").unwrap_or(params);
    map_session_update(update)
}

/// `tool_call` / `tool_call_update` 落定的结果值。明确失败时顶层必须带
/// `isError: true`（强制覆盖对象内已有的 `isError: false`，非对象与 `null`
/// 也包裹为对象并保留原始输出），避免前端把失败调用参数里的路径误报成
/// `file-changed`；成功调用原样透传输出。omp / grok / minimax / qoder 共用。
pub(crate) fn tool_completed_result(
    output: Option<Value>,
    error: Option<String>,
    failed: bool,
) -> Value {
    let failed = failed || error.is_some();
    if !failed {
        return output.unwrap_or(Value::Null);
    }
    match output {
        Some(Value::Object(mut fields)) => {
            fields.insert("isError".to_string(), Value::Bool(true));
            if let Some(text) = error {
                // ACP can put the diagnostic in a separate content block.
                if extract_content_text(fields.get("content")).trim() != text {
                    fields.entry("text").or_insert(Value::String(text));
                }
            }
            Value::Object(fields)
        }
        None => match error {
            Some(text) => json!({ "text": text, "isError": true }),
            None => json!({ "isError": true }),
        },
        Some(other) => {
            let mut fields = serde_json::Map::new();
            fields.insert("isError".to_string(), Value::Bool(true));
            if let Some(text) = error {
                let same_as_output = other
                    .as_str()
                    .is_some_and(|raw| raw.trim() == text.as_str());
                if !same_as_output {
                    fields.insert("text".to_string(), Value::String(text));
                }
            }
            fields.insert("output".to_string(), other);
            Value::Object(fields)
        }
    }
}

// ==================== agent-initiated requests ====================

/// Headless permission policy: pick the first allow* option (bypassPermissions
/// mode means the CLI should not ask; when it still does, blocking forever
/// is worse than allowing).
pub(crate) fn permission_auto_answer(params: &Value) -> Result<Value, String> {
    let options = params
        .get("options")
        .and_then(Value::as_array)
        .ok_or_else(|| "session/request_permission missing options".to_string())?;
    let option = options.iter().find(|option| {
        option
            .get("kind")
            .and_then(Value::as_str)
            .map(|kind| kind.to_ascii_lowercase().starts_with("allow"))
            .unwrap_or(false)
    });
    let option_id = option
        .and_then(|option| {
            option
                .get("optionId")
                .or_else(|| option.get("option_id"))
                .or_else(|| option.get("id"))
                .and_then(Value::as_str)
        })
        .ok_or_else(|| "session/request_permission has no allow* option".to_string())?;
    Ok(json!({
        "outcome": {
            "outcome": "selected",
            "optionId": option_id,
        }
    }))
}

/// Confine an agent-requested path to the workspace root; the fs capability
/// this client advertises must never read or write outside it.
pub(crate) fn confine_path_to_workspace(
    workspace_root: &Path,
    requested: &str,
    for_write: bool,
) -> Result<PathBuf, String> {
    let requested = requested.trim();
    if requested.is_empty() {
        return Err("empty path".to_string());
    }
    let candidate = PathBuf::from(requested);
    let absolute = if candidate.is_absolute() {
        candidate
    } else {
        workspace_root.join(candidate)
    };
    let root = std::fs::canonicalize(workspace_root).unwrap_or_else(|_| {
        if workspace_root.is_absolute() {
            workspace_root.to_path_buf()
        } else {
            std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join(workspace_root)
        }
    });
    let resolved = if for_write && !absolute.exists() {
        // Canonicalize the nearest EXISTING ancestor, then re-append the
        // remainder: the immediate parent may not exist yet either, and a
        // raw join compares a symlinked ancestor (macOS /var → /private/var)
        // against the canonical root and falsely rejects in-workspace writes.
        let mut ancestor = absolute.as_path();
        let mut remainder = Vec::new();
        loop {
            let Some(parent) = ancestor.parent() else {
                break absolute.clone();
            };
            remainder.push(
                ancestor
                    .file_name()
                    .ok_or_else(|| "invalid path".to_string())?,
            );
            if parent.exists() {
                let mut resolved =
                    std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
                for component in remainder.iter().rev() {
                    resolved.push(component);
                }
                break resolved;
            }
            ancestor = parent;
        }
    } else {
        std::fs::canonicalize(&absolute).unwrap_or(absolute.clone())
    };
    if resolved == root || resolved.starts_with(&root) {
        Ok(resolved)
    } else {
        Err(format!(
            "path '{}' escapes workspace root '{}'",
            requested,
            root.display()
        ))
    }
}

pub(crate) fn handle_fs_read(workspace_root: &Path, params: &Value) -> Result<Value, String> {
    let path = params
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| "fs/read_text_file missing path".to_string())?;
    let confined = confine_path_to_workspace(workspace_root, path, false)?;
    let content = std::fs::read_to_string(&confined).map_err(|error| error.to_string())?;
    Ok(json!({ "content": content }))
}

pub(crate) fn handle_fs_write(workspace_root: &Path, params: &Value) -> Result<Value, String> {
    let path = params
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| "fs/write_text_file missing path".to_string())?;
    let content = params
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| "fs/write_text_file missing content".to_string())?;
    let confined = confine_path_to_workspace(workspace_root, path, true)?;
    if let Some(parent) = confined.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    std::fs::write(&confined, content).map_err(|error| error.to_string())?;
    Ok(json!({}))
}

pub(crate) fn answer_agent_request(
    workspace_root: &Path,
    id: &Value,
    method: &str,
    params: &Value,
) -> Value {
    match method {
        "session/request_permission" => match permission_auto_answer(params) {
            Ok(result) => jsonrpc_result_response(id, result),
            Err(message) => jsonrpc_error_response(id, JSONRPC_INVALID_PARAMS, &message),
        },
        "fs/read_text_file" => match handle_fs_read(workspace_root, params) {
            Ok(result) => jsonrpc_result_response(id, result),
            Err(message) => jsonrpc_error_response(id, JSONRPC_INVALID_PARAMS, &message),
        },
        "fs/write_text_file" => match handle_fs_write(workspace_root, params) {
            Ok(result) => jsonrpc_result_response(id, result),
            Err(message) => jsonrpc_error_response(id, JSONRPC_INVALID_PARAMS, &message),
        },
        _ => jsonrpc_error_response(id, JSONRPC_METHOD_NOT_FOUND, "Method not found"),
    }
}

// ACP clientInfo is optional. Omit host identity so each CLI keeps its native
// request identity; capability negotiation below is independent of branding.
pub(crate) fn initialize_params() -> Value {
    json!({
        "protocolVersion": ACP_PROTOCOL_VERSION,
        "clientCapabilities": {
            "fs": {
                "readTextFile": true,
                "writeTextFile": true,
            }
        }
    })
}

fn extract_session_id(value: &Value) -> Option<String> {
    value
        .get("sessionId")
        .or_else(|| value.get("session_id"))
        .or_else(|| value.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn session_setting_error(setting: &str, value: &str, error: String) -> String {
    format!("Qoder {setting} `{value}` setup failed: {error}")
}

/// The model the CLI actually started/resumed the session with.
fn session_model_id(session_result: &Value) -> Option<&str> {
    session_result
        .pointer("/models/currentModelId")
        .and_then(Value::as_str)
}

/// The reasoning effort the CLI actually reports for the session.
fn session_reasoning_effort(session_result: &Value) -> Option<&str> {
    session_result
        .get("configOptions")?
        .as_array()?
        .iter()
        .find(|config| config.get("id").and_then(Value::as_str) == Some("reasoning_effort"))?
        .get("currentValue")?
        .as_str()
}

/// Startup flags are applied before the session exists, so the session result
/// is the source of truth for what the CLI actually selected. A mismatch
/// (unsupported effort, invalid model id, CLI fallback) must fail the turn
/// instead of silently running a different model/effort than the UI shows.
fn validate_session_settings(
    session_result: &Value,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<(), String> {
    if let Some(requested_model) = model {
        let actual = session_model_id(session_result);
        if actual != Some(requested_model) {
            return Err(session_setting_error(
                "model",
                requested_model,
                format!("CLI reports `{}`", actual.unwrap_or("none")),
            ));
        }
    }
    if let Some(requested_effort) = effort.filter(|effort| *effort != "auto") {
        let actual = session_reasoning_effort(session_result);
        if actual != Some(requested_effort) {
            return Err(session_setting_error(
                "reasoning effort",
                requested_effort,
                format!(
                    "CLI reports `{}` for model `{}`",
                    actual.unwrap_or("none"),
                    session_model_id(session_result).unwrap_or("unknown")
                ),
            ));
        }
    }
    Ok(())
}

fn parse_rpc_error_message(message: &str) -> String {
    if let Some(rest) = message.strip_prefix("rpc:") {
        if let Some((_, text)) = rest.split_once(':') {
            return text.to_string();
        }
    }
    message.to_string()
}

/// ACP prompt content blocks: text plus base64 image blocks (the qoder
/// image transport — supports_images is true because this exists).
fn assemble_prompt_blocks(
    text: &str,
    images: &[String],
    workspace: &Path,
) -> Result<Vec<Value>, String> {
    let mut blocks = vec![json!({ "type": "text", "text": text })];
    for raw in images {
        let (mime, base64) = super::images::load_image(raw, workspace)?;
        blocks.push(json!({
            "type": "image",
            "data": base64,
            "mimeType": mime,
        }));
    }
    Ok(blocks)
}

// ==================== ACP process ====================

pub(crate) struct AcpProcess {
    /// Shared with the registry: a parked question is answered by writing
    /// this child's stdin from `answer_question`, not from the read loop.
    pub(crate) stdin: Arc<TokioMutex<Option<ChildStdin>>>,
    reader: BufReader<ChildStdout>,
    /// Partial-line bytes survive a cancelled read (KILL_POLL ticks land
    /// mid-line); read_line_capped only ever appends to it.
    line_buf: Vec<u8>,
    next_id: u64,
    workspace_root: PathBuf,
    qoder_login: QoderLoginWatch,
    #[cfg(test)]
    oauth_login_timeout: Duration,
}

#[derive(PartialEq)]
enum QoderLoginWatch {
    Inactive,
    Watching,
    NoticeSeen,
}

impl QoderLoginWatch {
    fn observe_stdout(&mut self, bytes: &[u8]) {
        if *self != Self::Watching {
            return;
        }
        // Only terminal text preceding an ACP frame can be a login notice.
        let prefix = bytes.split(|&b| b == b'{').next().unwrap_or_default();
        if is_oauth_prompt(&String::from_utf8_lossy(prefix)) {
            *self = Self::NoticeSeen;
        }
    }
}

impl AcpProcess {
    pub(crate) fn new(
        stdin: Arc<TokioMutex<Option<ChildStdin>>>,
        stdout: ChildStdout,
        workspace_root: PathBuf,
    ) -> Self {
        Self {
            stdin,
            reader: BufReader::new(stdout),
            line_buf: Vec::new(),
            next_id: 1,
            workspace_root,
            qoder_login: QoderLoginWatch::Inactive,
            #[cfg(test)]
            oauth_login_timeout: OAUTH_LOGIN_TIMEOUT,
        }
    }

    fn oauth_login_timeout(&self) -> Duration {
        #[cfg(test)]
        {
            self.oauth_login_timeout
        }
        #[cfg(not(test))]
        {
            OAUTH_LOGIN_TIMEOUT
        }
    }

    pub(crate) async fn write_line(&mut self, value: &Value) -> Result<(), String> {
        let bytes = encode_ndjson(value)?;
        let mut stdin = self.stdin.lock().await;
        let handle = stdin
            .as_mut()
            .ok_or_else(|| "the ACP session's stdin is already closed".to_string())?;
        handle
            .write_all(&bytes)
            .await
            .map_err(|error| format!("failed to write ACP request: {error}"))?;
        handle
            .flush()
            .await
            .map_err(|error| format!("failed to flush ACP request: {error}"))?;
        Ok(())
    }

    /// One JSON-RPC request → its result, with agent-initiated requests
    /// settled inline (the ACP permission and fs surface): the qoder CLI
    /// never asks the user anything this client has to park.
    async fn request(
        &mut self,
        method: &str,
        params: Value,
        timeout_dur: impl Into<Option<Duration>>,
        killed: &AtomicBool,
        cancel_session_id: Option<&str>,
        on_update: &mut (dyn FnMut(&Value) + Send),
    ) -> Result<Value, String> {
        let workspace = self.workspace_root.clone();
        let mut router = |line: &AcpLine| match line {
            AcpLine::Notification { method, params } if method == "session/update" => {
                on_update(params);
                None
            }
            AcpLine::AgentRequest { id, method, params } => {
                Some(answer_agent_request(&workspace, id, method, params))
            }
            _ => None,
        };
        self.routed(
            method,
            params,
            timeout_dur,
            killed,
            cancel_session_id,
            &mut router,
        )
        .await
    }

    /// The read loop behind [`AcpProcess::request`]: session/update
    /// notifications stream through `router`, which answers an agent request
    /// by returning the frame to write — or returns `None` when the driver
    /// answers it out of band (a question parked for the user).
    ///
    /// The read wait is capped at KILL_POLL so an interrupt lands even
    /// mid-handshake: with a `cancel_session_id` (prompt phase) the loop
    /// first sends session/cancel and grants the CLI CANCEL_SETTLE_TIMEOUT to
    /// answer typed; without one the call aborts immediately. A `None`
    /// timeout waits as long as the CLI keeps the request open.
    pub(crate) async fn routed(
        &mut self,
        method: &str,
        params: Value,
        timeout_dur: impl Into<Option<Duration>>,
        killed: &AtomicBool,
        cancel_session_id: Option<&str>,
        router: &mut LineRouter<'_>,
    ) -> Result<Value, String> {
        // A Stop between two calls: the next one, possibly the prompt itself,
        // must not be written first and cancelled after.
        if killed.load(Ordering::SeqCst) {
            return Err(CANCELLED.to_string());
        }
        let id = self.next_id;
        self.next_id += 1;
        let expected_key = id.to_string();
        self.write_line(&jsonrpc_request(id, method, params))
            .await?;
        let deadline = timeout_dur.into().map(|limit| Instant::now() + limit);
        let mut oauth_deadline = None;
        let drain_trailing = method == "session/prompt";
        let mut settled: Option<Value> = None;
        let mut drain_deadline: Option<Instant> = None;
        let mut cancel_sent_at: Option<Instant> = None;
        loop {
            if killed.load(Ordering::SeqCst) {
                match (cancel_sent_at, cancel_session_id) {
                    (None, Some(session_id)) => {
                        let _ = self
                            .notify("session/cancel", json!({ "sessionId": session_id }))
                            .await;
                        cancel_sent_at = Some(Instant::now());
                    }
                    (None, None) => return Err(CANCELLED.to_string()),
                    (Some(sent), _) if sent.elapsed() > CANCEL_SETTLE_TIMEOUT => {
                        return Err(CANCELLED.to_string());
                    }
                    (Some(_), _) => {}
                }
            }
            let wait = if settled.is_some() {
                let cap_remaining = drain_deadline
                    .map(|until| until.saturating_duration_since(Instant::now()))
                    .unwrap_or(PROMPT_TRAILING_IDLE);
                if cap_remaining.is_zero() {
                    return Ok(settled.take().unwrap_or(Value::Null));
                }
                PROMPT_TRAILING_IDLE.min(cap_remaining)
            } else {
                let now = Instant::now();
                if drain_trailing
                    && cancel_sent_at.is_none()
                    && self.qoder_login == QoderLoginWatch::NoticeSeen
                    && *oauth_deadline.get_or_insert_with(|| now + self.oauth_login_timeout())
                        <= now
                {
                    return Err(OAUTH_LOGIN_TIMEOUT_MESSAGE.to_string());
                }
                let remaining = deadline.map(|until| until.saturating_duration_since(now));
                if remaining == Some(Duration::ZERO) {
                    return Err(format!("{method} timed out"));
                }
                remaining.map_or(KILL_POLL, |remaining| remaining.min(KILL_POLL))
            };

            let previous_len = self.line_buf.len();
            let read = timeout(
                wait,
                super::read_line_capped(&mut self.reader, &mut self.line_buf),
            )
            .await;
            let bytes = match read {
                Ok(Ok(super::LineRead::Line(bytes))) => bytes,
                Ok(Ok(super::LineRead::Eof)) => {
                    return match settled.take() {
                        Some(result) => Ok(result),
                        None => Err(format!("{method} ended: ACP stdout closed")),
                    };
                }
                Ok(Ok(super::LineRead::TooLong)) => {
                    return Err(format!(
                        "{method} emitted a line over {} MiB without a newline; run terminated",
                        super::MAX_LINE_BYTES / (1024 * 1024),
                    ));
                }
                Ok(Err(error)) => {
                    return match settled.take() {
                        Some(result) => Ok(result),
                        None => Err(format!("{method} stdout error: {error}")),
                    };
                }
                Err(_) => {
                    if let Some(result) = settled.take() {
                        return Ok(result);
                    }
                    // readline prints its question without a newline and can
                    // remain silent indefinitely. Partial bytes survive this tick.
                    if self.line_buf.len() != previous_len {
                        self.qoder_login.observe_stdout(&self.line_buf);
                    }
                    continue;
                }
            };
            self.qoder_login.observe_stdout(&bytes);
            let text = String::from_utf8_lossy(&bytes);
            let line = text.trim();
            if line.is_empty() {
                continue;
            }
            let Some(value) = parse_jsonrpc_line(line) else {
                continue;
            };
            let parsed = parse_acp_line(&value);
            match parsed {
                AcpLine::Response {
                    id: response_id,
                    result,
                    error,
                } => {
                    if jsonrpc_id_key(&response_id).as_deref() != Some(expected_key.as_str()) {
                        continue;
                    }
                    if let Some(error) = error {
                        return Err(format!("rpc:{}:{method}: {}", error.code, error.message));
                    }
                    let result = result.unwrap_or(Value::Null);
                    if !drain_trailing {
                        return Ok(result);
                    }
                    settled = Some(result);
                    drain_deadline = Some(Instant::now() + PROMPT_TRAILING_CAP);
                }
                other => {
                    if drain_trailing
                        && self.qoder_login != QoderLoginWatch::Inactive
                        && cancel_session_id.is_some_and(|id| is_session_progress(&other, id))
                    {
                        // The CLI accepted this turn, even if another login banner follows.
                        self.qoder_login = QoderLoginWatch::Inactive;
                    }
                    if let Some(response) = router(&other) {
                        self.write_line(&response).await?;
                    }
                }
            }
        }
    }

    async fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        self.write_line(&jsonrpc_notification(method, params)).await
    }
}

/// The CLI's MCP OAuth consent prompt. qodercli prints it to stdout without a
/// newline; the same prompt can steal ACP stdin with its readline.
fn is_oauth_prompt(line: &str) -> bool {
    line.contains("Opening authentication page in your browser")
        || line.contains("Do you want to continue? [Y/n]")
}

fn is_session_progress(line: &AcpLine, session_id: &str) -> bool {
    if let AcpLine::AgentRequest { method, params, .. } = line {
        return matches!(
            method.as_str(),
            "session/request_permission" | "fs/read_text_file" | "fs/write_text_file"
        ) && params["sessionId"].as_str() == Some(session_id);
    }
    let AcpLine::Notification { method, params } = line else {
        return false;
    };
    if method != "session/update" || params["sessionId"].as_str() != Some(session_id) {
        return false;
    }
    let update = params.get("update").unwrap_or(params);
    matches!(
        update.get("sessionUpdate").and_then(Value::as_str),
        Some(
            "user_message_chunk"
                | "agent_message_chunk"
                | "agent_thought_chunk"
                | "tool_call"
                | "tool_call_update"
                | "plan"
        )
    )
}

/// One stdout line as JSON. A CLI prompt printed without a newline (qodercli's
/// MCP OAuth "Do you want to continue? [Y/n]:") glues the next JSON-RPC message
/// onto its line, so a line that fails whole is retried from that message.
fn parse_jsonrpc_line(line: &str) -> Option<Value> {
    serde_json::from_str(line).ok().or_else(|| {
        let start = line.find(r#"{"jsonrpc""#).filter(|start| *start > 0)?;
        serde_json::from_str(&line[start..]).ok()
    })
}

pub(crate) struct SpawnedAcp {
    pub(crate) child: Child,
    pub(crate) acp: AcpProcess,
    pub(crate) stderr_buf: Arc<Mutex<String>>,
    /// Kill-on-close job guard (Windows): drops after teardown, sweeping any
    /// grandchild the CLI orphaned before `taskkill /T` could see a tree.
    #[cfg(windows)]
    pub(crate) _tree_guard: Option<Arc<super::job::KillOnCloseJob>>,
}

/// Spawn a prepared ACP command as this driver's own child: piped stdio, own
/// process group (so teardown sweeps the tree), and a drop backstop — a
/// dropped driver future must never orphan the CLI.
pub(crate) fn spawn_piped_acp(
    command: &mut Command,
    label: &str,
    workspace: &Path,
) -> Result<SpawnedAcp, String> {
    command
        .current_dir(workspace)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    super::hide_console(command);
    let mut child = command
        .spawn()
        .map_err(|error| format!("failed to spawn {label}: {error}"))?;
    #[cfg(windows)]
    let tree_guard = super::job::assign_kill_on_close(&child);
    let (stdin, stdout, stderr) =
        match (child.stdin.take(), child.stdout.take(), child.stderr.take()) {
            (Some(stdin), Some(stdout), Some(stderr)) => (stdin, stdout, stderr),
            _ => {
                let _ = child.start_kill();
                return Err("missing stdio pipe after spawn".to_string());
            }
        };
    Ok(SpawnedAcp {
        child,
        acp: AcpProcess::new(
            Arc::new(TokioMutex::new(Some(stdin))),
            stdout,
            workspace.to_path_buf(),
        ),
        stderr_buf: super::spawn_stderr_capture(stderr),
        #[cfg(windows)]
        _tree_guard: tree_guard,
    })
}

/// Start every session in bypass mode via the documented startup flag
/// (accepted by 1.1.28 through 1.1.79): qodercli 1.1.78/1.1.79 map the ACP
/// `bypassPermissions` mode to their internal `yolo` id, which their own
/// set_permission_mode then rejects ("unknown permission_mode: yolo"), so
/// session/set_mode can no longer switch into bypass after the fact.
const ACP_LAUNCH_ARGS: [&str; 3] = ["--acp", "--permission-mode", "bypass_permissions"];

/// The catalog probe is a throwaway handshake in the temp dir, but qodercli
/// still loads the user's plugin MCP servers there (an unfinished OAuth among
/// them prints a prompt onto stdout). `session/new`'s `mcpServers: []` only
/// lists client-provided servers; `--strict-mcp-config` alone drops the CLI's
/// own and plugin servers (qodercli 1.1.28+). No inline `--mcp-config` JSON:
/// its quotes break `cmd /c` for a `.cmd` shim on a path with spaces.
/// Real turns keep the user's MCP servers.
const MODEL_PROBE_MCP_ARGS: [&str; 1] = ["--strict-mcp-config"];

/// qodercli accepts these effort ids; `ultra` is a UI-only level mapped to
/// the CLI's highest (`max`). Unknown values are not put on the command line
/// (the CLI exits with `Invalid reasoning effort` on them).
fn normalized_effort(effort: Option<&str>) -> Option<&'static str> {
    let effort = effort.map(str::trim).filter(|value| !value.is_empty())?;
    match effort.to_ascii_lowercase().as_str() {
        "ultra" | "max" => Some("max"),
        "high" => Some("high"),
        "medium" => Some("medium"),
        "low" => Some("low"),
        "xhigh" => Some("xhigh"),
        "auto" => Some("auto"),
        "none" | "off" | "disabled" => Some("none"),
        _ => None,
    }
}

fn effort_launch_args(effort: Option<&str>) -> Vec<&'static str> {
    normalized_effort(effort)
        .map(|effort| vec!["--reasoning-effort", effort])
        .unwrap_or_default()
}

/// Put the model on the command line too, so `--reasoning-effort` applies to
/// the model that answers. Switching models via session/set_model afterwards
/// would restore that model's own saved effort instead.
fn model_launch_args(model: Option<&str>) -> Vec<&str> {
    model
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|model| vec!["--model", model])
        .unwrap_or_default()
}

/// Model ids are passed through `cmd /c` when the Windows CLI is a batch
/// wrapper. Reject shell syntax and controls before they become command text.
fn is_batch_model_id(model: &str) -> bool {
    model
        .chars()
        .all(|c| c.is_alphanumeric() || "._-/:@+".contains(c))
}

fn acp_command(bin: &str, extra_args: &[&str]) -> Command {
    let mut command = super::command_for_binary(bin);
    command.args(ACP_LAUNCH_ARGS).args(extra_args);
    command
}

async fn spawn_acp(bin: &str, workspace: &Path, extra_args: &[&str]) -> Result<SpawnedAcp, String> {
    let mut command = acp_command(bin, extra_args);
    spawn_piped_acp(&mut command, bin, workspace)
}

/// Whether session/new|resume already reports bypass: older CLIs name it
/// `bypassPermissions`, 1.1.78/1.1.79 report the internal `yolo` id.
fn bypass_mode_active(session_result: &Value) -> bool {
    matches!(
        session_result
            .pointer("/modes/currentModeId")
            .and_then(Value::as_str),
        Some("bypassPermissions" | "yolo")
    )
}

/// The CLI stays resident after the response (ACP is a session protocol);
/// every exit path tears the tree down so no run orphans a qodercli.
pub(crate) async fn teardown(child: &mut Child) {
    if let Some(pid) = child.id() {
        super::kill_process_group(pid);
    }
    let _ = child.kill().await;
    let _ = timeout(POST_TERMINAL_DRAIN, child.wait()).await;
}

// ==================== turn driver ====================

/// Per-turn projection state.
#[derive(Default)]
struct TurnView {
    /// [Error]-prefixed chunks held back from the text stream; they become
    /// the terminal error message when the turn fails.
    pending_error_chunks: Vec<String>,
    last_usage: Option<Value>,
    /// toolCallId → tool name from tool_call starts, so the matching
    /// tool_call_update patch can find the row it belongs to.
    tool_names: HashMap<String, String>,
}

/// Drive one send as a qoder ACP turn. Mirrors run_host_turn's settle
/// contract: dispatch events until a terminal done/error, then drain this
/// run's registry entries. Transport/rpc failures surface as
/// EngineEvent::Error — except on interrupt, which commits partial output
/// as a normal turn end (the same contract as the SIGKILL'd process path).
pub(crate) async fn run_acp_turn(
    core: TurnCore,
    req: SendRequest,
    bin: String,
    killed: Arc<AtomicBool>,
    virtual_pid: u32,
) {
    let mut state = TurnState::new(req.session_id.clone());
    let mut view = TurnView::default();
    let preassigned_session_id = req.session_id.clone();
    // Abort-safe backstop: the by-name removals below only run when the task
    // finishes normally. An abort or a panic would otherwise leave this run's
    // keys pinning a concurrency slot until app exit.
    let _registry_guard =
        VirtualRunGuard::new(Arc::clone(&core.registry), core.run_id.clone(), virtual_pid);
    let result = turn_inner(&core, &mut state, &mut view, &req, &bin, &killed).await;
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
    core.registry.remove_if_pid(&core.run_id, virtual_pid);
    // Clean up both the native session id (if the engine reported one) and
    // the preassigned session id (if we resumed an existing conversation).
    // A resumed session was keyed at spawn under req.session_id, so we must
    // remove that alias even if the native id differs or never arrived.
    if let Some(session_id) = state.native_session_id.clone() {
        core.registry.remove_if_pid(&session_id, virtual_pid);
    }
    if let Some(session_id) = preassigned_session_id {
        core.registry.remove_if_pid(&session_id, virtual_pid);
    }
    core.sink.flush();
}

async fn turn_inner(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    req: &SendRequest,
    bin: &str,
    killed: &Arc<AtomicBool>,
) -> Result<(), String> {
    if super::qoder::is_qoder_ide_launcher_bin(bin) {
        return Err(
            "qoderBin must point to qodercli, not the Qoder IDE launcher (`qoder`)".to_string(),
        );
    }
    let mut command = acp_command(bin, &[]);
    let requested_model = req.model.as_deref().map(str::trim);
    if cfg!(windows)
        && command.as_std().get_program() == "cmd"
        && requested_model.is_some_and(|model| !is_batch_model_id(model))
    {
        return Err(UNSUPPORTED_MODEL_ID.to_string());
    }
    command
        .args(model_launch_args(requested_model))
        .args(effort_launch_args(req.effort.as_deref()));
    // Stopped before this task got to run: start nothing.
    super::ensure_not_stopped(killed)?;
    let mut spawned = spawn_piped_acp(&mut command, bin, &req.workspace)?;
    spawned.acp.qoder_login = QoderLoginWatch::Watching;
    let result = handshake_and_prompt(&mut spawned.acp, core, state, view, req, killed).await;
    teardown(&mut spawned.child).await;
    match result {
        Ok(()) => Ok(()),
        Err(error) => Err(terminal_message(error, view, &spawned.stderr_buf)),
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
    acp.request(
        "initialize",
        initialize_params(),
        RPC_HANDSHAKE_TIMEOUT,
        killed,
        None,
        &mut |_| {},
    )
    .await?;
    let cwd = req.workspace.to_string_lossy().to_string();
    let session_result = match req.session_id.as_deref() {
        Some(session_id) => {
            acp.request(
                "session/resume",
                json!({ "cwd": cwd, "mcpServers": [], "sessionId": session_id }),
                SESSION_RESUME_TIMEOUT,
                killed,
                None,
                &mut |_| {},
            )
            .await?
        }
        None => {
            acp.request(
                "session/new",
                json!({ "cwd": cwd, "mcpServers": [] }),
                SESSION_NEW_TIMEOUT,
                killed,
                None,
                &mut |_| {},
            )
            .await?
        }
    };
    let session_id = extract_session_id(&session_result)
        .or_else(|| req.session_id.clone())
        .ok_or_else(|| "Qoder session handshake returned no sessionId".to_string())?;
    core.dispatch_event(state, EngineEvent::SessionId(session_id.clone()));

    let requested_model = req
        .model
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    validate_session_settings(
        &session_result,
        requested_model,
        normalized_effort(req.effort.as_deref()),
    )?;
    // Only switch when the startup flag did not take (folder trust or a
    // settings policy downgraded to default, or a CLI that ignores it); the
    // CLI's own error then surfaces instead of a silent non-bypass turn.
    if !bypass_mode_active(&session_result) {
        acp.request(
            "session/set_mode",
            json!({ "sessionId": session_id, "modeId": "bypassPermissions" }),
            SESSION_SETTINGS_TIMEOUT,
            killed,
            None,
            &mut |_| {},
        )
        .await?;
    }

    let prompt_blocks = assemble_prompt_blocks(&req.prompt, &req.images, &req.workspace)?;
    let result = acp
        .request(
            "session/prompt",
            json!({ "sessionId": session_id, "prompt": prompt_blocks }),
            PROMPT_TIMEOUT,
            killed,
            Some(&session_id),
            &mut |params| handle_session_update(core, state, view, params),
        )
        .await?;
    if let Some(usage) = result.get("usage").filter(|usage| !usage.is_null()) {
        view.last_usage = Some(attach_context_window(usage.clone()));
        core.dispatch_event(
            state,
            EngineEvent::Usage(attach_context_window(usage.clone())),
        );
    }
    Ok(())
}

/// One session/update notification projected to engine events.
fn handle_session_update(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    params: &Value,
) {
    match session_update_from_notification(params) {
        QoderSessionUpdate::AgentMessageChunk { text } => {
            if is_error_prefixed_text(&text) {
                view.pending_error_chunks.push(text);
                return;
            }
            core.dispatch_event(state, EngineEvent::Delta(text));
        }
        QoderSessionUpdate::AgentThoughtChunk { text } => {
            core.dispatch_event(state, EngineEvent::Thinking(text));
        }
        QoderSessionUpdate::ToolStarted {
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
        QoderSessionUpdate::ToolCompleted {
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
            let result = tool_completed_result(output, error, failed);
            core.dispatch_event(
                state,
                super::tool_result_patch_with_id(name, Some(&result), Some(&tool_id)),
            );
        }
        QoderSessionUpdate::Ignore => {}
    }
}

/// Terminal message precedence (reference-proven): held-back [Error] chunks
/// → the rpc error's message part → the stderr tail → the raw error.
fn terminal_message(raw: String, view: &TurnView, stderr_buf: &Arc<Mutex<String>>) -> String {
    if !view.pending_error_chunks.is_empty() {
        return view.pending_error_chunks.join("\n");
    }
    let parsed = parse_rpc_error_message(&raw);
    if !parsed.trim().is_empty() {
        return parsed;
    }
    let stderr_tail = stderr_buf
        .lock()
        .map(|tail| tail.trim().to_string())
        .unwrap_or_default();
    if !stderr_tail.is_empty() {
        stderr_tail
    } else {
        raw
    }
}

// ==================== model catalog probe ====================

/// One availableModels entry from the session/new result.
pub(crate) struct QoderModelEntry {
    pub id: String,
    pub name: Option<String>,
    pub is_default: bool,
}

pub(crate) fn parse_models_from_session_new(result: &Value) -> Vec<QoderModelEntry> {
    let models_node = result.get("models").unwrap_or(result);
    let current = models_node
        .get("currentModelId")
        .or_else(|| models_node.get("current_model_id"))
        .and_then(Value::as_str);
    let mut models: Vec<QoderModelEntry> = models_node
        .get("availableModels")
        .or_else(|| models_node.get("available_models"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let id = entry
                .get("modelId")
                .or_else(|| entry.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())?
                .to_string();
            let name = entry
                .get("name")
                .or_else(|| entry.get("displayName"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty() && *name != id)
                .map(str::to_string);
            let is_default = current == Some(id.as_str());
            Some(QoderModelEntry {
                id,
                name,
                is_default,
            })
        })
        .collect();
    if current.is_none() {
        if let Some(first) = models.first_mut() {
            first.is_default = true;
        }
    }
    models
}

/// Live ACP model catalog via a throwaway `qodercli --acp` handshake in the
/// temp dir (session/new scans the cwd — a real workspace could take 90s).
/// On-demand only (the model picker); failures degrade to an error so the
/// frontend keeps whatever catalog it already has.
pub(crate) async fn probe_models(bin: &str) -> Result<Vec<QoderModelEntry>, String> {
    if super::qoder::is_qoder_ide_launcher_bin(bin) {
        return Err(
            "qoderBin must point to qodercli, not the Qoder IDE launcher (`qoder`)".to_string(),
        );
    }
    let cwd = std::env::temp_dir();
    let killed = AtomicBool::new(false);
    let result = timeout(MODEL_PROBE_TOTAL, async {
        let mut spawned = spawn_acp(bin, &cwd, &MODEL_PROBE_MCP_ARGS).await?;
        let cwd_string = cwd.to_string_lossy().to_string();
        let result = async {
            spawned
                .acp
                .request(
                    "initialize",
                    initialize_params(),
                    RPC_HANDSHAKE_TIMEOUT,
                    &killed,
                    None,
                    &mut |_| {},
                )
                .await?;
            spawned
                .acp
                .request(
                    "session/new",
                    json!({ "cwd": cwd_string, "mcpServers": [] }),
                    MODEL_PROBE_TIMEOUT,
                    &killed,
                    None,
                    &mut |_| {},
                )
                .await
        }
        .await;
        teardown(&mut spawned.child).await;
        result
    })
    .await
    .map_err(|_| "Qoder 模型目录探测超时".to_string())??;
    Ok(parse_models_from_session_new(&result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_response_notification_and_agent_request() {
        let response = json!({"jsonrpc":"2.0","id":1,"result":{"ok":true}});
        match parse_acp_line(&response) {
            AcpLine::Response { id, result, error } => {
                assert_eq!(id, json!(1));
                assert_eq!(result, Some(json!({"ok":true})));
                assert!(error.is_none());
            }
            _ => panic!("expected response"),
        }
        let notification = json!({
            "jsonrpc":"2.0",
            "method":"session/update",
            "params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hi"}}}
        });
        match parse_acp_line(&notification) {
            AcpLine::Notification { method, .. } => assert_eq!(method, "session/update"),
            _ => panic!("expected notification"),
        }
        // method + id = the agent is asking US (permission, fs).
        let request =
            json!({"jsonrpc":"2.0","id":9,"method":"session/request_permission","params":{}});
        match parse_acp_line(&request) {
            AcpLine::AgentRequest { id, method, .. } => {
                assert_eq!(id, json!(9));
                assert_eq!(method, "session/request_permission");
            }
            _ => panic!("expected agent request"),
        }
        // String ids key responses too.
        assert_eq!(jsonrpc_id_key(&json!("req-1")).as_deref(), Some("req-1"));
        assert_eq!(jsonrpc_id_key(&json!(7)).as_deref(), Some("7"));
        assert!(matches!(
            parse_acp_line(&json!({"hello":"world"})),
            AcpLine::Other
        ));
        assert!(matches!(
            parse_acp_line(&json!({"jsonrpc":"2.0"})),
            AcpLine::Other
        ));
        let error =
            json!({"jsonrpc":"2.0","id":2,"error":{"code":-32601,"message":"no such method"}});
        match parse_acp_line(&error) {
            AcpLine::Response {
                error: Some(error), ..
            } => {
                assert_eq!(error.code, -32601);
                assert_eq!(error.message, "no such method");
            }
            _ => panic!("expected error response"),
        }
    }

    #[test]
    fn maps_session_update_kinds() {
        let text =
            json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hello"}});
        assert_eq!(
            map_session_update(&text),
            QoderSessionUpdate::AgentMessageChunk {
                text: "hello".to_string()
            }
        );
        let thought = json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"thinking","thinking":"hmm"}});
        assert_eq!(
            map_session_update(&thought),
            QoderSessionUpdate::AgentThoughtChunk {
                text: "hmm".to_string()
            }
        );
        let tool = json!({"sessionUpdate":"tool_call","toolCallId":"call-1","title":"read","status":"pending","rawInput":{"path":"a.rs"}});
        assert_eq!(
            map_session_update(&tool),
            QoderSessionUpdate::ToolStarted {
                tool_id: "call-1".to_string(),
                tool_name: "read".to_string(),
                input: Some(json!({"path":"a.rs"})),
            }
        );
        // A completed snapshot carries the result instead of a start.
        let done = json!({"sessionUpdate":"tool_call","toolCallId":"call-1","title":"read","status":"completed","rawOutput":"ok"});
        assert_eq!(
            map_session_update(&done),
            QoderSessionUpdate::ToolCompleted {
                tool_id: "call-1".to_string(),
                tool_name: Some("read".to_string()),
                output: Some(json!("ok")),
                error: None,
                failed: false,
            }
        );
        let failed = json!({"sessionUpdate":"tool_call_update","toolCallId":"call-2","status":"failed","content":[{"type":"content","content":{"type":"text","text":"boom"}}]});
        assert_eq!(
            map_session_update(&failed),
            QoderSessionUpdate::ToolCompleted {
                tool_id: "call-2".to_string(),
                tool_name: None,
                output: Some(json!([{"type":"content","content":{"type":"text","text":"boom"}}])),
                error: Some("boom".to_string()),
                failed: true,
            }
        );
        // 仅带 status=failed 且无错误文本时，tool_call 与 tool_call_update 都必须保留 failed=true。
        let bare_update_fail =
            json!({"sessionUpdate":"tool_call_update","toolCallId":"call-2b","status":"failed"});
        assert_eq!(
            map_session_update(&bare_update_fail),
            QoderSessionUpdate::ToolCompleted {
                tool_id: "call-2b".to_string(),
                tool_name: None,
                output: None,
                error: None,
                failed: true,
            }
        );
        let bare_call_fail = json!({"sessionUpdate":"tool_call","toolCallId":"call-2c","name":"edit","status":"failed","rawInput":{"path":"a.md"}});
        assert_eq!(
            map_session_update(&bare_call_fail),
            QoderSessionUpdate::ToolCompleted {
                tool_id: "call-2c".to_string(),
                tool_name: Some("edit".to_string()),
                output: None,
                error: None,
                failed: true,
            }
        );
        // Concrete tool ids win over the human title: `_meta.<vendor>.toolName`
        // first (any vendor), then ACP `name`, then `title`, then `kind`.
        // Shared by every ACP driver (omp, grok, kimi, minimax, qoder).
        let named = json!({"sessionUpdate":"tool_call","toolCallId":"c3","name":"bash","title":"ls -la /secret","kind":"execute","status":"pending"});
        assert_eq!(extract_tool_name(&named).as_deref(), Some("bash"));
        let vendor = json!({"toolCallId":"c4","name":"bash","title":"ls","_meta":{"qoder":{"toolName":"Bash"}}});
        assert_eq!(extract_tool_name(&vendor).as_deref(), Some("Bash"));
        let other_vendor = json!({"toolCallId":"c5","title":"ls","_meta":{"acme":{"toolName":"shell"}}});
        assert_eq!(extract_tool_name(&other_vendor).as_deref(), Some("shell"));
        let titled = json!({"toolCallId":"c6","title":"read","kind":"read"});
        assert_eq!(extract_tool_name(&titled).as_deref(), Some("read"));
        let kind_only = json!({"toolCallId":"c7","kind":"edit"});
        assert_eq!(extract_tool_name(&kind_only).as_deref(), Some("edit"));
        // Updates without a usable id or text are ignored.
        assert_eq!(
            map_session_update(&json!({"sessionUpdate":"tool_call","status":"pending"})),
            QoderSessionUpdate::Ignore
        );
        assert_eq!(
            map_session_update(&json!({"sessionUpdate":"agent_message_chunk","content":{}})),
            QoderSessionUpdate::Ignore
        );
        // Notifications wrap the update under params.update.
        let wrapped =
            json!({"update":{"sessionUpdate":"agent_message_chunk","content":{"text":"wrapped"}}});
        assert_eq!(
            session_update_from_notification(&wrapped),
            QoderSessionUpdate::AgentMessageChunk {
                text: "wrapped".to_string()
            }
        );
    }

    #[test]
    fn error_prefixed_chunks_are_detected() {
        assert!(is_error_prefixed_text("[Error] Network attempt failed"));
        assert!(is_error_prefixed_text("  [Error] boom"));
        assert!(!is_error_prefixed_text("hello [Error] later"));
    }

    #[test]
    fn rpc_error_message_strips_the_code_prefix() {
        assert_eq!(parse_rpc_error_message("rpc:-32601:no method"), "no method");
        assert_eq!(parse_rpc_error_message("plain failure"), "plain failure");
    }

    #[test]
    fn permission_auto_answer_selects_first_allow_kind() {
        let params = json!({
            "options": [
                {"kind":"reject_once","optionId":"no"},
                {"kind":"allow_always","optionId":"yes"},
            ]
        });
        let answer = permission_auto_answer(&params).unwrap();
        assert_eq!(answer["outcome"]["optionId"], json!("yes"));
        assert!(permission_auto_answer(&json!({"options":[]})).is_err());
    }

    #[test]
    fn rpc_internal_error_retains_safe_details_instead_of_hiding_the_cause() {
        let response = json!({"jsonrpc":"2.0", "id":4, "error": {
            "code":-32603, "message":"Internal error", "data": {
                "details":"Unknown model alias: missing-model; api_key=sk-private\nprivate stack trace",
                "request": {"prompt":"private conversation"}
            }
        }});
        let AcpLine::Response {
            error: Some(error), ..
        } = parse_acp_line(&response)
        else {
            panic!("expected RPC error");
        };
        assert!(error.message.contains("Unknown model alias: missing-model"));
        assert!(!error.message.contains("sk-private"));
        assert!(!error.message.contains("private stack"));
        assert!(!error.message.contains("private conversation"));
    }

    #[test]
    fn fs_sandbox_rejects_escape() {
        let root = std::env::temp_dir().join(format!("qoder-fs-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let err = confine_path_to_workspace(&root, "/etc/passwd", false).expect_err("escape");
        assert!(err.contains("escapes workspace root"), "{err}");
        let nested = confine_path_to_workspace(&root, "sub/file.txt", true).unwrap();
        assert!(nested.starts_with(std::fs::canonicalize(&root).unwrap()));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn unknown_agent_request_returns_method_not_found() {
        let root = std::env::temp_dir();
        let response = answer_agent_request(&root, &json!(3), "totally/unknown", &json!({}));
        assert_eq!(response["error"]["code"], json!(JSONRPC_METHOD_NOT_FOUND));
    }

    #[test]
    fn parses_models_from_session_new() {
        let result = json!({
            "sessionId": "s-1",
            "models": {
                "currentModelId": "qoder-pro",
                "availableModels": [
                    {"modelId": "qoder-pro", "name": "Qoder Pro"},
                    {"modelId": "qoder-flash"},
                ],
            },
        });
        let models = parse_models_from_session_new(&result);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "qoder-pro");
        assert_eq!(models[0].name.as_deref(), Some("Qoder Pro"));
        assert!(models[0].is_default);
        assert!(!models[1].is_default);
        assert_eq!(models[1].name, None);
        // No current model: the first entry becomes the default.
        let result = json!({"models": {"availableModels": [{"modelId": "a"}]}});
        let models = parse_models_from_session_new(&result);
        assert!(models[0].is_default);
    }

    #[test]
    fn bypass_started_session_skips_set_mode() {
        // qodercli 1.1.78/1.1.79 report the internal "yolo" id for a session
        // started with --permission-mode bypass_permissions; set_mode on
        // that id fails with "unknown permission_mode: yolo".
        let started = json!({"sessionId": "s-1", "modes": {"currentModeId": "yolo"}});
        assert!(bypass_mode_active(&started));
        let legacy = json!({"modes": {"currentModeId": "bypassPermissions"}});
        assert!(bypass_mode_active(&legacy));
        // Trust/policy downgrade or a CLI that ignores the flag: switch.
        let downgraded = json!({"modes": {"currentModeId": "default"}});
        assert!(!bypass_mode_active(&downgraded));
        assert!(!bypass_mode_active(&json!({"sessionId": "s-1"})));
        assert_eq!(
            ACP_LAUNCH_ARGS,
            ["--acp", "--permission-mode", "bypass_permissions"]
        );
    }

    #[test]
    fn model_probe_disables_cli_mcp_servers() {
        let command = acp_command("qodercli", &MODEL_PROBE_MCP_ARGS);
        let args: Vec<&str> = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_str().unwrap())
            .collect();
        assert_eq!(
            args.as_slice(),
            [
                "--acp",
                "--permission-mode",
                "bypass_permissions",
                "--strict-mcp-config",
            ]
            .as_slice()
        );

        // Real turns keep the user's MCP servers; only the probe is strict.
        let command = acp_command("qodercli", &[]);
        let args: Vec<&str> = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_str().unwrap())
            .collect();
        assert_eq!(args.as_slice(), ACP_LAUNCH_ARGS.as_slice());
    }

    #[test]
    fn effort_launch_args_map_ui_levels_and_filter_unknown() {
        assert_eq!(
            effort_launch_args(Some("max")).as_slice(),
            ["--reasoning-effort", "max"].as_slice()
        );
        assert_eq!(
            effort_launch_args(Some("ultra")).as_slice(),
            ["--reasoning-effort", "max"].as_slice()
        );
        assert_eq!(
            effort_launch_args(Some(" HIGH ")).as_slice(),
            ["--reasoning-effort", "high"].as_slice()
        );
        assert_eq!(
            effort_launch_args(Some("xhigh")).as_slice(),
            ["--reasoning-effort", "xhigh"].as_slice()
        );
        assert_eq!(
            effort_launch_args(Some("off")).as_slice(),
            ["--reasoning-effort", "none"].as_slice()
        );
        assert_eq!(
            effort_launch_args(Some("disabled")).as_slice(),
            ["--reasoning-effort", "none"].as_slice()
        );
        assert!(effort_launch_args(Some("bogus")).is_empty());
        assert!(effort_launch_args(Some("  ")).is_empty());
        assert!(effort_launch_args(None).is_empty());

        let command = acp_command("qodercli", &effort_launch_args(Some("ultra")));
        let args: Vec<&str> = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_str().unwrap())
            .collect();
        assert_eq!(
            args.as_slice(),
            [
                "--acp",
                "--permission-mode",
                "bypass_permissions",
                "--reasoning-effort",
                "max",
            ]
            .as_slice()
        );
    }

    #[test]
    fn model_launch_args_trim_and_skip_empty() {
        assert_eq!(
            model_launch_args(Some(" dfmodel ")).as_slice(),
            ["--model", "dfmodel"].as_slice()
        );
        assert!(model_launch_args(None).is_empty());
        assert!(model_launch_args(Some("  ")).is_empty());

        let mut args = model_launch_args(Some("dfmodel"));
        args.extend(effort_launch_args(Some("ultra")));
        assert_eq!(
            args.as_slice(),
            ["--model", "dfmodel", "--reasoning-effort", "max"].as_slice()
        );

        assert!(is_batch_model_id("cc-switch-deep-seek/deepseek-flash"));
        assert!(is_batch_model_id("6fb2d1df-fe3f-4b0c-ba36-0801eb301771"));
        for unsafe_id in [
            "provider/model&name",
            "%PATH%",
            "model!var",
            "bad\nmodel",
            "\"quoted\"",
        ] {
            assert!(!is_batch_model_id(unsafe_id), "{unsafe_id:?}");
        }
    }

    #[test]
    fn validate_session_settings_uses_the_cli_reported_config() {
        let result = json!({
            "models": {"currentModelId": "dfmodel"},
            "configOptions": [
                {"id": "model", "currentValue": "dfmodel"},
                {
                    "id": "reasoning_effort",
                    "currentValue": "max",
                    "options": [{"value": "high"}, {"value": "max"}]
                }
            ]
        });
        assert!(validate_session_settings(&result, Some("dfmodel"), Some("max")).is_ok());
        // auto lets the CLI choose a supported concrete level.
        assert!(validate_session_settings(&result, Some("dfmodel"), Some("auto")).is_ok());
        assert!(validate_session_settings(&result, None, None).is_ok());

        let error = validate_session_settings(&result, Some("dfmodel"), Some("low")).unwrap_err();
        assert!(error.contains("reasoning effort") && error.contains("low"));

        let error =
            validate_session_settings(&result, Some("other-model"), Some("max")).unwrap_err();
        assert!(error.contains("model") && error.contains("other-model"));

        // A CLI that started without the effort config (unsupported level)
        // must fail instead of silently running the model's default.
        let no_effort = json!({"models": {"currentModelId": "dfmodel"}});
        let error =
            validate_session_settings(&no_effort, Some("dfmodel"), Some("max")).unwrap_err();
        assert!(error.contains("reasoning effort"));

        let disabled = json!({
            "models": {"currentModelId": "dfmodel"},
            "configOptions": [{"id": "reasoning_effort", "currentValue": "none"}]
        });
        assert_eq!(normalized_effort(Some("disabled")), Some("none"));
        assert_eq!(normalized_effort(Some("off")), Some("none"));
        assert!(
            validate_session_settings(&disabled, None, normalized_effort(Some("disabled"))).is_ok()
        );
        assert!(validate_session_settings(&disabled, None, Some("none")).is_ok());
    }

    #[test]
    fn detects_oauth_prompt_lines() {
        assert!(is_oauth_prompt(
            "Authentication required for MCP Server: 'crowncad_mcp.' \
             Opening authentication page in your browser. Do you want to continue? [Y/n]: "
        ));
        assert!(is_oauth_prompt(
            r#"Do you want to continue? [Y/n]: {"jsonrpc":"2.0","id":1}"#
        ));
        assert!(!is_oauth_prompt(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#));
    }

    #[test]
    fn session_progress_is_limited_to_the_prompt_session() {
        let progress = AcpLine::Notification {
            method: "session/update".into(),
            params: json!({
                "sessionId": "s-1",
                "update": {"sessionUpdate": "user_message_chunk"}
            }),
        };
        assert!(is_session_progress(&progress, "s-1"));
        assert!(!is_session_progress(&progress, "s-2"));
        let unrelated = AcpLine::Notification {
            method: "session/update".into(),
            params: json!({
                "sessionId": "s-1",
                "update": {"sessionUpdate": "config_option_update"}
            }),
        };
        assert!(!is_session_progress(&unrelated, "s-1"));
    }

    /// session/prompt carries PROMPT_TIMEOUT for every ACP driver (qoder,
    /// grok/kimi, minimax, omp): a prompt silent past 30 minutes must still
    /// end on its own response, not "session/prompt timed out". The paused
    /// clock races the read loop's idle ticks forward; the 31 minutes start
    /// once the CLI has the request, because the loop's clock starts only
    /// after the write.
    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn a_prompt_silent_past_thirty_minutes_runs_to_its_own_response() {
        let directory =
            std::env::temp_dir().join(format!("ccgui-acp-long-prompt-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        let received = directory.join("received");
        let release = directory.join("release");
        let response = json!({ "jsonrpc": "2.0", "id": 1, "result": { "stopReason": "end_turn" } });
        let mut command = Command::new("sh");
        command.args([
            "-c",
            &format!(
                "read request; : > '{}'; while [ ! -e '{}' ]; do sleep 0.05; done; echo '{response}'; exec sleep 30",
                received.display(),
                release.display(),
            ),
        ]);
        let mut spawned = spawn_piped_acp(&mut command, "sh", &directory).unwrap();
        let killed = AtomicBool::new(false);
        let mut on_update = |_: &Value| {};
        let (result, silent_for) = tokio::join!(
            spawned.acp.request(
                "session/prompt",
                json!({ "sessionId": "s-1", "prompt": [] }),
                PROMPT_TIMEOUT,
                &killed,
                Some("s-1"),
                &mut on_update,
            ),
            async {
                while !received.exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                let quiet_since = Instant::now();
                tokio::time::sleep(Duration::from_secs(31 * 60)).await;
                std::fs::write(&release, b"").unwrap();
                quiet_since.elapsed()
            },
        );
        teardown(&mut spawned.child).await;
        let _ = std::fs::remove_dir_all(&directory);
        assert_eq!(result.unwrap(), json!({ "stopReason": "end_turn" }));
        assert!(silent_for >= Duration::from_secs(31 * 60), "{silent_for:?}");
    }

    /// Without a wall-clock cap, Stop is what ends a hung prompt: the loop
    /// sends session/cancel and, when the CLI never answers, still gives up
    /// after the settle window instead of waiting forever.
    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn stopping_a_hung_prompt_gives_up_after_the_settle_window() {
        let directory =
            std::env::temp_dir().join(format!("ccgui-acp-hung-prompt-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        let received = directory.join("received");
        let mut command = Command::new("sh");
        // The shell keeps stdout open (a hung CLI, not an exited one) while
        // cat records what the driver sends.
        command.args(["-c", &format!("cat > '{}'; exec sleep 30", received.display())]);
        let mut spawned = spawn_piped_acp(&mut command, "sh", &directory).unwrap();
        let killed = AtomicBool::new(false);
        let mut on_update = |_: &Value| {};
        // A broken settle window would spin forever; the outer bound turns
        // that into a failure (it costs nothing on the paused clock).
        let (result, stopped_at) = timeout(Duration::from_secs(40 * 60), async {
            tokio::join!(
                spawned.acp.request(
                    "session/prompt",
                    json!({ "sessionId": "s-1", "prompt": [] }),
                    PROMPT_TIMEOUT,
                    &killed,
                    Some("s-1"),
                    &mut on_update,
                ),
                async {
                    tokio::time::sleep(Duration::from_secs(31 * 60)).await;
                    killed.store(true, Ordering::SeqCst);
                    Instant::now()
                },
            )
        })
        .await
        .expect("Stop must end a hung prompt");
        let settled_in = stopped_at.elapsed();
        let sent = recorded(&received, "\"session/cancel\"");
        teardown(&mut spawned.child).await;
        let _ = std::fs::remove_dir_all(&directory);
        assert_eq!(result.unwrap_err(), CANCELLED);
        assert!(
            settled_in <= CANCEL_SETTLE_TIMEOUT + KILL_POLL * 2,
            "{settled_in:?}"
        );
        assert!(sent.contains("\"session/cancel\""), "{sent}");
    }

    /// A CLI prompt printed without a newline (qodercli's MCP OAuth
    /// "[Y/n]:") glues the JSON-RPC reply onto its line; the reply must still
    /// settle the request instead of being dropped until the timeout.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_reply_glued_to_a_cli_prompt_still_settles_the_request() {
        let directory =
            std::env::temp_dir().join(format!("ccgui-acp-glued-reply-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        let response = json!({ "jsonrpc": "2.0", "id": 1, "result": { "ok": true } });
        let mut command = Command::new("sh");
        command.args([
            "-c",
            &format!(
                "read request; printf 'Do you want to continue? [Y/n]: '; echo '{response}'; exec sleep 30"
            ),
        ]);
        let mut spawned = spawn_piped_acp(&mut command, "sh", &directory).unwrap();
        let killed = AtomicBool::new(false);
        let result = spawned
            .acp
            .request(
                "session/new",
                json!({ "cwd": "/tmp", "mcpServers": [] }),
                Duration::from_secs(5),
                &killed,
                None,
                &mut |_| {},
            )
            .await;
        teardown(&mut spawned.child).await;
        let _ = std::fs::remove_dir_all(&directory);
        assert_eq!(result.unwrap(), json!({ "ok": true }));
    }

    #[cfg(unix)]
    fn fake_acp(script: &str) -> SpawnedAcp {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        let mut spawned = spawn_piped_acp(&mut command, "sh", &std::env::temp_dir()).unwrap();
        spawned.acp.oauth_login_timeout = Duration::from_millis(50);
        spawned
    }

    #[cfg(unix)]
    async fn fake_prompt(spawned: &mut SpawnedAcp) -> Result<Value, String> {
        let result = timeout(
            Duration::from_secs(5),
            spawned.acp.request(
                "session/prompt",
                json!({ "sessionId": "s-1", "prompt": [] }),
                PROMPT_TIMEOUT,
                &AtomicBool::new(false),
                Some("s-1"),
                &mut |_| {},
            ),
        )
        .await;
        teardown(&mut spawned.child).await;
        result.expect("the fake CLI should finish or reach the login deadline")
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn oauth_prompt_without_progress_ends_with_login_guidance() {
        let mut spawned =
            fake_acp("read request; printf 'Do you want to continue? [Y/n]: '; exec sleep 30");
        spawned.acp.qoder_login = QoderLoginWatch::Watching;
        assert_eq!(
            fake_prompt(&mut spawned).await.unwrap_err(),
            OAUTH_LOGIN_TIMEOUT_MESSAGE
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn oauth_prompt_seen_during_session_setup_bounds_the_first_prompt() {
        let session = json!({"jsonrpc": "2.0", "id": 1, "result": {"sessionId": "s-1"}});
        let mut spawned = fake_acp(&format!(
            "read request; printf 'Do you want to continue? [Y/n]: '; echo '{session}'; exec sleep 30"
        ));
        spawned.acp.qoder_login = QoderLoginWatch::Watching;
        let setup = spawned
            .acp
            .request(
                "session/new",
                json!({ "cwd": "/tmp", "mcpServers": [] }),
                SESSION_NEW_TIMEOUT,
                &AtomicBool::new(false),
                None,
                &mut |_| {},
            )
            .await
            .unwrap();
        assert_eq!(setup["sessionId"], "s-1");
        assert_eq!(
            fake_prompt(&mut spawned).await.unwrap_err(),
            OAUTH_LOGIN_TIMEOUT_MESSAGE
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn oauth_prompt_after_progress_does_not_end_a_long_turn() {
        let progress = json!({
            "jsonrpc": "2.0", "method": "session/update",
            "params": {
                "sessionId": "s-1",
                "update": {"sessionUpdate": "agent_message_chunk", "content": {"text": "started"}}
            }
        });
        let done = json!({"jsonrpc": "2.0", "id": 1, "result": {"stopReason": "end_turn"}});
        let mut spawned = fake_acp(&format!(
            "read request; printf 'Do you want to continue? [Y/n]: '; echo '{progress}'; \
             echo 'Do you want to continue? [Y/n]'; sleep 0.5; echo '{done}'"
        ));
        spawned.acp.qoder_login = QoderLoginWatch::Watching;
        assert_eq!(
            fake_prompt(&mut spawned).await.unwrap()["stopReason"],
            "end_turn"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn other_acp_engines_ignore_qoder_login_banners() {
        let done = json!({"jsonrpc": "2.0", "id": 1, "result": {"stopReason": "end_turn"}});
        let mut spawned = fake_acp(&format!(
            "read request; echo 'Do you want to continue? [Y/n]'; sleep 0.5; echo '{done}'"
        ));
        assert_eq!(
            fake_prompt(&mut spawned).await.unwrap()["stopReason"],
            "end_turn"
        );
    }

    #[test]
    fn oauth_prompt_quoted_in_protocol_data_is_not_a_login_banner() {
        let mut watch = QoderLoginWatch::Watching;
        watch.observe_stdout(br#"{"text":"Do you want to continue? [Y/n]"}"#);
        assert!(watch == QoderLoginWatch::Watching);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn oauth_prompt_does_not_relabel_an_upstream_timeout() {
        let response = json!({
            "jsonrpc": "2.0", "id": 1,
            "error": {"code": -32603, "message": "upstream connection timed out"}
        });
        let mut spawned = fake_acp(&format!(
            "read request; printf 'Do you want to continue? [Y/n]: '; echo '{response}'"
        ));
        spawned.acp.qoder_login = QoderLoginWatch::Watching;
        let error = fake_prompt(&mut spawned).await.unwrap_err();
        assert!(error.contains("upstream connection timed out"), "{error}");
    }

    /// Paused time races past the child process, so wait on the wall clock
    /// for `cat` to record what the driver sent before tearing it down.
    #[cfg(unix)]
    fn recorded(path: &Path, needle: &str) -> String {
        for _ in 0..300 {
            let sent = std::fs::read_to_string(path).unwrap_or_default();
            if sent.contains(needle) {
                return sent;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        std::fs::read_to_string(path).unwrap_or_default()
    }

    #[test]
    fn tool_completed_result_keeps_the_failure_flag_on_raw_output() {
        // 1. 仅 status=failed、无 output 与错误文本 → 顶层仍有 isError: true
        assert_eq!(
            tool_completed_result(None, None, true),
            json!({ "isError": true })
        );
        // 2. output 为 null 且失败（有/无错误文本）→ 包裹为对象并保留错误文本
        assert_eq!(
            tool_completed_result(Some(Value::Null), None, true),
            json!({ "output": null, "isError": true })
        );
        assert_eq!(
            tool_completed_result(Some(Value::Null), Some("boom".to_string()), true),
            json!({ "output": null, "text": "boom", "isError": true })
        );
        assert_eq!(
            tool_completed_result(
                Some(json!({"stdout": "partial"})),
                Some("boom".into()),
                true
            ),
            json!({ "stdout": "partial", "isError": true, "text": "boom" })
        );
        // 3. output 为对象且失败：补顶层 isError 并保留 details；已有 isError: false 必须被覆盖
        let raw = json!({
            "content": [{ "type": "text", "text": "boom" }],
            "details": { "isError": true, "error": "boom" }
        });
        let settled = tool_completed_result(Some(raw.clone()), Some("boom".to_string()), true);
        assert_eq!(settled["isError"], json!(true));
        assert_eq!(settled["details"], raw["details"]);

        let false_flag = json!({ "isError": false, "details": { "path": "a.md" } });
        let overridden = tool_completed_result(Some(false_flag), None, true);
        assert_eq!(overridden["isError"], json!(true));
        assert_eq!(overridden["details"], json!({ "path": "a.md" }));

        // 4. output 为字符串 / content 数组且失败 → 顶层 isError: true 且保留原始输出
        let str_fail = tool_completed_result(
            Some(json!("disk full")),
            Some("disk full".to_string()),
            true,
        );
        assert_eq!(str_fail, json!({ "isError": true, "output": "disk full" }));

        let blocks = json!([{ "type": "content", "content": { "type": "text", "text": "boom" } }]);
        let arr_fail = tool_completed_result(Some(blocks.clone()), Some("boom".to_string()), true);
        assert_eq!(arr_fail["isError"], json!(true));
        assert_eq!(arr_fail["text"], json!("boom"));
        assert_eq!(arr_fail["output"], blocks);

        // 5. 成功对照：对象、字符串、数组、null 均原样透传，不打失败标记
        let ok_obj = json!({ "isError": false, "details": { "path": "a.md", "diff": "-a\n+b" } });
        assert_eq!(
            tool_completed_result(Some(ok_obj.clone()), None, false),
            ok_obj
        );
        assert_eq!(
            tool_completed_result(Some(json!("ok")), None, false),
            json!("ok")
        );
        assert_eq!(
            tool_completed_result(Some(blocks.clone()), None, false),
            blocks
        );
        assert_eq!(tool_completed_result(None, None, false), Value::Null);
    }
}
