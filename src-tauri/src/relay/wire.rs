//! Worker protocol frames and payload encoding.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use tokio::sync::mpsc;

#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
pub(super) enum AgentFrame {
    Open {
        id: u64,
        #[serde(default)]
        ws: bool,
        #[serde(default)]
        method: String,
        #[serde(default)]
        path: String,
        #[serde(default)]
        headers: HashMap<String, String>,
    },
    Body {
        id: u64,
        b64: String,
    },
    End {
        id: u64,
    },
    /// Socket payload: phone → desktop.
    Data {
        id: u64,
        b64: String,
        /// Lets the Worker hand the phone a text frame instead of bytes: the
        /// app's JS client reads JSON, and a Blob used to be dropped.
        #[serde(skip_serializing_if = "Option::is_none")]
        text: Option<bool>,
    },
    Close {
        id: u64,
    },
}

#[derive(Serialize)]
#[serde(tag = "t", rename_all = "lowercase")]
pub(super) enum ClientFrame {
    Head {
        id: u64,
        status: u16,
        headers: HashMap<String, String>,
    },
    Data {
        id: u64,
        b64: String,
        /// Worker-side frame type. Absent from older Workers, which sent
        /// everything as bytes; the bridge's protocol is JSON text, so an
        /// absent flag is read as text.
        #[serde(default)]
        text: Option<bool>,
    },
    Close {
        id: u64,
    },
    Error {
        id: u64,
        message: String,
    },
}

/// What the writer task puts on the wire: protocol replies, plus the liveness
/// ping the read loop schedules.
pub(super) enum OutFrame {
    Text(String),
    Ping(tokio::sync::oneshot::Sender<tokio::time::Instant>),
}

pub(super) async fn send(out: &mpsc::Sender<OutFrame>, frame: &ClientFrame) -> Result<(), ()> {
    let Ok(text) = serde_json::to_string(frame) else {
        return Err(());
    };
    out.send(OutFrame::Text(text)).await.map_err(|_| ())
}

pub(super) fn b64_to_bytes(text: &str) -> Vec<u8> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(text)
        .unwrap_or_default()
}

pub(super) fn bytes_to_b64(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}
