use super::*;

use super::super::session::{session_missing, session_runs, session_start, SessionStart};
#[test]
fn existing_conversations_are_resumed_instead_of_recreated() {
    assert_eq!(session_start(None), SessionStart::Create);
    assert_eq!(session_start(Some(" ")), SessionStart::Create);
    assert_eq!(
        session_start(Some(" session-existing ")),
        SessionStart::Resume("session-existing")
    );
}

/// The existence probe sends a read-only `session/page` cut at -1 and
/// reports "missing" only for `session/not-found`; a stored session or any
/// other failure keeps the resume path.
#[tokio::test]
async fn session_probe_flags_only_not_found_as_missing() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let bodies = Arc::new(StdMutex::new(Vec::<Value>::new()));
    let seen = Arc::clone(&bodies);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let body = loop {
                let n = socket.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    break None;
                }
                raw.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&raw).to_string();
                let Some((head, body)) = text.split_once("\r\n\r\n") else {
                    continue;
                };
                let length = head
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                    })
                    .unwrap_or(0);
                if body.len() >= length {
                    break serde_json::from_str::<Value>(body).ok();
                }
            };
            let Some(body) = body else { continue };
            let session = body
                .pointer("/payload/args/request/address/sessionId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            seen.lock().unwrap().push(body);
            let result = match session.as_str() {
                "session-gone" => {
                    json!({ "ok": false, "error": { "code": "session/not-found", "message": "not found" } })
                }
                "session-locked" => {
                    json!({ "ok": false, "error": { "code": "session/writer-held", "message": "held" } })
                }
                _ => json!({ "ok": true, "value": { "records": [], "hasMore": true } }),
            };
            let reply = json!({ "type": "server-response", "result": result }).to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                reply.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
        }
    });

    assert!(session_missing(&origin, "session-gone").await);
    assert!(!session_missing(&origin, "session-live").await);
    assert!(!session_missing(&origin, "session-locked").await);

    let bodies = bodies.lock().unwrap().clone();
    assert_eq!(bodies.len(), 3, "{bodies:?}");
    assert_eq!(bodies[0]["method"], "session/page");
    assert_eq!(
        bodies[0]["payload"]["args"]["request"],
        json!({
            "address": { "kind": "session", "sessionId": "session-gone" },
            "throughSeq": -1,
            "maxMessages": 1,
        })
    );
}

/// "Send now" stops the running turn and sends at once; the new send must
/// wait until the stopped run on the same session has finished.
#[tokio::test]
async fn a_send_waits_for_the_previous_run_on_its_session() {
    let running = AtomicBool::new(false);
    let previous = SessionRun::enter("session-run-wait", &running).await;
    let next = tokio::spawn(async {
        let running = AtomicBool::new(false);
        let _held = SessionRun::enter("session-run-wait", &running).await;
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !next.is_finished(),
        "must wait while the previous run holds the session"
    );
    drop(previous);
    tokio::time::timeout(Duration::from_secs(2), next)
        .await
        .expect("enters once the previous run is gone")
        .unwrap();
    assert!(!session_runs().contains_key("session-run-wait"));

    // A stop while waiting cuts the wait short.
    let _held = SessionRun::enter("session-run-stop", &running).await;
    let stopped = AtomicBool::new(true);
    let started = tokio::time::Instant::now();
    let _other = SessionRun::enter("session-run-stop", &stopped).await;
    assert!(started.elapsed() < Duration::from_millis(100));
}

#[tokio::test]
async fn interrupted_resume_cannot_create_a_replacement_session() {
    use axum::{routing::post, Json, Router};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let killed = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(&killed);
    let (tx, mut calls) = tokio::sync::mpsc::unbounded_channel();
    let rpc = move |Json(body): Json<Value>| {
        let stop = Arc::clone(&stop);
        let tx = tx.clone();
        async move {
            let method = body["method"].as_str().unwrap();
            tx.send(method.to_owned()).unwrap();
            let result = match method {
                "workspace/create" => json!({"ok":true,"value":{"workspace":{"workspaceId":"ws"}}}),
                "session/page" => {
                    stop.store(true, Ordering::SeqCst);
                    json!({"ok":false,"error":{"code":"session/not-found","message":"gone"}})
                }
                _ => json!({"ok":true,"value":{"sessionId":"replacement"}}),
            };
            Json(json!({"type":"server-response","result":result}))
        }
    };
    let app = Router::new().route("/api/{*method}", post(rpc));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (core, _, _) = test_core();
    let req = SendRequest {
        session_id: Some("old".into()),
        workspace: std::env::temp_dir(),
        prompt: "fixture".into(),
        images: vec![],
        model: None,
        prompt_contributions: vec![],
        native_compact: false,
        effort: None,
        service_tier: None,
        permission: None,
        additional_dirs: vec![],
        provider_id: None,
        computer_use: None,
        memory_bot: None,
        allowed_tools: None,
        no_tools: false,
        workspace_extensions: false,
    };
    let mut state = TurnState::new(req.session_id.clone());
    let result = connected_turn(
        &core,
        &mut state,
        &mut TurnView::default(),
        &req,
        origin,
        &killed,
    )
    .await;
    server.abort();
    assert!(result.is_ok());
    assert_eq!(calls.try_recv().unwrap(), "workspace/create");
    assert_eq!(calls.try_recv().unwrap(), "session/page");
    assert!(calls.try_recv().is_err(), "extra request after stop");
    assert_eq!(state.native_session_id, req.session_id);
}
