//! OpenCode server-session turn driver: one codemoss send = one turn on the
//! managed `opencode serve`.
//!
//! Wire (verified live against opencode 1.18.30/1.18.31):
//! - `POST /session` (resume reuses the stored ses_ id) →
//!   `GET /event` (SSE, global stream filtered by sessionID) must be live
//!   before `POST /session/:id/prompt_async` (204, fire-and-forget).
//! - The turn streams as `message.part.updated` / `message.part.delta`
//!   (text+reasoning), tool parts carry their state, `session.status`
//!   busy→idle settles the turn, `session.error` fails it.
//! - The built-in `question` tool parks server-side: `question.asked` →
//!   answer card → `POST /question/:requestID/reply {answers: string[][]}`
//!   (or `/reject`). `permission.asked` is auto-answered: "once" per
//!   ask, or "always" under bypass (approve matching asks for the rest
//!   of the session) — either way the old headless run never prompted,
//!   same net outcome; config denies never reach us.
//! - Interrupt sends `POST /session/:id/abort`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio::sync::mpsc;

use super::opencode_server::{self, ApiFlavor, OpencodeServerState, ServerHandle};
use super::{EngineEvent, SendRequest, TurnCore, TurnState};

/// The killed-flag poll cadence inside the select loop.
const KILL_POLL: Duration = Duration::from_millis(150);

/// Per-turn projection state for the SSE stream.
#[derive(Default)]
struct TurnView {
    /// (messageID, partID) → part type, so deltas route text vs reasoning
    /// (both delta on the part's `text` field; the type only arrives with
    /// `message.part.updated`).
    part_types: HashMap<(String, String), String>,
    /// Usage from the latest finished assistant message (Done snapshot).
    last_usage: Option<Value>,
    /// Latest emitted usage snapshot per assistant message. OpenCode can replay
    /// `message.updated`, and may also update token counts for the same message.
    usage_message_snapshots: HashMap<String, Value>,
    /// `"provider/model"` → effective context window, read once per turn from
    /// the server's merged config. opencode's usage payload carries only token
    /// counts, so the window has to be attached from here or the gauge falls
    /// back to its assumed 200k.
    context_windows: HashMap<String, u64>,
    /// Latest model seen on a v2 step; used to attach the context window to
    /// the step's token report.
    last_model: Option<(String, String)>,
    /// v2 tool call id → tool name, so the success/failure event can patch the
    /// row opened by `session.tool.input.started`.
    tool_names: HashMap<String, String>,
    turn_ended: bool,
    saw_content: bool,
}

/// Drive one send as a server turn. Mirrors `run_host_turn`'s settle
/// contract: dispatch events until a terminal done/error, settle parked
/// questions first, then drain this run's registry entries.
pub(crate) async fn run_server_turn(
    core: TurnCore,
    req: SendRequest,
    bin: String,
    server: Arc<OpencodeServerState>,
    killed: Arc<AtomicBool>,
    virtual_pid: u32,
) {
    run_server_turn_with_probe_port(
        core,
        req,
        bin,
        server,
        killed,
        virtual_pid,
        opencode_server::DEFAULT_PORT,
    )
    .await
}

/// `probe_port` 可注入:测试让驱动 adopt mock server,不必占用默认端口。
async fn run_server_turn_with_probe_port(
    core: TurnCore,
    req: SendRequest,
    bin: String,
    server: Arc<OpencodeServerState>,
    killed: Arc<AtomicBool>,
    virtual_pid: u32,
    probe_port: u16,
) {
    let mut state = TurnState::new(req.session_id.clone());
    let mut view = TurnView::default();
    let preassigned_session_id = req.session_id.clone();
    let result = turn_inner(
        &core, &mut state, &mut view, &req, &bin, &server, &killed, probe_port,
    )
    .await;
    // Pending questions die with the turn: settle their cards BEFORE any
    // terminal dispatch, or the monotonic saw_done/saw_error guard would drop
    // these and leave answerable cards pointing at a settled turn.
    for key in [
        state.native_session_id.clone(),
        Some(core.run_id.clone()),
        preassigned_session_id.clone(),
    ]
    .into_iter()
    .flatten()
    {
        for request_id in core.registry.take_questions(&key) {
            core.dispatch_event(&mut state, EngineEvent::QuestionSettled { request_id });
        }
    }
    if let Err(error) = result {
        core.dispatch_event(&mut state, EngineEvent::Error(error));
    }
    if !state.saw_done && !state.saw_error {
        // User-initiated stop commits the partial turn as done; an SSE drop
        // mid-turn without any content is an error (reported by turn_inner).
        let session_id = state.native_session_id.clone();
        let usage = if killed.load(Ordering::SeqCst) {
            None
        } else {
            view.last_usage.clone()
        };
        core.dispatch_event(&mut state, EngineEvent::Done { session_id, usage });
    }
    core.registry.remove_if_pid(&core.run_id, virtual_pid);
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
    server: &Arc<OpencodeServerState>,
    killed: &Arc<AtomicBool>,
    probe_port: u16,
) -> Result<(), String> {
    let server = opencode_server::ensure_server(server, bin, probe_port).await?;
    let directory = req.workspace.to_string_lossy().to_string();

    // The context gauge needs the model's window; opencode's usage payload
    // never carries one, so read the server's merged config once per turn and
    // attach it on each usage event (a probe failure just keeps the gauge's
    // own fallback — never fails the turn).
    view.context_windows = load_context_windows(&server, &directory).await;

    // Session continuity: resume the stored ses_ id, else create one. The
    // question tool only exists server-side, so the session must live on the
    // server even though the transcript renders here.
    let session_id = match req.session_id.as_deref() {
        Some(id) => {
            let id = id.to_string();
            prepare_session(&server, &directory, &id, req).await?;
            id
        }
        None => create_session(&server, &directory, req).await?,
    };
    core.dispatch_event(state, EngineEvent::SessionId(session_id.clone()));

    // The SSE stream must be live before the prompt, or a question asked at
    // the very top of the turn would park unnoticed. Spawning the reader is
    // not enough — wait for the subscription to actually connect (bounded:
    // a wedged stream must not stall sends, but the user hears about it).
    let (mut events, ready) = spawn_event_stream(&server, &directory, session_id.clone());
    let ready = tokio::time::timeout(Duration::from_secs(5), ready).await;
    if !matches!(ready, Ok(Ok(true))) {
        core.dispatch_event(
            state,
            EngineEvent::Warn("事件流未就绪，本轮中的提问请求可能无法显示".to_string()),
        );
    }
    prompt(&server, &directory, &session_id, req).await?;

    let mut kill_poll = tokio::time::interval(KILL_POLL);
    kill_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let permission_reply = permission_reply(server.api, req.permission.as_deref());
    loop {
        tokio::select! {
            frame = events.recv() => match frame {
                Some(value) => {
                    handle_server_event(core, state, view, &value, &server, &directory, permission_reply).await;
                    if view.turn_ended {
                        return Ok(());
                    }
                }
                // The server dropped the stream mid-turn: without it neither
                // content nor asks arrive. Done/error already seen settles
                // normally; anything else is a transport failure.
                None => {
                    if view.turn_ended || state.saw_done || state.saw_error {
                        return Ok(());
                    }
                    return Err("opencode 事件流中断,本轮结果未知".to_string());
                }
            },
            _ = kill_poll.tick() => {
                if killed.load(Ordering::SeqCst) {
                    let _ = interrupt_session(&server, &directory, &session_id).await;
                    return Ok(());
                }
            }
        }
    }
}

async fn interrupt_session(
    server: &ServerHandle,
    directory: &str,
    session_id: &str,
) -> Result<(), String> {
    let path = match server.api {
        ApiFlavor::V1 => format!("/session/{session_id}/abort"),
        ApiFlavor::V2 => format!("/api/session/{session_id}/interrupt"),
    };
    server.post(&path, directory, None).await
}

/// No interactive card exists to retry an automatic reply. Do not replay an
/// ambiguous approval. Abort the waiting execution and settle locally even
/// when the server also rejects the interrupt.
async fn fail_waiting_request(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    server: &ServerHandle,
    directory: &str,
    mut error: String,
) {
    if let Some(id) = &state.native_session_id {
        if let Err(interrupt) = interrupt_session(server, directory, id).await {
            error = format!("{error}; {interrupt}");
        }
    }
    view.turn_ended = true;
    core.dispatch_event(state, EngineEvent::Error(error));
}

/// OpenCode 2.x event projection. The v2 stream is typed per part
/// (`session.text.delta`, `session.tool.success`, …) instead of v1's generic
/// part snapshots, but the engine event surface is the same.
async fn handle_v2_event(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    value: &Value,
    server: &ServerHandle,
    directory: &str,
) {
    let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
    let data = value.get("data").cloned().unwrap_or(Value::Null);
    match kind {
        "session.text.delta" => {
            if let Some(delta) = data.get("delta").and_then(Value::as_str) {
                if !delta.is_empty() {
                    view.saw_content = true;
                    core.dispatch_event(state, EngineEvent::Delta(delta.to_string()));
                }
            }
        }
        "session.reasoning.delta" => {
            if let Some(delta) = data.get("delta").and_then(Value::as_str) {
                if !delta.is_empty() {
                    view.saw_content = true;
                    core.dispatch_event(state, EngineEvent::Thinking(delta.to_string()));
                }
            }
        }
        "session.tool.input.started" => {
            let Some(id) = data.get("id").and_then(Value::as_str) else {
                return;
            };
            let name = data.get("name").and_then(Value::as_str).unwrap_or("tool");
            view.tool_names.insert(id.to_string(), name.to_string());
            core.dispatch_event(
                state,
                super::tool_call_message_with_id(name, None, Some(id)),
            );
        }
        "session.tool.called" => {
            let Some(id) = data.get("id").and_then(Value::as_str) else {
                return;
            };
            let name = view
                .tool_names
                .get(id)
                .map(String::as_str)
                .unwrap_or("tool");
            core.dispatch_event(
                state,
                super::tool_call_patch_with_id(name, data.get("input"), Some(id)),
            );
        }
        "session.tool.success" => {
            let Some(id) = data.get("id").and_then(Value::as_str) else {
                return;
            };
            let name = view
                .tool_names
                .get(id)
                .map(String::as_str)
                .unwrap_or("tool");
            let result = v2_tool_result(&data, false);
            core.dispatch_event(
                state,
                super::tool_result_patch_with_id(name, Some(&result), Some(id)),
            );
        }
        "session.tool.failed" => {
            let Some(id) = data.get("id").and_then(Value::as_str) else {
                return;
            };
            let name = view
                .tool_names
                .get(id)
                .map(String::as_str)
                .unwrap_or("tool");
            let result = v2_tool_result(&data, true);
            core.dispatch_event(
                state,
                super::tool_result_patch_with_id(name, Some(&result), Some(id)),
            );
        }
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
            // Preserve each finished step as a usage boundary, even when
            // OpenCode omits its token report. The consumer uses the empty
            // report to mark timing/output pairs incomplete for this turn.
            let usage = data
                .get("tokens")
                .filter(|tokens| !tokens.is_null())
                .map(|tokens| attach_v2_context(v2_usage(tokens), view, &view.context_windows))
                .unwrap_or_else(|| json!({}));
            if !usage.as_object().is_some_and(serde_json::Map::is_empty) {
                view.last_usage = Some(usage.clone());
            }
            core.dispatch_event(state, EngineEvent::Usage(usage));
        }
        "session.step.failed" => {
            if let Some(message) = extract_error_message(&data) {
                core.dispatch_event(state, EngineEvent::Warn(message));
            }
        }
        "session.retry.scheduled" => {
            core.dispatch_event(
                state,
                EngineEvent::Retry {
                    attempt: data.get("attempt").and_then(Value::as_u64).unwrap_or(0),
                    max: 0,
                    message: extract_error_message(&data).unwrap_or_default(),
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
                extract_error_message(&data).unwrap_or_else(|| "opencode 会话错误".to_string());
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

fn v2_usage(tokens: &Value) -> Value {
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
    let cache_read = tokens
        .pointer("/cache/read")
        .filter(|value| value.is_number())
        .map(|value| count(Some(value)));
    let cache_write = tokens
        .pointer("/cache/write")
        .filter(|value| value.is_number())
        .map(|value| count(Some(value)));
    let mut usage = serde_json::Map::new();
    if tokens.get("input").is_some_and(Value::is_number) {
        usage.insert("input_tokens".into(), json!(input));
    }
    if tokens.get("output").is_some_and(Value::is_number) {
        usage.insert("output_tokens".into(), json!(output));
    }
    usage.insert("reasoning_tokens".into(), json!(reasoning));
    if let Some(cache_read) = cache_read {
        usage.insert("cache_read_input_tokens".into(), json!(cache_read));
    }
    if let Some(cache_write) = cache_write {
        usage.insert("cache_creation_input_tokens".into(), json!(cache_write));
    }
    usage.insert(
        "total_tokens".into(),
        json!(input + output + reasoning + cache_read.unwrap_or(0) + cache_write.unwrap_or(0)),
    );
    Value::Object(usage)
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

fn v2_tool_result(data: &Value, failed: bool) -> Value {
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

/// Effective model context windows from the server's merged config:
/// `provider.<pid>.models.<mid>.limit.context` → `"pid/mid"`. Best effort —
/// a missing/unreachable config just yields an empty map, and the gauge keeps
/// its own fallback.
async fn load_context_windows(server: &ServerHandle, directory: &str) -> HashMap<String, u64> {
    let response = match server.api {
        ApiFlavor::V1 => {
            server
                .get_json(
                    "/config",
                    &[("directory", directory)],
                    Duration::from_secs(10),
                )
                .await
        }
        ApiFlavor::V2 => {
            server
                .get_json(
                    "/api/config",
                    &[("location[directory]", directory)],
                    Duration::from_secs(10),
                )
                .await
        }
    };
    response
        .map(|config| parse_context_windows(&config))
        .unwrap_or_default()
}

/// Pull `provider.<pid>.models.<mid>.limit.context` into a `"pid/mid"` map.
fn parse_context_windows(config: &Value) -> HashMap<String, u64> {
    let mut windows = HashMap::new();
    // v1 returns one merged config object; v2 returns config documents from
    // lowest to highest priority, each carrying its own `info`.
    let mut configs = Vec::new();
    if let Some(array) = config.as_array() {
        for entry in array {
            configs.push(entry.get("info").unwrap_or(entry));
        }
    } else {
        configs.push(config);
    }
    for config in configs {
        merge_context_windows(config, &mut windows);
    }
    windows
}

fn merge_context_windows(config: &Value, windows: &mut HashMap<String, u64>) {
    // v1 calls the map `provider`; v2 config documents call it `providers`.
    for key in ["provider", "providers"] {
        let Some(providers) = config.get(key).and_then(Value::as_object) else {
            continue;
        };
        for (provider_id, provider) in providers {
            let Some(models) = provider.get("models").and_then(Value::as_object) else {
                continue;
            };
            for (model_id, model) in models {
                if let Some(context) = model.pointer("/limit/context").and_then(Value::as_u64) {
                    windows.insert(format!("{provider_id}/{model_id}"), context);
                }
            }
        }
    }
}

/// Attach the model's window to a usage payload when opencode didn't report
/// one, keyed as `model_context_window` — the field the rest of the app reads.
/// The provider/model come off the assistant message, so resumed sessions and
/// model switches both resolve correctly.
fn attach_context_window(mut usage: Value, info: &Value, windows: &HashMap<String, u64>) -> Value {
    if usage.get("model_context_window").is_some() {
        return usage;
    }
    let provider = info.get("providerID").and_then(Value::as_str).unwrap_or("");
    let model = info.get("modelID").and_then(Value::as_str).unwrap_or("");
    if provider.is_empty() || model.is_empty() {
        return usage;
    }
    if let Some(window) = windows.get(&format!("{provider}/{model}")) {
        if let Some(object) = usage.as_object_mut() {
            object.insert("model_context_window".to_string(), Value::from(*window));
        }
    }
    usage
}

fn model_ref(req: &SendRequest) -> Option<Value> {
    // GUI model selectors are `provider/model`; both API generations expect
    // the split (`modelID` in v1 prompt_async, `id` in v2 Model.Ref).
    let (provider, model) = req.model.as_deref()?.split_once('/')?;
    if provider.is_empty() || model.is_empty() {
        return None;
    }
    let mut value = json!({ "providerID": provider, "id": model });
    if let Some(effort) = req
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|effort| !effort.is_empty())
    {
        value["variant"] = json!(effort);
    }
    Some(value)
}

async fn create_session(
    server: &ServerHandle,
    directory: &str,
    req: &SendRequest,
) -> Result<String, String> {
    let title: String = req.prompt.trim().chars().take(40).collect();
    let (path, body) = match server.api {
        ApiFlavor::V1 => {
            let body = if title.is_empty() {
                json!({})
            } else {
                json!({ "title": title })
            };
            ("/session", body)
        }
        ApiFlavor::V2 => {
            let mut body = json!({ "location": { "directory": directory } });
            if !title.is_empty() {
                body["title"] = json!(title);
            }
            if let Some(model) = model_ref(req) {
                body["model"] = model;
            }
            body["agent"] = json!(session_agent(req.permission.as_deref()));
            ("/api/session", body)
        }
    };
    let created = server
        .post_json(path, directory, Some(body))
        .await
        .map_err(|e| format!("opencode 创建会话失败:{e}"))?;
    let created = if server.api == ApiFlavor::V2 {
        created.get("data").cloned().unwrap_or(created)
    } else {
        created
    };
    created
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| "opencode 创建会话未返回 id".to_string())
}

fn session_agent(permission: Option<&str>) -> &'static str {
    if permission == Some("plan") {
        "plan"
    } else {
        "build"
    }
}

/// v2 stores model/agent on the session; set them before every resumed turn so
/// switching out of plan mode is not ignored.
async fn prepare_session(
    server: &ServerHandle,
    directory: &str,
    session_id: &str,
    req: &SendRequest,
) -> Result<(), String> {
    if server.api != ApiFlavor::V2 {
        return Ok(());
    }
    if let Some(model) = model_ref(req) {
        server
            .post(
                &format!("/api/session/{session_id}/model"),
                directory,
                Some(json!({ "model": model })),
            )
            .await?;
    }
    server
        .post(
            &format!("/api/session/{session_id}/agent"),
            directory,
            Some(json!({ "agent": session_agent(req.permission.as_deref()) })),
        )
        .await?;
    Ok(())
}

async fn prompt(
    server: &ServerHandle,
    directory: &str,
    session_id: &str,
    req: &SendRequest,
) -> Result<(), String> {
    let body = match server.api {
        ApiFlavor::V1 => {
            let mut parts = vec![json!({ "type": "text", "text": req.prompt })];
            for raw in &req.images {
                let (mime, data) = super::images::load_image(raw, &req.workspace)?;
                parts.push(json!({
                    "type": "file",
                    "mime": mime,
                    "url": format!("data:{mime};base64,{data}"),
                }));
            }
            let mut body = json!({ "parts": parts });
            if let Some(model) = req.model.as_deref().and_then(|m| m.split_once('/')) {
                body["model"] = json!({ "providerID": model.0, "modelID": model.1 });
            }
            if req.permission.as_deref() == Some("plan") {
                body["agent"] = json!("plan");
            }
            if let Some(effort) = req
                .effort
                .as_deref()
                .map(str::trim)
                .filter(|e| !e.is_empty())
            {
                body["variant"] = json!(effort);
            }
            body
        }
        ApiFlavor::V2 => {
            let mut files = Vec::new();
            for raw in &req.images {
                let (mime, data) = super::images::load_image(raw, &req.workspace)?;
                files.push(json!({
                    "uri": format!("data:{mime};base64,{data}"),
                    "source": { "type": "inline" },
                }));
            }
            let mut body = json!({ "text": req.prompt });
            if !files.is_empty() {
                body["files"] = Value::Array(files);
            }
            body
        }
    };
    let path = match server.api {
        ApiFlavor::V1 => format!("/session/{session_id}/prompt_async"),
        ApiFlavor::V2 => format!("/api/session/{session_id}/prompt"),
    };
    server
        .post(&path, directory, Some(body))
        .await
        .map_err(|e| format!("opencode 任务下发失败:{e}"))
}

/// Spawn the global SSE reader (`GET /event`) and forward decoded frames for
/// this session only. The channel closes when the stream ends. The oneshot
/// reports whether the subscription connected, so the prompt can gate on it.
fn spawn_event_stream(
    server: &ServerHandle,
    directory: &str,
    session_id: String,
) -> (mpsc::Receiver<Value>, tokio::sync::oneshot::Receiver<bool>) {
    let (tx, rx) = mpsc::channel::<Value>(64);
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<bool>();
    let path = match server.api {
        ApiFlavor::V1 => "/event",
        ApiFlavor::V2 => "/api/event",
    }
    .to_string();
    let server = server.clone();
    let directory = directory.to_string();
    tokio::spawn(async move {
        let request = match server.stream_request(&path) {
            Ok(request) => {
                if server.api == ApiFlavor::V1 {
                    request.query(&[("directory", directory.as_str())])
                } else {
                    request
                }
            }
            Err(_) => {
                let _ = ready_tx.send(false);
                return;
            }
        };
        let response = tokio::select! {
            _ = tx.closed() => return,
            response = request.send() => response,
        };
        let Ok(response) = response else {
            let _ = ready_tx.send(false);
            return;
        };
        let _ = ready_tx.send(response.status().is_success());
        let mut buffer = Vec::new();
        let mut stream = response.bytes_stream();
        loop {
            let chunk = tokio::select! {
                _ = tx.closed() => return,
                chunk = stream.next() => chunk,
            };
            let Some(Ok(chunk)) = chunk else { break };
            // HTTP chunks can split a UTF-8 scalar or the blank line itself.
            // Inspect only the new bytes and decode complete SSE frames.
            for part in chunk.split_inclusive(|b| *b == b'\n') {
                buffer.extend_from_slice(part);
                if !sse_frame_complete(&buffer) {
                    continue;
                }
                for line in buffer.split(|b| *b == b'\n') {
                    let Some(data) = line.strip_prefix(b"data:") else {
                        continue;
                    };
                    let Ok(value) = serde_json::from_slice::<Value>(data) else {
                        continue;
                    };
                    // Only this turn's session: the global stream mixes every
                    // session on the server. Session-less frames (heartbeats,
                    // server.connected) never match and drop here.
                    let matches_session = event_session_id(&value) == Some(session_id.as_str());
                    if matches_session && tx.send(value).await.is_err() {
                        return;
                    }
                }
                buffer.clear();
            }
        }
    });
    (rx, ready_rx)
}

fn sse_frame_complete(buffer: &[u8]) -> bool {
    buffer.ends_with(b"\n\n") || buffer.ends_with(b"\r\n\r\n")
}

fn event_session_id(value: &Value) -> Option<&str> {
    value
        .pointer("/properties/sessionID")
        .or_else(|| value.pointer("/data/sessionID"))
        .or_else(|| value.pointer("/data/form/sessionID"))
        .and_then(Value::as_str)
}

/// On v1, bypass remembers approvals within the session. On v2, even bypass
/// must approve individual asks to avoid leaving a project-wide permission.
fn permission_reply(api: ApiFlavor, permission: Option<&str>) -> &'static str {
    if api == ApiFlavor::V1 && permission == Some("bypass") {
        "always"
    } else {
        "once"
    }
}

async fn reply_to_permission(
    server: &ServerHandle,
    directory: &str,
    value: &Value,
    reply: &str,
) -> Result<(), String> {
    let (field, body) = match server.api {
        ApiFlavor::V1 => ("properties", json!({ "reply": reply })),
        ApiFlavor::V2 => ("data", json!({ "decision": reply })),
    };
    let request_id = value[field]["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| "Missing permission request ID".to_string())?;
    let path = match server.api {
        ApiFlavor::V1 => format!("/permission/{request_id}/reply"),
        ApiFlavor::V2 => {
            let session_id = value[field]["sessionID"]
                .as_str()
                .ok_or_else(|| "Missing permission session ID".to_string())?;
            format!("/api/session/{session_id}/permission/{request_id}/reply")
        }
    };
    server.post(&path, directory, Some(body)).await
}

/// One server event for this session, projected to engine events.
async fn handle_server_event(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    value: &Value,
    server: &ServerHandle,
    directory: &str,
    permission_reply: &str,
) {
    let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
    if kind == "permission.asked" {
        let result = reply_to_permission(server, directory, value, permission_reply).await;
        if let Err(error) = result {
            let error = format!("CCGUI_OPENCODE_PERMISSION_REPLY_FAILED: {error}");
            fail_waiting_request(core, state, view, server, directory, error).await;
        }
        return;
    }
    if server.api == ApiFlavor::V2 {
        handle_v2_event(core, state, view, value, server, directory).await;
        return;
    }
    let properties = value.get("properties").cloned().unwrap_or(Value::Null);
    match kind {
        "message.part.updated" => {
            let part = properties.get("part").cloned().unwrap_or(Value::Null);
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
                handle_tool_part(core, state, &part);
            }
        }
        "message.part.delta" => {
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
                Some("reasoning") => {
                    core.dispatch_event(state, EngineEvent::Thinking(delta.to_string()))
                }
                // Unknown parts default to text: part.updated normally lands
                // before the first delta, and text is the common case.
                _ => core.dispatch_event(state, EngineEvent::Delta(delta.to_string())),
            }
        }
        "message.updated" => {
            let info = properties.get("info").cloned().unwrap_or(Value::Null);
            if info.get("role").and_then(Value::as_str) != Some("assistant") {
                return;
            }
            // Finished assistant messages carry the authoritative token usage.
            if let Some(tokens) = info.get("tokens").filter(|t| !t.is_null()) {
                let message_id = info.get("id").and_then(Value::as_str);
                let mut usage =
                    attach_context_window(v2_usage(tokens), &info, &view.context_windows);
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
                    view.last_usage = Some(usage.clone());
                    core.dispatch_event(state, EngineEvent::Usage(usage));
                }
            }
            // A model/API error embedded in the assistant message fails the
            // turn when nothing else recovers it.
            if let Some(message) = extract_error_message(&info) {
                core.dispatch_event(state, EngineEvent::Warn(message));
            }
        }
        "session.status" => {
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
        "session.error" => {
            let message = extract_error_message(&properties)
                .unwrap_or_else(|| "opencode 会话错误".to_string());
            view.turn_ended = true;
            core.dispatch_event(state, EngineEvent::Error(message));
        }
        "question.asked" => park_question(core, state, &properties, server, directory),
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
            core.dispatch_event(state, super::tool_result_patch(name, Some(&result)));
        }
        "running" | "pending" => {
            core.dispatch_event(
                state,
                super::tool_call_message(name, tool_state.get("input")),
            );
        }
        _ => {}
    }
}

/// Park a server-side question: surface the card and stash the answer
/// context (HTTP reply needs origin + requestId + the original questions for
/// answer ordering) under the same request id.
fn park_question(
    core: &TurnCore,
    state: &mut TurnState,
    properties: &Value,
    server: &ServerHandle,
    directory: &str,
) {
    let request_id = properties
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let questions = render_questions(properties);
    if request_id.is_empty() || questions.is_empty() {
        return;
    }
    core.dispatch_event(
        state,
        EngineEvent::Question {
            request_id: request_id.clone(),
            tool_use_id: None,
            input: json!({ "questions": questions }),
        },
    );
    // dispatch_event parked the render input; overwrite with the answer
    // context the answer command actually needs.
    if let Some(entry) = core.registry.get(&core.run_id) {
        if let Ok(mut parked) = entry.questions.lock() {
            let mut context = server.to_json();
            context["directory"] = json!(directory);
            context["requestId"] = properties.get("id").cloned().unwrap_or(Value::Null);
            context["request"] = properties.clone();
            parked.insert(request_id, json!({ "opencode": context }));
        }
    }
}

/// Park a v2 `form.created`: render its fields as a question card and stash
/// the original form for the answer command's keyboard/type-aware reply.
async fn park_form(
    core: &TurnCore,
    state: &mut TurnState,
    form: &Value,
    server: &ServerHandle,
    directory: &str,
) -> Result<(), String> {
    let session_id = form
        .get("sessionID")
        .and_then(Value::as_str)
        .ok_or_else(|| "opencode form is missing its session ID".to_string())?;
    let request_id = form
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let questions = form_questions(form);
    if request_id.is_empty() {
        return Err("opencode form is missing its request ID".to_string());
    }
    if questions.is_empty() {
        let path = format!("/api/session/{session_id}/form/{request_id}");
        return server.delete(&path, directory).await;
    }
    core.dispatch_event(
        state,
        EngineEvent::Question {
            request_id: request_id.clone(),
            tool_use_id: None,
            input: json!({ "questions": questions }),
        },
    );
    if let Some(entry) = core.registry.get(&core.run_id) {
        if let Ok(mut parked) = entry.questions.lock() {
            let mut context = server.to_json();
            context["directory"] = json!(directory);
            context["formId"] = json!(request_id);
            context["sessionID"] = json!(session_id);
            context["form"] = form.clone();
            parked.insert(request_id, json!({ "opencode": context }));
        }
    }
    Ok(())
}

fn form_question(field: &Value) -> String {
    let title = field.get("title").and_then(Value::as_str).unwrap_or("");
    let description = field
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !description.is_empty() {
        description.to_string()
    } else if !title.is_empty() {
        title.to_string()
    } else {
        field
            .get("key")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    }
}

fn form_questions(form: &Value) -> Vec<Value> {
    let Some(fields) = form.get("fields").and_then(Value::as_array) else {
        return Vec::new();
    };
    let form_title = form.get("title").and_then(Value::as_str).unwrap_or("提问");
    fields
        .iter()
        .filter(|field| field.get("hidden").and_then(Value::as_bool) != Some(true))
        .map(|field| {
            let field_type = field.get("type").and_then(Value::as_str).unwrap_or("string");
            let title = field.get("title").and_then(Value::as_str).unwrap_or("");
            let mut options: Vec<Value> = field
                .get("options")
                .and_then(Value::as_array)
                .map(|options| {
                    options
                        .iter()
                        .map(|option| {
                            json!({
                                "label": option.get("label").and_then(Value::as_str).unwrap_or(""),
                                "description": option.get("description").cloned().unwrap_or(Value::Null),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            if field_type == "boolean" {
                options = vec![json!({ "label": "true" }), json!({ "label": "false" })];
            }
            json!({
                "question": form_question(field),
                "answerKey": field.get("key"),
                "required": field.get("required").and_then(Value::as_bool).unwrap_or(false),
                "allowOther": field_type != "boolean",
                "header": if title.is_empty() { form_title } else { title },
                "multiSelect": field_type == "multiselect",
                "options": options,
            })
        })
        .collect()
}

/// Build the v2 `Form.Reply` body from the UI's answer map (protocol
/// field key → label(s) or free-form text), converting to the field's declared type.
pub(crate) fn form_reply_body(form: &Value, answers: &Value) -> Option<Value> {
    let fields = form.get("fields").and_then(Value::as_array)?;
    let map = answers.as_object()?;
    let mut answer = serde_json::Map::new();
    for field in fields {
        if field.get("hidden").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let Some(key) = field.get("key").and_then(Value::as_str) else {
            continue;
        };
        let Some(raw) = map.get(key) else {
            continue;
        };
        let field_type = field
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("string");
        let value = match field_type {
            "multiselect" => {
                let values: Vec<Value> = match raw {
                    Value::Array(items) => items
                        .iter()
                        .map(|item| json!(option_value(field, &answer_text(item))))
                        .collect(),
                    Value::String(text) => vec![json!(option_value(field, text))],
                    _ => Vec::new(),
                };
                Value::Array(values)
            }
            "boolean" => match raw {
                Value::Bool(value) => json!(value),
                Value::String(text) => json!(text.parse::<bool>().ok()?),
                _ => return None,
            },
            "integer" => {
                let text = answer_text(raw);
                json!(text.trim().parse::<i64>().ok()?)
            }
            "number" => {
                let text = answer_text(raw);
                json!(text.trim().parse::<f64>().ok()?)
            }
            _ => json!(option_value(field, &answer_text(raw))),
        };
        answer.insert(key.to_string(), value);
    }
    Some(json!({ "answer": Value::Object(answer) }))
}

/// The UI only carries option labels, but `Form.Reply` expects each option's
/// `value`. Free-form text (and a `custom` option) has no matching label and
/// passes through unchanged.
fn option_value(field: &Value, label: &str) -> String {
    field
        .get("options")
        .and_then(Value::as_array)
        .and_then(|options| {
            options.iter().find_map(|option| {
                let option_label = option.get("label").and_then(Value::as_str)?;
                if option_label != label {
                    return None;
                }
                option
                    .get("value")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| Some(label.to_string()))
            })
        })
        .unwrap_or_else(|| label.to_string())
}

fn answer_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Array(items) => items.first().map(answer_text).unwrap_or_default(),
        _ => String::new(),
    }
}

/// Project a `question.asked` payload onto the card spec: `multiple` →
/// `multiSelect`, options pass through. `custom` needs nothing — the card
/// always offers free-form input. The answer command re-derives answer keys
/// from the parked original through this same mapping.
fn render_questions(properties: &Value) -> Vec<Value> {
    let Some(questions) = properties.get("questions").and_then(Value::as_array) else {
        return Vec::new();
    };
    questions
        .iter()
        .map(|question| {
            json!({
                "question": question.get("question").and_then(Value::as_str).unwrap_or(""),
                "header": question.get("header").and_then(Value::as_str).unwrap_or("提问"),
                "multiSelect": question.get("multiple").and_then(Value::as_bool).unwrap_or(false),
                "options": question.get("options").cloned().unwrap_or_else(|| json!([])),
            })
        })
        .collect()
}

/// Build the `/question/:requestID/reply` body from the UI's answer map
/// (rendered question text → label(s) or free-form text): one string array
/// per question, in the original order; free text travels as its own entry
/// (opencode treats unknown labels as custom text).
/// `request` is the parked `question.asked` properties object.
pub(crate) fn reply_answers(request: &Value, answers: &Value) -> Option<Vec<Vec<String>>> {
    let rendered = render_questions(request);
    let questions = request.get("questions").and_then(Value::as_array)?;
    let map = answers.as_object()?;
    let mut out = Vec::new();
    for (index, _) in questions.iter().enumerate() {
        let key = rendered
            .get(index)
            .and_then(|r| r.get("question"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let selected: Vec<String> = match map.get(key) {
            Some(Value::Array(labels)) => labels
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
            Some(Value::String(text)) => vec![text.clone()],
            _ => Vec::new(),
        };
        out.push(selected);
    }
    Some(out)
}

/// Extract a readable message from an opencode error object
/// (`{name, data: {message}}` shapes, with string fallbacks).
fn extract_error_message(value: &Value) -> Option<String> {
    for pointer in ["/error/data/message", "/error/message", "/data/message"] {
        if let Some(text) = value.pointer(pointer).and_then(Value::as_str) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    value
        .get("error")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod stream_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn v1_message_updated_normalizes_nested_cache_and_preserves_missing_output() {
        use crate::event_sink::{Emit, EventSink};
        use std::sync::Mutex;

        #[derive(Default)]
        struct Sink(Mutex<Vec<Value>>);
        impl Emit for Sink {
            fn emit_json(&self, _: &str, raw: &str) {
                self.0
                    .lock()
                    .unwrap()
                    .extend(serde_json::from_str::<Vec<Value>>(raw).unwrap());
            }
        }
        let sink = Arc::new(Sink::default());
        let core = TurnCore {
            sink: EventSink::new(sink.clone()),
            registry: Arc::default(),
            engine_id: "opencode".into(),
            run_id: "test".into(),
            db: None,
            followup: None,
        };
        let server = ServerHandle::from_json(&json!({
            "origin":"http://127.0.0.1:1", "api":"v1"
        }))
        .unwrap();
        let mut state = TurnState::new(Some("ses_1".into()));
        let mut view = TurnView::default();
        for (index, tokens) in [
            json!({"input":40,"output":20,"cache":{"read":50,"write":10}}),
            json!({"input":40}),
            json!({"input":40,"output":0,"cache":{"read":0}}),
            json!({"output":20,"cache":{"read":50}}),
        ].into_iter().enumerate() {
            handle_server_event(
                &core,
                &mut state,
                &mut view,
                &json!({"type":"message.updated","properties":{"info":{
                    "id":format!("msg_{index}"),"role":"assistant","tokens":tokens
                }}}),
                &server,
                "",
                "once",
            )
            .await;
        }
        core.sink.flush();
        let events = sink.0.lock().unwrap();
        let usages = events
            .iter()
            .filter(|event| event["kind"] == "usage")
            .map(|event| &event["data"])
            .collect::<Vec<_>>();
        assert_eq!(usages.len(), 4);
        assert_eq!(usages[0]["input_tokens"], 40);
        assert_eq!(usages[0]["cache_read_input_tokens"], 50);
        assert_eq!(usages[0]["cache_creation_input_tokens"], 10);
        assert_eq!(usages[0]["total_tokens"], 120);
        assert!(usages[1].get("cache_read_input_tokens").is_none());
        assert!(usages[1].get("output_tokens").is_none());
        assert_eq!(usages[2]["cache_read_input_tokens"], 0);
        assert_eq!(usages[2]["output_tokens"], 0);
        assert!(usages[3].get("input_tokens").is_none());
        assert_eq!(view.last_usage.as_ref(), Some(usages[3]));
    }

    #[tokio::test]
    async fn v2_step_ended_without_tokens_emits_boundary_without_replacing_last_usage() {
        use crate::event_sink::{Emit, EventSink};
        use std::sync::Mutex;

        #[derive(Default)]
        struct Sink(Mutex<Vec<Value>>);
        impl Emit for Sink {
            fn emit_json(&self, _: &str, raw: &str) {
                self.0
                    .lock()
                    .unwrap()
                    .extend(serde_json::from_str::<Vec<Value>>(raw).unwrap());
            }
        }
        let sink = Arc::new(Sink::default());
        let core = TurnCore {
            sink: EventSink::new(sink.clone()),
            registry: Arc::default(),
            engine_id: "opencode".into(),
            run_id: "test".into(),
            db: None,
            followup: None,
        };
        let server =
            ServerHandle::from_json(&json!({"origin":"http://127.0.0.1:1","api":"v2"})).unwrap();
        let mut state = TurnState::new(Some("ses_1".into()));
        let mut view = TurnView::default();
        handle_server_event(
            &core,
            &mut state,
            &mut view,
            &json!({"type":"session.step.ended"}),
            &server,
            "",
            "once",
        )
        .await;
        handle_server_event(&core, &mut state, &mut view, &json!({"type":"session.step.ended","data":{"tokens":{"input":100,"output":30,"cache":{"read":10}}}}), &server, "", "once").await;
        core.sink.flush();
        let events = sink.0.lock().unwrap();
        let usages = events
            .iter()
            .filter(|event| event["kind"] == "usage")
            .collect::<Vec<_>>();
        assert_eq!(usages.len(), 2);
        assert_eq!(usages[0]["data"], json!({}));
        assert_eq!(usages[1]["data"]["output_tokens"], 30);
        assert_eq!(usages[1]["data"]["cache_read_input_tokens"], 10);
        assert_eq!(view.last_usage.as_ref(), Some(&usages[1]["data"]));
    }

    #[tokio::test]
    async fn v1_replayed_message_usage_is_deduplicated_by_message_id() {
        use crate::event_sink::{Emit, EventSink};
        use std::sync::Mutex;
        #[derive(Default)]
        struct Sink(Mutex<Vec<Value>>);
        impl Emit for Sink {
            fn emit_json(&self, _: &str, raw: &str) {
                self.0.lock().unwrap().extend(serde_json::from_str::<Vec<Value>>(raw).unwrap());
            }
        }
        let sink = Arc::new(Sink::default());
        let core = TurnCore { sink: EventSink::new(sink.clone()), registry: Arc::default(),
            engine_id: "opencode".into(), run_id: "test".into(), db: None, followup: None };
        let server = ServerHandle::from_json(&json!({"origin":"http://127.0.0.1:1","api":"v1"})).unwrap();
        let (mut state, mut view) = (TurnState::new(Some("ses_1".into())), TurnView::default());
        for (id, input) in [("msg_a", 50), ("msg_a", 50), ("msg_b", 63)] {
            handle_server_event(&core, &mut state, &mut view, &json!({"type":"message.updated","properties":{"info":{"id":id,"role":"assistant","tokens":{"input":input}}}}), &server, "", "once").await;
        }
        core.sink.flush();
        let events = sink.0.lock().unwrap();
        let usages = events.iter().filter(|event| event["kind"] == "usage").collect::<Vec<_>>();
        assert_eq!(usages.len(), 2);
        assert_eq!(usages[0]["data"]["input_tokens"], 50);
        assert_eq!(usages[1]["data"]["input_tokens"], 63);
    }

    #[tokio::test]
    async fn v1_updated_message_usage_replaces_earlier_snapshot() {
        use crate::event_sink::{Emit, EventSink};
        use std::sync::Mutex;
        #[derive(Default)]
        struct Sink(Mutex<Vec<Value>>);
        impl Emit for Sink {
            fn emit_json(&self, _: &str, raw: &str) {
                self.0.lock().unwrap().extend(serde_json::from_str::<Vec<Value>>(raw).unwrap());
            }
        }
        let sink = Arc::new(Sink::default());
        let core = TurnCore { sink: EventSink::new(sink.clone()), registry: Arc::default(),
            engine_id: "opencode".into(), run_id: "test".into(), db: None, followup: None };
        let server = ServerHandle::from_json(&json!({"origin":"http://127.0.0.1:1","api":"v1"})).unwrap();
        let (mut state, mut view) = (TurnState::new(Some("ses_1".into())), TurnView::default());
        for input in [50, 63] {
            handle_server_event(&core, &mut state, &mut view, &json!({"type":"message.updated","properties":{"info":{"id":"msg_a","role":"assistant","tokens":{"input":input}}}}), &server, "", "once").await;
        }
        core.sink.flush();
        let events = sink.0.lock().unwrap();
        let usages = events.iter().filter(|event| event["kind"] == "usage").collect::<Vec<_>>();
        assert_eq!(usages.len(), 2);
        assert_eq!(usages[0]["data"]["input_tokens"], 50);
        assert_eq!(usages[1]["data"]["input_tokens"], 63);
        assert_eq!(view.last_usage.as_ref(), Some(&usages[1]["data"]));
    }

    #[tokio::test]
    async fn v1_usage_reports_carry_the_assistant_message_id_as_usage_step_id() {
        use crate::event_sink::{Emit, EventSink};
        use std::sync::Mutex;
        #[derive(Default)]
        struct Sink(Mutex<Vec<Value>>);
        impl Emit for Sink {
            fn emit_json(&self, _: &str, raw: &str) {
                self.0.lock().unwrap().extend(serde_json::from_str::<Vec<Value>>(raw).unwrap());
            }
        }
        let sink = Arc::new(Sink::default());
        let core = TurnCore { sink: EventSink::new(sink.clone()), registry: Arc::default(),
            engine_id: "opencode".into(), run_id: "test".into(), db: None, followup: None };
        let server = ServerHandle::from_json(&json!({"origin":"http://127.0.0.1:1","api":"v1"})).unwrap();
        let (mut state, mut view) = (TurnState::new(Some("ses_1".into())), TurnView::default());
        for (id, input) in [("msg_a", 50), ("msg_a", 63), ("msg_b", 70)] {
            handle_server_event(&core, &mut state, &mut view, &json!({"type":"message.updated","properties":{"info":{"id":id,"role":"assistant","tokens":{"input":input}}}}), &server, "", "once").await;
        }
        core.sink.flush();
        let events = sink.0.lock().unwrap();
        let usages = events.iter().filter(|event| event["kind"] == "usage").collect::<Vec<_>>();
        assert_eq!(usages.len(), 3);
        assert_eq!(usages[0]["data"]["usage_step_id"], "msg_a");
        assert_eq!(usages[1]["data"]["usage_step_id"], "msg_a");
        assert_eq!(usages[1]["data"]["input_tokens"], 63);
        assert_eq!(usages[2]["data"]["usage_step_id"], "msg_b");
    }

    fn asked() -> Value {
        json!({
            "id": "que_1",
            "sessionID": "ses_1",
            "questions": [
                { "question": "部署到哪?", "header": "目标",
                  "options": [{ "label": "staging", "description": "预发" }, { "label": "prod" }] },
                { "question": "附带哪些组件?", "header": "组件", "multiple": true,
                  "options": [{ "label": "api" }, { "label": "web" }, { "label": "worker" }] },
                { "question": "备注?", "header": "自由", "options": [] },
            ],
        })
    }

    #[test]
    fn render_questions_maps_multiple_to_multiselect() {
        let rendered = render_questions(&asked());
        assert_eq!(rendered.len(), 3);
        assert_eq!(rendered[0]["header"], "目标");
        assert_eq!(rendered[0]["multiSelect"], false);
        assert_eq!(rendered[0]["options"][0]["description"], "预发");
        assert_eq!(rendered[1]["multiSelect"], true);
        assert_eq!(rendered[2]["options"], json!([]));
        // 缺 header 时兜底。
        assert_eq!(
            render_questions(&json!({ "questions": [{ "question": "x" }] }))[0]["header"],
            "提问"
        );
        assert_eq!(render_questions(&json!({})), Vec::<Value>::new());
    }

    #[test]
    fn reply_answers_orders_labels_and_free_text_per_question() {
        let answers = json!({
            "部署到哪?": "prod",
            "附带哪些组件?": ["api", "worker"],
            "备注?": "周三灰度",
        });
        let reply = reply_answers(&asked(), &answers).expect("reply");
        assert_eq!(
            reply,
            vec![
                vec!["prod".to_string()],
                vec!["api".to_string(), "worker".to_string()],
                vec!["周三灰度".to_string()],
            ]
        );
        // 未回答的问题回空数组,位置不动。
        let partial = reply_answers(&asked(), &json!({})).expect("reply");
        assert_eq!(partial, vec![Vec::<String>::new(), Vec::new(), Vec::new()]);
        // 畸形上下文不悄悄吞掉。
        assert!(reply_answers(&json!({}), &answers).is_none());
    }

    /// End-to-end against a mock `opencode serve` on the default port:
    /// health → session create → prompt_async → SSE (delta + question.asked)
    /// → HTTP reply → idle → Done. Proves the whole driver path without a
    /// live model.
    #[tokio::test]
    async fn serves_a_full_question_turn_against_a_mock_server() {
        use crate::engine::registry::ChildEntry;
        use crate::engine::ProcessRegistry;
        use crate::event_sink::{Emit, EventSink};
        use std::sync::Mutex as StdMutex;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        struct CollectingEmitter(StdMutex<Vec<String>>);
        impl Emit for CollectingEmitter {
            fn emit_json(&self, _name: &str, raw_json: &str) {
                self.0.lock().unwrap().push(raw_json.to_string());
            }
        }

        async fn respond_json(socket: &mut tokio::net::TcpStream, body: &str) {
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = socket.write_all(response.as_bytes()).await;
        }

        let (reply_seen_tx, mut reply_seen) = mpsc::channel::<String>(1);
        // The mock server: one connection at a time, scripted responses.
        // 非默认端口:不跟本机真实 opencode serve(4096)打架,驱动侧也用同
        // 一个探测端口 adopt 这个 mock。
        const MOCK_PORT: u16 = 4190;
        let listener = TcpListener::bind(("127.0.0.1", MOCK_PORT))
            .await
            .expect("mock server must bind its port");
        let server_task = tokio::spawn(async move {
            let mut sse_socket = None;
            loop {
                let (mut socket, _) = listener.accept().await.expect("accept");
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                // Read request line + headers (bodies are small; read per
                // content-length below).
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    if socket.read(&mut byte).await.unwrap_or(0) == 0 {
                        break;
                    }
                    head.push(byte[0]);
                    if head.len() > 16384 {
                        break;
                    }
                }
                let head = String::from_utf8_lossy(&head).to_string();
                let request_line = head.lines().next().unwrap_or("").to_string();
                // Header 名大小写不敏感:本机代理会重写为 Content-Length。
                let content_length: usize = head
                    .lines()
                    .find_map(|l| {
                        let (name, value) = l.split_once(':')?;
                        name.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                let mut body = vec![0u8; content_length];
                if content_length > 0 {
                    let _ = socket.read_exact(&mut body).await;
                }
                eprintln!("[mock] {request_line}");
                if request_line.starts_with("GET /global/health") {
                    respond_json(&mut socket, r#"{"healthy":true,"version":"mock"}"#).await;
                } else if request_line.starts_with("POST /session?") {
                    respond_json(&mut socket, r#"{"id":"ses_mock1","slug":"mock"}"#).await;
                } else if request_line.starts_with("GET /event") {
                    // Chunked SSE stream; keep the socket for scripted frames.
                    let _ = socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n",
                        )
                        .await;
                    sse_socket = Some(socket);
                } else if request_line.starts_with("POST /session/ses_mock1/prompt_async") {
                    let _ = socket
                        .write_all(b"HTTP/1.1 204 No Content\r\nconnection: close\r\n\r\n")
                        .await;
                    if let Some(sse) = sse_socket.as_mut() {
                        let frames = [
                            json!({"type":"message.part.updated","properties":{"sessionID":"ses_mock1","part":{"id":"p1","messageID":"m1","type":"text"}}}),
                            json!({"type":"message.part.delta","properties":{"sessionID":"ses_mock1","messageID":"m1","partID":"p1","field":"text","delta":"先问一个问题"}}),
                            json!({"type":"question.asked","properties":{"id":"que_mock","sessionID":"ses_mock1","questions":[{"question":"部署到哪?","header":"目标","options":[{"label":"staging"},{"label":"prod"}]}]}}),
                        ];
                        for frame in frames {
                            let data = format!("data: {frame}\n\n");
                            let chunk = format!("{:x}\r\n{data}\r\n", data.len());
                            let _ = sse.write_all(chunk.as_bytes()).await;
                        }
                    }
                } else if request_line.starts_with("POST /question/que_mock/reply") {
                    let _ = reply_seen_tx
                        .send(String::from_utf8_lossy(&body).to_string())
                        .await;
                    respond_json(&mut socket, "true").await;
                    if let Some(sse) = sse_socket.as_mut() {
                        let frames = [
                            json!({"type":"message.part.delta","properties":{"sessionID":"ses_mock1","messageID":"m1","partID":"p1","field":"text","delta":",已收到 prod"}}),
                            json!({"type":"session.status","properties":{"sessionID":"ses_mock1","status":{"type":"idle"}}}),
                        ];
                        for frame in frames {
                            let data = format!("data: {frame}\n\n");
                            let chunk = format!("{:x}\r\n{data}\r\n", data.len());
                            let _ = sse.write_all(chunk.as_bytes()).await;
                        }
                    }
                } else {
                    respond_json(&mut socket, r#"{"error":"unmocked"}"#).await;
                }
            }
        });

        let emitter = Arc::new(CollectingEmitter(StdMutex::new(Vec::new())));
        let registry = Arc::new(ProcessRegistry::default());
        let core = TurnCore {
            sink: EventSink::new(emitter.clone()),
            registry: Arc::clone(&registry),
            engine_id: "opencode".to_string(),
            run_id: "oc-test-run".to_string(),
            db: None,
            followup: None,
        };
        // The virtual registry entry the host path creates at send time.
        registry.insert(
            "oc-test-run".to_string(),
            ChildEntry {
                child: None,
                pid: 4_000_000_201,
                run_id: "oc-test-run".to_string(),
                killed: Arc::new(AtomicBool::new(false)),
                reader_abort: Arc::new(std::sync::OnceLock::new()),
                stdin: None,
                questions: Arc::new(StdMutex::new(HashMap::new())),
                plans: Arc::new(StdMutex::new(HashMap::new())),
            },
        );
        let req = SendRequest {
            session_id: None,
            workspace: std::path::PathBuf::from("/tmp"),
            prompt: "测试提问".to_string(),
            prompt_contributions: Vec::new(),
            native_compact: false,
            images: Vec::new(),
            model: None,
            effort: None,
            service_tier: None,
            permission: None,
            additional_dirs: Vec::new(),
            provider_id: None,
            computer_use: None,
            memory_bot: None,
            allowed_tools: None,
            no_tools: false,
            workspace_extensions: false,
        };
        let turn = tokio::spawn(run_server_turn_with_probe_port(
            core,
            req,
            "opencode".to_string(),
            Arc::new(OpencodeServerState::default()),
            Arc::new(AtomicBool::new(false)),
            4_000_000_201,
            MOCK_PORT,
        ));
        // 等提问 park 进 registry,然后走 answer_question 的完整路径:读
        // parked 上下文 → reply_answers → POST /question/:id/reply。
        let mut parked = None;
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            parked = registry.get("oc-test-run").and_then(|entry| {
                entry
                    .questions
                    .lock()
                    .ok()
                    .and_then(|q| q.get("que_mock").cloned())
            });
            if parked.is_some() {
                break;
            }
        }
        let parked = parked.expect("question never parked");
        let context = parked.get("opencode").cloned().expect("answer context");
        let handle = opencode_server::ServerHandle::from_json(&context).expect("server handle");
        let directory = context["directory"].as_str().unwrap().to_string();
        let answers = reply_answers(&context["request"], &json!({ "部署到哪?": "prod" }))
            .expect("reply answers");
        handle
            .post(
                "/question/que_mock/reply",
                &directory,
                Some(json!({ "answers": answers })),
            )
            .await
            .expect("reply post");
        turn.await.expect("turn task");
        server_task.abort();

        let events = emitter.0.lock().unwrap().clone();
        let mut kinds = Vec::new();
        for raw in &events {
            let flushed: Value = serde_json::from_str(raw).expect("flushed batch must be JSON");
            for value in flushed.as_array().cloned().unwrap_or_else(|| vec![flushed]) {
                kinds.push((
                    value
                        .get("kind")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    value.get("data").cloned().unwrap_or(Value::Null),
                ));
            }
        }
        // Session announced, deltas streamed, question parked, done settled.
        assert!(
            kinds
                .iter()
                .any(|(k, d)| k == "session" && d == "ses_mock1"),
            "{kinds:?}"
        );
        let deltas: String = kinds
            .iter()
            .filter(|(k, _)| k == "delta")
            .filter_map(|(_, d)| d.as_str())
            .collect();
        assert_eq!(deltas, "先问一个问题,已收到 prod", "{kinds:?}");
        let question = kinds
            .iter()
            .find(|(k, _)| k == "question")
            .map(|(_, d)| d.clone())
            .expect("no question event");
        assert_eq!(question["requestId"], "que_mock");
        assert_eq!(
            question["input"]["questions"][0]["options"][1]["label"],
            "prod"
        );
        assert!(kinds.iter().any(|(k, _)| k == "done"), "{kinds:?}");
        assert!(!kinds.iter().any(|(k, _)| k == "error"), "{kinds:?}");

        // The answered card must be out of the parked map (answer path removes
        // it before the turn-end drain ever sees it — same contract as the
        // answer_question command).
        let still_parked = registry.get("oc-test-run").and_then(|entry| {
            entry
                .questions
                .lock()
                .ok()
                .and_then(|q| q.get("que_mock").cloned())
        });
        // The reply was posted directly (mirroring answer_question), which
        // does not remove the parked copy; the drain settles it afterwards.
        assert!(
            still_parked.is_none(),
            "drain must settle the parked question"
        );
        // The mock saw the reply body the driver's mapping produced.
        let reply_body = reply_seen.try_recv().expect("mock saw no reply POST");
        let reply_json: Value = serde_json::from_str(&reply_body).expect("reply body json");
        assert_eq!(reply_json, json!({ "answers": [["prod"]] }));
    }

    #[test]
    fn parses_context_windows_from_merged_config() {
        let config = json!({
            "provider": {
                "qf": { "models": {
                    "deepseek-v4.1-flash": {
                        "limit": { "context": 1_048_576, "output": 393_216 }
                    },
                    "no-limit": {}
                }},
                "opencode": { "models": {
                    "big-pickle": { "limit": { "context": 200_000 } }
                }}
            }
        });
        let windows = parse_context_windows(&config);
        assert_eq!(windows.get("qf/deepseek-v4.1-flash"), Some(&1_048_576));
        assert_eq!(windows.get("opencode/big-pickle"), Some(&200_000));
        assert_eq!(windows.get("qf/no-limit"), None);
        assert!(parse_context_windows(&json!({})).is_empty());
        // The mock server's unmocked reply must not match or panic.
        assert!(parse_context_windows(&json!({ "error": "unmocked" })).is_empty());
    }

    #[test]
    fn parses_context_windows_from_v2_config_documents() {
        // v2 returns an array of config documents (lowest priority first) and
        // spells the provider map `providers`.
        let config = json!([
            { "type": "document", "path": "a", "info": { "providers": {
                "qf": { "models": { "m": { "limit": { "context": 100 } } } }
            }}},
            { "type": "directory", "path": "ignored" },
            { "type": "document", "path": "b", "info": { "providers": {
                "qf": { "models": { "m": { "limit": { "context": 456 } } } }
            }}},
        ]);
        let windows = parse_context_windows(&config);
        assert_eq!(windows.get("qf/m"), Some(&456));
    }

    fn v2_form() -> Value {
        json!({
            "id": "frm_1",
            "sessionID": "ses_1",
            "title": "部署",
            "fields": [
                { "key": "target", "type": "string", "title": "目标", "options": [
                    { "value": "staging", "label": "预发" },
                    { "value": "prod", "label": "生产" },
                ]},
                { "key": "components", "type": "multiselect", "title": "组件", "options": [
                    { "value": "api", "label": "API" },
                    { "value": "web", "label": "Web" },
                ]},
                { "key": "dry", "type": "boolean", "title": "演练" },
                { "key": "replicas", "type": "integer", "title": "副本数" },
            ],
        })
    }

    #[test]
    fn renders_v2_form_fields_as_question_card() {
        let questions = form_questions(&v2_form());
        assert_eq!(questions.len(), 4);
        assert_eq!(questions[0]["question"], "目标");
        assert_eq!(questions[0]["options"][1]["label"], "生产");
        assert_eq!(questions[1]["multiSelect"], true);
        assert_eq!(questions[2]["options"][1]["label"], "false");
    }

    #[test]
    fn form_reply_maps_labels_to_values_and_converts_types() {
        let answers = json!({
            "target": "生产",
            "components": ["API", "Web"],
            "dry": "false",
            "replicas": "3",
        });
        let body = form_reply_body(&v2_form(), &answers).expect("reply body");
        assert_eq!(body["answer"]["target"], "prod");
        assert_eq!(body["answer"]["components"], json!(["api", "web"]));
        assert_eq!(body["answer"]["dry"], json!(false));
        assert_eq!(body["answer"]["replicas"], json!(3));
        // Free-form text with no matching option passes through.
        let free = form_reply_body(&v2_form(), &json!({ "target": "canary" })).expect("reply");
        assert_eq!(free["answer"]["target"], "canary");
    }

    #[test]
    fn v2_forms_keep_field_identity_and_reject_ambiguous_booleans() {
        let form = json!({"fields":[
            {"key":"start","type":"string","description":"City","required":true},
            {"key":"end","type":"string","description":"City","required":true},
            {"key":"note","type":"string","required":false},
            {"key":"ok","type":"boolean"}
        ]});
        let questions = form_questions(&form);
        assert_eq!(questions[0]["answerKey"], "start");
        assert_eq!(questions[1]["answerKey"], "end");
        assert_eq!(questions[0]["required"], true);
        assert_eq!(questions[2]["required"], false);
        assert_eq!(questions[3]["allowOther"], false);
        let answers = json!({"start":"Paris","end":"London","ok":"true"});
        assert_eq!(
            form_reply_body(&form, &answers),
            Some(json!({"answer":{
                "start":"Paris","end":"London","ok":true
            }}))
        );
        assert!(
            form_reply_body(&form, &json!({"start":"Paris","end":"London","ok":"是"})).is_none()
        );
    }

    #[test]
    fn sse_delimiters_accept_lf_and_crlf() {
        assert!(sse_frame_complete(b"a\n\n"));
        assert!(sse_frame_complete(b"data: x\r\n\r\n"));
        assert!(!sse_frame_complete(b"data: partial\r\n\r"));
    }

    #[tokio::test]
    async fn form_and_permission_reply_failures_interrupt_the_session_and_settle() {
        use crate::event_sink::{Emit, EventSink};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        struct Sink;
        impl Emit for Sink {
            fn emit_json(&self, _: &str, _: &str) {}
        }
        let core = TurnCore {
            sink: EventSink::new(Arc::new(Sink)),
            registry: Arc::default(),
            engine_id: "opencode".into(),
            run_id: "test".into(),
            db: None,
            followup: None,
        };
        let form = json!({"type":"form.created","data":{"form":{
            "id":"frm_1","sessionID":"ses_1","fields":[{"key":"a","type":"string","hidden":true}]
        }}});
        let permission =
            json!({"type":"permission.asked","data":{"id":"req_1","sessionID":"ses_1"}});
        let permission_v1 =
            json!({"type":"permission.asked","properties":{"id":"req_1","sessionID":"ses_1"}});
        for (event, api, route) in [
            (&form, "v2", "DELETE /api/session/ses_1/form/frm_1 HTTP/1.1"),
            (
                &permission,
                "v2",
                "POST /api/session/ses_1/permission/req_1/reply HTTP/1.1",
            ),
            (
                &permission_v1,
                "v1",
                "POST /permission/req_1/reply?directory= HTTP/1.1",
            ),
        ] {
            for fail in [false, true] {
                let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                    .await
                    .unwrap();
                let handle = ServerHandle::from_json(&json!({
                    "origin":format!("http://{}",listener.local_addr().unwrap()),"api":api
                }))
                .unwrap();
                let responses = tokio::spawn(async move {
                    let mut paths = Vec::new();
                    for index in 0..if fail { 2 } else { 1 } {
                        let (mut socket, _) = listener.accept().await.unwrap();
                        let mut line = String::new();
                        BufReader::new(&mut socket)
                            .read_line(&mut line)
                            .await
                            .unwrap();
                        paths.push(line.trim().to_string());
                        let status = if fail && index == 0 {
                            "500 Error"
                        } else {
                            "204 No Content"
                        };
                        socket.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
                    }
                    paths
                });
                let mut state = TurnState::new(Some("ses_1".into()));
                let mut view = TurnView::default();
                handle_server_event(&core, &mut state, &mut view, event, &handle, "", "once").await;
                assert_eq!(state.saw_error, fail, "{route}");
                assert_eq!(view.turn_ended, fail, "{route}");
                let paths = tokio::time::timeout(Duration::from_secs(3), responses)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(paths[0], route);
                if fail {
                    let interrupt = if api == "v2" {
                        "POST /api/session/ses_1/interrupt HTTP/1.1"
                    } else {
                        "POST /session/ses_1/abort?directory= HTTP/1.1"
                    };
                    assert_eq!(paths[1], interrupt);
                }
            }
        }
    }

    #[test]
    fn event_session_id_reads_v2_frames() {
        assert_eq!(
            event_session_id(&json!({ "data": { "sessionID": "ses_1" } })),
            Some("ses_1")
        );
        assert_eq!(
            event_session_id(&json!({ "data": { "form": { "sessionID": "ses_2" } } })),
            Some("ses_2")
        );
        assert_eq!(
            event_session_id(&json!({ "properties": { "sessionID": "ses_3" } })),
            Some("ses_3")
        );
        assert_eq!(
            event_session_id(&json!({ "type": "server.connected" })),
            None
        );
    }

    #[test]
    fn v2_usage_sums_token_buckets() {
        let usage = v2_usage(&json!({
            "input": 10, "output": 5, "reasoning": 2,
            "cache": { "read": 3, "write": 1 }
        }));
        assert_eq!(usage["input_tokens"], 10);
        assert_eq!(usage["output_tokens"], 5);
        assert_eq!(usage["reasoning_tokens"], 2);
        assert_eq!(usage["cache_read_input_tokens"], 3);
        assert_eq!(usage["cache_creation_input_tokens"], 1);
        assert_eq!(usage["total_tokens"], 21);
    }

    #[test]
    fn v2_usage_preserves_absent_and_explicit_zero_cache_counters() {
        let absent = v2_usage(&json!({ "input": 10, "output": 5 }));
        assert!(absent.get("cache_read_input_tokens").is_none());

        let reported_zero = v2_usage(&json!({
            "input": 10, "output": 5, "cache": { "read": 0 }
        }));
        assert_eq!(reported_zero["cache_read_input_tokens"], 0);
        assert!(reported_zero.get("cache_creation_input_tokens").is_none());
    }

    #[test]
    fn attaches_the_window_only_when_usage_omits_it() {
        let mut windows = HashMap::new();
        windows.insert("qf/deepseek-v4.1-flash".to_string(), 1_048_576u64);
        let info = json!({ "providerID": "qf", "modelID": "deepseek-v4.1-flash" });

        let usage = attach_context_window(json!({ "input": 12018, "output": 50 }), &info, &windows);
        assert_eq!(usage["model_context_window"], 1_048_576);

        // An engine-reported window wins; an unknown model stays untouched.
        let reported = attach_context_window(
            json!({ "input": 1, "model_context_window": 200_000 }),
            &info,
            &windows,
        );
        assert_eq!(reported["model_context_window"], 200_000);
        let unknown = attach_context_window(
            json!({ "input": 1 }),
            &json!({ "providerID": "other", "modelID": "x" }),
            &windows,
        );
        assert!(unknown.get("model_context_window").is_none());
    }

    #[test]
    fn error_messages_come_out_of_nested_shapes() {
        assert_eq!(
            extract_error_message(&json!({
                "error": { "name": "APIError", "data": { "message": "invalid x-api-key" } }
            })),
            Some("invalid x-api-key".to_string())
        );
        assert_eq!(
            extract_error_message(&json!({ "error": "plain" })),
            Some("plain".to_string())
        );
        assert_eq!(extract_error_message(&json!({})), None);
    }

    #[test]
    fn bypass_approval_is_scoped_to_the_session_or_the_individual_ask() {
        assert_eq!(permission_reply(ApiFlavor::V1, Some("bypass")), "always");
        assert_eq!(permission_reply(ApiFlavor::V2, Some("bypass")), "once");
        // Every other mode (and unresolved/unknown values) approves each
        // ask individually; the engine trait already falls back to "auto".
        for api in [ApiFlavor::V1, ApiFlavor::V2] {
            for permission in [Some("auto"), Some("plan"), Some("manual"), None] {
                assert_eq!(permission_reply(api, permission), "once");
            }
        }
    }

    #[test]
    fn v2_session_agent_returns_to_build_after_plan() {
        assert_eq!(session_agent(Some("plan")), "plan");
        assert_eq!(session_agent(Some("auto")), "build");
        assert_eq!(session_agent(Some("bypass")), "build");
        assert_eq!(session_agent(None), "build");
    }
}
