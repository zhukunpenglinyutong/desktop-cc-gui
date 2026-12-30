//! 拉取模型: probe one channel's `/v1/models`-style endpoint. The chat
//! picker uses this for a selected legacy channel without a whitelist, the
//! settings dialog offers an explicit fetch, and plugins opt into refresh.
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

/// Candidate model-list URLs for a channel base URL, most specific first:
/// the URL itself + /v1/models, then derivations for the common conventions
/// (trailing /v1, trailing /anthropic, bare origin).
fn model_list_candidates(base_url: &str) -> Vec<String> {
    let base = base_url.trim().trim_end_matches('/').to_string();
    if base.is_empty() {
        return Vec::new();
    }

    let mut candidates = Vec::new();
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

    if let Ok(parsed) = reqwest::Url::parse(&base) {
        if let Some(host) = parsed.host_str() {
            let origin = match parsed.port() {
                Some(port) => format!("{}://{}:{}", parsed.scheme(), host, port),
                None => format!("{}://{}", parsed.scheme(), host),
            };
            push_unique_candidate(&mut candidates, format!("{origin}/v1/models"));
        }
    }

    candidates
}

/// Model-list APIs also advertise standalone tasks. Match names on the model
/// portion of the id; a chat model that accepts vision input still qualifies.
pub(crate) fn is_chat_model_id(id: &str) -> bool {
    static NON_CHAT: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let id = id.rsplit('/').next().unwrap_or_default().trim();
    !id.is_empty()
        && !NON_CHAT
            .get_or_init(|| {
                regex::Regex::new(concat!(
                    "(?i)(?:^|[^a-z0-9])(?:embeddings?|embed|bge|rerank(?:er|ing)?|moderation|",
                    "tts|stt|audio|speech|whisper|transcrib(?:e|er)|transcription|gpt[-_. ]image|",
                    "image[-_. ]gen(?:eration)?|dall[-_. ]?e|imagen|stable[-_. ]diffusion|flux|",
                    "midjourney|seedream|text[-_. ]to[-_. ](?:image|video)|sora|video[-_. ]gen(?:eration)?)",
                    "(?:$|[^a-z0-9])"
                ))
                .expect("valid non-chat model pattern")
            })
            .is_match(id)
}

fn push_model_id(models: &mut Vec<String>, value: &Value) {
    let candidate = match value {
        Value::String(value) => Some(value.as_str()),
        Value::Object(map) => {
            if map.get("visibility").and_then(Value::as_str) == Some("hide") {
                return;
            }
            if ["type", "model_type", "task"].into_iter().any(|key| {
                map.get(key)
                    .and_then(Value::as_str)
                    .is_some_and(|kind| {
                        let kind = kind.trim();
                        kind.eq_ignore_ascii_case("image")
                            || kind.eq_ignore_ascii_case("video")
                            || (!kind.is_empty() && !is_chat_model_id(kind))
                    })
            }) {
                return;
            }
            map.get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .or_else(|| map.get("slug").and_then(Value::as_str))
        }
        _ => None,
    };
    let Some(candidate) = candidate.map(str::trim).filter(|value| is_chat_model_id(value)) else {
        return;
    };
    if !models.iter().any(|model| model == candidate) {
        models.push(candidate.to_string());
    }
}

/// A recognized empty list is still a successful probe. Other JSON shapes
/// (such as an error envelope returned as HTTP 200) do not confirm a catalog.
fn extract_model_ids(value: &Value) -> Option<Vec<String>> {
    let arrays = [
        value.as_array(),
        value.get("data").and_then(Value::as_array),
        value.get("models").and_then(Value::as_array),
    ];
    let mut recognized = false;
    for items in arrays.into_iter().flatten() {
        recognized = true;
        let mut models = Vec::new();
        for item in items {
            push_model_id(&mut models, item);
        }
        if !models.is_empty() {
            return Some(models);
        }
    }
    recognized.then(Vec::new)
}

/// GET the channel's model list. The key rides both auth headers — OpenAI
/// relays read `Authorization: Bearer`, Anthropic relays read `x-api-key`.
/// Shared by the `fetch_provider_models` command and the plugin model
/// catalog; not itself a command.
pub(crate) async fn fetch_provider_models_inner(
    base_url: String,
    api_key: String,
) -> Result<ProviderModelList, String> {
    if base_url.trim().is_empty() {
        return Err("empty base url".to_string());
    }

    let client = reqwest::Client::builder()
        // Relay credentials belong only to the configured endpoint.
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("build http client: {e}"))?;
    let api_key = api_key.trim().to_string();
    let mut last_error: Option<String> = None;

    for endpoint in model_list_candidates(&base_url) {
        let response = match client
            .get(&endpoint)
            .header("Authorization", format!("Bearer {api_key}"))
            .header("x-api-key", api_key.as_str())
            .send()
            .await
        {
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

        let Some(models) = extract_model_ids(&value) else {
            last_error = Some(format!("{endpoint}: response did not contain a model list"));
            continue;
        };
        return Ok(ProviderModelList { models, endpoint });
    }

    Err(format!(
        "failed to fetch models: {}",
        last_error.unwrap_or_else(|| "no candidate endpoint succeeded".to_string())
    ))
}

#[tauri::command]
pub async fn fetch_provider_models(
    base_url: String,
    api_key: String,
) -> Result<ProviderModelList, String> {
    fetch_provider_models_inner(base_url, api_key).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn authenticated_model_probe_does_not_follow_a_cross_origin_redirect() {
        use axum::{http::HeaderMap, response::Redirect, routing::get, Router};
        use tokio::net::TcpListener;

        let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let redirect_url = format!("http://{}/models", target.local_addr().unwrap());
        let target_server = tokio::spawn(async move {
            let router = Router::new().route("/models", get(|| async { r#"["wrong-origin"]"# }));
            axum::serve(target, router).await.unwrap();
        });
        let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", origin.local_addr().unwrap());
        let origin_server = tokio::spawn(async move {
            let router = Router::new().route(
                "/v1/models",
                get(move |headers: HeaderMap| async move {
                    assert_eq!(headers["authorization"], "Bearer test-key");
                    assert_eq!(headers["x-api-key"], "test-key");
                    Redirect::temporary(&redirect_url)
                }),
            );
            axum::serve(origin, router).await.unwrap();
        });

        let result = fetch_provider_models_inner(base_url, "test-key".into()).await;
        origin_server.abort();
        target_server.abort();
        assert!(result.unwrap_err().contains("HTTP 307"));
    }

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
    fn extract_filters_non_chat_models_by_id_and_explicit_type() {
        let value = serde_json::json!({"data": [
            {"id": "text-embedding-3-small"}, {"slug": "bge-m3"},
            {"id": "openai/dall-e-3"}, {"id": "GPT-IMAGE-1"},
            {"id": "tts-1"}, {"id": "gpt-4o-audio-preview"}, {"id": "whisper-1"},
            {"id": "rerank-v3"}, {"id": "omni-moderation-latest"},
            {"id": "opaque-id", "type": "image"},
            {"id": "opaque-gte", "task": "embeddings"},
            {"id": "gpt-4-vision-preview"}, {"id": "audio-relay/claude-sonnet"}
        ]});
        assert_eq!(
            extract_model_ids(&value).unwrap(),
            vec!["gpt-4-vision-preview", "audio-relay/claude-sonnet"]
        );
    }

    #[test]
    fn extract_distinguishes_empty_catalogs_from_unrecognized_responses() {
        let empty = Some(Vec::<String>::new());
        assert_eq!(extract_model_ids(&serde_json::json!({"data": []})), empty);
        assert_eq!(extract_model_ids(&serde_json::json!({"data": [{"id": "tts-1"}]})), empty);
        assert_eq!(extract_model_ids(&serde_json::json!({"error": {"message": "down"}})), None);
    }

    #[test]
    fn extract_openai_shape() {
        let value = serde_json::json!({"data": [{"id": "a"}, {"id": "b"}, {"id": "a"}]});
        assert_eq!(extract_model_ids(&value).unwrap(), vec!["a", "b"]);
    }

    #[test]
    fn extract_bare_array_and_anthropic_models_shape() {
        let bare = serde_json::json!(["x", {"id": "y"}, {"slug": "z"}]);
        assert_eq!(extract_model_ids(&bare).unwrap(), vec!["x", "y", "z"]);
        let anthropic = serde_json::json!({"models": [{"id": "m1"}]});
        assert_eq!(extract_model_ids(&anthropic).unwrap(), vec!["m1"]);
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
            extract_model_ids(&value).unwrap(),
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
        assert_eq!(extract_model_ids(&value).unwrap(), vec!["fallback-model"]);
    }

    #[test]
    fn extract_keeps_data_precedence_when_it_has_usable_ids() {
        let value = serde_json::json!({
            "data": [{"id": "openai-model"}],
            "models": [{"slug": "codex-model"}]
        });
        assert_eq!(extract_model_ids(&value).unwrap(), vec!["openai-model"]);
    }
}
