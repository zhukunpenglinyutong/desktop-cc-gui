use serde_json::{json, Value};
use std::sync::LazyLock;
use std::time::Duration;

use super::host_cookie;

const DESCRIBE_METHOD: &str = "settings/describe";
pub(super) const DESCRIBE_CONNECT_TIMEOUT: Duration = Duration::from_millis(800);
pub(super) const DESCRIBE_TOTAL_TIMEOUT: Duration = Duration::from_secs(3);
// ==================== Probes ====================

/// RPC client for the DSH host, split by origin locality.
///
/// Local origins never ride a proxy: the host runs on this machine, and
/// letting the configured network proxy reroute a loopback dial turned a
/// dead host into proxy chatter — every failed catalog probe surfaced as a
/// refused proxied connection. Remote origins keep reqwest's default
/// env-proxy behaviour so they stay reachable through a configured proxy.
fn http_client(origin: &str) -> &'static reqwest::Client {
    static LOCAL: LazyLock<reqwest::Client> = LazyLock::new(|| {
        reqwest::Client::builder()
            .connect_timeout(DESCRIBE_CONNECT_TIMEOUT)
            .timeout(DESCRIBE_TOTAL_TIMEOUT)
            .no_proxy()
            .build()
            .expect("reqwest client")
    });
    static REMOTE: LazyLock<reqwest::Client> = LazyLock::new(|| {
        reqwest::Client::builder()
            .connect_timeout(DESCRIBE_CONNECT_TIMEOUT)
            .timeout(DESCRIBE_TOTAL_TIMEOUT)
            .build()
            .expect("reqwest client")
    });
    if origin_is_local(origin) {
        &LOCAL
    } else {
        &REMOTE
    }
}

/// One HTTP round-trip: `POST {origin}/api/{method}` with the client-request
/// envelope (0.1.2 wraps call args in `payload.args`) and the stored auth
/// cookie, returning `(HTTP status, parsed envelope)`. Transport failures map
/// to Err; a non-JSON body yields `Value::Null` with its status intact so
/// callers can classify auth failures.
async fn host_post(origin: &str, method: &str, args: Value) -> Result<(u16, Value), String> {
    let mut request = http_client(origin)
        .post(format!("{origin}/api/{method}"))
        .header(reqwest::header::CONTENT_TYPE, "application/json");
    if let Some(cookie) = host_cookie(origin) {
        request = request.header(reqwest::header::COOKIE, cookie);
    }
    let body = json!({
        "type": "client-request",
        "rpcId": uuid::Uuid::new_v4().to_string(),
        "method": method,
        "payload": { "args": args },
    });
    let response = request
        .body(body.to_string())
        .send()
        .await
        .map_err(|e| format!("无法连接 {origin}（{e}）"))?;
    let status = response.status().as_u16();
    let text = response
        .text()
        .await
        .map_err(|e| format!("{method} 响应读取失败（{e}）"))?;
    Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
}

/// One unary RPC round-trip, returning the server-response `result.value`.
pub(crate) async fn host_call(origin: &str, method: &str, args: Value) -> Result<Value, String> {
    host_call_rpc(origin, method, args)
        .await
        .map_err(|error| error.message)
}

/// RPC refusal with the gateway's structured error kept intact, so callers
/// can classify on `code`/`details.reason` (e.g. the image-admission
/// leftover refusal) instead of parsing a flattened message. `message`
/// carries the same flattened text `host_call` reports; transport-level
/// failures (401, non-envelope) use synthetic codes.
pub(crate) struct HostRpcError {
    pub code: String,
    pub message: String,
    pub details: Value,
}

/// One unary RPC round-trip, returning the server-response `result.value`.
pub(crate) async fn host_call_rpc(
    origin: &str,
    method: &str,
    args: Value,
) -> Result<Value, HostRpcError> {
    let flattened = match host_post(origin, method, args).await {
        Ok(pair) => pair,
        Err(message) => {
            return Err(HostRpcError {
                code: "transport".to_string(),
                message,
                details: Value::Null,
            })
        }
    };
    decode_rpc_response(method, flattened)
}

/// DSH 从 0.2.3-alpha.3 起迁移了目录接口。仅在 HTTP 路由缺失或网关明确报告方法未导出时回退。
pub(crate) async fn model_catalog(origin: &str) -> Result<Value, String> {
    let method = "models/catalog";
    let (status, envelope) = host_post(origin, method, json!({})).await?;
    // 旧网关也会通过 RPC 报告未注册的方法。同一错误码还用于权限拒绝，
    // 因此必须同时确认是当前目录方法未导出。
    let result = &envelope["result"];
    let error = &result["error"];
    let missing_method = matches!(status, 200 | 404)
        && envelope["type"] == "server-response"
        && result["ok"] == false
        && error["code"] == "gateway/invocation-unavailable"
        && error["message"].as_str().is_some_and(|message| {
            let reason = "no active Remote method exports this endpoint";
            let message = message.trim_end_matches(['.', ' ']);
            message == reason || message.ends_with(&format!("{method}: {reason}"))
        });
    let catalog = if missing_method || (status == 404 && envelope["type"] != "server-response") {
        host_call(origin, "session/modelCatalog", json!({})).await?
    } else {
        decode_rpc_response(method, (status, envelope)).map_err(|error| error.message)?
    };
    if !catalog["groups"].is_array() {
        return Err("DSH 模型目录响应缺少有效的 groups 数组".to_string());
    }
    Ok(catalog)
}

fn decode_rpc_response(
    method: &str,
    (status, envelope): (u16, Value),
) -> Result<Value, HostRpcError> {
    if status == 401 {
        return Err(HostRpcError {
            code: "unauthorized".to_string(),
            message: format!(
                "{method} 未授权（401）：host 凭据缺失或已失效，请在设置里重新启动 DSH host。"
            ),
            details: Value::Null,
        });
    }
    if envelope.get("type").and_then(Value::as_str) != Some("server-response") {
        return Err(HostRpcError {
            code: "bad-envelope".to_string(),
            message: format!("{method} 响应格式不正确（HTTP {status}，非 server-response）"),
            details: Value::Null,
        });
    }
    let result = envelope.get("result").cloned().unwrap_or(Value::Null);
    if result.get("ok").and_then(Value::as_bool) == Some(true) {
        if !(200..300).contains(&status) {
            return Err(HostRpcError {
                code: "bad-envelope".into(),
                message: format!("{method} HTTP {status} 与成功响应不一致"),
                details: Value::Null,
            });
        }
        return Ok(result.get("value").cloned().unwrap_or(Value::Null));
    }
    let error = result.get("error").cloned().unwrap_or(Value::Null);
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("未知错误");
    Err(HostRpcError {
        code: error
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string(),
        message: format!("{method} 被拒绝：{message}"),
        details: error.get("details").cloned().unwrap_or(Value::Null),
    })
}

/// Liveness classification for the describe probe. `Unauthorized` means the
/// host is up but rejects our credentials — distinct from down, and the
/// adopt/respawn decision hinges on it (0.1.2 BrowserAuth semantics).
pub(crate) enum ProbeOutcome {
    Live(Value),
    Unauthorized,
    /// Something answered HTTP but is not a usable DSH host (non-envelope
    /// body, refused describe): the port is taken, not free.
    Answered(String),
    /// Nothing reachable (connect / transport failure).
    Down(String),
}

impl ProbeOutcome {
    pub(super) fn is_live(&self) -> bool {
        matches!(self, ProbeOutcome::Live(_))
    }
}

/// One `settings/describe` round-trip against `origin` (0.1.2 removed
/// host.describe; provider/model live under the `agent-default-model`
/// namespace of the returned value).
pub(crate) async fn probe_describe(origin: &str) -> ProbeOutcome {
    let (status, envelope) = match host_post(origin, DESCRIBE_METHOD, json!({})).await {
        Ok(pair) => pair,
        Err(e) => return ProbeOutcome::Down(e),
    };
    if status == 401 {
        return ProbeOutcome::Unauthorized;
    }
    if envelope.get("type").and_then(Value::as_str) != Some("server-response") {
        return ProbeOutcome::Answered(format!("describe 响应格式不正确（HTTP {status}）"));
    }
    let result = envelope.get("result").cloned().unwrap_or(Value::Null);
    if result.get("ok").and_then(Value::as_bool) == Some(true) {
        return ProbeOutcome::Live(result.get("value").cloned().unwrap_or(Value::Null));
    }
    let message = result
        .pointer("/error/message")
        .and_then(Value::as_str)
        .unwrap_or("未知错误");
    ProbeOutcome::Answered(format!("describe 被拒绝：{message}"))
}

// ==================== Locality ====================

fn is_local_host(host: &str) -> bool {
    matches!(
        host.trim().to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "::1" | "0.0.0.0" | "[::1]" | "[::]"
    )
}

/// True when a configured `http(s)://host[:port]` origin points at this
/// machine (see [`is_local_host`]).
pub(super) fn origin_is_local(origin: &str) -> bool {
    let lowered = origin.trim().to_ascii_lowercase();
    let authority = lowered
        .strip_prefix("http://")
        .or_else(|| lowered.strip_prefix("https://"))
        .unwrap_or(lowered.as_str());
    let authority = authority.split(['/', '?', '#']).next().unwrap_or("");
    // Stripping `:port` must leave `[::1]` intact when no port is present.
    let host = match authority.rsplit_once(':') {
        Some((head, tail)) if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) => head,
        _ => authority,
    };
    is_local_host(host)
}
