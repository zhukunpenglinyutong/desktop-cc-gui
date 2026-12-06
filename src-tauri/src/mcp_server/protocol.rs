//! MCP over Streamable HTTP, stateless and JSON-only: every POST carries one
//! JSON-RPC message and gets its answer in the response body.
//!
//! Security: loopback only; a browser page must not reach it, so requests
//! carrying an Origin are refused and the Host must be this machine (DNS
//! rebinding); every request needs the bearer token.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};
use tauri::Manager;
use tokio::sync::watch;

use super::{tools, McpServerState, PORT};

/// Versions this server speaks; anything else is answered with the newest.
const PROTOCOL_VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

#[derive(Clone)]
struct Ctx {
    app: tauri::AppHandle,
    /// Turns true when the server is switched off.
    stopped: watch::Receiver<bool>,
}

pub(super) fn router(app: tauri::AppHandle, stopped: watch::Receiver<bool>) -> Router {
    Router::new()
        .route("/mcp", post(handle).get(not_allowed).delete(not_allowed))
        .with_state(Ctx { app, stopped })
}

/// No server-initiated stream and no sessions to end.
async fn not_allowed() -> Response {
    (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "POST")]).into_response()
}

/// Switching the server off ends requests still waiting, at once.
async fn handle(State(ctx): State<Ctx>, headers: HeaderMap, body: Bytes) -> Response {
    let mut stopped = ctx.stopped.clone();
    tokio::select! {
        response = answer(&ctx.app, &headers, &body) => response,
        _ = stopped.wait_for(|stopped| *stopped) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

async fn answer(app: &tauri::AppHandle, headers: &HeaderMap, body: &[u8]) -> Response {
    let token = app.state::<McpServerState>().token();
    if let Err(status) = admit(headers, token.as_deref()) {
        return status.into_response();
    }
    let Ok(message) = serde_json::from_slice::<Value>(body) else {
        let mut response = rpc_error(Value::Null, -32700, "Parse error");
        *response.status_mut() = StatusCode::BAD_REQUEST;
        return response;
    };
    if !message.is_object() {
        return rpc_error(
            Value::Null,
            -32600,
            "Invalid Request: send one JSON-RPC message per request",
        );
    }
    let Some(id) = message.get("id").cloned() else {
        // Notifications and client responses need no answer.
        return StatusCode::ACCEPTED.into_response();
    };
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    match message["method"].as_str().unwrap_or_default() {
        "initialize" => {
            app.state::<McpServerState>()
                .saw_client(app, &params["clientInfo"]);
            rpc_result(id, initialize_result(&params))
        }
        "ping" => rpc_result(id, json!({})),
        "tools/list" => rpc_result(
            id,
            json!({ "tools": tools::list(&app.state::<McpServerState>()) }),
        ),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or_default().to_string();
            if !tools::exists(&app.state::<McpServerState>(), &name) {
                return rpc_error(id, -32602, &format!("Unknown tool: {name}"));
            }
            let arguments = match params.get("arguments") {
                Some(Value::Object(map)) => Value::Object(map.clone()),
                _ => json!({}),
            };
            rpc_result(id, tools::call(app, &name, arguments).await)
        }
        _ => rpc_error(id, -32601, "Method not found"),
    }
}

fn admit(headers: &HeaderMap, token: Option<&str>) -> Result<(), StatusCode> {
    if headers.contains_key(header::ORIGIN) {
        return Err(StatusCode::FORBIDDEN);
    }
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    let local_hosts = [format!("127.0.0.1:{PORT}"), format!("localhost:{PORT}")];
    if !host.is_some_and(|host| local_hosts.iter().any(|local| local == host)) {
        return Err(StatusCode::FORBIDDEN);
    }
    let presented = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, token)| token);
    match (presented, token) {
        (Some(presented), Some(token)) if same_secret(presented.trim(), token) => Ok(()),
        _ => Err(StatusCode::UNAUTHORIZED),
    }
}

/// Compares without stopping at the first differing byte.
fn same_secret(presented: &str, expected: &str) -> bool {
    presented.len() == expected.len()
        && presented
            .bytes()
            .zip(expected.bytes())
            .fold(0u8, |diff, (a, b)| diff | (a ^ b))
            == 0
}

fn initialize_result(params: &Value) -> Value {
    let requested = params["protocolVersion"].as_str().unwrap_or_default();
    let version = PROTOCOL_VERSIONS
        .iter()
        .find(|known| **known == requested)
        .unwrap_or(&PROTOCOL_VERSIONS[0]);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": {} },
        "serverInfo": { "name": "ccgui", "version": env!("CARGO_PKG_VERSION") },
    })
}

fn rpc_result(id: Value, result: Value) -> Response {
    Json(json!({ "jsonrpc": "2.0", "id": id, "result": result })).into_response()
}

fn rpc_error(id: Value, code: i64, message: &str) -> Response {
    Json(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }))
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(header::HeaderName, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(name.clone(), value.parse().unwrap());
        }
        map
    }

    fn local(token: &str) -> HeaderMap {
        headers(&[
            (header::HOST, "127.0.0.1:14300"),
            (header::AUTHORIZATION, &format!("Bearer {token}")),
        ])
    }

    #[test]
    fn admits_a_local_request_with_the_token() {
        assert!(admit(&local("secret"), Some("secret")).is_ok());
    }

    #[test]
    fn refuses_a_wrong_or_missing_token() {
        assert_eq!(
            admit(&local("guess"), Some("secret")),
            Err(StatusCode::UNAUTHORIZED)
        );
        assert_eq!(admit(&local("secret"), None), Err(StatusCode::UNAUTHORIZED));
        let no_token = headers(&[(header::HOST, "127.0.0.1:14300")]);
        assert_eq!(
            admit(&no_token, Some("secret")),
            Err(StatusCode::UNAUTHORIZED)
        );
    }

    #[test]
    fn reads_the_bearer_scheme_in_any_case() {
        let lower = headers(&[
            (header::HOST, "localhost:14300"),
            (header::AUTHORIZATION, "bearer secret"),
        ]);
        assert!(admit(&lower, Some("secret")).is_ok());
    }

    #[test]
    fn refuses_browser_requests() {
        let mut from_page = local("secret");
        from_page.insert(header::ORIGIN, "https://evil.example".parse().unwrap());
        assert_eq!(
            admit(&from_page, Some("secret")),
            Err(StatusCode::FORBIDDEN)
        );
    }

    #[test]
    fn refuses_other_hosts() {
        let rebound = headers(&[
            (header::HOST, "evil.example:14300"),
            (header::AUTHORIZATION, "Bearer secret"),
        ]);
        assert_eq!(admit(&rebound, Some("secret")), Err(StatusCode::FORBIDDEN));
    }

    #[test]
    fn echoes_a_known_protocol_version_and_offers_the_newest_otherwise() {
        let known = initialize_result(&json!({ "protocolVersion": "2025-06-18" }));
        assert_eq!(known["protocolVersion"], "2025-06-18");
        let unknown = initialize_result(&json!({ "protocolVersion": "2099-01-01" }));
        assert_eq!(unknown["protocolVersion"], "2025-11-25");
    }
}
