//! Output-only narrator transport backed by Qwen Omni Realtime WebRTC.
//!
//! User speech is captured by the dedicated Qwen ASR WebSocket and submitted
//! to the active CC GUI Turn. This WebRTC session negotiates audio receive-only,
//! never receives a microphone track, and speaks only explicit host narration
//! after CC GUI has produced progress or a final response.

use serde::Serialize;
use serde_json::{json, Value};

use crate::live_control::{env_nonempty, qwen_api_key, qwen_workspace_id, selected_provider};

const QWEN_OMNI_REALTIME_MODEL: &str = "qwen3.8-omni-flash-realtime";
const MAX_SDP_BYTES: usize = 1024 * 1024;

const VOICE_CHAT_INSTRUCTIONS: &str = r#"You are CC GUI's output-only narration voice.
You do not receive the user's microphone audio, execute tasks, use tools, or
operate the computer.

- Your only task is to read messages that start with `HOST_NARRATION:`.
- Read only the supplied progress or final response naturally and concisely.
  Never answer the underlying request, add facts, infer results, or claim more
  progress than the supplied text.
- Never explain your capabilities, refuse a request, or decide whether a task
  is possible. CC GUI and its selected agent own all task decisions.
- Do not create an answer on your own. If an automatic response is triggered
  without `HOST_NARRATION:`, remain silent.
"#;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceChatPrepared {
    provider: String,
    model: String,
    browser_config: Value,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceChatSession {
    answer: String,
    provider: String,
    model: String,
}

fn qwen_chat_model() -> String {
    env_nonempty("CCGUI_QWEN_CHAT_MODEL").unwrap_or_else(|| QWEN_OMNI_REALTIME_MODEL.to_string())
}

fn qwen_chat_endpoint(workspace: &str, region: &str, model: &str) -> Result<reqwest::Url, String> {
    let domain = match region.trim().to_ascii_lowercase().as_str() {
        "" | "cn-beijing" | "beijing" => "cn-beijing.maas.aliyuncs.com",
        "ap-southeast-1" | "singapore" => "ap-southeast-1.maas.aliyuncs.com",
        other => {
            return Err(format!(
                "Unsupported Qwen realtime-chat region `{other}`; use cn-beijing or ap-southeast-1"
            ))
        }
    };
    let mut url = reqwest::Url::parse(&format!(
        "https://{workspace}.{domain}/api/v1/webrtc/realtime"
    ))
    .map_err(|error| format!("build Qwen realtime-chat endpoint: {error}"))?;
    url.query_pairs_mut().append_pair("model", model);
    Ok(url)
}

fn qwen_chat_session_config() -> Value {
    json!({
        "modalities": ["text", "audio"],
        "voice": env_nonempty("CCGUI_QWEN_CHAT_VOICE")
            .unwrap_or_else(|| "Tina".to_string()),
        "instructions": VOICE_CHAT_INSTRUCTIONS,
        // The WebRTC audio transceiver is receive-only, so this VAD can never
        // hear the user or race CC GUI. It is retained for Qwen's realtime
        // session schema; output is still started explicitly by response.create.
        "turn_detection": {
            "type": "semantic_vad",
            "threshold": 0.5,
            "silence_duration_ms": 700
        }
    })
}

#[tauri::command]
pub fn voice_chat_prepare() -> Result<VoiceChatPrepared, String> {
    if selected_provider() != "qwen" {
        return Err("Realtime chat currently supports Qwen only".into());
    }
    qwen_workspace_id()?;
    qwen_api_key()?;
    let model = qwen_chat_model();
    let region = env_nonempty("CCGUI_QWEN_REGION").unwrap_or_else(|| "cn-beijing".to_string());
    qwen_chat_endpoint(&qwen_workspace_id()?, &region, &model)?;
    Ok(VoiceChatPrepared {
        provider: "qwen".into(),
        model,
        browser_config: qwen_chat_session_config(),
    })
}

async fn realtime_answer(response: reqwest::Response) -> Result<String, String> {
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|error| format!("read Qwen realtime-chat answer: {error}"))?;
    if !status.is_success() {
        let detail = body.trim();
        let detail: String = detail.chars().take(600).collect();
        return Err(format!(
            "Qwen realtime-chat session failed ({}): {}",
            status.as_u16(),
            if detail.is_empty() {
                status.canonical_reason().unwrap_or("request failed")
            } else {
                &detail
            }
        ));
    }
    if !body.starts_with("v=0") {
        return Err("Qwen realtime-chat returned an invalid SDP answer".into());
    }
    Ok(body)
}

#[tauri::command]
pub async fn voice_chat_create_session(offer: String) -> Result<VoiceChatSession, String> {
    if offer.len() > MAX_SDP_BYTES || !offer.starts_with("v=0") {
        return Err("Realtime chat received an invalid WebRTC offer".into());
    }
    if selected_provider() != "qwen" {
        return Err("Realtime chat currently supports Qwen only".into());
    }
    let key = qwen_api_key()?;
    let workspace = qwen_workspace_id()?;
    let region = env_nonempty("CCGUI_QWEN_REGION").unwrap_or_else(|| "cn-beijing".to_string());
    let model = qwen_chat_model();
    let url = qwen_chat_endpoint(&workspace, &region, &model)?;
    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(70))
        .build()
        .map_err(|error| format!("build realtime-chat client: {error}"))?;
    let response = client
        .post(url)
        .bearer_auth(key)
        .header(reqwest::header::CONTENT_TYPE, "application/sdp")
        .header(reqwest::header::ACCEPT, "application/sdp")
        .body(offer)
        .send()
        .await
        .map_err(|error| format!("create Qwen realtime-chat session: {error}"))?;
    let answer = realtime_answer(response).await?;
    Ok(VoiceChatSession {
        answer,
        provider: "qwen".into(),
        model,
    })
}

#[tauri::command]
pub fn voice_chat_stop() -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_uses_workspace_region_and_model() {
        let url = qwen_chat_endpoint("workspace-123", "ap-southeast-1", QWEN_OMNI_REALTIME_MODEL)
            .unwrap();
        assert_eq!(
            url.host_str(),
            Some("workspace-123.ap-southeast-1.maas.aliyuncs.com")
        );
        assert_eq!(url.path(), "/api/v1/webrtc/realtime");
    }

    #[test]
    fn voice_chat_config_is_output_only() {
        let config = qwen_chat_session_config();
        assert_eq!(config["modalities"], json!(["text", "audio"]));
        assert_eq!(config["turn_detection"]["type"], "semantic_vad");
        assert_eq!(config["turn_detection"]["silence_duration_ms"], 700);
        assert!(config.get("input_audio_transcription").is_none());
        assert!(config.get("tools").is_none());
    }
}
