use super::{run_probe, run_probe_with_env, run_probe_with_env_budget, EngineModel, ProbeError};
use crate::engine::agy::AGY_GATEWAY_ENV_KEYS;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::time::Duration;

/// Offline fallback when the probe cannot run (binary missing, not signed in,
/// network, timeout): the built-in list agy 1.5.x itself prints when it cannot
/// fetch the account catalog, so every row still resolves under `--model`.
/// The live probe always wins when it returns rows.
const FALLBACK: &[(&str, &str)] = &[
    ("gemini-3.8-flash-high", "Gemini 3.8 Flash (High)"),
    ("gemini-3.8-flash-medium", "Gemini 3.8 Flash (Medium)"),
    ("gemini-3.8-flash-low", "Gemini 3.8 Flash (Low)"),
    ("claude-sonnet-4-6", "Claude Sonnet 4.6 (Thinking)"),
    ("claude-opus-4-6-thinking", "Claude Opus 4.6 (Thinking)"),
    ("gpt-oss-120b-medium", "GPT-OSS 120B (Medium)"),
];

/// Cached per-binary offline fallback model id list that `agy models` prints
/// with exit code 0 when its gateway request fails (401 / unreachable).
/// Detecting this dynamically avoids hardcoding version-specific fallback ids.
/// Only successful non-empty parses are cached so a transient first failure
/// never permanently disables fallback detection.
static OFFLINE_FALLBACK_CACHE: LazyLock<parking_lot::Mutex<HashMap<String, Vec<String>>>> =
    LazyLock::new(Default::default);

async fn agy_offline_fallback_ids(bin: &str) -> Option<Vec<String>> {
    if let Some(cached) = OFFLINE_FALLBACK_CACHE.lock().get(bin).cloned() {
        return Some(cached);
    }
    let mut env = HashMap::new();
    env.insert(
        "AGY_LLM_GATEWAY_URL".to_string(),
        "http://127.0.0.1:1".to_string(),
    );
    env.insert(
        "AGY_LLM_GATEWAY_API_KEY".to_string(),
        "ccgui-offline-probe".to_string(),
    );
    env.insert(
        "AGY_LLM_GATEWAY_WIRE_PROTOCOL".to_string(),
        "openai".to_string(),
    );
    let ids = match run_probe_with_env_budget(
        bin,
        &["models"],
        "models",
        AGY_GATEWAY_ENV_KEYS,
        Some(&env),
        Duration::from_secs(5),
    )
    .await
    {
        Ok(stdout) => {
            let parsed: Vec<String> = parse_agy_models_tsv(&stdout)
                .into_iter()
                .map(|m| m.id)
                .collect();
            if parsed.is_empty() {
                return None;
            }
            parsed
        }
        Err(ProbeError::Timeout(_)) | Err(ProbeError::Failed(_)) => return None,
    };
    OFFLINE_FALLBACK_CACHE
        .lock()
        .insert(bin.to_string(), ids.clone());
    Some(ids)
}

fn matches_offline_fallback(
    models: &[EngineModel],
    offline_ids: &[String],
    extra_models_env: Option<&str>,
) -> bool {
    let extra: HashSet<&str> = extra_models_env
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let offline: HashSet<&str> = offline_ids.iter().map(String::as_str).collect();
    let non_extra: Vec<&str> = models
        .iter()
        .map(|m| m.id.as_str())
        .filter(|id| !extra.contains(id) || offline.contains(id))
        .collect();
    !non_extra.is_empty()
        && non_extra.len() == offline_ids.len()
        && non_extra
            .iter()
            .zip(offline_ids.iter())
            .all(|(a, b)| *a == b.as_str())
}

pub(super) async fn agy_catalog(
    bin: &str,
    channel_env: Option<&HashMap<String, String>>,
) -> super::EngineCatalog {
    let stdout = match channel_env {
        Some(env) => {
            run_probe_with_env(bin, &["models"], "models", AGY_GATEWAY_ENV_KEYS, Some(env)).await
        }
        None => run_probe(bin, &["models"], "models").await,
    };
    if let Ok(stdout) = stdout {
        let models = parse_agy_models_tsv(&stdout);
        if !models.is_empty() {
            if let Some(env) = channel_env.filter(|env| env.contains_key("AGY_LLM_GATEWAY_URL")) {
                if let Some(offline_ids) = agy_offline_fallback_ids(bin).await {
                    if matches_offline_fallback(
                        &models,
                        &offline_ids,
                        env.get("AGY_LLM_GATEWAY_EXTRA_MODELS").map(String::as_str),
                    ) {
                        return super::EngineCatalog {
                            models,
                            authoritative: false,
                            remote: false,
                        };
                    }
                }
            }
            return super::EngineCatalog::authoritative(models);
        }
    }
    // Not authoritative: the account may serve more (Gemini 4), so a stored
    // pick outside this list must survive instead of being reset to row one.
    super::EngineCatalog {
        models: fallback_models(),
        authoritative: false,
        remote: false,
    }
}

/// Probe a draft `agy` gateway channel using the local `agy models` CLI so the
/// CLI handles protocol routing, auth, and its own client headers.
///
/// Returns `Ok(Some(models))` when `agy models` returns a live gateway model
/// list, `Ok(None)` when `agy` returned only its built-in offline fallback (so
/// callers can fall back to HTTP and surface the real 401 / network error), and
/// `Err` when the binary cannot run.
pub(crate) async fn probe_agy_gateway_models(
    bin: &str,
    base_url: &str,
    api_key: &str,
    wire_protocol: &str,
) -> Result<Option<Vec<String>>, String> {
    let mut env = HashMap::new();
    let normalized =
        crate::provider_files::normalize_agy_gateway_url(base_url, Some(wire_protocol));
    env.insert("AGY_LLM_GATEWAY_URL".to_string(), normalized);
    let key = api_key.trim();
    if !key.is_empty() {
        env.insert("AGY_LLM_GATEWAY_API_KEY".to_string(), key.to_string());
    }
    env.insert(
        "AGY_LLM_GATEWAY_WIRE_PROTOCOL".to_string(),
        wire_protocol.to_string(),
    );
    let stdout =
        run_probe_with_env(bin, &["models"], "models", AGY_GATEWAY_ENV_KEYS, Some(&env)).await?;
    let models = parse_agy_models_tsv(&stdout);
    if models.is_empty() {
        return Ok(None);
    }
    if let Some(offline_ids) = agy_offline_fallback_ids(bin).await {
        if matches_offline_fallback(&models, &offline_ids, None) {
            return Ok(None);
        }
    }
    Ok(Some(models.into_iter().map(|m| m.id).collect()))
}

/// `agy models` prints a status line then `id<TAB>Display Name` rows.
/// There is no `--json` flag on 1.2.x.
pub fn parse_agy_models_tsv(stdout: &str) -> Vec<EngineModel> {
    let mut models = Vec::new();
    let mut seen = HashSet::new();
    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() || !line.contains('\t') {
            continue;
        }
        let mut parts = line.splitn(2, '\t');
        let Some(id) = parts.next().map(str::trim).filter(|id| !id.is_empty()) else {
            continue;
        };
        if id.contains(' ') || !seen.insert(id.to_string()) {
            continue;
        }
        let name = parts
            .next()
            .map(str::trim)
            .filter(|name| !name.is_empty() && *name != id)
            .map(str::to_string);
        models.push(EngineModel {
            id: id.to_string(),
            name,
            description: None,
            provider: provider_of(id).to_string(),
            context_window: None,
        });
    }
    models
}

fn fallback_models() -> Vec<EngineModel> {
    FALLBACK
        .iter()
        .map(|(id, name)| EngineModel {
            id: (*id).to_string(),
            name: Some((*name).to_string()),
            description: None,
            provider: provider_of(id).to_string(),
            context_window: None,
        })
        .collect()
}

fn provider_from_segment(segment: &str) -> Option<&'static str> {
    if segment.starts_with("claude") || segment == "anthropic" {
        Some("anthropic")
    } else if segment.starts_with("gpt")
        || segment.starts_with("o1")
        || segment.starts_with("o3")
        || segment.starts_with("o4")
        || segment.starts_with("chatgpt")
        || segment.starts_with("codex")
        || segment == "openai"
    {
        Some("openai")
    } else if segment.starts_with("gemini")
        || segment.starts_with("gemma")
        || segment.starts_with("imagen")
        || segment.starts_with("veo")
        || segment == "google"
    {
        Some("google")
    } else if segment.starts_with("deepseek") {
        Some("deepseek")
    } else if segment.starts_with("qwen")
        || segment.starts_with("qwq")
        || segment.starts_with("tongyi")
    {
        Some("qwen")
    } else if segment.starts_with("glm")
        || segment.starts_with("chatglm")
        || segment.starts_with("cogview")
        || segment.starts_with("zhipu")
        || segment == "z-ai"
    {
        Some("zhipu")
    } else if segment.starts_with("kimi") || segment.starts_with("moonshot") {
        Some("moonshot")
    } else if segment.starts_with("minimax") || segment.starts_with("abab") {
        Some("minimax")
    } else if segment.starts_with("grok") || segment == "xai" || segment == "x-ai" {
        Some("xai")
    } else if segment.starts_with("llama") || segment.starts_with("meta") {
        Some("meta")
    } else if segment.starts_with("mistral")
        || segment.starts_with("mixtral")
        || segment.starts_with("codestral")
        || segment.starts_with("pixtral")
    {
        Some("mistral")
    } else if segment.starts_with("doubao")
        || segment.starts_with("bytedance")
        || segment.starts_with("volc")
    {
        Some("bytedance")
    } else if segment.starts_with("step") {
        Some("stepfun")
    } else if segment.starts_with("cohere") || segment.starts_with("command") {
        Some("cohere")
    } else if segment.starts_with("sonar") || segment.starts_with("perplexity") {
        Some("perplexity")
    } else if segment.starts_with("yi-") || segment == "yi" {
        Some("yi")
    } else {
        None
    }
}

fn provider_of(id: &str) -> &'static str {
    let lower = id.to_ascii_lowercase();
    if let Some((prefix, rest)) = lower.split_once('/') {
        if let Some(provider) = provider_from_segment(rest) {
            return provider;
        }
        if let Some(provider) = provider_from_segment(prefix) {
            return provider;
        }
    }
    provider_from_segment(&lower).unwrap_or("other")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tsv_and_skips_status_line() {
        let stdout = "\
Fetching available models...
gemini-3.8-flash-high\tGemini 3.8 Flash (High)
gemini-3.1-pro-low\tGemini 3.1 Pro (Low)
claude-sonnet-4-6\tClaude Sonnet 4.6 (Thinking)
";
        let models = parse_agy_models_tsv(stdout);
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "gemini-3.8-flash-high",
                "gemini-3.1-pro-low",
                "claude-sonnet-4-6"
            ]
        );
        assert_eq!(models[0].name.as_deref(), Some("Gemini 3.8 Flash (High)"));
        assert_eq!(models[0].provider, "google");
        assert_eq!(models[2].provider, "anthropic");
    }

    #[test]
    fn provider_of_classifies_third_party_gateway_models() {
        assert_eq!(provider_of("gemini-2.5-pro"), "google");
        assert_eq!(provider_of("claude-sonnet-4-6"), "anthropic");
        assert_eq!(provider_of("gpt-4.1"), "openai");
        assert_eq!(provider_of("o4-mini"), "openai");
        assert_eq!(provider_of("deepseek-r1"), "deepseek");
        assert_eq!(provider_of("deepseek/deepseek-chat"), "deepseek");
        assert_eq!(provider_of("qwen3-coder-plus"), "qwen");
        assert_eq!(provider_of("glm-4.5"), "zhipu");
        assert_eq!(provider_of("z-ai/glm-5"), "zhipu");
        assert_eq!(provider_of("kimi-k2"), "moonshot");
        assert_eq!(provider_of("minimax-m2"), "minimax");
        assert_eq!(provider_of("grok-4"), "xai");
        assert_eq!(provider_of("x-ai/grok-code"), "xai");
        assert_eq!(provider_of("custom-relay-model"), "other");
    }

    #[test]
    fn matches_offline_fallback_ignores_extra_models_injected_by_channel() {
        let offline = vec![
            "gemini-3.1-pro-preview".to_string(),
            "gemini-pro-orchestrator".to_string(),
        ];
        let fallback_with_extra = vec![
            EngineModel {
                id: "gemini-3.1-pro-preview".into(),
                name: None,
                description: None,
                provider: "google".into(),
                context_window: None,
            },
            EngineModel {
                id: "custom-model".into(),
                name: None,
                description: None,
                provider: "other".into(),
                context_window: None,
            },
            EngineModel {
                id: "gemini-pro-orchestrator".into(),
                name: None,
                description: None,
                provider: "google".into(),
                context_window: None,
            },
        ];
        assert!(matches_offline_fallback(
            &fallback_with_extra,
            &offline,
            Some("custom-model")
        ));
        assert!(!matches_offline_fallback(
            &fallback_with_extra,
            &offline,
            None
        ));
    }

    // Issue #1530: a failed probe showed the stale 1.2.x list as authoritative,
    // which reset a stored Gemini 4 pick to the first fallback row.
    #[tokio::test]
    async fn failed_probe_falls_back_without_resetting_picks() {
        let catalog = agy_catalog("/nonexistent/ccgui-test/agy", None).await;
        assert!(!catalog.authoritative);
        assert!(!catalog.models.is_empty());
        assert!(catalog
            .models
            .iter()
            .all(|m| !m.id.starts_with("gemini-3.1-pro")));
    }

    #[test]
    fn ignores_blank_and_duplicate_rows() {
        let stdout = "\n\nid-a\tName A\nid-a\tName A again\n";
        let models = parse_agy_models_tsv(stdout);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "id-a");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stub_agy_injects_gateway_env_and_detects_offline_fallback() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "ccgui-agy-stub-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("fake-agy");
        std::fs::write(
            &script,
            "#!/bin/sh\n\
             if [ \"$AGY_LLM_GATEWAY_URL\" = \"https://live.example\" ] && [ \"$AGY_LLM_GATEWAY_API_KEY\" = \"sk-live\" ] && [ \"$AGY_LLM_GATEWAY_WIRE_PROTOCOL\" = \"openai\" ]; then\n\
               printf 'deepseek-r1\\tDeepSeek R1\\n'\n\
             else\n\
               printf 'gemini-offline-fallback\\tOffline Fallback\\n'\n\
             fi\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let bin = script.to_string_lossy().to_string();

        let live = probe_agy_gateway_models(&bin, "https://live.example", "sk-live", "openai")
            .await
            .unwrap();
        assert_eq!(live, Some(vec!["deepseek-r1".to_string()]));

        // A failing gateway prints the same offline fallback as the unreachable probe -> Ok(None).
        let offline = probe_agy_gateway_models(&bin, "https://bad.example", "sk-bad", "openai")
            .await
            .unwrap();
        assert_eq!(offline, None);

        // agy_catalog marks an offline-fallback gateway response non-authoritative.
        let mut bad_env = HashMap::new();
        bad_env.insert(
            "AGY_LLM_GATEWAY_URL".to_string(),
            "https://bad.example".to_string(),
        );
        let bad_catalog = agy_catalog(&bin, Some(&bad_env)).await;
        assert!(!bad_catalog.authoritative);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn offline_fallback_probe_failure_is_not_cached_and_recovers() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "ccgui-agy-offline-retry-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("first-run");
        let script = dir.join("flaky-agy");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\n\
                 if [ \"$AGY_LLM_GATEWAY_URL\" = \"http://127.0.0.1:1\" ]; then\n\
                   if [ ! -f \"{marker}\" ]; then\n\
                     touch \"{marker}\"\n\
                     exit 1\n\
                   fi\n\
                   printf 'gemini-offline-only\\tOffline Only\\n'\n\
                   exit 0\n\
                 fi\n\
                 printf 'gemini-offline-only\\tOffline Only\\n'\n",
                marker = marker.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let bin = script.to_string_lossy().to_string();

        // First probe sees the offline baseline fail, so it cannot yet detect
        // the fallback; the failure must NOT be cached.
        let first = probe_agy_gateway_models(&bin, "https://bad.example", "sk-bad", "openai")
            .await
            .unwrap();
        assert_eq!(first, Some(vec!["gemini-offline-only".to_string()]));

        // Second probe retries the offline baseline, succeeds, and classifies
        // the identical list as offline fallback -> Ok(None).
        let second = probe_agy_gateway_models(&bin, "https://bad.example", "sk-bad", "openai")
            .await
            .unwrap();
        assert_eq!(second, None);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
