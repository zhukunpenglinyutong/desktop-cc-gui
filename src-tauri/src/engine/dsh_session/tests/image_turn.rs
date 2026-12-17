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
        ("agree", 1, true),
        ("provider_changed", 0, false),
        ("model_changed", 0, false),
        ("text_refused", 0, false),
        ("text_agree", 0, true),
        ("text_provider_changed", 0, false),
        ("text_model_changed", 0, false),
        ("text_legacy", 0, true),
        ("slash", 0, true),
        ("collision", 0, false),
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
                if !matches!(case, "unknown" | "text_legacy") {
                    values["modelSelection"] = json!({"next": if matches!(case, "provider_changed" | "text_provider_changed") {
                        json!({"provider":"A","model":"two"})
                    } else if matches!(case, "model_changed" | "text_model_changed") {
                        json!({"provider":"B","model":"one"})
                    } else if matches!(case, "resume" | "agree" | "text_agree") {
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
                    "session/selectModel" if case == "text_legacy" => json!({}),
                    "session/selectModel" if case == "slash" => {
                        json!({"selected":{"provider":"B","model":"org/two"}})
                    }
                    "session/selectModel" => json!({"selected":{"provider":"B","model":"two"}}),
                    "models/catalog" if matches!(case, "slash" | "collision") => {
                        let mut groups =
                            vec![json!({"id":"B","models":[{"id":"two"},{"id":"org/two"}]})];
                        if case == "collision" {
                            groups.push(json!({"id":"B/org","models":[{"id":"two"}]}));
                        }
                        json!({"groups":groups,"failures":[{"id":"offline","name":"Offline","message":"timeout"}]})
                    }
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
                    ("refused" | "text_refused", "session/selectModel") => {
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
            images: if case.starts_with("text_") || matches!(case, "slash" | "collision") {
                vec![]
            } else {
                vec!["data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==".into()]
            },
            model: match case {
                "slash" | "collision" => Some("B/org/two".into()),
                "text_agree" | "text_provider_changed" | "text_model_changed" | "text_legacy" => {
                    Some("B/two".into())
                }
                "receipt" | "refused" | "agree" | "provider_changed" | "model_changed"
                | "text_refused" => Some(" A / one ".into()),
                _ => None,
            },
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
        if case.ends_with("_changed") {
            assert!(outcome.as_ref().unwrap_err().contains("重新选择"));
        }
        if case == "text_refused" {
            assert!(outcome.as_ref().unwrap_err().contains("确认模型"));
        }
        if case == "collision" {
            assert!(outcome.as_ref().unwrap_err().contains("无法唯一确定"));
        }
        let mut selections = 0;
        let mut writes = 0;
        let mut prompts = 0;
        while let Ok((method, args)) = calls.try_recv() {
            match method.as_str() {
                "session/selectModel" => {
                    selections += 1;
                    let (provider, model) = if case == "slash" {
                        ("B", "org/two")
                    } else if req.model.as_deref() == Some("B/two") {
                        ("B", "two")
                    } else {
                        ("A", "one")
                    };
                    assert_eq!(args["request"]["provider"], provider);
                    assert_eq!(args["request"]["model"], model);
                }
                "settings/mutate" => {
                    writes += 1;
                    let provider = if case == "cancel_conflict" { "A" } else { "B" };
                    assert_eq!(
                        args["ops"][0]["path"],
                        json!(["providers", provider, "defaultInput"])
                    );
                }
                "session/prompt" => {
                    if !req.images.is_empty() {
                        assert_eq!(args["request"]["content"][1]["type"], "image");
                    }
                    prompts += 1;
                }
                _ => {}
            }
        }
        assert_eq!(
            selections,
            usize::from(req.model.is_some() && case != "collision"),
            "{case}"
        );
        assert_eq!(
            (writes, prompts),
            (expected_writes, usize::from(expected_prompt)),
            "{case}: {outcome:?}"
        );
        assert_eq!(outcome.is_ok(), case.starts_with("cancel"), "{case}");
    }
}
