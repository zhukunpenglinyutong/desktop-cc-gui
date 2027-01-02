//! 拉取模型: probe a channel's `/v1/models`-style endpoint for the model
//! list shown in the provider dialog's datalists.
//!
//! Ported from the reference desktop-cc-gui's `vendor_fetch_claude_models`,
//! generalized for every channel engine: relays speak the OpenAI
//! (`{ data: [{ id }] }`) shape, the Anthropic (`{ data: [...] }` /
//! `{ models: [...] }`) shape, or Codex's model catalog
//! (`{ models: [{ slug }] }`), so the parser accepts all of them.

use serde::Serialize;
use serde_json::Value;
use std::time::Duration;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderModelList {
    pub models: Vec<String>,
    /// The candidate URL that answered — shown in the UI so the user can see
    /// which derivation of their base URL worked.
    pub endpoint: String,
    /// Optional discovery source for engines with a CLI-first probe (`agy`):
    /// `"cli"` when answered by `agy models`, `"http_fallback"` when direct
    /// HTTP answered after the CLI could not verify the gateway.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Machine-readable reason when `source == Some("http_fallback")`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
}

fn push_unique_candidate(candidates: &mut Vec<String>, candidate: String) {
    if !candidate.trim().is_empty() && !candidates.contains(&candidate) {
        candidates.push(candidate);
    }
}

fn origin_of(base: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(base).ok()?;
    let host = parsed.host_str()?;
    Some(match parsed.port() {
        Some(port) => format!("{}://{}:{}", parsed.scheme(), host, port),
        None => format!("{}://{}", parsed.scheme(), host),
    })
}

/// Candidate model-list URLs for a channel base URL, most specific first:
/// the URL itself + /v1/models (or /v1beta/models for GenAI), then derivations
/// for common conventions (trailing /v1, /v1beta, /anthropic, bare origin).
fn model_list_candidates_for(base_url: &str, wire_protocol: Option<&str>) -> Vec<String> {
    let base = base_url.trim().trim_end_matches('/').to_string();
    if base.is_empty() {
        return Vec::new();
    }

    let mut candidates = Vec::new();
    if wire_protocol == Some("genai") {
        let normalized = crate::provider_files::normalize_agy_gateway_url(&base, Some("genai"));
        if normalized.to_ascii_lowercase().ends_with("/v1beta") {
            push_unique_candidate(&mut candidates, format!("{normalized}/models"));
        } else {
            push_unique_candidate(&mut candidates, format!("{normalized}/v1beta/models"));
        }
        if let Some(origin) = origin_of(&normalized) {
            push_unique_candidate(&mut candidates, format!("{origin}/v1beta/models"));
        }
        return candidates;
    }

    push_unique_candidate(&mut candidates, format!("{base}/v1/models"));

    if base.ends_with("/v1") {
        push_unique_candidate(&mut candidates, format!("{base}/models"));
    }

    if let Some(stripped) = base.strip_suffix("/anthropic") {
        let stripped = stripped.trim_end_matches('/');
        if !stripped.is_empty() {
            push_unique_candidate(&mut candidates, format!("{stripped}/v1/models"));
        }
    }

    if let Some(origin) = origin_of(&base) {
        push_unique_candidate(&mut candidates, format!("{origin}/v1/models"));
    }

    candidates
}

#[cfg(test)]
fn model_list_candidates(base_url: &str) -> Vec<String> {
    model_list_candidates_for(base_url, None)
}

fn push_model_id(models: &mut Vec<String>, value: &Value, genai: bool) {
    let candidate = match value {
        Value::String(value) => Some(value.as_str()),
        Value::Object(map) => {
            if map.get("visibility").and_then(Value::as_str) == Some("hide") {
                return;
            }
            if genai {
                if let Some(methods) = map
                    .get("supportedGenerationMethods")
                    .and_then(Value::as_array)
                {
                    let supports_generate = methods.iter().any(|method| {
                        method
                            .as_str()
                            .is_some_and(|m| m.eq_ignore_ascii_case("generateContent"))
                    });
                    if !supports_generate {
                        return;
                    }
                }
            }
            map.get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .or_else(|| {
                    map.get("slug")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                })
                .or_else(|| {
                    map.get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .and_then(|name| {
                            if let Some(stripped) = name.strip_prefix("models/") {
                                Some(stripped)
                            } else if genai {
                                Some(name)
                            } else {
                                None
                            }
                        })
                        .filter(|value| !value.is_empty())
                })
        }
        _ => None,
    };
    let Some(candidate) = candidate.map(str::trim).filter(|value| !value.is_empty()) else {
        return;
    };
    if !models.iter().any(|model| model == candidate) {
        models.push(candidate.to_string());
    }
}

/// Model ids out of the OpenAI (`data`), bare-array, Anthropic (`models`),
/// Codex (`models[].slug`), and GenAI (`models[].name`) response shapes.
/// `data` keeps precedence when it yields usable entries; otherwise the parser
/// falls back to `models`.
fn extract_model_ids_for(value: &Value, genai: bool) -> Vec<String> {
    let mut models = Vec::new();

    if let Some(data) = value.get("data").and_then(Value::as_array) {
        for item in data {
            push_model_id(&mut models, item, genai);
        }
    }

    if let Some(data) = value.as_array() {
        for item in data {
            push_model_id(&mut models, item, genai);
        }
        return models;
    }

    if models.is_empty() {
        if let Some(data) = value.get("models").and_then(Value::as_array) {
            for item in data {
                push_model_id(&mut models, item, genai);
            }
        }
    }

    models
}

#[cfg(test)]
fn extract_model_ids(value: &Value) -> Vec<String> {
    extract_model_ids_for(value, false)
}

const MAX_GENAI_MODEL_PAGES: usize = 10;

enum PageFetchError {
    /// Endpoint mismatch or transient failure: try the next candidate URL.
    Retryable(String),
    /// Definitive auth error (401/403): surface immediately instead of masking
    /// it behind a 404 on a fallback candidate URL.
    Fatal(String),
}

async fn fetch_json_page(
    client: &reqwest::Client,
    url: &str,
    api_key: &str,
    genai: bool,
) -> Result<Value, PageFetchError> {
    let mut request = client
        .get(url)
        .header("Authorization", format!("Bearer {api_key}"));
    if genai {
        request = request.header("x-goog-api-key", api_key);
    } else {
        request = request.header("x-api-key", api_key);
    }
    let response = request
        .send()
        .await
        .map_err(|e| PageFetchError::Retryable(format!("{url}: {e}")))?;
    let status = response.status();
    if !status.is_success() {
        let err = format!("{url} returned HTTP {status}");
        return Err(
            if status == reqwest::StatusCode::UNAUTHORIZED
                || status == reqwest::StatusCode::FORBIDDEN
            {
                PageFetchError::Fatal(err)
            } else {
                PageFetchError::Retryable(err)
            },
        );
    }
    let body = response
        .text()
        .await
        .map_err(|e| PageFetchError::Retryable(format!("{url}: failed to read response body: {e}")))?;
    serde_json::from_str::<Value>(&body)
        .map_err(|e| PageFetchError::Retryable(format!("{url}: failed to parse JSON response: {e}")))
}

fn next_page_token(value: &Value) -> Option<String> {
    value
        .get("nextPageToken")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(str::to_string)
}

fn append_page_token(endpoint: &str, token: &str) -> Option<String> {
    let mut parsed = reqwest::Url::parse(endpoint).ok()?;
    parsed.query_pairs_mut().append_pair("pageToken", token);
    Some(parsed.to_string())
}

async fn fetch_provider_models_http(
    base_url: &str,
    api_key: &str,
    wire_protocol: Option<&str>,
) -> Result<ProviderModelList, String> {
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("build http client: {e}"))?;
    let api_key = api_key.trim().to_string();
    let genai = wire_protocol == Some("genai");
    let mut last_error: Option<String> = None;

    for endpoint in model_list_candidates_for(base_url, wire_protocol) {
        let first_page = match fetch_json_page(&client, &endpoint, &api_key, genai).await {
            Ok(value) => value,
            Err(PageFetchError::Fatal(err)) => {
                return Err(format!("failed to fetch models: {err}"));
            }
            Err(PageFetchError::Retryable(err)) => {
                last_error = Some(err);
                continue;
            }
        };

        let mut models = extract_model_ids_for(&first_page, genai);
        if genai {
            let mut seen_tokens = std::collections::HashSet::new();
            let mut next_token = next_page_token(&first_page);
            let mut pages = 1usize;
            while let Some(token) = next_token {
                if pages >= MAX_GENAI_MODEL_PAGES || !seen_tokens.insert(token.clone()) {
                    break;
                }
                let Some(next_url) = append_page_token(&endpoint, &token) else {
                    break;
                };
                match fetch_json_page(&client, &next_url, &api_key, true).await {
                    Ok(page) => {
                        for id in extract_model_ids_for(&page, true) {
                            if !models.iter().any(|existing| existing == &id) {
                                models.push(id);
                            }
                        }
                        pages += 1;
                        next_token = next_page_token(&page);
                    }
                    Err(_) => break,
                }
            }
        }

        return Ok(ProviderModelList {
            models,
            endpoint,
            source: None,
            fallback_reason: None,
        });
    }

    Err(format!(
        "failed to fetch models: {}",
        last_error.unwrap_or_else(|| "no candidate endpoint succeeded".to_string())
    ))
}

/// Fetch a channel's model list.
///
/// For `agy`, delegate discovery to `agy models` first so the CLI itself owns
/// protocol routing, auth, and its versioned client headers; if `agy` is
/// unavailable or returns only its offline fallback, fall back to direct HTTP
/// (supporting both OpenAI `/v1/models` and GenAI `/v1beta/models`) and tag
/// the response with `source: "http_fallback"` so the UI can warn that the
/// gateway was not verified by the CLI itself.
///
/// Shared by the `fetch_provider_models` command and the plugin model
/// catalog; not itself a command.
pub(crate) async fn fetch_provider_models_inner(
    base_url: String,
    api_key: String,
    engine: Option<String>,
    wire_protocol: Option<String>,
) -> Result<ProviderModelList, String> {
    fetch_provider_models_with_bin(base_url, api_key, engine, wire_protocol, None).await
}

async fn fetch_provider_models_with_bin(
    base_url: String,
    api_key: String,
    engine: Option<String>,
    wire_protocol: Option<String>,
    agy_bin_override: Option<&str>,
) -> Result<ProviderModelList, String> {
    if base_url.trim().is_empty() {
        return Err("empty base url".to_string());
    }

    let engine_id = engine
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    // 停用 (设置 → CLI 管理) gates model fetching too: a disabled engine must
    // neither spawn its CLI nor send network requests.
    if let Some(id) = engine_id {
        crate::config::ensure_engine_enabled(id)?;
    }

    let protocol = if engine_id == Some("agy") {
        Some(
            wire_protocol
                .as_deref()
                .and_then(crate::provider_files::normalize_agy_wire_protocol)
                .unwrap_or("genai"),
        )
    } else {
        wire_protocol
            .as_deref()
            .and_then(crate::provider_files::normalize_agy_wire_protocol)
    };

    let mut fallback_reason: Option<String> = None;
    if engine_id == Some("agy") {
        let proto = protocol.unwrap_or("genai");
        let normalized_base =
            crate::provider_files::normalize_agy_gateway_url(&base_url, Some(proto));
        let bin = match agy_bin_override {
            Some(override_bin) => override_bin.to_string(),
            None => tokio::task::spawn_blocking(|| {
                let settings = crate::settings::read_settings().unwrap_or_default();
                crate::engine::engine_bin(&settings, "agy")
            })
            .await
            .unwrap_or_else(|_| "agy".to_string()),
        };
        match crate::engine::models::probe_agy_gateway_models(
            &bin,
            &normalized_base,
            &api_key,
            proto,
        )
        .await
        {
            Ok(Some(models)) => {
                return Ok(ProviderModelList {
                    models,
                    endpoint: format!("agy models ({proto})"),
                    source: Some("cli".to_string()),
                    fallback_reason: None,
                });
            }
            Ok(None) => {
                fallback_reason = Some("cli_offline_fallback".to_string());
            }
            Err(_) => {
                fallback_reason = Some("cli_unavailable".to_string());
            }
        }
    }

    let mut result = fetch_provider_models_http(&base_url, &api_key, protocol).await?;
    if engine_id == Some("agy") {
        result.source = Some("http_fallback".to_string());
        result.fallback_reason = fallback_reason;
    }
    Ok(result)
}

#[tauri::command]
pub async fn fetch_provider_models(
    base_url: String,
    api_key: String,
    engine: Option<String>,
    wire_protocol: Option<String>,
) -> Result<ProviderModelList, String> {
    fetch_provider_models_inner(base_url, api_key, engine, wire_protocol).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_plain_base() {
        assert_eq!(
            model_list_candidates("https://api.example.com"),
            vec!["https://api.example.com/v1/models"]
        );
    }

    #[test]
    fn candidates_trailing_v1() {
        assert_eq!(
            model_list_candidates("https://api.example.com/v1"),
            vec![
                "https://api.example.com/v1/v1/models",
                "https://api.example.com/v1/models",
            ]
        );
    }

    #[test]
    fn candidates_trailing_anthropic() {
        assert_eq!(
            model_list_candidates("https://proxy.example.com/anthropic"),
            vec![
                "https://proxy.example.com/anthropic/v1/models",
                "https://proxy.example.com/v1/models",
            ]
        );
    }

    #[test]
    fn candidates_strip_slashes_and_add_origin() {
        assert_eq!(
            model_list_candidates(" https://localhost:8787/api/anthropic/// "),
            vec![
                "https://localhost:8787/api/anthropic/v1/models",
                "https://localhost:8787/api/v1/models",
                "https://localhost:8787/v1/models",
            ]
        );
    }

    #[test]
    fn extract_openai_shape() {
        let value = serde_json::json!({"data": [{"id": "a"}, {"id": "b"}, {"id": "a"}]});
        assert_eq!(extract_model_ids(&value), vec!["a", "b"]);
    }

    #[test]
    fn extract_bare_array_and_anthropic_models_shape() {
        let bare = serde_json::json!(["x", {"id": "y"}, {"slug": "z"}]);
        assert_eq!(extract_model_ids(&bare), vec!["x", "y", "z"]);
        let anthropic = serde_json::json!({"models": [{"id": "m1"}]});
        assert_eq!(extract_model_ids(&anthropic), vec!["m1"]);
    }

    #[test]
    fn extract_codex_slug_shape_and_skip_hidden_models() {
        let value = serde_json::json!({
            "models": [
                {
                    "id": null,
                    "slug": "deepseek/deepseek-v4.1-flash-1017",
                    "display_name": "TokenPlus/DeepSeek-V4.1-Flash-1017",
                    "visibility": "list"
                },
                {
                    "slug": "hidden-model",
                    "visibility": "hide"
                },
                {
                    "id": "id-wins",
                    "slug": "slug-loses",
                    "visibility": "list"
                },
                {
                    "id": "",
                    "slug": "empty-id-falls-back"
                }
            ]
        });
        assert_eq!(
            extract_model_ids(&value),
            vec![
                "deepseek/deepseek-v4.1-flash-1017",
                "id-wins",
                "empty-id-falls-back",
            ]
        );
    }

    #[test]
    fn extract_falls_back_to_models_when_data_has_no_usable_ids() {
        let value = serde_json::json!({
            "data": [],
            "models": [{"slug": "fallback-model"}]
        });
        assert_eq!(extract_model_ids(&value), vec!["fallback-model"]);
    }

    #[test]
    fn extract_keeps_data_precedence_when_it_has_usable_ids() {
        let value = serde_json::json!({
            "data": [{"id": "openai-model"}],
            "models": [{"slug": "codex-model"}]
        });
        assert_eq!(extract_model_ids(&value), vec!["openai-model"]);
    }

    #[test]
    fn candidates_genai_protocol() {
        assert_eq!(
            model_list_candidates_for("https://gw.example.com", Some("genai")),
            vec!["https://gw.example.com/v1beta/models"]
        );
        assert_eq!(
            model_list_candidates_for("https://gw.example.com/v1beta/", Some("genai")),
            vec![
                "https://gw.example.com/v1beta/models",
            ]
        );
        assert_eq!(
            model_list_candidates_for("https://gw.example.com/proxy/v1", Some("genai")),
            vec![
                "https://gw.example.com/proxy/v1beta/models",
                "https://gw.example.com/v1beta/models",
            ]
        );
    }

    #[tokio::test]
    async fn fetch_provider_models_rejects_disabled_engine() {
        let _lock = crate::paths::HOME_ENV_LOCK.lock();
        let dir = std::env::temp_dir().join(format!(
            "ccgui-provider-models-disabled-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let prev_home = std::env::var_os("HOME");
        let prev_profile = std::env::var_os("USERPROFILE");
        std::env::set_var("HOME", &dir);
        std::env::set_var("USERPROFILE", &dir);

        crate::paths::ensure_dirs().unwrap();
        let mut config = crate::config::CliConfig::default();
        config.section_mut("agy").unwrap().current =
            Some(crate::config::DISABLED_PROVIDER_ID.to_string());
        crate::settings::atomic_write(
            &crate::paths::config_path(),
            &serde_json::to_string(&config).unwrap(),
        )
        .unwrap();

        let err = fetch_provider_models_inner(
            "http://127.0.0.1:1".to_string(),
            "sk-test".to_string(),
            Some("agy".to_string()),
            Some("genai".to_string()),
        )
        .await
        .unwrap_err();
        assert!(
            err.contains("停用") || err.contains("disabled"),
            "unexpected disabled error: {err}"
        );

        match prev_home {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }
        match prev_profile {
            Some(v) => std::env::set_var("USERPROFILE", v),
            None => std::env::remove_var("USERPROFILE"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn fetch_provider_models_http_genai_paginates_filters_embedding_and_marks_source() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let _lock = crate::paths::HOME_ENV_LOCK.lock();
        let dir = std::env::temp_dir().join(format!(
            "ccgui-provider-models-genai-page-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let prev_home = std::env::var_os("HOME");
        let prev_profile = std::env::var_os("USERPROFILE");
        std::env::set_var("HOME", &dir);
        std::env::set_var("USERPROFILE", &dir);
        crate::paths::ensure_dirs().unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut paths = Vec::new();
            for page in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let first_line = req.lines().next().unwrap_or("").to_string();
                paths.push(first_line);
                let body = if page == 0 {
                    r#"{"models":[{"name":"models/text-embedding-004","supportedGenerationMethods":["embedContent"]},{"name":"models/gemini-2.5-pro","supportedGenerationMethods":["generateContent","countTokens"]}],"nextPageToken":"tok 2"}"#
                } else {
                    r#"{"models":[{"name":"models/gemini-2.5-flash","supportedGenerationMethods":["generateContent"]}]}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                socket.write_all(resp.as_bytes()).await.unwrap();
            }
            paths
        });

        let result = fetch_provider_models_with_bin(
            format!("http://{addr}/proxy/v1"),
            "sk-genai-page".to_string(),
            Some("agy".to_string()),
            Some("genai".to_string()),
            Some("/nonexistent/ccgui-test/agy"),
        )
        .await
        .unwrap();
        let paths = server.await.unwrap();
        assert_eq!(paths.len(), 2);
        assert!(paths[0].starts_with("GET /proxy/v1beta/models HTTP/1.1"));
        assert!(
            paths[1].starts_with("GET /proxy/v1beta/models?pageToken=tok+2 HTTP/1.1"),
            "unexpected page 2 request: {}",
            paths[1]
        );
        assert_eq!(result.models, vec!["gemini-2.5-pro", "gemini-2.5-flash"]);
        assert_eq!(result.source.as_deref(), Some("http_fallback"));
        assert_eq!(result.fallback_reason.as_deref(), Some("cli_unavailable"));

        match prev_home {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }
        match prev_profile {
            Some(v) => std::env::set_var("USERPROFILE", v),
            None => std::env::remove_var("USERPROFILE"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extract_genai_models_strips_models_prefix() {
        let value = serde_json::json!({
            "models": [
                {"name": "models/gemini-2.5-pro", "displayName": "Gemini 2.5 Pro"},
                {"name": "models/claude-sonnet-4-6", "displayName": "Claude Sonnet 4.6"},
                {"name": "models/gemini-2.5-pro"}
            ]
        });
        assert_eq!(
            extract_model_ids(&value),
            vec!["gemini-2.5-pro", "claude-sonnet-4-6"]
        );
        // Non-GenAI endpoints must not treat arbitrary display `name` fields
        // without `models/` prefix as model ids, whereas GenAI mode accepts bare names.
        let bare_name = serde_json::json!({
            "models": [{"id": "", "name": "Bare Display Name"}]
        });
        assert!(extract_model_ids_for(&bare_name, false).is_empty());
        assert_eq!(
            extract_model_ids_for(&bare_name, true),
            vec!["Bare Display Name"]
        );
    }

    #[tokio::test]
    async fn fetch_provider_models_http_genai_sends_auth_and_strips_prefix() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let body = r#"{"models":[{"name":"models/gemini-2.5-pro","displayName":"Gemini 2.5 Pro"}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(resp.as_bytes()).await.unwrap();
            req
        });

        let result = fetch_provider_models_http(
            &format!("http://{addr}"),
            "sk-genai-test",
            Some("genai"),
        )
        .await
        .unwrap();
        let raw_req = server.await.unwrap();
        let lower_req = raw_req.to_ascii_lowercase();
        assert!(raw_req.starts_with("GET /v1beta/models HTTP/1.1"));
        assert!(lower_req.contains("x-goog-api-key: sk-genai-test"));
        assert!(lower_req.contains("authorization: bearer sk-genai-test"));
        assert_eq!(result.models, vec!["gemini-2.5-pro"]);
        assert_eq!(result.endpoint, format!("http://{addr}/v1beta/models"));
    }

    #[tokio::test]
    async fn fetch_provider_models_http_stops_on_401_without_masking_as_fallback_404() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_server = Arc::clone(&hits);
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            hits_server.fetch_add(1, Ordering::SeqCst);
            let mut buf = vec![0u8; 4096];
            let _ = socket.read(&mut buf).await;
            let body = r#"{"error":"unauthorized"}"#;
            let resp = format!(
                "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = socket.write_all(resp.as_bytes()).await;
        });

        let err = fetch_provider_models_http(
            &format!("http://{addr}/proxy/v1"),
            "sk-bad",
            Some("genai"),
        )
        .await
        .unwrap_err();
        server.await.unwrap();
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "401 must not fall through to origin /v1beta/models"
        );
        assert!(err.contains("401"), "expected 401 in error: {err}");
    }
}
