//! Shared provider names, credential validation and redacted snapshots.
use super::AuthProviderSnapshot;

pub(super) struct ProviderDef {
    id: &'static str,
    /// env var the CLI falls back to when no credential is stored;
    /// `None` marks OAuth-only providers (GitHub Copilot).
    env_var: Option<&'static str>,
}

/// Provider catalog aligned with pi v0.84.3's env map (omp forked the same
/// provider registry). `google-vertex` uses ADC/service accounts (no paste-able
/// key) and is deliberately excluded.
const PROVIDER_CATALOG: &[ProviderDef] = &[
    ProviderDef {
        id: "anthropic",
        env_var: Some("ANTHROPIC_API_KEY"),
    },
    ProviderDef {
        id: "ant-ling",
        env_var: Some("ANT_LING_API_KEY"),
    },
    ProviderDef {
        id: "azure-openai-responses",
        env_var: Some("AZURE_OPENAI_API_KEY"),
    },
    ProviderDef {
        id: "openai",
        env_var: Some("OPENAI_API_KEY"),
    },
    ProviderDef {
        id: "deepseek",
        env_var: Some("DEEPSEEK_API_KEY"),
    },
    ProviderDef {
        id: "nvidia",
        env_var: Some("NVIDIA_API_KEY"),
    },
    ProviderDef {
        id: "google",
        env_var: Some("GEMINI_API_KEY"),
    },
    ProviderDef {
        id: "amazon-bedrock",
        env_var: Some("AWS_BEARER_TOKEN_BEDROCK"),
    },
    ProviderDef {
        id: "mistral",
        env_var: Some("MISTRAL_API_KEY"),
    },
    ProviderDef {
        id: "groq",
        env_var: Some("GROQ_API_KEY"),
    },
    ProviderDef {
        id: "cerebras",
        env_var: Some("CEREBRAS_API_KEY"),
    },
    ProviderDef {
        id: "cloudflare-ai-gateway",
        env_var: Some("CLOUDFLARE_API_KEY"),
    },
    ProviderDef {
        id: "cloudflare-workers-ai",
        env_var: Some("CLOUDFLARE_API_KEY"),
    },
    ProviderDef {
        id: "xai",
        env_var: Some("XAI_API_KEY"),
    },
    ProviderDef {
        id: "openrouter",
        env_var: Some("OPENROUTER_API_KEY"),
    },
    ProviderDef {
        id: "vercel-ai-gateway",
        env_var: Some("AI_GATEWAY_API_KEY"),
    },
    ProviderDef {
        id: "zai",
        env_var: Some("ZAI_API_KEY"),
    },
    ProviderDef {
        id: "zai-coding-cn",
        env_var: Some("ZAI_CODING_CN_API_KEY"),
    },
    ProviderDef {
        id: "opencode",
        env_var: Some("OPENCODE_API_KEY"),
    },
    ProviderDef {
        id: "opencode-go",
        env_var: Some("OPENCODE_API_KEY"),
    },
    ProviderDef {
        id: "radius",
        env_var: Some("RADIUS_API_KEY"),
    },
    ProviderDef {
        id: "huggingface",
        env_var: Some("HF_TOKEN"),
    },
    ProviderDef {
        id: "fireworks",
        env_var: Some("FIREWORKS_API_KEY"),
    },
    ProviderDef {
        id: "together",
        env_var: Some("TOGETHER_API_KEY"),
    },
    ProviderDef {
        id: "baseten",
        env_var: Some("BASETEN_API_KEY"),
    },
    ProviderDef {
        id: "kimi-coding",
        env_var: Some("KIMI_API_KEY"),
    },
    ProviderDef {
        id: "moonshotai",
        env_var: Some("MOONSHOT_API_KEY"),
    },
    ProviderDef {
        id: "moonshotai-cn",
        env_var: Some("MOONSHOT_API_KEY"),
    },
    ProviderDef {
        id: "minimax",
        env_var: Some("MINIMAX_API_KEY"),
    },
    ProviderDef {
        id: "minimax-cn",
        env_var: Some("MINIMAX_CN_API_KEY"),
    },
    ProviderDef {
        id: "qwen-token-plan",
        env_var: Some("QWEN_TOKEN_PLAN_API_KEY"),
    },
    ProviderDef {
        id: "qwen-token-plan-individual",
        env_var: Some("QWEN_TOKEN_PLAN_API_KEY"),
    },
    ProviderDef {
        id: "qwen-token-plan-cn",
        env_var: Some("QWEN_TOKEN_PLAN_CN_API_KEY"),
    },
    ProviderDef {
        id: "xiaomi",
        env_var: Some("XIAOMI_API_KEY"),
    },
    ProviderDef {
        id: "xiaomi-token-plan-cn",
        env_var: Some("XIAOMI_TOKEN_PLAN_CN_API_KEY"),
    },
    ProviderDef {
        id: "xiaomi-token-plan-ams",
        env_var: Some("XIAOMI_TOKEN_PLAN_AMS_API_KEY"),
    },
    ProviderDef {
        id: "xiaomi-token-plan-sgp",
        env_var: Some("XIAOMI_TOKEN_PLAN_SGP_API_KEY"),
    },
    // OAuth-only (no env var / api_key path).
    ProviderDef {
        id: "github-copilot",
        env_var: None,
    },
];

pub(super) fn catalog_entry(provider_id: &str) -> Option<&'static ProviderDef> {
    PROVIDER_CATALOG.iter().find(|item| item.id == provider_id)
}

/// Mask a stored key for display. Never exposes more than head(6) + tail(4).
pub(super) fn mask_key(key: &str) -> String {
    if key.starts_with('!') || key.starts_with('$') {
        // Command execution / env interpolation: not a secret literal.
        return key.to_string();
    }
    if key.chars().count() > 10 {
        let head: String = key.chars().take(6).collect();
        let tail: String = key
            .chars()
            .rev()
            .take(4)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        format!("{head}········{tail}")
    } else {
        "········".to_string()
    }
}

fn key_source(key: &str) -> &'static str {
    if key.starts_with('!') {
        "command"
    } else if key.starts_with('$') {
        "envRef"
    } else {
        "literal"
    }
}

pub(super) fn validate_new_key(provider_id: &str, key: &str) -> Result<String, String> {
    let def = catalog_entry(provider_id).ok_or_else(|| {
        format!("[PI_FAMILY_AUTH_UNKNOWN_PROVIDER] unknown provider: {provider_id}")
    })?;
    if def.env_var.is_none() {
        return Err(format!(
            "[PI_FAMILY_AUTH_OAUTH_ONLY] {provider_id} is OAuth-only; log in from the CLI instead"
        ));
    }
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return Err("[PI_FAMILY_AUTH_EMPTY_KEY] API key must not be empty".to_string());
    }
    if trimmed.contains('\n') || trimmed.contains('\r') {
        return Err("[PI_FAMILY_AUTH_INVALID_KEY] API key must not contain newlines".to_string());
    }
    Ok(trimmed.to_string())
}

/// Snapshots for every catalog entry, given a lookup that yields the stored
/// literal key for an id.
pub(super) fn snapshots_for(get_key: impl Fn(&str) -> Option<String>) -> Vec<AuthProviderSnapshot> {
    PROVIDER_CATALOG
        .iter()
        .map(|def| {
            // Deliberately auth-store only: the app process env ≠ the login
            // shell env the CLI actually inherits, so reporting "env active"
            // here would be unreliable.
            let (state, masked_key, src) = match get_key(def.id) {
                Some(key) => (
                    "configured".to_string(),
                    Some(mask_key(&key)),
                    Some(key_source(&key).to_string()),
                ),
                None => ("none".to_string(), None, None),
            };
            AuthProviderSnapshot {
                id: def.id.to_string(),
                env_var: def.env_var.map(str::to_string),
                state,
                masked_key,
                key_source: src,
            }
        })
        .collect()
}
