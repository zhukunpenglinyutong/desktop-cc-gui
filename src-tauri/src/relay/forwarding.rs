//! Forward HTTP requests through the local bridge and return streaming responses.

use futures_util::StreamExt;
use std::collections::HashMap;
use tokio::sync::mpsc;
use tokio::task::{AbortHandle, JoinSet};

use super::wire::{bytes_to_b64, send, ClientFrame, OutFrame};
use super::{HOP_HEADERS, VIA_HEADER};

/// An HTTP stream that has been announced but not yet fully received.
pub(super) struct PendingHttp {
    pub(super) method: String,
    pub(super) path: String,
    pub(super) headers: HashMap<String, String>,
    pub(super) body: Vec<u8>,
}

pub(super) fn spawn_http(
    tasks: &mut JoinSet<u64>,
    id: u64,
    pending: PendingHttp,
    port: u16,
    out: mpsc::Sender<OutFrame>,
    client: reqwest::Client,
) -> AbortHandle {
    tasks.spawn(async move {
        forward_http(id, pending, port, out, client).await;
        id
    })
}

/// Serve one HTTP stream against the local bridge and stream it back.
async fn forward_http(
    id: u64,
    pending: PendingHttp,
    port: u16,
    out: mpsc::Sender<OutFrame>,
    client: reqwest::Client,
) {
    // The path comes from a remote Open frame; only a real path keeps the
    // 127.0.0.1 authority — `@host/…` would be parsed as userinfo and the
    // request would leave the machine for a host of the caller's choice.
    if !pending.path.starts_with('/') {
        let _ = send(
            &out,
            &ClientFrame::Error {
                id,
                message: format!("请求路径无效：{}", pending.path),
            },
        )
        .await;
        return;
    }
    let url = format!("http://127.0.0.1:{port}{}", pending.path);
    let method =
        reqwest::Method::from_bytes(pending.method.as_bytes()).unwrap_or(reqwest::Method::GET);
    let mut request = client.request(method, &url).header(VIA_HEADER, "relay");
    for (name, value) in &pending.headers {
        if HOP_HEADERS.contains(&name.to_ascii_lowercase().as_str()) {
            continue;
        }
        request = request.header(name, value);
    }
    let response = match request.body(pending.body).send().await {
        Ok(response) => response,
        Err(e) => {
            let _ = send(
                &out,
                &ClientFrame::Error {
                    id,
                    message: format!("本机请求失败：{e}"),
                },
            )
            .await;
            return;
        }
    };

    send_response(id, response, &out).await;
}

async fn send_response(id: u64, response: reqwest::Response, out: &mpsc::Sender<OutFrame>) {
    let status = response.status().as_u16();
    let mut headers = HashMap::new();
    for (name, value) in response.headers() {
        let name = name.as_str().to_ascii_lowercase();
        if HOP_HEADERS.contains(&name.as_str()) {
            continue;
        }
        if let Ok(value) = value.to_str() {
            headers.insert(name, value.to_string());
        }
    }
    if send(
        out,
        &ClientFrame::Head {
            id,
            status,
            headers,
        },
    )
    .await
    .is_err()
    {
        return;
    }

    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        match chunk {
            Ok(bytes) => {
                if send(
                    out,
                    &ClientFrame::Data {
                        id,
                        b64: bytes_to_b64(&bytes),
                        text: None,
                    },
                )
                .await
                .is_err()
                {
                    return;
                }
            }
            Err(e) => {
                let _ = send(
                    out,
                    &ClientFrame::Error {
                        id,
                        message: format!("读取响应失败：{e}"),
                    },
                )
                .await;
                return;
            }
        }
    }
    let _ = send(out, &ClientFrame::Close { id }).await;
}
