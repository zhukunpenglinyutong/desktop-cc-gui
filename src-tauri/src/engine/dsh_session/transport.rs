use super::*;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

pub(super) async fn mux_connect(origin: &str, cookie: Option<&str>) -> Result<Ws, String> {
    let authority = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
        .unwrap_or(origin);
    let mut request = format!("ws://{authority}/api/remote.mux")
        .into_client_request()
        .map_err(|error| format!("dsh 会话流地址无效：{error}"))?;
    if let Some(value) = cookie.and_then(|cookie| cookie.parse().ok()) {
        request
            .headers_mut()
            .insert(tokio_tungstenite::tungstenite::http::header::COOKIE, value);
    }
    let (stream, _response) = tokio_tungstenite::connect_async(request)
        .await
        .map_err(|error| format!("dsh 会话流连接失败（{origin}）：{error}"))?;
    Ok(stream)
}

async fn ws_send(ws: &mut Ws, payload: Value) -> Result<(), String> {
    ws.send(Message::Text(payload.to_string().into()))
        .await
        .map_err(|error| format!("dsh 会话流发送失败：{error}"))
}

/// Streams opened on the mux: the events clientId plus the plan projection
/// read off the follow snapshot (plan 权限下区分 /plan noop 与 committed —
/// 已激活时不会再有 plan/mode 事件可回读）。
pub(super) struct StreamsOpened {
    pub(super) next_model: Option<Value>,
    pub(super) events_client_id: Option<String>,
    /// follow 快照里的 plan 投影见 [`plan_engaged`]；快照缺失或投影未注册时
    /// 为 false。
    pub(super) plan_active: bool,
    /// The follow snapshot arrived before the prompt, so every later follow
    /// event postdates the subscription.
    pub(super) follow_ready: bool,
}

/// Open both logical streams and wait for the follow snapshot (proof the
/// follow subscription is live) AND the `$events` ready frame (its clientId
/// heads every `$events/result` answer) before the caller dispatches the
/// prompt — with a bounded fallback so a gateway that skips either cannot
/// stall sends. Returns the events clientId when the ready frame arrived in
/// time; a late ready frame is still picked up by the main loop.
pub(super) async fn ws_open_and_wait(ws: &mut Ws, session_id: &str) -> StreamsOpened {
    let opened = async {
        ws_send(
            ws,
            json!({
                "type": "open",
                "streamId": STREAM_FOLLOW,
                "endpoint": "session/follow",
                "payload": { "args": { "request": {
                    "address": { "kind": "session", "sessionId": session_id },
                    "maxMessages": FOLLOW_MAX_MESSAGES,
                    "assistantStream": true,
                } } },
            }),
        )
        .await?;
        ws_send(
            ws,
            json!({
                "type": "open",
                "streamId": STREAM_EVENTS,
                "endpoint": "$events",
                "payload": { "args": {} },
            }),
        )
        .await
    };
    if let Err(error) = opened.await {
        eprintln!("[dsh] mux stream open failed: {error}");
        return StreamsOpened {
            next_model: None,
            events_client_id: None,
            plan_active: false,
            follow_ready: false,
        };
    }
    let mut follow_ready = false;
    let mut next_model = None;
    let mut events_client_id: Option<String> = None;
    let mut plan_active = false;
    let started = tokio::time::Instant::now();
    while started.elapsed() < FOLLOW_READY_TIMEOUT && !(follow_ready && events_client_id.is_some())
    {
        let next = tokio::time::timeout(FOLLOW_READY_TIMEOUT - started.elapsed(), ws.next()).await;
        match next {
            Ok(Some(Ok(Message::Text(text)))) => {
                let Ok(value) = serde_json::from_str::<Value>(text.as_str()) else {
                    continue;
                };
                if value.get("type").and_then(Value::as_str) != Some("item") {
                    continue;
                }
                match value.get("streamId").and_then(Value::as_str) {
                    Some(STREAM_FOLLOW)
                        if value.pointer("/value/type").and_then(Value::as_str)
                            == Some("snapshot") =>
                    {
                        follow_ready = true;
                        next_model = value
                            .pointer("/value/projections/values/modelSelection/next")
                            .cloned();
                        plan_active = plan_engaged(&value);
                    }
                    Some(STREAM_EVENTS)
                        if value.pointer("/value/type").and_then(Value::as_str)
                            == Some("ready") =>
                    {
                        events_client_id = value
                            .pointer("/value/clientId")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                    }
                    _ => {}
                }
            }
            Ok(Some(Ok(_))) | Ok(Some(Err(_))) | Ok(None) | Err(_) => break,
        }
    }
    StreamsOpened {
        next_model,
        events_client_id,
        plan_active,
        follow_ready,
    }
}

/// plan 投影的裁剪视图 {active, pending}（dsh-plan-mode planProjectionDefinition
/// wire；缺失即未注册插件）。`pending` 表示已记录、尚未生效的切换（有 open
/// turn 时 `/plan` 排到下一个 pre-step），所以两位任一为真都说明这个会话
/// 已经或即将处在计划模式：进入时 `/plan` 不会再追加 plan/mode 可回读，非
/// plan 轮次则要 `/plan off`。
pub(super) fn plan_engaged(snapshot_frame: &Value) -> bool {
    let plan = snapshot_frame.pointer("/value/projections/values/plan");
    let flag = |key: &str| {
        plan.and_then(|plan| plan.get(key))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    };
    flag("active") || flag("pending")
}
