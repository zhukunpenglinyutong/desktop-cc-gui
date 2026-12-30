use super::*;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio::time::timeout;

const DEADLINE: Duration = Duration::from_secs(3);

struct Session {
    worker: tokio_tungstenite::WebSocketStream<TcpStream>,
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl Session {
    async fn start(bridge_port: u16) -> Self {
        let (agent, worker) = socket_pair().await;
        let (stop, mut stop_rx) = watch::channel(false);
        let task = tokio::spawn(async move {
            serve(agent, || Some(bridge_port), &mut stop_rx).await;
        });
        Self { worker, stop, task }
    }

    async fn send(&mut self, message: serde_json::Value) {
        self.worker
            .send(Message::Text(message.to_string().into()))
            .await
            .unwrap();
    }

    async fn request(&mut self, id: u64) {
        self.send(serde_json::json!({
            "t": "open", "id": id, "method": "GET", "path": "/probe"
        }))
        .await;
        self.send(serde_json::json!({"t":"end", "id": id})).await;
    }

    async fn finish(self) {
        self.stop.send(true).unwrap();
        timeout(DEADLINE, self.task)
            .await
            .expect("turning off the relay must release the agent even if a request is hung")
            .unwrap();
    }
}

async fn listen() -> TcpListener {
    TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap()
}

async fn pending_request() -> (Session, TcpStream) {
    let listener = listen().await;
    let mut session = Session::start(listener.local_addr().unwrap().port()).await;
    session.request(1).await;
    let (mut bridge, _) = timeout(DEADLINE, listener.accept()).await.unwrap().unwrap();
    // Confirm that the local request has started before making the cancellation race.
    let mut buf = [0; 256];
    let n = timeout(DEADLINE, bridge.read(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert!(n > 0);
    (session, bridge)
}

async fn expect_closed(mut bridge: TcpStream) {
    let mut remaining = Vec::new();
    timeout(DEADLINE, bridge.read_to_end(&mut remaining))
        .await
        .expect("a cancelled HTTP request must release the bridge connection")
        .unwrap();
}

#[tokio::test]
async fn stopping_releases_an_http_stream_waiting_for_headers() {
    let (session, bridge) = pending_request().await;
    session.finish().await;
    expect_closed(bridge).await;
}

#[tokio::test]
async fn close_after_end_cancels_the_http_hop_without_dropping_the_session() {
    let (mut session, bridge) = pending_request().await;
    session.send(serde_json::json!({"t":"close", "id":1})).await;
    expect_closed(bridge).await;
    assert!(!session.task.is_finished());
    session.finish().await;
}

#[tokio::test]
async fn redirect_and_cookie_are_forwarded_without_following() {
    let port = serve_local(axum::Router::new().route(
        "/probe",
        axum::routing::get(|| async {
            (
                axum::http::StatusCode::FOUND,
                [("location", "/login"), ("set-cookie", "test=fixture")],
            )
        }),
    ))
    .await;
    let mut session = Session::start(port).await;
    session.request(3).await;
    let head = timeout(DEADLINE, session.worker.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&head.into_data()).unwrap();
    assert_eq!(value["id"], 3);
    assert_eq!(value["t"], "head");
    assert_eq!(value["status"], 302);
    assert_eq!(value["headers"]["location"], "/login");
    assert_eq!(value["headers"]["set-cookie"], "test=fixture");
    session.finish().await;
}

#[tokio::test]
async fn unanswered_ping_ends_the_agent_after_one_more_interval() {
    // Keep the Worker socket open but never poll it, so no Pong is sent.
    let session = Session::start(0).await;
    tokio::time::pause();
    let start = tokio::time::Instant::now();
    timeout(HEARTBEAT_INTERVAL * 3, session.task)
        .await
        .expect("a silent Worker must trigger a redial")
        .unwrap();
    assert!(start.elapsed() >= HEARTBEAT_INTERVAL * 2);
}
