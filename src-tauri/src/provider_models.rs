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
        if base.ends_with("/v1beta") {
            push_unique_candidate(&mut candidates, format!("{base}/models"));
        } else if let Some(stripped) = base.strip_suffix("/v1") {
            let stripped = stripped.trim_end_matches('/');
            if !stripped.is_empty() {
                push_unique_candidate(&mut candidates, format!("{stripped}/v1beta/models"));
            }
            push_unique_candidate(&mut candidates, format!("{base}/v1beta/models"));
        } else {
            push_unique_candidate(&mut candidates, format!("{base}/v1beta/models"));
        }
        if let Some(origin) = origin_of(&base) {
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
    let mut last_error: Option<String> = None;

    for endpoint in model_list_candidates_for(base_url, wire_protocol) {
        let mut request = client
            .get(&endpoint)
            .header("Authorization", format!("Bearer {api_key}"));
        if wire_protocol == Some("genai") {
            request = request.header("x-goog-api-key", api_key.as_str());
        } else {
            request = request.header("x-api-key", api_key.as_str());
        }
        let response = match request.send().await {
            Ok(response) => response,
            Err(e) => {
                last_error = Some(format!("{endpoint}: {e}"));
                continue;
            }
        };

        let status = response.status();
        if !status.is_success() {
            last_error = Some(format!("{endpoint} returned HTTP {status}"));
            continue;
        }

        let body = match response.text().await {
            Ok(body) => body,
            Err(e) => {
                last_error = Some(format!("{endpoint}: failed to read response body: {e}"));
                continue;
            }
        };

        let value = match serde_json::from_str::<Value>(&body) {
            Ok(value) => value,
            Err(e) => {
                last_error = Some(format!("{endpoint}: failed to parse JSON response: {e}"));
                continue;
            }
        };

        return Ok(ProviderModelList {
            models: extract_model_ids_for(&value, wire_protocol == Some("genai")),
            endpoint,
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
/// (supporting both OpenAI `/v1/models` and GenAI `/v1beta/models`) so the UI
/// either still fetches models or surfaces the real HTTP error.
///
/// Shared by the `fetch_provider_models` command and the plugin model
/// catalog; not itself a command.
pub(crate) async fn fetch_provider_models_inner(
    base_url: String,
    api_key: String,
    engine: Option<String>,
    wire_protocol: Option<String>,
) -> Result<ProviderModelList, String> {
    if base_url.trim().is_empty() {
        return Err("empty base url".to_string());
    }

    let engine_id = engine
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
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

    if engine_id == Some("agy") {
        let proto = protocol.unwrap_or("genai");
        let bin = tokio::task::spawn_blocking(|| {
            let settings = crate::settings::read_settings().unwrap_or_default();
            crate::engine::engine_bin(&settings, "agy")
        })
        .await
        .unwrap_or_else(|_| "agy".to_string());
        if let Ok(Some(models)) =
            crate::engine::models::probe_agy_gateway_models(&bin, &base_url, &api_key, proto).await
        {
            return Ok(ProviderModelList {
                models,
                endpoint: format!("agy models ({proto})"),
            });
        }
    }

    fetch_provider_models_http(&base_url, &api_key, protocol).await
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
                "https://gw.example.com/proxy/v1/v1beta/models",
                "https://gw.example.com/v1beta/models",
            ]
        );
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
}
