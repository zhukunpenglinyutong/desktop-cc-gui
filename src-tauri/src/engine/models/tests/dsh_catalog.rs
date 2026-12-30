use super::*;

use super::super::dsh::{
    dsh_catalog_at, dsh_catalog_result, flatten_llm_models, resolve_dsh_selector,
};
#[test]
fn dsh_catalog_never_invents_unlisted_models() {
    let catalog = serde_json::json!({
        "default": {"provider": "custom", "model": "v1"},
        "groups": [{"id": "a", "models": [{"id": "one", "default": true}]}]
    });
    assert!(flatten_llm_models(&serde_json::json!({"groups": []})).is_empty());
    let models = flatten_llm_models(&catalog);
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "a/one");
    let empty = serde_json::json!({"default": catalog["default"], "groups": []});
    assert!(flatten_llm_models(&empty).is_empty());
    // 多斜杠撞名时，置顶默认模型必须同时核对 provider。
    let colliding = serde_json::json!({
        "default": {"provider": "A/x", "model": "y"},
        "groups": [
            {"id": "A", "models": [{"id": "x/y"}]},
            {"id": "A/x", "models": [{"id": "y"}]}
        ]
    });
    let promoted = flatten_llm_models(&colliding);
    assert_eq!(promoted.len(), 2);
    assert_eq!(promoted[0].provider, "A/x");
    assert_eq!(promoted[0].id, "A/x/y");
}

#[test]
fn dsh_selectors_require_a_unique_provider_and_model() {
    let mut catalog = serde_json::json!({"groups":[
        {"id":"A","models":[{"id":"x/y"},{"id":"one"}]},
        {"id":"A/x","models":[{"id":"y"},{"id":"two"},{"id":"one"}]},
    ]});
    assert_eq!(dsh_catalog_result(&catalog).models.len(), 5);
    assert_eq!(resolve_dsh_selector(&catalog, "A/x/y"), None);
    assert_eq!(resolve_dsh_selector(&catalog, "one"), None);
    assert_eq!(
        resolve_dsh_selector(&catalog, "two"),
        Some(("A/x".into(), "two".into()))
    );
    catalog["failures"] =
        serde_json::json!([{"id":"offline","name":"Offline","message":"timeout"}]);
    assert_eq!(
        resolve_dsh_selector(&catalog, "A/x/two"),
        Some(("A/x".into(), "two".into()))
    );
    assert_eq!(resolve_dsh_selector(&catalog, "two"), None);
    catalog["failures"] = serde_json::json!([{"id":"A"}]);
    assert_eq!(resolve_dsh_selector(&catalog, "A/x/two"), None);
    catalog["failures"] = serde_json::json!([{"message":"unknown provider"}]);
    assert_eq!(resolve_dsh_selector(&catalog, "A/x/two"), None);
    let partial = serde_json::json!({
        "groups":[{"id":"B","models":[{"id":"org/two"}]}],
        "failures":[{"id":"B/org","name":"Other","message":"timeout"}]
    });
    assert_eq!(resolve_dsh_selector(&partial, "B/org/two"), None);
    for bad in [
        serde_json::json!({"models":[{"id":"missing-provider"}]}),
        serde_json::json!({"id":"B"}),
    ] {
        let raw = serde_json::json!({"groups":[{"id":"A","models":[{"id":"one"}]}, bad]});
        let partial = dsh_catalog_result(&raw);
        assert_eq!(partial.models.len(), 1);
        assert!(!partial.authoritative);
    }
}

#[tokio::test]
async fn dsh_cache_discards_stale_empty_and_partial_probes() {
    use serde_json::json;
    let engine = "dsh";
    let key = "test-host";
    let full = json!({"groups": [{"id":"B","models":[{"id":"two"}]}], "failures":[]});
    let empty = json!({"groups":[], "default":{"provider":"removed","model":"gone"}});
    let partial = json!({"groups":[{"id":"A","models":[{"id":"one"}]}],"failures":[{"id":"B"}]});
    let failed = json!({"groups":[], "failures":[{"id":"B"}]});
    let probe = |value| async move { Ok(dsh_probe(dsh_catalog_result(&value))) };
    invalidate_local_catalog(engine);
    let (late, queued) = tokio::join!(
        biased;
        resolve_local_catalog_with(engine, key, false, |_| async {
            tokio::task::yield_now().await;
            probe(partial.clone()).await
        }),
        async {
            invalidate_local_catalog(engine);
            resolve_local_catalog_with(engine, key, false, |_| probe(full.clone())).await
        }
    );
    assert!(late.is_err());
    assert_eq!(queued.unwrap().models[0].id, "B/two");
    for value in [empty, partial, failed] {
        let refreshed = resolve_local_catalog_with(engine, key, true, |_| probe(value.clone()))
            .await
            .unwrap();
        assert_eq!(refreshed.authoritative, value.get("failures").is_none());
        assert_eq!(
            refreshed.models.len(),
            value["groups"].as_array().unwrap().len()
        );
        assert!(read_cached_local_catalog(engine, key).is_none());
        let restored = resolve_local_catalog_with(engine, key, false, |_| probe(full.clone()))
            .await
            .unwrap();
        assert_eq!(restored.models[0].id, "B/two");
    }
    // 强制刷新遇网络/RPC 错误时必须清理旧缓存，避免后续非强制调用继续命中过期宿主。
    let err =
        resolve_local_catalog_with(engine, key, true, |_| async { Err("host down".into()) }).await;
    assert!(err.is_err());
    assert!(read_cached_local_catalog(engine, key).is_none());
    invalidate_local_catalog(engine);
}

#[tokio::test]
async fn dsh_catalog_routes_and_default_selection() {
    use axum::{http::StatusCode, routing::post, Json, Router};
    use serde_json::{json, Value};

    let missing = "typert gateway: models/catalog: no active Remote method exports this endpoint";
    for (status, refusal, legacy) in [
        (200, None, false),
        (404, None, true),
        (200, Some(missing), true),
        (404, Some(missing), true),
        (
            404,
            Some("no active Remote method exports this endpoint."),
            true,
        ),
        (
            200,
            Some("only owner Peers answer forwarded Remote events"),
            false,
        ),
        (404, Some("provider missing"), false),
        (401, None, false),
        (403, None, false),
        (500, None, false),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let (tx, mut calls) = tokio::sync::mpsc::unbounded_channel();
        let handler = move |axum::extract::Path(method): axum::extract::Path<String>,
                            Json(body): Json<Value>| async move {
            assert_eq!(body["method"], method);
            assert_eq!(body["payload"]["args"], json!({}));
            tx.send(method.clone()).unwrap();
            if method == "models/catalog" {
                let status = StatusCode::from_u16(status).unwrap();
                if let Some(message) = refusal {
                    let error =
                        json!({"code": "gateway/invocation-unavailable", "message": message});
                    let response = json!({
                        "type": "server-response", "result": {"ok": false, "error": error}
                    });
                    return (status, response.to_string());
                }
                if status != StatusCode::OK {
                    return (status, "not found".to_owned());
                }
            }
            let provider = if legacy { " " } else { "b" };
            let value = json!({
                "default": {"provider": provider, "model": "two"},
                "groups": [
                    {"id": "a", "models": [{"id": "one"}]},
                    {"id": "b", "models": [{"id": "two", "default": true}, {"id": "three"}]}
                ]
            });
            let response = json!({
                "type": "server-response", "result": {"ok": true, "value": value}
            });
            (StatusCode::OK, response.to_string())
        };
        let app = Router::new().route("/api/{*method}", post(handler));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let result = dsh_catalog_at(&origin).await;
        use crate::engine::dsh_images::current_selection;
        let selection = current_selection(&origin, Some(&Value::Null)).await;
        server.abort();
        for _ in 0..2 {
            assert_eq!(calls.try_recv().unwrap(), "models/catalog");
            if legacy {
                assert_eq!(calls.try_recv().unwrap(), "session/modelCatalog");
            }
        }
        assert!(calls.try_recv().is_err());
        if (status == 200 && refusal.is_none()) || legacy {
            let catalog = result.unwrap();
            assert!(catalog.authoritative);
            let ids: Vec<_> = catalog.models.iter().map(|m| m.id.as_str()).collect();
            assert_eq!(ids, ["b/two", "a/one", "b/three"]);
            assert_eq!(selection.unwrap(), ("b".into(), "two".into()));
        } else {
            let error = result.err().unwrap();
            if let Some(message) = refusal {
                assert!(error.contains(message));
            } else {
                assert!(error.contains(&status.to_string()));
            }
            assert_eq!(selection.unwrap_err(), error);
        }
    }
}

#[test]
fn dsh_local_catalog_cache_key_tracks_configured_origin() {
    let mut settings = crate::settings::AppSettings::default();
    settings.dsh_host = Some("127.0.0.1".to_string());
    settings.dsh_port = Some(7777);
    let k1 = local_catalog_cache_key(&settings, "dsh", "dsh");
    settings.dsh_port = Some(8888);
    let k2 = local_catalog_cache_key(&settings, "dsh", "dsh");
    assert_ne!(k1, k2);
    assert_eq!(
        local_catalog_cache_key(&settings, "claude", "claude"),
        "claude"
    );
}

#[test]
fn dsh_selector_checks_the_whole_name_even_when_a_composite_would_collide() {
    let catalog = serde_json::json!({"groups": [
        {"id": "B", "models": [{"id": "two"}, {"id": "org / x"}]},
        {"id": "C", "models": [{"id": "B/two"}]}
    ]});
    assert_eq!(
        resolve_dsh_selector(&catalog, "two"),
        Some(("B".into(), "two".into()))
    );
    assert_eq!(resolve_dsh_selector(&catalog, "B/two"), None);
    assert_eq!(
        resolve_dsh_selector(&catalog, "B/org / x"),
        Some(("B".into(), "org / x".into()))
    );
}

#[test]
fn dsh_selector_requires_a_unique_full_name_or_selector_independent_of_channel() {
    let catalog = serde_json::json!({"groups": [
        {"id": "first", "models": [{"id": "shared"}, {"id": "unique"}]},
        {"id": "second", "models": [{"id": "shared"}, {"id": "org/two"}, {"id": "org/x/y"}]}
    ]});
    for (id, provider, model) in [
        ("unique", "first", "unique"),
        ("second/shared", "second", "shared"),
        ("org/two", "second", "org/two"),
        ("second/org/two", "second", "org/two"),
        ("org/x/y", "second", "org/x/y"),
    ] {
        assert_eq!(
            resolve_dsh_selector(&catalog, id),
            Some((provider.into(), model.into()))
        );
    }
    for id in ["shared", "missing", "two", "x/y", "first/org/two"] {
        assert_eq!(resolve_dsh_selector(&catalog, id), None);
    }
    for provider in ["org", "other"] {
        let mut ambiguous = catalog.clone();
        let model = if provider == "org" { "two" } else { "org/two" };
        ambiguous["groups"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({"id":provider, "models":[{"id":model}]}));
        assert_eq!(resolve_dsh_selector(&ambiguous, "org/two"), None);
    }
    let mut partial = catalog;
    partial["failures"] = serde_json::json!([{"id":"offline"}]);
    assert_eq!(resolve_dsh_selector(&partial, "org/two"), None);
    assert_eq!(
        resolve_dsh_selector(&partial, "second/org/two"),
        Some(("second".into(), "org/two".into()))
    );
}
