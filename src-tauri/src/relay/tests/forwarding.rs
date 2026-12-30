use super::*;
use crate::relay::forwarding::{spawn_http, PendingHttp};
use crate::relay::socket::spawn_socket;
use tokio::task::JoinSet;

/// A path that is not a path must never leave 127.0.0.1: `@host/…` in an
/// Open frame would otherwise be parsed as userinfo and the local request
/// would go to a host of the remote's choosing.
#[tokio::test]
async fn a_remote_path_that_is_not_a_path_is_rejected() {
    let (out, mut rx) = mpsc::channel(1);
    let mut tasks = JoinSet::new();
    spawn_http(
        &mut tasks,
        7,
        PendingHttp {
            method: "GET".into(),
            path: "@169.254.169.254/latest/meta-data".into(),
            headers: HashMap::new(),
            body: Vec::new(),
        },
        9, // nothing listens; the request must never be attempted
        out,
        reqwest::Client::new(),
    );

    let Some(OutFrame::Text(text)) = rx.recv().await else {
        panic!("an invalid path answers with an error frame");
    };
    let frame: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(frame["t"], "error");
    assert_eq!(frame["id"], 7);
    assert!(frame["message"].as_str().unwrap().contains("路径"));
}

/// Collect this stream's frames until it closes, folding them into
/// (status, body). Panics on an `error` frame: the tests below all describe
/// hops that must succeed.
async fn drain_stream(frames: &mut mpsc::Receiver<OutFrame>, id: u64) -> (Option<u64>, Vec<u8>) {
    let mut status = None;
    let mut body = Vec::new();
    loop {
        let text = match tokio::time::timeout(std::time::Duration::from_secs(5), frames.recv())
            .await
            .expect("the stream produced no frame")
            .expect("the stream ended without closing")
        {
            OutFrame::Text(text) => text,
            OutFrame::Ping(_) => continue,
        };
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["id"], id, "every frame carries its stream id");
        match value["t"].as_str().unwrap() {
            "head" => status = value["status"].as_u64(),
            "data" => body.extend(b64_to_bytes(value["b64"].as_str().unwrap())),
            "close" => return (status, body),
            other => panic!("unexpected {other} frame: {text}"),
        }
    }
}

/// The HTTP hop end to end: the bridge sees the phone's method, path and
/// body, the answer comes back as head → data → close, and the hop carries
/// exactly one `VIA_HEADER` — ours. A phone that sends its own copy is
/// telling the bridge how to classify itself, which is the gate's input.
#[tokio::test]
async fn http_stream_round_trips_and_owns_the_via_tag() {
    #[derive(Clone)]
    struct Seen(Arc<Mutex<Vec<String>>>);

    let seen = Seen(Arc::new(Mutex::new(Vec::new())));
    let bridge = axum::Router::new()
        .route(
            "/echo",
            axum::routing::post(
                |axum::extract::State(seen): axum::extract::State<Seen>,
                 headers: axum::http::HeaderMap,
                 body: String| async move {
                    seen.0.lock().push(
                        headers
                            .get_all(VIA_HEADER)
                            .iter()
                            .map(|value| value.to_str().unwrap_or_default().to_string())
                            .collect::<Vec<_>>()
                            .join(","),
                    );
                    (axum::http::StatusCode::CREATED, body)
                },
            ),
        )
        .with_state(seen.clone());
    let port = serve_local(bridge).await;

    let (out, mut frames) = mpsc::channel::<OutFrame>(32);
    let mut headers = HashMap::new();
    // The phone's own claim about the hop, and a hop-by-hop header that
    // would describe a body length reqwest is about to set itself.
    headers.insert(VIA_HEADER.to_string(), "lan".to_string());
    headers.insert("content-length".to_string(), "999".to_string());
    let mut tasks = JoinSet::new();
    spawn_http(
        &mut tasks,
        7,
        PendingHttp {
            method: "POST".into(),
            path: "/echo".into(),
            headers,
            body: b"hello relay".to_vec(),
        },
        port,
        out,
        reqwest::Client::new(),
    );

    let (status, body) = drain_stream(&mut frames, 7).await;
    assert_eq!(status, Some(201));
    assert_eq!(String::from_utf8(body).unwrap(), "hello relay");
    assert_eq!(
        seen.0.lock().as_slice(),
        ["relay"],
        "one via header, ours: the phone may neither add nor replace it"
    );
}

/// Socket payloads keep their frame type in both directions. The bridge
/// speaks JSON text and the app's client parses text; when this regressed,
/// every reply reached the browser as bytes and the web UI rendered empty.
#[tokio::test]
async fn socket_frames_keep_text_and_binary_apart() {
    let bridge = axum::Router::new().route(
        "/ws",
        axum::routing::get(|ws: axum::extract::WebSocketUpgrade| async move {
            ws.on_upgrade(|mut socket| async move {
                use axum::extract::ws::Message as Axum;
                // Echo each frame back in the kind it arrived in.
                while let Some(Ok(message)) = socket.recv().await {
                    let echo = match message {
                        Axum::Text(text) => Axum::Text(text),
                        Axum::Binary(bytes) => Axum::Binary(bytes),
                        Axum::Close(_) => break,
                        _ => continue,
                    };
                    if socket.send(echo).await.is_err() {
                        break;
                    }
                }
            })
        }),
    );
    let port = serve_local(bridge).await;

    let (out, mut frames) = mpsc::channel::<OutFrame>(32);
    let mut tasks = JoinSet::new();
    let live = spawn_socket(&mut tasks, 11, "/ws".into(), HashMap::new(), port, out);
    let text_payload = br#"{"type":"hello"}"#.to_vec();
    // Deliberately not UTF-8: a binary frame decoded as text would corrupt.
    let binary_payload = vec![0xff, 0x00, 0x01];
    live.frames
        .send((text_payload.clone(), true))
        .await
        .unwrap();
    live.frames
        .send((binary_payload.clone(), false))
        .await
        .unwrap();

    let mut got = Vec::new();
    while got.len() < 2 {
        let text = match tokio::time::timeout(std::time::Duration::from_secs(5), frames.recv())
            .await
            .expect("the socket produced no frame")
            .expect("the socket closed before both echoes")
        {
            OutFrame::Text(text) => text,
            OutFrame::Ping(_) => continue,
        };
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        if value["t"] == "data" {
            got.push((
                b64_to_bytes(value["b64"].as_str().unwrap()),
                value["text"].as_bool(),
            ));
        }
    }
    assert_eq!(got[0], (text_payload, Some(true)), "text stays text");
    assert_eq!(got[1], (binary_payload, Some(false)), "bytes stay bytes");
    live.task.abort();
}

/// `serve` assembles `open` + every `body` + `end` into one request. The
/// Worker splits bodies across frames as a matter of course, so dropping
/// one would silently truncate an upload rather than fail it.
#[tokio::test]
async fn serve_assembles_a_split_body_before_dispatching() {
    let bridge = axum::Router::new().route(
        "/upload",
        axum::routing::post(|body: String| async move { body }),
    );
    let bridge_port = serve_local(bridge).await;

    let scripted = Arc::new(vec![
        serde_json::json!({"t":"open","id":3,"method":"POST","path":"/upload","headers":{}})
            .to_string(),
        serde_json::json!({"t":"body","id":3,"b64":bytes_to_b64(b"first ")}).to_string(),
        serde_json::json!({"t":"body","id":3,"b64":bytes_to_b64(b"second")}).to_string(),
        serde_json::json!({"t":"end","id":3}).to_string(),
    ]);
    let (got_tx, mut got_rx) = mpsc::channel::<OutFrame>(32);
    let worker = axum::Router::new()
        .route(
            "/agent",
            axum::routing::get(
                |axum::extract::State((scripted, got)): axum::extract::State<(
                    Arc<Vec<String>>,
                    mpsc::Sender<OutFrame>,
                )>,
                 ws: axum::extract::WebSocketUpgrade| async move {
                    ws.on_upgrade(move |mut socket| async move {
                        use axum::extract::ws::Message as Axum;
                        for frame in scripted.iter() {
                            if socket.send(Axum::Text(frame.clone().into())).await.is_err() {
                                return;
                            }
                        }
                        while let Some(Ok(Axum::Text(text))) = socket.recv().await {
                            if got.send(OutFrame::Text(text.to_string())).await.is_err() {
                                return;
                            }
                        }
                    })
                },
            ),
        )
        .with_state((scripted, got_tx));
    let worker_port = serve_local(worker).await;

    let (socket, _) =
        tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{worker_port}/agent"))
            .await
            .unwrap();
    let (stop_tx, stop_rx) = watch::channel(false);
    let served = tokio::spawn(async move {
        let mut stop = stop_rx;
        serve(socket, || Some(bridge_port), &mut stop).await;
    });

    let (status, body) = drain_stream(&mut got_rx, 3).await;
    assert_eq!(status, Some(200));
    assert_eq!(
        String::from_utf8(body).unwrap(),
        "first second",
        "both body frames have to reach the bridge"
    );

    stop_tx.send(true).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), served)
        .await
        .unwrap()
        .unwrap();
}

async fn bridge(label: &'static str) -> u16 {
    serve_local(
        axum::Router::new()
            .route("/probe", axum::routing::get(move || async move { label }))
            .route(
                "/ws",
                axum::routing::get(move |ws: axum::extract::WebSocketUpgrade| async move {
                    ws.on_upgrade(move |mut socket| async move {
                        let _ = socket
                            .send(axum::extract::ws::Message::Text(label.into()))
                            .await;
                        let _ = socket.send(axum::extract::ws::Message::Close(None)).await;
                    })
                }),
            ),
    )
    .await
}

#[tokio::test]
async fn relay_streams_follow_bridge_stop_and_restart_without_reconnecting() {
    let first = bridge("first bridge").await;
    let replacement = bridge("replacement bridge").await;
    let target = Arc::new(Mutex::new(Some(first)));
    let (agent, mut worker) = socket_pair().await;
    let resolver = Arc::clone(&target);
    let (stop_tx, mut stop) = watch::channel(false);
    let served = tokio::spawn(async move {
        serve(agent, move || *resolver.lock(), &mut stop).await;
    });

    // Keep the first listener alive: hitting a stale port must be detected
    // even when that port accepts connections instead of refusing them.
    for (index, (port, expected)) in [
        (Some(first), Some("first bridge")),
        (None, None),
        (Some(replacement), Some("replacement bridge")),
    ]
    .into_iter()
    .enumerate()
    {
        *target.lock() = port;
        for ws in [false, true] {
            let id = (index * 2 + usize::from(ws)) as u64;
            let path = if ws { "/ws" } else { "/probe" };
            worker
                .send(Message::Text(
                    serde_json::json!({
                        "t":"open", "id":id, "ws":ws, "method":"GET", "path":path, "headers":{}
                    })
                    .to_string()
                    .into(),
                ))
                .await
                .unwrap();
            if !ws {
                worker
                    .send(Message::Text(
                        serde_json::json!({"t":"end","id":id}).to_string().into(),
                    ))
                    .await
                    .unwrap();
            }
            let mut body = Vec::new();
            let mut error = None;
            loop {
                let message =
                    tokio::time::timeout(std::time::Duration::from_secs(5), worker.next())
                        .await
                        .expect("stream stalled")
                        .unwrap()
                        .unwrap();
                let Message::Text(text) = message else {
                    continue;
                };
                let frame: serde_json::Value = serde_json::from_str(&text).unwrap();
                assert_eq!(frame["id"], id);
                match frame["t"].as_str().unwrap() {
                    "head" => assert_eq!(frame["status"], 200),
                    "data" => body.extend(b64_to_bytes(frame["b64"].as_str().unwrap())),
                    "error" => {
                        error = Some(frame["message"].clone());
                        break;
                    }
                    "close" => break,
                    other => panic!("unexpected frame: {other}"),
                }
            }
            match expected {
                Some(label) => {
                    assert_eq!(error, None);
                    assert_eq!(body, label.as_bytes());
                }
                None => assert!(
                    error.is_some(),
                    "a stopped bridge must not use the old port"
                ),
            }
        }
    }

    stop_tx.send(true).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), served)
        .await
        .unwrap()
        .unwrap();
}
