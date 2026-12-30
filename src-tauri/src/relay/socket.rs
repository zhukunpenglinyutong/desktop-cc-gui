//! Relay a single WebSocket stream without changing its frame types.

use futures_util::{SinkExt, StreamExt};
use std::collections::HashMap;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{http, Message};

use super::wire::{bytes_to_b64, send, ClientFrame, OutFrame};
use super::{HOP_HEADERS, VIA_HEADER};

/// A live socket stream, with the handle needed to drop it on `close`.
pub(super) struct LiveSocket {
    /// Frame bytes plus whether they are a text frame (see `spawn_socket`).
    pub(super) frames: mpsc::Sender<(Vec<u8>, bool)>,
    pub(super) task: tokio::task::AbortHandle,
}

/// Dial the bridge's socket route and pipe payloads both ways.
pub(super) fn spawn_socket(
    tasks: &mut JoinSet<u64>,
    id: u64,
    path: String,
    headers: HashMap<String, String>,
    port: u16,
    out: mpsc::Sender<OutFrame>,
) -> LiveSocket {
    let (frames_tx, frames_rx) = mpsc::channel::<(Vec<u8>, bool)>(256);
    let task = tasks.spawn(async move {
        forward_socket(id, path, headers, port, out, frames_rx).await;
        id
    });
    LiveSocket {
        frames: frames_tx,
        task,
    }
}

fn socket_request(
    path: &str,
    headers: &HashMap<String, String>,
    port: u16,
) -> Option<http::Request<()>> {
    if !path.starts_with('/') {
        return None;
    }
    let target = format!("ws://127.0.0.1:{port}{path}");
    let mut request = target.into_client_request().ok()?;
    request.headers_mut().insert(
        http::HeaderName::from_static(VIA_HEADER),
        http::HeaderValue::from_static("relay"),
    );
    for (name, value) in headers {
        // HOP_HEADERS carries VIA_HEADER, so the tag set just above cannot
        // be overwritten by a phone that sent its own — `insert` below
        // would otherwise replace it and the bridge would stop seeing the
        // request as relayed. `origin` and the handshake's own
        // `sec-websocket-*` belong to this hop only.
        if HOP_HEADERS.contains(&name.to_ascii_lowercase().as_str())
            || name.to_ascii_lowercase().starts_with("sec-websocket")
            || name.eq_ignore_ascii_case("origin")
        {
            continue;
        }
        if let (Ok(name), Ok(value)) = (
            name.parse::<http::HeaderName>(),
            value.parse::<http::HeaderValue>(),
        ) {
            request.headers_mut().insert(name, value);
        }
    }
    Some(request)
}

async fn forward_socket(
    id: u64,
    path: String,
    headers: HashMap<String, String>,
    port: u16,
    out: mpsc::Sender<OutFrame>,
    mut frames_rx: mpsc::Receiver<(Vec<u8>, bool)>,
) {
    let Some(request) = socket_request(&path, &headers, port) else {
        let _ = send(
            &out,
            &ClientFrame::Error {
                id,
                message: "socket path is invalid".into(),
            },
        )
        .await;
        return;
    };
    let socket = match tokio_tungstenite::connect_async(request).await {
        Ok((socket, _)) => socket,
        Err(e) => {
            let _ = send(
                &out,
                &ClientFrame::Error {
                    id,
                    message: format!("本机 socket 连接失败：{e}"),
                },
            )
            .await;
            return;
        }
    };
    let (mut ws_tx, mut ws_rx) = socket.split();

    loop {
        tokio::select! {
            frame = frames_rx.recv() => match frame {
                Some((bytes, as_text)) => {
                    // The bridge speaks JSON text; sending the phone's
                    // frames as binary made its handler ignore every one of
                    // them, which is why the web UI stayed empty.
                    let message = if as_text {
                        Message::Text(String::from_utf8_lossy(&bytes).into_owned().into())
                    } else {
                        Message::Binary(bytes.into())
                    };
                    if ws_tx.send(message).await.is_err() {
                        break;
                    }
                }
                None => {
                    let _ = ws_tx.send(Message::Close(None)).await;
                    break;
                }
            },
            message = ws_rx.next() => match message {
                Some(Ok(Message::Binary(bytes))) => {
                    if send(
                        &out,
                        &ClientFrame::Data { id, b64: bytes_to_b64(&bytes), text: Some(false) },
                    )
                    .await
                    .is_err()
                    {
                        break;
                    }
                }
                Some(Ok(Message::Text(text))) => {
                    if send(
                        &out,
                        &ClientFrame::Data { id, b64: bytes_to_b64(text.as_bytes()), text: Some(true) },
                    )
                    .await
                    .is_err()
                    {
                        break;
                    }
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => continue,
            },
        }
    }
    let _ = send(&out, &ClientFrame::Close { id }).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_socket_requires_a_path_and_owns_its_via_header() {
        let mut headers = HashMap::new();
        headers.insert("X-Ccgui-Via".into(), "lan".into());
        headers.insert("Origin".into(), "fixture".into());
        headers.insert("Sec-WebSocket-Protocol".into(), "fixture".into());
        assert!(socket_request("relative/path", &headers, 8080).is_none());
        let request = socket_request("/ws?test=1", &headers, 8080).unwrap();
        assert_eq!(request.uri().to_string(), "ws://127.0.0.1:8080/ws?test=1");
        assert_eq!(request.headers()[VIA_HEADER], "relay");
        assert!(!request.headers().contains_key("origin"));
        assert!(!request.headers().contains_key("sec-websocket-protocol"));
    }
}
