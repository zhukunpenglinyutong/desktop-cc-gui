//! A connected Worker has one writer and owns all of its local bridge tasks.

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use std::collections::HashMap;
use tokio::sync::{mpsc, watch};
use tokio::task::{AbortHandle, JoinSet};
use tokio_tungstenite::tungstenite::Message;

use super::forwarding::{spawn_http, PendingHttp};
use super::socket::{spawn_socket, LiveSocket};
use super::wire::{b64_to_bytes, send, AgentFrame, ClientFrame, OutFrame};

type AgentSocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Liveness probe period on a connected agent socket. A Cloudflare blip can
/// leave the socket open at this end with no Durable Object behind it, and the
/// switch keeps reading 已连接; a ping that stays unanswered for a whole period
/// drops the socket so the outer loop redials.
pub(super) const HEARTBEAT_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15);

/// The response deadline starts only once the writer has flushed the ping.
pub(super) fn queue_heartbeat(
    out: &mpsc::Sender<OutFrame>,
    pending: &mut Option<tokio::sync::oneshot::Receiver<tokio::time::Instant>>,
) -> bool {
    let (sent, ack) = tokio::sync::oneshot::channel();
    match out.try_send(OutFrame::Ping(sent)) {
        Ok(()) => {
            *pending = Some(ack);
            true
        }
        Err(mpsc::error::TrySendError::Full(_)) => true,
        Err(mpsc::error::TrySendError::Closed(_)) => false,
    }
}

/// An idle relay may outlive the LAN listener. Fail only this stream while
/// stopped; the next one resolves the replacement without redialing the Worker.
async fn require_bridge_port(
    id: u64,
    port: Option<u16>,
    out: &mpsc::Sender<OutFrame>,
) -> Option<u16> {
    if port.is_none() {
        let _ = send(
            out,
            &ClientFrame::Error {
                id,
                message: "本机 Web 访问已停止".into(),
            },
        )
        .await;
    }
    port
}

/// One connected agent socket: dispatch streams, pump frames until it dies.
pub(super) async fn serve(
    socket: AgentSocket,
    bridge_port: impl Fn() -> Option<u16>,
    stop: &mut watch::Receiver<bool>,
) {
    if *stop.borrow() {
        return;
    }
    let (tx, rx) = socket.split();
    let (out, queue) = mpsc::channel(256);
    let mut streams = Streams::new(out);

    // Keep the stop watch live even if a full queue stalls dispatch or a
    // socket write blocks. Dropping either pump releases its half of the socket.
    tokio::select! {
        biased;
        _ = stop.changed() => {}
        _ = write_frames(tx, queue) => {}
        _ = read_frames(rx, bridge_port, &mut streams) => {}
    }
    streams.tasks.shutdown().await;
}

async fn write_frames(
    mut tx: SplitSink<AgentSocket, Message>,
    mut out_rx: mpsc::Receiver<OutFrame>,
) {
    while let Some(frame) = out_rx.recv().await {
        let (message, ack) = match frame {
            OutFrame::Text(text) => (Message::Text(text.into()), None),
            OutFrame::Ping(sent) => (Message::Ping(Vec::new().into()), Some(sent)),
        };
        if !matches!(
            tokio::time::timeout(HEARTBEAT_INTERVAL * 2, tx.send(message)).await,
            Ok(Ok(()))
        ) {
            break;
        }
        if let Some(sent) = ack {
            let _ = sent.send(tokio::time::Instant::now());
        }
    }
}

async fn read_frames(
    mut rx: SplitStream<AgentSocket>,
    bridge_port: impl Fn() -> Option<u16>,
    streams: &mut Streams,
) {
    // Liveness probe. A Cloudflare blip can take the Durable Object out from
    // under an open socket: nothing arrives, nothing errors, and the switch
    // keeps reading 已连接 while every request answers 503. A ping that no
    // frame follows within one interval is the only signal that the far end is
    // gone, and dropping the socket here is what lets `run_agent` redial.
    let mut heartbeat = tokio::time::interval(HEARTBEAT_INTERVAL);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // First tick fires immediately; the first probe belongs one interval in.
    heartbeat.tick().await;
    let mut pending = None;
    let mut awaiting_reply = false;

    loop {
        let frame = tokio::select! {
            _ = heartbeat.tick() => {
                if awaiting_reply { break; }
                if pending.is_none() && !queue_heartbeat(&streams.out, &mut pending) { break; }
                continue;
            }
            sent = async { pending.as_mut().unwrap().await }, if pending.is_some() => {
                let Ok(sent) = sent else { break };
                pending = None;
                awaiting_reply = true;
                heartbeat.reset_at(sent + HEARTBEAT_INTERVAL);
                continue;
            }
            result = streams.tasks.join_next_with_id(), if !streams.tasks.is_empty() => {
                if let Some(Ok((task_id, stream_id))) = result {
                    streams.completed(stream_id, task_id);
                }
                continue;
            }
            next = rx.next() => {
                // A Pong or any other frame proves the Worker is still alive.
                pending = None;
                awaiting_reply = false;
                match next {
                    Some(Ok(Message::Text(text))) => serde_json::from_str(&text),
                    Some(Ok(Message::Binary(bytes))) => serde_json::from_slice(&bytes),
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    Some(Ok(_)) => continue,
                }
            }
        };
        if let Ok(frame) = frame {
            streams.dispatch(frame, &bridge_port).await;
        }
    }
}

enum LiveStream {
    Http(AbortHandle),
    Socket(LiveSocket),
}

impl LiveStream {
    fn task(&self) -> &AbortHandle {
        match self {
            Self::Http(task) => task,
            Self::Socket(socket) => &socket.task,
        }
    }
}

/// Only the Worker reader mutates these tables. A request remains cancellable
/// after its final body frame, even when the bridge has not yet sent headers.
struct Streams {
    pending: HashMap<u64, PendingHttp>,
    live: HashMap<u64, LiveStream>,
    tasks: JoinSet<u64>,
    out: mpsc::Sender<OutFrame>,
    client: reqwest::Client,
}

impl Streams {
    fn new(out: mpsc::Sender<OutFrame>) -> Self {
        // One client: keep-alive to the local bridge is worth reusing, and the
        // pool dies with the connection.
        let client = reqwest::Client::builder()
            // A pipe, not a browser: following a redirect would swallow the
            // status and any Set-Cookie the phone needs to see.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            pending: HashMap::new(),
            live: HashMap::new(),
            tasks: JoinSet::new(),
            out,
            client,
        }
    }

    async fn dispatch(&mut self, frame: AgentFrame, bridge_port: &impl Fn() -> Option<u16>) {
        match frame {
            AgentFrame::Open {
                id,
                ws,
                method,
                path,
                headers,
            } => {
                self.close(id);
                if ws {
                    let Some(port) = require_bridge_port(id, bridge_port(), &self.out).await else {
                        return;
                    };
                    let socket =
                        spawn_socket(&mut self.tasks, id, path, headers, port, self.out.clone());
                    self.live.insert(id, LiveStream::Socket(socket));
                } else {
                    self.pending.insert(
                        id,
                        PendingHttp {
                            method,
                            path,
                            headers,
                            body: Vec::new(),
                        },
                    );
                }
            }
            AgentFrame::Body { id, b64 } => {
                if let Some(pending) = self.pending.get_mut(&id) {
                    pending.body.extend(b64_to_bytes(&b64));
                }
            }
            AgentFrame::End { id } => {
                let Some(pending) = self.pending.remove(&id) else {
                    return;
                };
                let Some(port) = require_bridge_port(id, bridge_port(), &self.out).await else {
                    return;
                };
                let task = spawn_http(
                    &mut self.tasks,
                    id,
                    pending,
                    port,
                    self.out.clone(),
                    self.client.clone(),
                );
                self.live.insert(id, LiveStream::Http(task));
            }
            AgentFrame::Data { id, b64, text } => {
                self.socket_data(id, &b64, text.unwrap_or(true)).await;
            }
            AgentFrame::Close { id } => self.close(id),
        }
    }

    async fn socket_data(&mut self, id: u64, b64: &str, text: bool) {
        let Some(LiveStream::Socket(socket)) = self.live.get(&id) else {
            return;
        };
        // Waiting here would let one blocked socket freeze all other streams.
        match socket.frames.try_send((b64_to_bytes(b64), text)) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.close(id);
                let _ = send(
                    &self.out,
                    &ClientFrame::Error {
                        id,
                        message: "本机 socket 积压过多，已断开该连接".into(),
                    },
                )
                .await;
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                self.live.remove(&id);
            }
        }
    }

    fn close(&mut self, id: u64) {
        self.pending.remove(&id);
        if let Some(stream) = self.live.remove(&id) {
            stream.task().abort();
        }
    }

    fn completed(&mut self, id: u64, task_id: tokio::task::Id) {
        // A late completion must not retire a new stream that reused the id.
        if self
            .live
            .get(&id)
            .is_some_and(|stream| stream.task().id() == task_id)
        {
            self.live.remove(&id);
        }
    }
}
