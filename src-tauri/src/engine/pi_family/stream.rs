use super::*;

use super::questions::parse_ui_request;
use super::sidecar::served_model_from_sidecar;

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

pub(super) fn parse_pi_family_line_for_engine(
    id: &str,
    sidecar: Option<&std::path::Path>,
    line: &str,
    out: &mut Vec<EngineEvent>,
) {
    // Avoid a second JSON parse for normal OMP stream frames; only compact
    // responses need the OMP-specific terminal mapping below.
    if id == "omp"
        && line.contains("\"command\"")
        && line.contains("\"compact\"")
        && parse_omp_compact_response(line, out)
    {
        return;
    }
    parse_pi_family_line_with_sidecar(line, out, sidecar);
}

fn parse_omp_compact_response(line: &str, out: &mut Vec<EngineEvent>) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return false;
    };
    if value.get("type").and_then(Value::as_str) != Some("response")
        || value.get("command").and_then(Value::as_str) != Some("compact")
    {
        return false;
    }

    if value.get("success").and_then(Value::as_bool) == Some(true) {
        out.push(EngineEvent::Done {
            session_id: None,
            usage: None,
        });
    } else {
        let error = value
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("未知错误");
        out.push(EngineEvent::Error(format!("omp 压缩失败:{error}")));
    }
    true
}

#[cfg(test)]
/// Shared NDJSON parser for pi and omp (`--mode json`).
pub(super) fn parse_pi_family_line(line: &str, out: &mut Vec<EngineEvent>) {
    parse_pi_family_line_with_sidecar(line, out, None);
}

pub(super) fn parse_pi_family_line_with_sidecar(
    line: &str,
    out: &mut Vec<EngineEvent>,
    sidecar: Option<&std::path::Path>,
) {
    // Stream updates can include the entire growing message twice (message
    // and assistantMessageEvent.partial). Skip those snapshots without
    // allocating a JSON object tree for every token.
    #[derive(serde::Deserialize)]
    struct Envelope {
        #[serde(rename = "type")]
        kind: String,
        #[serde(rename = "assistantMessageEvent")]
        event: Option<Delta>,
    }
    #[derive(serde::Deserialize)]
    struct Delta {
        #[serde(rename = "type")]
        kind: String,
        delta: Option<String>,
    }
    let Ok(envelope) = serde_json::from_str::<Envelope>(line) else {
        return;
    };
    if envelope.kind == "message_update" {
        if let Some(delta) = envelope.event {
            if let Some(text) = delta.delta.filter(|text| !text.is_empty()) {
                match delta.kind.as_str() {
                    "text_delta" => out.push(EngineEvent::Delta(text)),
                    "thinking_delta" => out.push(EngineEvent::Thinking(text)),
                    _ => {}
                }
            }
        }
        return;
    }
    let event_type = envelope.kind.as_str();
    if !matches!(
        event_type,
        "session"
            | "tool_execution_start"
            | "tool_execution_end"
            | "message_end"
            | "message_start"
            | "turn_end"
            | "agent_end"
            | "auto_retry_start"
            | "auto_retry_end"
            | "auto_compaction_start"
            | "auto_compaction_end"
            | "agent_settled"
            | "response"
            | "extension_ui_request"
            | "rpc_frame_error"
            | "thinking_level_changed"
    ) {
        return;
    }
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return;
    };

    project_event(event_type, &value, out, sidecar);
}

fn project_event(
    event_type: &str,
    value: &Value,
    out: &mut Vec<EngineEvent>,
    sidecar: Option<&std::path::Path>,
) {
    match event_type {
        // Response stream opens: reader.rs starts the genMs window here so
        // TTFT and tool-argument decoding are counted, not just text deltas.
        "message_start" => out.push(EngineEvent::Generation { active: true }),
        "session" => {
            push_session_id(value, "id", out);
        }

        "thinking_level_changed" => thinking_level(value, out),
        "response" => command_response(value, out),
        // v1 超大帧被截断或服务端分帧失败:内容有损,但至少让用户知道。
        "rpc_frame_error" => {
            out.push(EngineEvent::Warn(
                "omp 协议帧错误,部分输出可能被截断".to_string(),
            ));
        }
        "extension_ui_request" => parse_ui_request(value, out),
        // pi 的完全落定(omp 不发这个帧,真发了也被单调落定守卫丢弃)。
        "agent_settled" => out.push(EngineEvent::AgentSettled),
        "tool_execution_start" => {
            let name = value
                .get("toolName")
                .and_then(Value::as_str)
                .unwrap_or("tool");
            let intent = value.get("intent").and_then(Value::as_str);
            out.push(crate::engine::tool_call_message_with_id(
                tool_label(name, intent),
                value.get("args"),
                value.get("toolCallId").and_then(Value::as_str),
            ));
        }

        "tool_execution_end" => tool_result(value, out),
        "message_end" => message_end(value, out, sidecar),
        "auto_compaction_start" => {
            // Forwarded by rpc-ui (omp) only — pi's rpc whitelist carries
            // just the end event, which harmlessly clears a never-shown
            // indicator.
            out.push(EngineEvent::Compaction {
                active: true,
                reason: value
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
            });
        }
        "auto_compaction_end" => {
            out.push(EngineEvent::Compaction {
                active: false,
                reason: None,
            });
        }

        "auto_retry_start" => retry_start(value, out),
        "auto_retry_end" => retry_end(value, out),
        "turn_end" | "agent_end" => attempt_end(event_type, value, out),
        _ => {}
    }
}

fn thinking_level(value: &Value, out: &mut Vec<EngineEvent>) {
    if let Some(level) = value.get("thinkingLevel").and_then(Value::as_str) {
        let trimmed = level.trim();
        if !trimmed.is_empty() {
            out.push(EngineEvent::Effort(trimmed.to_string()));
            // The session's effective level is the runtime's own
            // account of the level in force — auto-thinking can move
            // it away from the request, which is exactly what the
            // response check should surface.
            out.push(EngineEvent::Served {
                model: None,
                effort: Some(trimmed.to_string()),
            });
        }
    }
}

// omp rpc-ui 的命令响应:get_state 带回 sessionId(json 模式的
// session 头帧在 rpc 模式没有等价物);prompt 下发失败和 OMP compact
// 失败是致命的,其余命令失败仅告警。negotiate_protocol 失败 = 服务端
// 只讲 v1,大帧可能截断降级,但会话本身不受影响。
fn command_response(value: &Value, out: &mut Vec<EngineEvent>) {
    let command = value.get("command").and_then(Value::as_str).unwrap_or("");
    let success = value
        .get("success")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if success {
        if command == "get_state" {
            if let Some(id) = value
                .pointer("/data/sessionId")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
            {
                out.push(EngineEvent::SessionId(id.to_string()));
            }
        }
    } else {
        let error = value
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("未知错误");
        match command {
            "prompt" => out.push(EngineEvent::Error(format!("omp 任务下发失败:{error}"))),
            "negotiate_protocol" => {}
            _ => out.push(EngineEvent::Warn(format!(
                "omp 命令 {command} 失败:{error}"
            ))),
        }
    }
}

fn tool_result(value: &Value, out: &mut Vec<EngineEvent>) {
    let name = value.get("toolName").and_then(Value::as_str).unwrap_or("");
    // pi 只在事件顶层报告 isError（omp 在 result 里也带一份）；并进
    // result，前端才能把失败的编辑与成功区分开（不误报 file-changed）。
    let mut result = value.get("result").cloned();
    if value.get("isError").and_then(Value::as_bool) == Some(true) {
        result = Some(match result {
            Some(Value::Object(mut fields)) => {
                fields.insert("isError".into(), Value::Bool(true));
                Value::Object(fields)
            }
            Some(Value::String(text)) => serde_json::json!({"text":text,"isError":true}),
            content => serde_json::json!({"content":content,"isError":true}),
        });
    }
    out.push(crate::engine::tool_result_patch_with_id(
        name,
        result.as_ref(),
        value.get("toolCallId").and_then(Value::as_str),
    ));
}

fn message_end(value: &Value, out: &mut Vec<EngineEvent>, sidecar: Option<&std::path::Path>) {
    let reported_model = value
        .get("message")
        .and_then(|m| m.get("model"))
        .or_else(|| value.get("model"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let reported_effort = value
        .get("message")
        .and_then(|m| m.get("thinking_effort"))
        .or_else(|| value.get("thinking_effort"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(model) = reported_model.clone() {
        out.push(EngineEvent::Model(model));
    }
    if let Some(effort) = reported_effort.clone() {
        out.push(EngineEvent::Effort(effort));
    }
    // What actually served the turn, when the runtime can tell:
    // `upstreamModel` is the id recovered from the response itself
    // (thinking signature / router). When the runtime does not fill
    // it, the injected extension has already observed the provider's
    // own `model` field and appended it to this run's sidecar; match
    // it by the response id. `message.model` itself is only the
    // request record for OpenAI-compatible providers, so it is never
    // used as served evidence here.
    let response_id = value
        .get("message")
        .and_then(|m| {
            m.get("responseId")
                .or_else(|| m.get("response_id"))
                .or_else(|| m.get("id"))
        })
        .and_then(Value::as_str);
    let served_model = value
        .get("message")
        .and_then(|m| m.get("upstreamModel"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| served_model_from_sidecar(sidecar, response_id));
    if served_model.is_some() || reported_effort.is_some() {
        out.push(EngineEvent::Served {
            model: served_model,
            effort: reported_effort,
        });
    }
    if let Some(usage) = value
        .get("message")
        .and_then(|m| m.get("usage"))
        .filter(|u| !u.is_null())
    {
        out.push(EngineEvent::Usage(attach_context_window(usage.clone())));
    }
    // A failed model call can still retry. Only a terminal agent_end
    // (or process EOF) decides the run's outcome.
    if let Some(error) = nested_error_text(value, &["message"]) {
        out.push(EngineEvent::Warn(error));
    }
}

fn retry_start(value: &Value, out: &mut Vec<EngineEvent>) {
    // The CLI is backing off before re-issuing the request (provider
    // 5xx / stream-envelope failures). Live progress, not an error:
    // the run status line renders "重试中 x/y" and the next content
    // event clears it.
    out.push(EngineEvent::Retry {
        attempt: value.get("attempt").and_then(Value::as_u64).unwrap_or(0),
        max: value
            .get("maxAttempts")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        message: value
            .get("errorMessage")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("")
            .to_string(),
    });
}

fn retry_end(value: &Value, out: &mut Vec<EngineEvent>) {
    // A retry saga can hand off to compaction/continuation. Clear its
    // indicator, but leave run settlement to terminal agent_end/EOF.
    out.push(EngineEvent::Retry {
        attempt: 0,
        max: 0,
        message: String::new(),
    });
    if value.get("success").and_then(Value::as_bool) == Some(false) {
        let error = value
            .get("finalError")
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .unwrap_or("Automatic retry failed")
            .to_string();
        out.push(EngineEvent::AttemptEnd { error: Some(error) });
    }
}

fn attempt_end(event_type: &str, value: &Value, out: &mut Vec<EngineEvent>) {
    let error = attempt_error(value);
    // turn_end precedes the retry decision. OMP explicitly marks its
    // final agent_end; pi/older CLIs may emit agent_end BEFORE retry
    // and lack isTerminal, so their outcome remains provisional to EOF.
    if event_type == "agent_end"
        && value.get("isTerminal").and_then(Value::as_bool) == Some(true)
        && value.get("willRetry").and_then(Value::as_bool) != Some(true)
    {
        out.push(match error {
            Some(error) => EngineEvent::Error(error),
            None => EngineEvent::Done {
                session_id: None,
                usage: None,
            },
        });
    } else {
        out.push(EngineEvent::AttemptEnd { error });
    }
}

/// The final assistant result wins; earlier failed attempts may have recovered.
fn attempt_error(value: &Value) -> Option<String> {
    let message = value.get("message").or_else(|| {
        value
            .get("messages")?
            .as_array()?
            .iter()
            .rev()
            .find(|message| message.get("role").and_then(Value::as_str) == Some("assistant"))
    });
    nested_error_text(value, &["message"])
        .or_else(|| message.and_then(|message| nested_error_text(message, &[])))
        .or_else(|| {
            (message?.get("stopReason")?.as_str()? == "error")
                .then(|| "Model request failed".to_string())
        })
}
/// Find the first non-empty error text across the shapes omp emits:
/// `<prefix>.errorMessage`, top-level `errorMessage`, `error.message`, and
/// `<prefix>.error` when it is a plain string. Returns the
/// trimmed text; None when the event carries no error.
fn nested_error_text(value: &Value, prefix: &[&str]) -> Option<String> {
    let mut candidates: Vec<Option<&str>> = Vec::new();
    for pre in prefix {
        candidates.push(
            value
                .get(*pre)
                .and_then(|m| m.get("errorMessage"))
                .and_then(Value::as_str),
        );
    }
    candidates.push(value.get("errorMessage").and_then(Value::as_str));
    candidates.push(
        value
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str),
    );
    for pre in prefix {
        candidates.push(
            value
                .get(*pre)
                .and_then(|m| m.get("error"))
                .and_then(Value::as_str),
        );
    }
    candidates
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|text| !text.is_empty())
        .map(str::to_string)
}
