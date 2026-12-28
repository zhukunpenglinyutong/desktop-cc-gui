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

mod questions;
mod v1;
mod v2;

#[cfg(test)]
use questions::{form_questions, render_questions};
pub(crate) use questions::{form_reply_body, reply_answers};
use questions::{park_form, park_question};
#[cfg(test)]
use v2::v2_usage;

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

    // Also releases the aliases on forced abort while starting or streaming.
    let registry_guard =
        super::VirtualRunGuard::new(Arc::clone(&core.registry), core.run_id.clone(), virtual_pid);
    let result = turn_inner(
        &core, &mut state, &mut view, &req, &bin, &server, &killed, probe_port,
    )
    .await;
    // Session aliases can already point at a successor. Only drain this run.
    super::reader::settle_pending_cards(&core, &mut state, virtual_pid);
    if let Err(error) = result {
        if !killed.load(Ordering::SeqCst) {
            core.dispatch_event(&mut state, EngineEvent::Error(error));
        }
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
    drop(registry_guard);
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
    if killed.load(Ordering::SeqCst) {
        return Ok(());
    }
    let server = opencode_server::ensure_server(server, bin, probe_port).await?;
    if killed.load(Ordering::SeqCst) {
        return Ok(());
    }
    let directory = req.workspace.to_string_lossy().to_string();

    // The context gauge needs the model's window; opencode's usage payload
    // never carries one, so read the server's merged config once per turn and
    // attach it on each usage event (a probe failure just keeps the gauge's
    // own fallback — never fails the turn).
    view.context_windows = tokio::select! {
        _ = wait_for_stop(killed) => return Ok(()),
        windows = load_context_windows(&server, &directory) => windows,
    };
    if killed.load(Ordering::SeqCst) {
        return Ok(());
    }

    // Session continuity: resume the stored ses_ id, else create one. The
    // question tool only exists server-side, so the session must live on the
    // server even though the transcript renders here.
    let session_id = match req.session_id.as_deref() {
        Some(id) => {
            let id = id.to_string();
            prepare_session(&server, &directory, &id, req, killed).await?;
            id
        }
        None => create_session(&server, &directory, req).await?,
    };
    core.dispatch_event(state, EngineEvent::SessionId(session_id.clone()));
    if killed.load(Ordering::SeqCst) {
        return Ok(());
    }

    stream_prompt(
        core,
        state,
        view,
        req,
        &server,
        &directory,
        &session_id,
        killed,
    )
    .await
}

async fn stream_prompt(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    req: &SendRequest,
    server: &ServerHandle,
    directory: &str,
    session_id: &str,
    killed: &AtomicBool,
) -> Result<(), String> {
    // The SSE stream must be live before the prompt, or a question asked at
    // the very top of the turn would park unnoticed. Spawning the reader is
    // not enough — wait for the subscription to actually connect (bounded:
    // a wedged stream must not stall sends, but the user hears about it).
    let (mut events, ready) = spawn_event_stream(server, directory, session_id.to_string());

    tokio::select! {
        _ = wait_for_stop(killed) => return Ok(()),
        ready = tokio::time::timeout(Duration::from_secs(5), ready) => {
            if !matches!(ready, Ok(Ok(true))) && !killed.load(Ordering::SeqCst) {
                core.dispatch_event(
                    state,
                    EngineEvent::Warn("事件流未就绪，本轮中的提问请求可能无法显示".to_string()),
                );
            }
        }
    }
    if killed.load(Ordering::SeqCst) {
        return Ok(());
    }

    if !prompt(server, directory, session_id, req, killed).await? {
        return Ok(());
    }

    let mut kill_poll = tokio::time::interval(KILL_POLL);
    kill_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let permission_reply = permission_reply(server.api, req.permission.as_deref());
    loop {
        tokio::select! {
            frame = events.recv() => match frame {
                Some(value) => {
                    handle_server_event(core, state, view, &value, server, directory, permission_reply).await;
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
                    let _ = interrupt_session(server, directory, session_id).await;
                    return Ok(());
                }
            }
        }
    }
}

async fn wait_for_stop(killed: &AtomicBool) {
    while !killed.load(Ordering::SeqCst) {
        tokio::time::sleep(KILL_POLL).await;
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
    killed: &AtomicBool,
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
    if killed.load(Ordering::SeqCst) {
        return Ok(());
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
    killed: &AtomicBool,
) -> Result<bool, String> {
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

    // Image reads can race a stop. Do not interrupt an earlier turn on this
    // session if this one never actually submitted its prompt.
    if killed.load(Ordering::SeqCst) {
        return Ok(false);
    }
    server
        .post(&path, directory, Some(body))
        .await
        .map(|()| true)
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

    match server.api {
        ApiFlavor::V1 => v1::handle_event(
            core,
            state,
            view,
            kind,
            &value["properties"],
            server,
            directory,
        ),
        ApiFlavor::V2 => {
            v2::handle_event(core, state, view, kind, &value["data"], server, directory).await
        }
    }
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
mod tests;
