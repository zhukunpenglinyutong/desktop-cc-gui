use futures_util::{SinkExt, StreamExt};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use super::session::{serve, HEARTBEAT_INTERVAL};
use super::wire::{b64_to_bytes, bytes_to_b64, OutFrame};
use super::*;

mod forwarding;
mod lifecycle;
mod pack;
mod retry;

/// Start a router on an ephemeral loopback port; returns the port. Stands
/// in for whichever end the test needs: the local bridge, or the Worker
/// holding the agent socket.
async fn serve_local(router: axum::Router) -> u16 {
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    port
}

async fn socket_pair() -> (
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
) {
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let url = format!("ws://{}/agent", listener.local_addr().unwrap());
    let (agent, worker) = tokio::join!(tokio_tungstenite::connect_async(url), async {
        let (stream, _) = listener.accept().await.unwrap();
        tokio_tungstenite::accept_async(stream).await.unwrap()
    });
    let (agent, _) = agent.unwrap();
    (agent, worker)
}
