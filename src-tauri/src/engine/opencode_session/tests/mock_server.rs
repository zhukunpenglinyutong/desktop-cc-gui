use super::*;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

pub(super) async fn respond_json(socket: &mut tokio::net::TcpStream, body: &str) {
    let response = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = socket.write_all(response.as_bytes()).await;
}

type Socket = tokio::net::TcpStream;

pub(super) async fn request(socket: &mut Socket) -> (String, Vec<u8>) {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    // Read request line + headers (bodies are small; read per
    // content-length below).
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        if socket.read(&mut byte).await.unwrap_or(0) == 0 {
            break;
        }
        head.push(byte[0]);
        if head.len() > 16384 {
            break;
        }
    }
    let head = String::from_utf8_lossy(&head).to_string();
    let request_line = head.lines().next().unwrap_or("").to_string();
    // Header 名大小写不敏感:本机代理会重写为 Content-Length。
    let content_length: usize = head
        .lines()
        .find_map(|l| {
            let (name, value) = l.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse().ok())
                .flatten()
        })
        .unwrap_or(0);
    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        let _ = socket.read_exact(&mut body).await;
    }
    (request_line, body)
}

pub(super) async fn bind_mock() -> (TcpListener, u16) {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("mock server must bind its port");
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

pub(super) async fn open_stream(socket: &mut Socket) {
    // Chunked SSE stream; keep the connection open.
    let _ = socket
        .write_all(
            b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n",
        )
        .await;
}

pub(super) async fn setup_request(socket: &mut Socket, request_line: &str) -> bool {
    if request_line.starts_with("GET /global/health") {
        respond_json(socket, r#"{"healthy":true,"version":"mock"}"#).await;
    } else if request_line.starts_with("POST /session?") {
        respond_json(socket, r#"{"id":"ses_mock1","slug":"mock"}"#).await;
    } else if request_line.starts_with("GET /event") {
        open_stream(socket).await;
    } else {
        return false;
    }
    true
}

pub(super) async fn question_server(listener: TcpListener, reply_seen_tx: mpsc::Sender<String>) {
    let mut sse_socket = None;
    loop {
        let (mut socket, _) = listener.accept().await.expect("accept");
        let (request_line, body) = request(&mut socket).await;
        if setup_request(&mut socket, &request_line).await {
            if request_line.starts_with("GET /event") {
                sse_socket = Some(socket);
            }
        } else if request_line.starts_with("POST /session/ses_mock1/prompt_async") {
            let _ = socket
                .write_all(b"HTTP/1.1 204 No Content\r\nconnection: close\r\n\r\n")
                .await;
            if let Some(sse) = sse_socket.as_mut() {
                let frames = [
                    json!({"type":"message.part.updated","properties":{"sessionID":"ses_mock1","part":{"id":"p1","messageID":"m1","type":"text"}}}),
                    json!({"type":"message.part.delta","properties":{"sessionID":"ses_mock1","messageID":"m1","partID":"p1","field":"text","delta":"先问一个问题"}}),
                    json!({"type":"question.asked","properties":{"id":"que_mock","sessionID":"ses_mock1","questions":[{"question":"部署到哪?","header":"目标","options":[{"label":"staging"},{"label":"prod"}]}]}}),
                ];
                for frame in frames {
                    let data = format!("data: {frame}\n\n");
                    let chunk = format!("{:x}\r\n{data}\r\n", data.len());
                    let _ = sse.write_all(chunk.as_bytes()).await;
                }
            }
        } else if request_line.starts_with("POST /question/que_mock/reply") {
            let _ = reply_seen_tx
                .send(String::from_utf8_lossy(&body).to_string())
                .await;
            respond_json(&mut socket, "true").await;
            if let Some(sse) = sse_socket.as_mut() {
                let frames = [
                    json!({"type":"message.part.delta","properties":{"sessionID":"ses_mock1","messageID":"m1","partID":"p1","field":"text","delta":",已收到 prod"}}),
                    json!({"type":"session.status","properties":{"sessionID":"ses_mock1","status":{"type":"idle"}}}),
                ];
                for frame in frames {
                    let data = format!("data: {frame}\n\n");
                    let chunk = format!("{:x}\r\n{data}\r\n", data.len());
                    let _ = sse.write_all(chunk.as_bytes()).await;
                }
            }
        } else {
            respond_json(&mut socket, r#"{"error":"unmocked"}"#).await;
        }
    }
}
