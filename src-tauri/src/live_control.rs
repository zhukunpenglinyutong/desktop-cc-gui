//! Live voice input (实时语音输入): Qwen3 ASR Realtime is used only as a
//! speech-to-text transport for the active CC GUI conversation.
//!
//! The live-control WebView captures 16 kHz PCM chunks while the user holds
//! the talk button (or Space) and sends them to Rust. Rust owns the
//! authenticated WebSocket session, its Manual mode `commit`/`finish` events,
//! and forwards recognition events back to the WebView. Every completed user
//! transcript is submitted to the main window as an ordinary typed Turn.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde_json::{json, Value};
use tauri::{Emitter, State};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::{
    client::IntoClientRequest,
    http::{
        header::{AUTHORIZATION, USER_AGENT},
        HeaderValue,
    },
    Message,
};

pub const LIVE_CONTROL_ASR_EVENT: &str = "livecontrol://asr-event";

const QWEN_ASR_REALTIME_MODEL: &str = "qwen3-asr-flash-realtime";
const MAX_AUDIO_BASE64_BYTES: usize = 256 * 1024;

type AsrSocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

enum WsCommand {
    Json(Value),
    Finish,
    Close,
}

struct AsrSession {
    tx: mpsc::UnboundedSender<WsCommand>,
    intended_close: Arc<AtomicBool>,
}

#[derive(Clone, Default)]
pub struct LiveControlState {
    session: Arc<Mutex<Option<AsrSession>>>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveControlPrepared {
    provider: String,
    model: String,
    /// Kept for API compatibility. The dedicated ASR transport lives in Rust
    /// and no browser-side Realtime session configuration is exposed.
    browser_config: Option<Value>,
}

/// Close the active ASR WebSocket when the app exits.
pub fn shutdown(state: &LiveControlState) {
    stop_session(state);
}

pub(crate) fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

pub(crate) fn selected_provider() -> String {
    env_nonempty("CCGUI_LIVE_CONTROL_PROVIDER")
        .unwrap_or_else(|| "qwen".to_string())
        .to_ascii_lowercase()
}

pub(crate) fn qwen_api_key() -> Result<String, String> {
    env_nonempty("DASHSCOPE_API_KEY")
        .or_else(|| env_nonempty("CCGUI_QWEN_API_KEY"))
        .ok_or_else(|| {
            "Qwen live voice input needs an Alibaba Cloud Model Studio API key. \
             Set DASHSCOPE_API_KEY for CC GUI."
                .to_string()
        })
}

pub(crate) fn qwen_workspace_id() -> Result<String, String> {
    let workspace = env_nonempty("CCGUI_QWEN_WORKSPACE_ID")
        .or_else(|| env_nonempty("QWEN_WORKSPACE_ID"))
        .ok_or_else(|| {
            "Qwen live voice input needs a Model Studio workspace ID. \
             Set CCGUI_QWEN_WORKSPACE_ID for CC GUI."
                .to_string()
        })?;
    if !workspace
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
    {
        return Err("CCGUI_QWEN_WORKSPACE_ID contains unsupported characters".into());
    }
    Ok(workspace)
}

fn qwen_model() -> String {
    env_nonempty("CCGUI_QWEN_MODEL").unwrap_or_else(|| QWEN_ASR_REALTIME_MODEL.to_string())
}

fn qwen_asr_endpoint(workspace: &str, region: &str, model: &str) -> Result<String, String> {
    let domain = match region.trim().to_ascii_lowercase().as_str() {
        "" | "cn-beijing" | "beijing" => "cn-beijing.maas.aliyuncs.com",
        "ap-southeast-1" | "singapore" => "ap-southeast-1.maas.aliyuncs.com",
        other => {
            return Err(format!(
                "Unsupported Qwen live-voice region `{other}`; use cn-beijing or ap-southeast-1"
            ))
        }
    };
    Ok(format!(
        "wss://{workspace}.{domain}/api-ws/v1/realtime?model={model}"
    ))
}

fn prepared_config() -> Result<LiveControlPrepared, String> {
    match selected_provider().as_str() {
        "qwen" => {
            qwen_workspace_id()?;
            qwen_api_key()?;
            let model = qwen_model();
            if model != QWEN_ASR_REALTIME_MODEL {
                return Err(format!(
                    "Qwen live voice input requires model `{QWEN_ASR_REALTIME_MODEL}`; got `{model}`"
                ));
            }
            Ok(LiveControlPrepared {
                provider: "qwen".into(),
                model,
                browser_config: None,
            })
        }
        other => Err(format!(
            "Live voice input currently supports Qwen only; got provider `{other}`"
        )),
    }
}

fn event_id(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("event_{prefix}_{nanos}")
}

fn session_update_event(continuous: bool) -> Value {
    let turn_detection = if continuous {
        json!({
            "type": "server_vad",
            "threshold": 0.5,
            // Realtime chat uses a longer end-of-turn silence so pauses
            // between clauses do not turn one spoken request into several
            // independent CC GUI messages.
            "silence_duration_ms": 700
        })
    } else {
        Value::Null
    };
    json!({
        "event_id": event_id("session_update"),
        "type": "session.update",
        "session": {
            "modalities": ["text"],
            "input_audio_format": "pcm",
            "sample_rate": 16000,
            // Manual mode is used by the editable voice-input draft. Continuous
            // mode is used only by realtime chat as a dedicated microphone
            // transport into the normal CC GUI Turn stream.
            "turn_detection": turn_detection
        }
    })
}

fn stop_session(state: &LiveControlState) {
    let session = state.session.lock().ok().and_then(|mut slot| slot.take());
    if let Some(session) = session {
        session.intended_close.store(true, Ordering::SeqCst);
        let _ = session.tx.send(WsCommand::Close);
    }
}

async fn run_writer(
    mut sink: futures_util::stream::SplitSink<AsrSocket, Message>,
    mut rx: mpsc::UnboundedReceiver<WsCommand>,
) {
    while let Some(command) = rx.recv().await {
        match command {
            WsCommand::Json(value) => {
                if sink
                    .send(Message::Text(value.to_string().into()))
                    .await
                    .is_err()
                {
                    break;
                }
            }
            WsCommand::Finish => {
                let commit = json!({
                    "event_id": event_id("commit"),
                    "type": "input_audio_buffer.commit"
                });
                let finish = json!({
                    "event_id": event_id("finish"),
                    "type": "session.finish"
                });
                if sink
                    .send(Message::Text(commit.to_string().into()))
                    .await
                    .is_err()
                {
                    break;
                }
                if sink
                    .send(Message::Text(finish.to_string().into()))
                    .await
                    .is_err()
                {
                    break;
                }
            }
            WsCommand::Close => {
                let _ = sink.send(Message::Close(None)).await;
                break;
            }
        }
    }
}

async fn run_reader(
    mut stream: futures_util::stream::SplitStream<AsrSocket>,
    app: tauri::AppHandle,
    intended_close: Arc<AtomicBool>,
) {
    while let Some(message) = stream.next().await {
        match message {
            Ok(Message::Text(text)) => match serde_json::from_str::<Value>(&text) {
                Ok(value) => {
                    let _ = app.emit(LIVE_CONTROL_ASR_EVENT, value);
                }
                Err(error) => {
                    let _ = app.emit(
                        LIVE_CONTROL_ASR_EVENT,
                        json!({
                            "type": "error",
                            "error": { "message": format!("decode Qwen ASR event: {error}") }
                        }),
                    );
                }
            },
            Ok(Message::Close(_)) => break,
            Ok(_) => {}
            Err(error) => {
                let _ = app.emit(
                    LIVE_CONTROL_ASR_EVENT,
                    json!({
                        "type": "error",
                        "error": { "message": format!("Qwen ASR connection failed: {error}") }
                    }),
                );
                break;
            }
        }
    }
    if !intended_close.load(Ordering::SeqCst) {
        let _ = app.emit(
            LIVE_CONTROL_ASR_EVENT,
            json!({ "type": "livecontrol.closed" }),
        );
    }
}

#[tauri::command]
pub async fn live_control_prepare(
    state: State<'_, LiveControlState>,
) -> Result<LiveControlPrepared, String> {
    stop_session(state.inner());
    prepared_config()
}

async fn start_asr_session(
    app: tauri::AppHandle,
    state: &LiveControlState,
    continuous: bool,
) -> Result<(), String> {
    prepared_config()?;
    stop_session(state);

    let workspace = qwen_workspace_id()?;
    let region = env_nonempty("CCGUI_QWEN_REGION").unwrap_or_else(|| "cn-beijing".to_string());
    let model = qwen_model();
    let url = qwen_asr_endpoint(&workspace, &region, &model)?;
    let key = qwen_api_key()?;

    let mut request = url
        .into_client_request()
        .map_err(|error| format!("build Qwen ASR WebSocket request: {error}"))?;
    request.headers_mut().insert(
        AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {key}"))
            .map_err(|error| format!("build Qwen ASR authorization header: {error}"))?,
    );
    request
        .headers_mut()
        .insert("OpenAI-Beta", HeaderValue::from_static("realtime=v1"));
    request
        .headers_mut()
        .insert(USER_AGENT, HeaderValue::from_static("ccgui-live-voice/1.0"));

    let (socket, _) = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        tokio_tungstenite::connect_async(request),
    )
    .await
    .map_err(|_| "Timed out connecting to Qwen ASR Realtime.".to_string())?
    .map_err(|error| format!("connect to Qwen ASR Realtime: {error}"))?;

    let (sink, stream) = socket.split();
    let (tx, rx) = mpsc::unbounded_channel();
    let intended_close = Arc::new(AtomicBool::new(false));
    tokio::spawn(run_writer(sink, rx));
    tokio::spawn(run_reader(stream, app, intended_close.clone()));
    tx.send(WsCommand::Json(session_update_event(continuous)))
        .map_err(|_| "Qwen ASR writer stopped before session initialization".to_string())?;

    *state
        .session
        .lock()
        .map_err(|_| "live-voice state lock poisoned".to_string())? =
        Some(AsrSession { tx, intended_close });
    Ok(())
}

#[tauri::command]
pub async fn live_control_asr_start(
    app: tauri::AppHandle,
    state: State<'_, LiveControlState>,
) -> Result<(), String> {
    start_asr_session(app, state.inner(), false).await
}

#[tauri::command]
pub async fn live_control_asr_start_continuous(
    app: tauri::AppHandle,
    state: State<'_, LiveControlState>,
) -> Result<(), String> {
    start_asr_session(app, state.inner(), true).await
}

#[tauri::command]
pub fn live_control_asr_audio(
    state: State<'_, LiveControlState>,
    audio: String,
) -> Result<(), String> {
    if audio.is_empty() {
        return Ok(());
    }
    if audio.len() > MAX_AUDIO_BASE64_BYTES {
        return Err("Live-voice audio chunk is too large".into());
    }
    BASE64
        .decode(audio.as_bytes())
        .map_err(|error| format!("invalid live-voice PCM chunk: {error}"))?;
    let tx = state
        .session
        .lock()
        .map_err(|_| "live-voice state lock poisoned".to_string())?
        .as_ref()
        .map(|session| session.tx.clone())
        .ok_or_else(|| "Live-voice ASR session is not open".to_string())?;
    tx.send(WsCommand::Json(json!({
        "event_id": event_id("audio"),
        "type": "input_audio_buffer.append",
        "audio": audio
    })))
    .map_err(|_| "Live-voice ASR writer is closed".to_string())
}

#[tauri::command]
pub fn live_control_asr_finish(state: State<'_, LiveControlState>) -> Result<(), String> {
    let tx = state
        .session
        .lock()
        .map_err(|_| "live-voice state lock poisoned".to_string())?
        .as_ref()
        .map(|session| session.tx.clone())
        .ok_or_else(|| "Live-voice ASR session is not open".to_string())?;
    tx.send(WsCommand::Finish)
        .map_err(|_| "Live-voice ASR writer is closed".to_string())
}

#[tauri::command]
pub fn live_control_asr_stop(state: State<'_, LiveControlState>) -> Result<(), String> {
    stop_session(state.inner());
    Ok(())
}

#[tauri::command]
pub async fn live_control_stop(state: State<'_, LiveControlState>) -> Result<(), String> {
    stop_session(state.inner());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qwen_asr_endpoint_targets_the_workspace_and_region() {
        let url =
            qwen_asr_endpoint("workspace-123", "ap-southeast-1", QWEN_ASR_REALTIME_MODEL).unwrap();
        assert_eq!(
            url,
            "wss://workspace-123.ap-southeast-1.maas.aliyuncs.com/api-ws/v1/realtime?model=qwen3-asr-flash-realtime"
        );
        assert!(qwen_asr_endpoint("workspace-123", "unknown", QWEN_ASR_REALTIME_MODEL).is_err());
    }

    #[test]
    fn qwen_asr_session_uses_manual_turn_control() {
        let event = session_update_event(false);
        assert_eq!(event["type"], "session.update");
        assert_eq!(event["session"]["modalities"], json!(["text"]));
        assert_eq!(event["session"]["input_audio_format"], "pcm");
        assert_eq!(event["session"]["sample_rate"], 16000);
        assert!(event["session"]["turn_detection"].is_null());
    }

    #[test]
    fn qwen_asr_continuous_session_enables_server_vad() {
        let event = session_update_event(true);
        assert_eq!(event["type"], "session.update");
        assert_eq!(event["session"]["modalities"], json!(["text"]));
        assert_eq!(event["session"]["turn_detection"]["type"], "server_vad");
        assert_eq!(
            event["session"]["turn_detection"]["silence_duration_ms"],
            700
        );
    }
}
