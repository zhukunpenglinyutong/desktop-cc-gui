//! DSH host-session turn driver: one codemoss send = one host turn, streamed
//! over the gateway mux.
//!
//! Wire (verified live against dsh 0.1.2):
//! - RPC is plain HTTP ([`crate::dsh_host::host_call`], cookie-authenticated):
//!   `workspace/create` → (`session/create` for a new conversation only) →
//!   `session/selectModel`? → `session/prompt` (mode "queue"); interrupt sends
//!   `session/cancel`. An existing conversation is resumed implicitly by
//!   `session/prompt`: `session/create` only reuses a Session while it is
//!   blank, and otherwise mints a replacement, dropping the context.
//!   Attachments ride the prompt as base64 image content parts, after
//!   [`super::dsh_images`] declares the input modality on hand-declared
//!   `llm-pi-ai` routes (`settings/mutate`).
//! - Streams share one WebSocket, `ws://<origin>/api/remote.mux` with the
//!   auth cookie: open `$events` (the ready frame yields the events clientId;
//!   waterfall frames are approval/question calls, answered via
//!   `$events/result`) and `session/follow` with **`assistantStream: true`** —
//!   the opt-in that adds live `assistant-stream` frames (start / chunk
//!   {block-start, text-delta, reasoning-delta, usage, finish, block-end} /
//!   end committed). Without the opt-in only durable session events flow
//!   (assistant/message lands whole — that is tmd-cli's subscription).
//! - Durable follow events project to tool rows; durable `assistant/message`
//!   renders only when an attempt streamed no deltas (fallback), so live
//!   text never doubles.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

use super::{dsh_images, EngineEvent, SendRequest, TurnCore, TurnState, VirtualRunGuard};
use crate::dsh_host::host_call;

mod follow;
mod plan;
mod prompt;
mod questions;
mod session;
mod transport;

use follow::{attach_context_window, handle_follow};
use plan::{ensure_plan_command, prepare_plan};
use prompt::{confirm_route, select_route, send_prompt};
pub(crate) use questions::*;
use session::SessionRun;
use transport::{mux_connect, ws_open_and_wait};

const STREAM_EVENTS: &str = "events";
const STREAM_FOLLOW: &str = "follow";
/// Follow history replay is useless here (codemoss renders its own stored
/// conversation); the smallest window keeps the opening snapshot light.
const FOLLOW_MAX_MESSAGES: u32 = 1;
/// The killed-flag poll cadence inside the WS select loop.
const KILL_POLL: Duration = Duration::from_millis(150);
/// Wait for the follow snapshot (proof the subscription is live) at most
/// this long before dispatching the prompt.
const FOLLOW_READY_TIMEOUT: Duration = Duration::from_secs(5);
/// plan 权限下等待 host 回读 plan/mode{active:true} 的上限：无 open turn
/// 时 /plan 立即 committed 并追加该日志事件，超时即 host 未确认。
const PLAN_MODE_CONFIRM_TIMEOUT: Duration = Duration::from_secs(10);
/// 订阅时还没收尾的那一轮结束后，等本次 `turn/start` 的上限。
const QUEUED_TURN_START_TIMEOUT: Duration = Duration::from_secs(15);
/// 续聊前等同一会话上一个 ccgui 运行收尾（发完 `session/cancel`）的上限。
const PREVIOUS_RUN_WAIT: Duration = Duration::from_secs(5);

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Per-turn view state: live deltas arrive per assistant attempt, and the
/// durable `assistant/message` settlement must not double-render them.
#[derive(Default)]
struct TurnView {
    attempt_streamed_text: bool,
    last_usage: Option<Value>,
    turn_ended: bool,
    /// 本次发送的轮次已开始（follow 增量里见到了 `turn/start`）。续聊复用同一
    /// 会话，订阅时可能还有一轮没收尾（如刚取消的上一轮）：在它之前到达的轮内
    /// 事件——尤其是那一轮的 `turn/end`——不属于本次发送。follow 未在 prompt
    /// 前就绪、或快照迟到时无法区分，直接置真，退回不过滤。
    turn_started: bool,
    /// 丢弃那一轮遗留 `turn/end` 的时刻。DSH 在一轮结束后会立刻开下一轮排队
    /// 的消息；超过 [`QUEUED_TURN_START_TIMEOUT`] 还没有 `turn/start`，说明
    /// 本次消息被留在了 DSH 队列里，主循环据此报错而不是无限等待。
    stale_turn_ended_at: Option<std::time::Instant>,
    /// `request/context` 通告的上下文窗口（本轮内有效）。usage 报告自带窗口时
    /// 由它兜底，done 载荷也要带上，否则前端在回合结束时丢回 200k 假定值。
    context_window: Option<i64>,
    /// `$events` clientId from the ready frame; required on every answer.
    events_client_id: Option<String>,
    /// callId → tool name from dispatched `tool/call` rows, so the matching
    /// `tool/result` patch can find the row it belongs to.
    tool_names: HashMap<String, String>,
    /// 工作区路径：plan-review 记录的身份字段（record.workspace_path）。
    workspace: String,
}

/// Drive one send as a host turn. Mirrors `run_reader`'s settle contract:
/// dispatch events until a terminal done/error, then drain this run's
/// registry entries. Transport/rpc failures surface as `EngineEvent::Error`.
pub(crate) async fn run_host_turn(
    core: TurnCore,
    req: SendRequest,
    host: Arc<crate::dsh_host::DshHostState>,
    killed: Arc<AtomicBool>,
    virtual_pid: u32,
) {
    let mut state = TurnState::new(req.session_id.clone());
    let mut view = TurnView::default();
    let preassigned_session_id = req.session_id.clone();
    view.workspace = req.workspace.to_string_lossy().into_owned();
    // Abort-safe backstop: the by-name removals below only run when the task
    // finishes normally. An abort or a panic would otherwise leave this run's
    // keys pinning a concurrency slot until app exit.
    let _registry_guard =
        VirtualRunGuard::new(Arc::clone(&core.registry), core.run_id.clone(), virtual_pid);
    let result = turn_inner(&core, &mut state, &mut view, &req, &host, &killed).await;
    // Pending questions die with the turn: settle their cards BEFORE any
    // terminal dispatch, or the monotonic saw_done/saw_error guard in
    // dispatch_event would drop these and leave answerable cards pointing at
    // a settled turn.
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
        // 停住的计划审批随运行消亡即过期（P1 收尾义务，PRD §8 防线 3）。
        super::reader::expire_parked_plans(&core, &mut state, &key);
    }
    if let Err(error) = result {
        core.dispatch_event(&mut state, EngineEvent::Error(error));
    }
    // An interrupted run commits its partial output as a normal turn end —
    // the same contract as the SIGKILL'd process path.
    if !state.saw_done && !state.saw_error {
        let usage = if killed.load(Ordering::SeqCst) {
            None
        } else {
            // 没有 usage 分片但 host 通告过窗口时，done 也要把窗口带上，
            // 否则回合结束前端又掉回 200k 假定值。
            view.last_usage
                .clone()
                .or_else(|| {
                    view.context_window
                        .map(|window| json!({ "contextWindow": window }))
                })
                .map(|usage| attach_context_window(usage, view.context_window))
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
    host: &Arc<crate::dsh_host::DshHostState>,
    killed: &Arc<AtomicBool>,
) -> Result<(), String> {
    if killed.load(Ordering::SeqCst) {
        return Ok(());
    }
    // The host must be up before anything else: ensure adopts or spawns it
    // (serialized internally, so a chat send racing autostart is safe).
    let settings = crate::settings::read_settings().unwrap_or_default();
    let origin = crate::dsh_host::configured_origin(&settings);
    crate::dsh_host::ensure_host(host, &settings).await?;
    connected_turn(core, state, view, req, origin, killed).await
}

async fn connected_turn(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    req: &SendRequest,
    origin: String,
    killed: &Arc<AtomicBool>,
) -> Result<(), String> {
    if killed.load(Ordering::SeqCst) {
        return Ok(());
    }
    let cookie = crate::dsh_host::host_cookie(&origin);

    let Some(session_id) = session::open_session(core, state, req, &origin, killed).await? else {
        return Ok(());
    };
    core.dispatch_event(state, EngineEvent::SessionId(session_id.clone()));
    let _session_run = SessionRun::enter(&session_id, killed).await;
    if killed.load(Ordering::SeqCst) {
        return Ok(()); // stopped while waiting: nothing reached the host
    }
    // 计划审批模式（PRD §5-DSH.2）：先经 commands/list 探测 host 是否组合了
    // plan-mode 插件，缺失即受控报错——HTTP 200 不等于命令存在，绝不降级
    // auto 执行。
    let plan_mode = req.permission.as_deref() == Some("plan");
    if plan_mode {
        ensure_plan_command(&origin, &session_id).await?;
    }
    if killed.load(Ordering::SeqCst) {
        return Ok(());
    }
    let prompt_images = dsh_images::load_prompt_images(&req.images, &req.workspace)?;
    let has_images = !prompt_images.is_empty();
    let selected = select_route(&origin, &session_id, req, has_images, killed).await?;
    if killed.load(Ordering::SeqCst) {
        return Ok(());
    }

    let mut ws = mux_connect(&origin, cookie.as_deref()).await?;
    if killed.load(Ordering::SeqCst) {
        return Ok(());
    }
    // Streams must be live before the prompt so no turn event races the
    // subscription: the follow snapshot proves the follow subscription landed,
    // and the $events ready frame carries the clientId every question answer
    // needs. Waiting for both kills the race where a waterfall frame arrived
    // before the ready frame and the question was skipped as "未就绪".
    let opened = ws_open_and_wait(&mut ws, &session_id).await;
    if killed.load(Ordering::SeqCst) {
        return Ok(());
    }
    confirm_route(&origin, &opened, selected, has_images, killed).await?;
    if killed.load(Ordering::SeqCst) {
        return Ok(());
    }
    view.events_client_id = opened.events_client_id;
    view.turn_started = !opened.follow_ready;
    if view.events_client_id.is_none() {
        core.dispatch_event(
            state,
            EngineEvent::Warn("提问通道未就绪，本轮中的提问请求将被跳过".to_string()),
        );
    }

    prepare_plan(
        core,
        state,
        plan_mode,
        opened.plan_active,
        &origin,
        &session_id,
        &mut ws,
    )
    .await?;
    if send_prompt(&mut ws, &origin, &session_id, req, &prompt_images, killed).await? {
        stream_turn(ws, core, state, view, &origin, &session_id, killed).await?;
    }
    Ok(())
}

async fn stream_turn(
    ws: Ws,
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    origin: &str,
    session_id: &str,
    killed: &AtomicBool,
) -> Result<(), String> {
    let (mut write, mut read) = ws.split();
    let mut kill_poll = tokio::time::interval(KILL_POLL);
    kill_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            frame = read.next() => match frame {
                Some(Ok(Message::Text(text))) => {
                    handle_text_frame(core, state, view, origin, text.as_str()).await;
                    if view.turn_ended {
                        break;
                    }
                }
                Some(Ok(_)) => {} // ping/pong/binary: keep the loop going
                Some(Err(error)) => {
                    if killed.load(Ordering::SeqCst) || view.turn_ended {
                        break;
                    }
                    return Err(format!("dsh 会话流中断：{error}"));
                }
                None => {
                    if killed.load(Ordering::SeqCst) || view.turn_ended {
                        break;
                    }
                    return Err("dsh 会话流已关闭".to_string());
                }
            },
            _ = kill_poll.tick() => {
                if killed.load(Ordering::SeqCst) {
                    // Best-effort server-side cancel; if this races the
                    // turn's completion the host simply ignores it.
                    let _ = host_call(
                        origin,
                        "session/cancel",
                        json!({ "request": { "sessionId": session_id } }),
                    )
                    .await;
                    break;
                }
                if view.queued_turn_stranded() {
                    let _ = write.close().await;
                    return Err(
                        "上一轮结束后 DSH 没有开始本轮：这条消息仍排在 DSH 的队列里，下次发送时会先执行它"
                            .to_string(),
                    );
                }
            }
        }
    }
    let _ = write.close().await;
    Ok(())
}

async fn handle_text_frame(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    origin: &str,
    text: &str,
) {
    let Ok(parsed) = serde_json::from_str::<Value>(text) else {
        return;
    };
    if parsed.get("type").and_then(Value::as_str) != Some("item") {
        return;
    }
    let stream_id = parsed.get("streamId").and_then(Value::as_str).unwrap_or("");
    let value = parsed.get("value").cloned().unwrap_or(Value::Null);
    match stream_id {
        STREAM_FOLLOW => handle_follow(core, state, view, &value),
        STREAM_EVENTS => {
            handle_events_frame(core, state, view, &value, origin).await;
        }
        _ => {}
    }
}
impl TurnView {
    /// A turn still open at subscribe time has ended, yet this send's turn
    /// never started within [`QUEUED_TURN_START_TIMEOUT`].
    fn queued_turn_stranded(&self) -> bool {
        !self.turn_started
            && self
                .stale_turn_ended_at
                .is_some_and(|ended| ended.elapsed() >= QUEUED_TURN_START_TIMEOUT)
    }
}

fn client_time_zone() -> String {
    std::env::var("TZ")
        .ok()
        .map(|tz| tz.trim_matches('"').trim().to_string())
        .filter(|tz| !tz.is_empty() && tz.contains('/'))
        .unwrap_or_else(|| "UTC".to_string())
}

#[cfg(test)]
mod tests;
