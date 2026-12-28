use super::grants::{network_grant_allows, require_network_grant};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Duration;

const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const HTTP_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Response body cap for plugin_http_request (returned as text; JSON not
/// required).
const MAX_RESPONSE_BODY_BYTES: usize = 8 * 1024 * 1024;
/// One shared client for plugin_http_request: building one per call wasted
/// a connection pool per request.
/// Redirects are NOT followed by reqwest: the network grant is only checked
/// for the URL the plugin passed, so an auto-followed 307/308 could carry the
/// request body to any host. plugin_http_request follows them itself and
/// re-checks the grant on every hop (same contract as plugins::assets).
static HTTP_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .connect_timeout(HTTP_CONNECT_TIMEOUT)
        .timeout(HTTP_REQUEST_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("HTTP client builds from static config")
});
/// Same bound reqwest's default policy uses.
const MAX_HTTP_REDIRECTS: usize = 10;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PluginHttpResponse {
    status: u16,
    body: String,
}

fn parse_http_method(method: &str) -> Result<reqwest::Method, String> {
    match method.trim().to_ascii_uppercase().as_str() {
        "GET" => Ok(reqwest::Method::GET),
        "POST" => Ok(reqwest::Method::POST),
        "PUT" => Ok(reqwest::Method::PUT),
        "PATCH" => Ok(reqwest::Method::PATCH),
        "DELETE" => Ok(reqwest::Method::DELETE),
        "HEAD" => Ok(reqwest::Method::HEAD),
        other => Err(format!("method not allowed: {other}")),
    }
}

/// Read a response body as text, enforcing the 8MB cap on both the declared
/// length and the bytes actually received.
async fn read_body_capped(mut response: reqwest::Response) -> Result<String, String> {
    let limit = MAX_RESPONSE_BODY_BYTES as u64;
    if response.content_length().is_some_and(|len| len > limit) {
        return Err("response body exceeds the 8MB limit".to_string());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("Failed to read response body: {error}"))?
    {
        if bytes.len() + chunk.len() > MAX_RESPONSE_BODY_BYTES {
            return Err("response body exceeds the 8MB limit".to_string());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub(super) async fn request(
    plugin_id: String,
    method: String,
    url: String,
    headers: Option<HashMap<String, String>>,
    body: Option<String>,
    grants: &[String],
) -> Result<PluginHttpResponse, String> {
    let call = HttpCall {
        method: parse_http_method(&method)?,
        url: reqwest::Url::parse(url.trim())
            .map_err(|error| format!("{plugin_id}: invalid url: {error}"))?,
        headers: header_map(headers),
        body,
    };
    // One budget for the whole redirect chain, as reqwest's own timeout was.
    tokio::time::timeout(
        HTTP_REQUEST_TIMEOUT,
        follow_redirects(&HTTP_CLIENT, grants, &plugin_id, call),
    )
    .await
    .map_err(|_| format!("{plugin_id}: request timed out"))?
}

struct HttpCall {
    method: reqwest::Method,
    url: reqwest::Url,
    headers: reqwest::header::HeaderMap,
    body: Option<String>,
}

/// Sends `call`, following up to MAX_HTTP_REDIRECTS redirects itself so every
/// hop passes the scheme / userinfo / network-grant gate before any byte is
/// sent there. Errors never echo URLs (they may carry tokens).
async fn follow_redirects(
    client: &reqwest::Client,
    grants: &[String],
    plugin_id: &str,
    call: HttpCall,
) -> Result<PluginHttpResponse, String> {
    let HttpCall {
        mut method,
        mut url,
        mut headers,
        mut body,
    } = call;
    authorize_http_url(grants, plugin_id, &url)?;
    for hop in 0..=MAX_HTTP_REDIRECTS {
        if hop > 0 {
            authorize_redirect(grants, plugin_id, &url)?;
        }
        let mut request = client
            .request(method.clone(), url.clone())
            .headers(headers.clone());
        if let Some(body) = body.clone() {
            request = request.body(body);
        }
        let response = request
            .send()
            .await
            .map_err(|error| format!("{plugin_id}: request failed: {}", error.without_url()))?;
        let status = response.status().as_u16();
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| std::str::from_utf8(value.as_bytes()).ok());
        let Some(next) = redirect_hop(status, location, &url, &method) else {
            let body = read_body_capped(response).await?;
            return Ok(PluginHttpResponse { status, body });
        };
        if hop == MAX_HTTP_REDIRECTS {
            break;
        }
        headers = headers_for_hop(&headers, &url, &next.url, next.keep_body);
        if !next.keep_body {
            body = None;
        }
        url = next.url;
        method = next.method;
    }
    Err(format!("{plugin_id}: too many redirects"))
}

/// Gate for the URL the plugin passed: scheme + network grant. Shares its
/// rules with the SDK's networkGrantAllows (spec/permissions.json vectors).
pub(super) fn authorize_http_url(
    grants: &[String],
    plugin_id: &str,
    url: &reqwest::Url,
) -> Result<(), String> {
    match url.scheme() {
        "http" | "https" => {}
        scheme => return Err(format!("{plugin_id}: url scheme not allowed: {scheme}")),
    }
    let host = url
        .host_str()
        .ok_or_else(|| format!("{plugin_id}: url has no host"))?;
    require_network_grant(grants, plugin_id, host, url.port_or_known_default())
}

/// Gate for a redirect target the server chose. Messages name the hop as a
/// redirect (host:port only) so plugin authors can tell why it failed.
fn authorize_redirect(
    grants: &[String],
    plugin_id: &str,
    url: &reqwest::Url,
) -> Result<(), String> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!(
            "{plugin_id}: redirect to unsupported scheme: {}",
            url.scheme()
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!("{plugin_id}: redirect target carries credentials"));
    }
    let host = url
        .host_str()
        .ok_or_else(|| format!("{plugin_id}: redirect target has no host"))?;
    let port = url.port_or_known_default();
    if network_grant_allows(grants, host, port) {
        return Ok(());
    }
    Err(format!(
        "{plugin_id}: redirect to {host}:{} is not covered by a network grant",
        port.map(|p| p.to_string())
            .unwrap_or_else(|| "*".to_string())
    ))
}

fn header_map(headers: Option<HashMap<String, String>>) -> reqwest::header::HeaderMap {
    let mut map = reqwest::header::HeaderMap::new();
    for (name, value) in headers.unwrap_or_default() {
        let Ok(name) = reqwest::header::HeaderName::from_bytes(name.as_bytes()) else {
            continue;
        };
        let Ok(value) = reqwest::header::HeaderValue::from_str(&value) else {
            continue;
        };
        // append, not insert: "X-Tag" and "x-tag" both go out, as before.
        map.append(name, value);
    }
    map
}

struct RedirectHop {
    url: reqwest::Url,
    method: reqwest::Method,
    keep_body: bool,
}

/// Next hop for a 3xx with Location, following browser method rules:
/// 307/308 keep method and body; 303 (and 301/302 for POST) become GET
/// without a body. The target's scheme is checked by authorize_redirect.
fn redirect_hop(
    status: u16,
    location: Option<&str>,
    current: &reqwest::Url,
    method: &reqwest::Method,
) -> Option<RedirectHop> {
    if !matches!(status, 301 | 302 | 303 | 307 | 308) {
        return None;
    }
    let url = current.join(location?).ok()?;
    let to_get = status == 303 || (matches!(status, 301 | 302) && *method == reqwest::Method::POST);
    if to_get {
        let method = if *method == reqwest::Method::HEAD {
            reqwest::Method::HEAD
        } else {
            reqwest::Method::GET
        };
        return Some(RedirectHop {
            url,
            method,
            keep_body: false,
        });
    }
    Some(RedirectHop {
        url,
        method: method.clone(),
        keep_body: true,
    })
}

/// Headers for the next hop: credentials never cross origins, and body
/// headers go away together with the body.
fn headers_for_hop(
    headers: &reqwest::header::HeaderMap,
    from: &reqwest::Url,
    to: &reqwest::Url,
    keep_body: bool,
) -> reqwest::header::HeaderMap {
    use reqwest::header;
    let mut next = headers.clone();
    if from.origin() != to.origin() {
        for name in [
            header::AUTHORIZATION,
            header::COOKIE,
            header::PROXY_AUTHORIZATION,
        ] {
            next.remove(name);
        }
    }
    if !keep_body {
        for name in [
            header::CONTENT_TYPE,
            header::CONTENT_LENGTH,
            header::CONTENT_ENCODING,
            header::TRANSFER_ENCODING,
        ] {
            next.remove(name);
        }
    }
    next
}

#[cfg(test)]
mod tests;
