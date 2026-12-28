use super::rpc::origin_is_local;
use super::trust::extract_launch_token;
use std::time::Duration;
#[test]
fn web_url_with_the_launch_token_is_only_offered_for_our_own_host() {
    let credentials = || {
        Some(super::HostCredentials {
            cookie: "c".into(),
            launch_token: "tok".into(),
        })
    };
    let origin = "http://127.0.0.1:3080";
    assert_eq!(
        super::compose_web_url(origin, true, credentials()).as_deref(),
        Some("http://127.0.0.1:3080/?token=tok")
    );
    // Something else on the port must never be handed the token.
    assert_eq!(super::compose_web_url(origin, false, credentials()), None);
    assert_eq!(super::compose_web_url(origin, true, None), None);
}

use super::*;
use serde_json::json;

#[tokio::test]
async fn dsh_catalog_rejects_invalid_responses_and_propagates_legacy_errors() {
    use axum::{http::StatusCode, routing::post, Router};

    let invalid = r#"{"type":"server-response","result":{"ok":true,"value":null}}"#;
    let success = r#"{"type":"server-response","result":{"ok":true,"value":{"groups":[]}}}"#;
    let denied = r#"{"type":"server-response","result":{"ok":false,"error":{"message":"denied"}}}"#;
    for (legacy, status, body, expected) in [
        (false, 403, success, "403"),
        (true, 500, success, "500"),
        (false, 200, "bad json", "非 server-response"),
        (false, 200, invalid, "groups"),
        (true, 200, invalid, "groups"),
        (true, 200, denied, "denied"),
        (true, 401, "", "401"),
        (true, 404, "", "404"),
        (true, 500, "", "500"),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let reply = move || async move { (StatusCode::from_u16(status).unwrap(), body) };
        let app = if legacy {
            Router::new().route("/api/session/modelCatalog", post(reply))
        } else {
            Router::new().route("/api/models/catalog", post(reply))
        };
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let error = model_catalog(&origin).await.unwrap_err();
        server.abort();
        assert!(error.contains(expected), "{error}");
    }
}

#[tokio::test]
async fn dsh_catalog_does_not_retry_disconnected_host() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        drop(listener.accept().await.unwrap());
        listener
    });
    assert!(model_catalog(&origin).await.is_err());
    let listener = server.await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );
}

#[test]
fn autostart_needs_the_switch_the_enabled_engine_and_a_binary() {
    assert!(should_autostart(None, true, true));
    assert!(should_autostart(Some(true), true, true));
    assert!(!should_autostart(Some(false), true, true), "switch off");
    assert!(
        !should_autostart(None, false, true),
        "engine disabled in CLI 管理"
    );
    assert!(!should_autostart(None, true, false), "dsh not installed");
}

#[test]
fn origin_locality_is_detected_from_the_configured_origin() {
    for origin in [
        "http://127.0.0.1:3080",
        "http://localhost:3080",
        "http://0.0.0.0:3080",
        "http://[::1]:3080",
        "http://[::1]",
        "http://127.0.0.1",
        "https://LOCALHOST:3080",
        "http://127.0.0.1:3080/",
    ] {
        assert!(origin_is_local(origin), "{origin}");
    }
    for origin in [
        "https://dsh.example.com:3080",
        "http://192.168.1.10:3080",
        "http://[2001:db8::1]:3080",
    ] {
        assert!(!origin_is_local(origin), "{origin}");
    }
}

#[test]
fn launch_token_is_extracted_from_web_url_line() {
    let line = "dsh web: http://127.0.0.1:3080/?token=RmF6KLIdrmQlbogo4A_StSQsyzSCzn79Et8S0CVjpUE";
    assert_eq!(
        extract_launch_token(line).as_deref(),
        Some("RmF6KLIdrmQlbogo4A_StSQsyzSCzn79Et8S0CVjpUE")
    );
}

#[test]
fn launch_token_needs_query_prefix_and_stops_at_delimiter() {
    assert!(extract_launch_token("no token here").is_none());
    // "dsh web: …" without a query prefix is not a token occurrence.
    assert!(extract_launch_token("dsh web: http://127.0.0.1:3080/token=x").is_none());
    assert_eq!(
        extract_launch_token("GET /?token=abc-DEF_123 trailing").as_deref(),
        Some("abc-DEF_123")
    );
}

#[test]
fn describe_namespace_is_normalized_to_flat_view() {
    let value = json!({
        "namespaces": [
            {"ns": "other", "value": {"provider": "x", "model": "y"}},
            {"ns": "agent-default-model", "value": {"provider": "deepseek", "model": "deepseek-chat"}},
        ]
    });
    assert_eq!(
        normalize_describe(&value),
        json!({"provider": "deepseek", "model": "deepseek-chat"})
    );
    assert_eq!(normalize_describe(&json!({})), json!({}));
}
