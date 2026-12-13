use super::*;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::time::timeout;

async fn subscribe(api: ApiFlavor) -> (TcpStream, mpsc::Receiver<Value>, oneshot::Receiver<bool>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = ServerHandle::from_json(&json!({
        "origin": format!("http://{}", listener.local_addr().unwrap()), "api": api.as_str(),
    }))
    .unwrap();
    let (rx, ready) = spawn_event_stream(&server, "/test", "ses_test".into());
    let (mut socket, _) = listener.accept().await.unwrap();
    let mut reader = BufReader::new(&mut socket);
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    assert!(line.starts_with(match api {
        ApiFlavor::V1 => "GET /event?",
        ApiFlavor::V2 => "GET /api/event ",
    }));
    loop {
        line.clear();
        assert!(reader.read_line(&mut line).await.unwrap() > 0);
        if line == "\r\n" {
            break;
        }
    }
    (socket, rx, ready)
}

async fn start(socket: &mut TcpStream, ready: oneshot::Receiver<bool>) {
    socket.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
    ).await.unwrap();
    assert!(ready.await.unwrap());
}

async fn chunk(socket: &mut TcpStream, data: &[u8]) {
    let mut bytes = format!("{:x}\r\n", data.len()).into_bytes();
    bytes.extend_from_slice(data);
    bytes.extend_from_slice(b"\r\n");
    socket.write_all(&bytes).await.unwrap();
}

#[tokio::test]
async fn split_utf8_and_delimiters_preserve_each_delta_once() {
    for api in [ApiFlavor::V2, ApiFlavor::V1] {
        let (mut socket, mut rx, ready) = subscribe(api).await;
        start(&mut socket, ready).await;
        let (data, delimiter) = match api {
            ApiFlavor::V1 => ("properties", "\n\n"),
            ApiFlavor::V2 => ("data", "\r\n\r\n"),
        };
        let event = json!({"type": "session.text.delta", (data): {"sessionID": "ses_test", "delta": "中文😀"}});
        let line = format!("data: {event}{delimiter}");
        for byte in line.as_bytes() {
            chunk(&mut socket, std::slice::from_ref(byte)).await;
        }
        chunk(&mut socket, b"data: {\"data\":{\"sessionID\":\"other\"}}\n\ndata: {\"data\":{\"sessionID\":\"ses_test\"}}\n\n").await;
        assert_eq!(
            timeout(Duration::from_secs(2), rx.recv()).await.unwrap(),
            Some(event)
        );
        assert_eq!(
            timeout(Duration::from_secs(2), rx.recv()).await.unwrap(),
            Some(json!({"data":{"sessionID":"ses_test"}}))
        );
    }
}

#[tokio::test]
async fn dropping_the_receiver_closes_even_an_idle_subscription() {
    for connected in [true, false] {
        let (mut socket, mut rx, ready) = subscribe(ApiFlavor::V2).await;
        if connected {
            start(&mut socket, ready).await;
            // Drain a final event first, so unread bytes cannot turn FIN into
            // a reset. No further traffic should be needed to release the socket.
            chunk(&mut socket, b"data: {\"type\":\"heartbeat\"}\r\n\r\ndata: {\"data\":{\"sessionID\":\"ses_test\"}}\r\n\r\n").await;
            assert!(timeout(Duration::from_secs(2), rx.recv())
                .await
                .unwrap()
                .is_some());
        }
        drop(rx);
        let eof = timeout(Duration::from_secs(2), socket.read(&mut [0; 1])).await;
        assert_eq!(
            eof.expect("reader still waiting for a matching event")
                .unwrap(),
            0
        );
    }
}
