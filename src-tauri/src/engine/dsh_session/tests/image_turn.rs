use super::*;
use axum::{
    extract::WebSocketUpgrade,
    routing::{get, post},
    Json, Router,
};

#[tokio::test]
async fn image_turn_only_mutates_the_confirmed_route_and_respects_stop() {
    for (case, expected_writes, expected_prompt) in [
        ("resume", 1, true),
        ("receipt", 1, true),
        ("refused", 0, false),
        ("unknown", 0, false),
        ("cancel_catalog", 0, false),
        ("cancel_conflict", 1, false),
    ] {
        let killed = Arc::new(AtomicBool::new(false));
        let stop = killed.clone();
        let (tx, mut calls) = tokio::sync::mpsc::unbounded_channel();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let mux = move |ws: WebSocketUpgrade| async move {
            ws.on_upgrade(move |mut socket| async move {
                let mut values = json!({});
                if case != "unknown" {
                    values["modelSelection"] = json!({"next": if case == "resume" {
                        json!({"provider":"B","model":"two"})
                    } else { Value::Null }});
                }
                for (stream, value) in [
                    (
                        STREAM_FOLLOW,
                        json!({"type":"snapshot","projections":{"values":values}}),
                    ),
                    (STREAM_EVENTS, json!({"type":"ready","clientId":"test"})),
                ] {
                    let item = json!({"type":"item","streamId":stream,"value":value});
                    socket
                        .send(axum::extract::ws::Message::Text(item.to_string().into()))
                        .await
                        .unwrap();
                }
                while socket.recv().await.is_some() {}
            })
        };
        let rpc = move |Json(body): Json<Value>| {
            let stop = stop.clone();
            let tx = tx.clone();
            async move {
                let method = body["method"].as_str().unwrap();
                tx.send((method.to_owned(), body["payload"]["args"].clone()))
                    .unwrap();
                let value = match method {
                    "workspace/create" => json!({"workspace":{"workspaceId":"w"}}),
                    "session/page" => json!({"records":[]}),
                    "session/selectModel" => json!({"selected":{"provider":"B","model":"two"}}),
                    "models/catalog" => {
                        if case == "cancel_catalog" {
                            stop.store(true, Ordering::SeqCst);
                        }
                        json!({"groups":[],"default":{"provider":"A","model":"one"}})
                    }
                    "settings/describe" => {
                        json!({"writable":true,"hasDocument":true,"namespaces":[{
                            "ns":"llm-pi-ai","revision":1,"value":{"providers":{"A":{},"B":{}}}
                        }]})
                    }
                    "llm/listConfigurableProviders" => json!([
                        {"provider":"A","settingsNs":"llm-pi-ai"},
                        {"provider":"B","settingsNs":"llm-pi-ai"}
                    ]),
                    _ => Value::Null,
                };
                let result = match (case, method) {
                    ("refused", "session/selectModel") => {
                        json!({"ok":false,"error":{"message":"refused"}})
                    }
                    ("cancel_conflict", "settings/mutate") => {
                        stop.store(true, Ordering::SeqCst);
                        json!({"ok":false,"error":{"code":"settings/conflict"}})
                    }
                    (_, "session/prompt") => {
                        json!({"ok":false,"error":{"message":"prompt received"}})
                    }
                    _ => json!({"ok":true,"value":value}),
                };
                Json(json!({"type":"server-response","result":result}))
            }
        };
        let app = Router::new()
            .route("/api/remote.mux", get(mux))
            .route("/api/{*method}", post(rpc));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let (core, _, _) = test_core();
        let req = SendRequest {
            session_id: Some("image-test".into()),
            workspace: std::env::temp_dir(),
            prompt: "看图".into(),
            images: vec!["data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==".into()],
            model: matches!(case, "receipt" | "refused").then(|| " A / one ".into()),
            prompt_contributions: vec![], native_compact: false, effort: None, service_tier: None,
            permission: None, additional_dirs: vec![], provider_id: None, computer_use: None,
            memory_bot: None, allowed_tools: None, no_tools: false,
        };
        let outcome = connected_turn(
            &core,
            &mut TurnState::new(req.session_id.clone()),
            &mut TurnView::default(),
            &req,
            origin,
            &killed,
        )
        .await;
        server.abort();
        let mut writes = 0;
        let mut prompts = 0;
        while let Ok((method, args)) = calls.try_recv() {
            match method.as_str() {
                "session/selectModel" => assert_eq!(args["request"]["provider"], "A"),
                "settings/mutate" => {
                    writes += 1;
                    let provider = if case == "cancel_conflict" { "A" } else { "B" };
                    assert_eq!(
                        args["ops"][0]["path"],
                        json!(["providers", provider, "defaultInput"])
                    );
                }
                "session/prompt" => {
                    assert_eq!(args["request"]["content"][1]["type"], "image");
                    prompts += 1;
                }
                _ => {}
            }
        }
        assert_eq!(
            (writes, prompts),
            (expected_writes, usize::from(expected_prompt)),
            "{case}: {outcome:?}"
        );
        assert_eq!(outcome.is_ok(), case.starts_with("cancel"), "{case}");
    }
}
