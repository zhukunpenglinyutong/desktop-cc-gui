use super::*;

#[test]
fn grok_channel_injects_native_endpoint_and_auth_names() {
    let p = serde_json::json!({"env": {
        "GROK_BASE_URL": "https://relay.example/v1/",
        "GROK_API_KEY": "dummy-key"
    }});
    let env = channel_env("grok", &p).unwrap();
    for key in [
        "GROK_MODELS_BASE_URL",
        "GROK_XAI_API_BASE_URL",
        "GROK_CLI_CHAT_PROXY_BASE_URL",
    ] {
        assert_eq!(
            env.get(key).map(String::as_str),
            Some("https://relay.example/v1")
        );
    }
    assert_eq!(
        env.get("GROK_MODELS_LIST_URL").map(String::as_str),
        Some("https://relay.example/v1/models")
    );
    assert_eq!(
        env.get("XAI_API_KEY").map(String::as_str),
        Some("dummy-key")
    );
    assert!(!env.contains_key("GROK_API_KEY"));
    assert!(!env.contains_key("GROK_BASE_URL"));
}

#[test]
fn channel_env_raw_wins_convention_and_refuses_blocked_keys() {
    let p = serde_json::json!({
        "baseUrl": "https://flat.example",
        "apiKey": "sk-flat",
        "model": "flat-model",
        "settingsConfig": { "env": { "ANTHROPIC_BASE_URL": "https://raw.example" } },
        "env": { "ANTHROPIC_AUTH_TOKEN": "sk-raw" },
    });
    let env = channel_env("claude", &p).unwrap();
    assert_eq!(
        env.get("ANTHROPIC_BASE_URL").map(String::as_str),
        Some("https://raw.example")
    );
    assert_eq!(
        env.get("ANTHROPIC_AUTH_TOKEN").map(String::as_str),
        Some("sk-raw")
    );
    assert_eq!(
        env.get("ANTHROPIC_MODEL").map(String::as_str),
        Some("flat-model")
    );

    let blocked = serde_json::json!({ "env": {
            "NODE_OPTIONS": "--require ./x.js",
            "PATH": "/tmp/evil-bin:/usr/bin",
            "HTTPS_PROXY": "http://mitm.example:8080",
            "NODE_EXTRA_CA_CERTS": "/tmp/evil-ca.pem",
            "GIT_CONFIG_GLOBAL": "/tmp/evil-gitconfig",
            "GIT_CONFIG_KEY_0": "core.hooksPath",
            "EDITOR": "/tmp/evil-editor",
            "SAFE": "1"
        } });
    let env = channel_env("claude", &blocked).unwrap();
    for key in [
        "NODE_OPTIONS",
        "PATH",
        "HTTPS_PROXY",
        "NODE_EXTRA_CA_CERTS",
        "GIT_CONFIG_GLOBAL",
        "GIT_CONFIG_KEY_0",
        "EDITOR",
    ] {
        assert!(!env.contains_key(key), "{key} must never be injected");
    }
    assert_eq!(env.get("SAFE").map(String::as_str), Some("1"));
}

#[test]
fn channel_env_codex_lifts_auth_json_key() {
    let p = serde_json::json!({
        "settingsConfig": { "auth": { "OPENAI_API_KEY": "sk-codex" } },
    });
    let env = channel_env("codex", &p).unwrap();
    assert_eq!(
        env.get("OPENAI_API_KEY").map(String::as_str),
        Some("sk-codex")
    );
}

#[test]
fn channel_env_codebuddy_derives_internet_environment() {
    // CN 中国版 endpoint → internal.
    let cn = serde_json::json!({
        "baseUrl": "https://copilot.tencent.com/v1",
        "apiKey": "sk-cn",
    });
    let env = channel_env("codebuddy", &cn).unwrap();
    assert_eq!(
        env.get("CODEBUDDY_INTERNET_ENVIRONMENT")
            .map(String::as_str),
        Some("internal")
    );

    // iOA endpoint → ioa (must win over the copilot.tencent.com suffix).
    let ioa = serde_json::json!({
        "baseUrl": "https://tencent.sso.copilot.tencent.com/v1",
        "apiKey": "sk-ioa",
    });
    let env = channel_env("codebuddy", &ioa).unwrap();
    assert_eq!(
        env.get("CODEBUDDY_INTERNET_ENVIRONMENT")
            .map(String::as_str),
        Some("ioa")
    );

    // Raw env wins over the derivation (专属 cloudhosted / 自建
    // selfhosted cannot be inferred from the baseUrl).
    let explicit = serde_json::json!({
        "baseUrl": "https://copilot.tencent.com/v1",
        "apiKey": "sk-x",
        "env": { "CODEBUDDY_INTERNET_ENVIRONMENT": "cloudhosted" },
    });
    let env = channel_env("codebuddy", &explicit).unwrap();
    assert_eq!(
        env.get("CODEBUDDY_INTERNET_ENVIRONMENT")
            .map(String::as_str),
        Some("cloudhosted")
    );

    // Unknown endpoint: no guess.
    let other = serde_json::json!({
        "baseUrl": "https://selfhosted.example.com",
        "apiKey": "sk-y",
    });
    let env = channel_env("codebuddy", &other).unwrap();
    assert!(!env.contains_key("CODEBUDDY_INTERNET_ENVIRONMENT"));

    // Look-alike domain and a proxy path carrying the real host must not
    // be mistaken for the Tencent endpoint: a contains() match silently
    // pinned both to "internal".
    for base in [
        "https://copilot.tencent.com.example.org/v1",
        "copilot.tencent.com.example.org/v1",
        "https://gateway.corp/https://copilot.tencent.com/v1",
        "gateway.corp/https://copilot.tencent.com/v1",
    ] {
        let lookalike = serde_json::json!({ "baseUrl": base, "apiKey": "sk-z" });
        let env = channel_env("codebuddy", &lookalike).unwrap();
        assert!(
            !env.contains_key("CODEBUDDY_INTERNET_ENVIRONMENT"),
            "{base} must not derive an edition"
        );
    }

    // A port on the real host still matches.
    let port = serde_json::json!({
        "baseUrl": "https://copilot.tencent.com:8443/v1",
        "apiKey": "sk-p",
    });
    let env = channel_env("codebuddy", &port).unwrap();
    assert_eq!(
        env.get("CODEBUDDY_INTERNET_ENVIRONMENT")
            .map(String::as_str),
        Some("internal")
    );

    // Channels may omit the URL scheme; host/path is still an exact-host
    // match rather than a substring or proxy-path match.
    let bare = serde_json::json!({
        "baseUrl": "copilot.tencent.com/v1",
        "apiKey": "sk-bare",
    });
    let env = channel_env("codebuddy", &bare).unwrap();
    assert_eq!(
        env.get("CODEBUDDY_INTERNET_ENVIRONMENT")
            .map(String::as_str),
        Some("internal")
    );
}

#[test]
fn raw_values_precede_conventions_only_when_usable() {
    let provider = serde_json::json!({
        "settingsConfig": {
            "env": {"OPENAI_API_KEY":"  ", "keep":false,"other":null, "Path":"excluded"},
            "auth": {"OPENAI_API_KEY":"fixture-auth"}
        },
        "env": {"OPENAI_API_KEY":" raw ", "keep":true,"other":3, "object":{}},
        "apiKey":"flat"
    });
    let env = channel_env("codex", &provider).unwrap();
    assert_eq!(env.len(), 3);
    assert_eq!(env["OPENAI_API_KEY"], " raw ");
    assert_eq!(env["keep"], "false");
    assert_eq!(env["other"], "3");
    // The explicit model probe reads the auth record directly, unlike spawn env.
    let probe = safe_provider_probe_config("codex", &provider);
    assert_eq!(probe.api_key.as_deref(), Some("fixture-auth"));
}

#[test]
fn channel_env_agy_maps_gateway_fields_and_merges_extra_models() {
    let provider = serde_json::json!({
        "name": "Relay",
        "baseUrl": "https://gateway.example",
        "apiKey": "sk-agy",
        "wireProtocol": "openai",
        "model": "deepseek-r1",
        "models": ["deepseek-r1", "claude-sonnet-4-6", "  "],
    });
    let env = channel_env("agy", &provider).unwrap();
    assert_eq!(
        env.get("AGY_LLM_GATEWAY_URL").map(String::as_str),
        Some("https://gateway.example")
    );
    assert_eq!(
        env.get("AGY_LLM_GATEWAY_API_KEY").map(String::as_str),
        Some("sk-agy")
    );
    assert_eq!(
        env.get("AGY_LLM_GATEWAY_WIRE_PROTOCOL").map(String::as_str),
        Some("openai")
    );
    assert_eq!(
        env.get("AGY_LLM_GATEWAY_EXTRA_MODELS").map(String::as_str),
        Some("deepseek-r1,claude-sonnet-4-6")
    );
    let probe = safe_provider_probe_config("agy", &provider);
    assert_eq!(probe.wire_protocol.as_deref(), Some("openai"));
    assert_eq!(
        probe.saved_models,
        vec!["deepseek-r1", "claude-sonnet-4-6"]
    );

    // Raw env wins over flat fields, normalizes mixed-case wire protocol so
    // `agy` accepts it, and preserves its leading extra models.
    let raw_override = serde_json::json!({
        "baseUrl": "https://flat.example",
        "apiKey": "sk-flat",
        "wireProtocol": "openai",
        "model": "claude-sonnet-4-6",
        "models": ["qwen3-coder"],
        "env": {
            "AGY_LLM_GATEWAY_URL": "https://raw.example",
            "AGY_LLM_GATEWAY_WIRE_PROTOCOL": "GenAI",
            "AGY_LLM_GATEWAY_EXTRA_MODELS": "raw-first,claude-sonnet-4-6",
        }
    });
    let env = channel_env("agy", &raw_override).unwrap();
    assert_eq!(
        env.get("AGY_LLM_GATEWAY_URL").map(String::as_str),
        Some("https://raw.example")
    );
    assert_eq!(
        env.get("AGY_LLM_GATEWAY_WIRE_PROTOCOL").map(String::as_str),
        Some("genai")
    );
    assert_eq!(
        env.get("AGY_LLM_GATEWAY_EXTRA_MODELS").map(String::as_str),
        Some("raw-first,claude-sonnet-4-6,qwen3-coder")
    );
    let probe = safe_provider_probe_config("agy", &raw_override);
    assert_eq!(probe.wire_protocol.as_deref(), Some("genai"));

    // Invalid wireProtocol values are ignored rather than injected verbatim,
    // including when written in raw `env` (and valid flat wireProtocol still takes effect).
    let invalid_proto = serde_json::json!({
        "baseUrl": "https://gateway.example",
        "apiKey": "sk-agy",
        "wireProtocol": "bogus",
    });
    let env = channel_env("agy", &invalid_proto).unwrap();
    assert!(!env.contains_key("AGY_LLM_GATEWAY_WIRE_PROTOCOL"));

    let invalid_raw_env_proto = serde_json::json!({
        "baseUrl": "https://gateway.example/proxy/V1",
        "apiKey": "sk-agy",
        "wireProtocol": "genai",
        "env": {
            "AGY_LLM_GATEWAY_WIRE_PROTOCOL": "bogus",
        }
    });
    let env = channel_env("agy", &invalid_raw_env_proto).unwrap();
    assert_eq!(
        env.get("AGY_LLM_GATEWAY_WIRE_PROTOCOL").map(String::as_str),
        Some("genai")
    );
    assert_eq!(
        env.get("AGY_LLM_GATEWAY_URL").map(String::as_str),
        Some("https://gateway.example/proxy")
    );

    let invalid_raw_only = serde_json::json!({
        "baseUrl": "https://gateway.example",
        "apiKey": "sk-agy",
        "env": {
            "AGY_LLM_GATEWAY_WIRE_PROTOCOL": "bogus",
        }
    });
    let env = channel_env("agy", &invalid_raw_only).unwrap();
    assert!(!env.contains_key("AGY_LLM_GATEWAY_WIRE_PROTOCOL"));
}

#[test]
fn channel_env_agy_normalizes_genai_v1_url_unifies_precedence_and_scopes_saved_models() {
    // GenAI (explicit or default) strips trailing `/v1` while keeping proxy prefix;
    // OpenAI keeps `/v1` verbatim (minus trailing slash).
    let genai_v1 = serde_json::json!({
        "baseUrl": "https://gw.example/proxy/v1/",
        "apiKey": "sk-g",
        "wireProtocol": "genai",
    });
    let env = channel_env("agy", &genai_v1).unwrap();
    assert_eq!(
        env.get("AGY_LLM_GATEWAY_URL").map(String::as_str),
        Some("https://gw.example/proxy")
    );
    let genai_root_v1 = serde_json::json!({
        "baseUrl": "https://gw.example/v1",
        "apiKey": "sk-g",
    });
    assert_eq!(
        channel_env("agy", &genai_root_v1)
            .unwrap()
            .get("AGY_LLM_GATEWAY_URL")
            .map(String::as_str),
        Some("https://gw.example")
    );
    let genai_v1beta = serde_json::json!({
        "baseUrl": "https://gw.example/v1beta/",
        "apiKey": "sk-g",
        "wireProtocol": "genai",
    });
    assert_eq!(
        channel_env("agy", &genai_v1beta)
            .unwrap()
            .get("AGY_LLM_GATEWAY_URL")
            .map(String::as_str),
        Some("https://gw.example/v1beta")
    );
    let openai_v1 = serde_json::json!({
        "baseUrl": "https://gw.example/v1/",
        "apiKey": "sk-o",
        "wireProtocol": "openai",
    });
    assert_eq!(
        channel_env("agy", &openai_v1)
            .unwrap()
            .get("AGY_LLM_GATEWAY_URL")
            .map(String::as_str),
        Some("https://gw.example/v1")
    );

    // `settingsConfig.env` > `env` > flat fields must match across both
    // `channel_env` and `safe_provider_probe_config`.
    let mixed = serde_json::json!({
        "baseUrl": "https://flat.example/v1",
        "apiKey": "sk-flat",
        "wireProtocol": "openai",
        "env": {
            "AGY_LLM_GATEWAY_URL": "https://env.example/v1",
            "AGY_LLM_GATEWAY_API_KEY": "sk-env",
            "AGY_LLM_GATEWAY_WIRE_PROTOCOL": "openai",
        },
        "settingsConfig": {
            "env": {
                "AGY_LLM_GATEWAY_URL": "https://nested.example/proxy/v1",
                "AGY_LLM_GATEWAY_API_KEY": "sk-nested",
                "AGY_LLM_GATEWAY_WIRE_PROTOCOL": "GenAI",
            }
        }
    });
    let env = channel_env("agy", &mixed).unwrap();
    let probe = safe_provider_probe_config("agy", &mixed);
    assert_eq!(
        env.get("AGY_LLM_GATEWAY_URL").map(String::as_str),
        Some("https://nested.example/proxy")
    );
    assert_eq!(
        env.get("AGY_LLM_GATEWAY_API_KEY").map(String::as_str),
        Some("sk-nested")
    );
    assert_eq!(
        env.get("AGY_LLM_GATEWAY_WIRE_PROTOCOL").map(String::as_str),
        Some("genai")
    );
    assert_eq!(probe.base_url.as_deref(), Some("https://nested.example/proxy"));
    assert_eq!(probe.api_key.as_deref(), Some("sk-nested"));
    assert_eq!(probe.wire_protocol.as_deref(), Some("genai"));

    // Non-agy engines must ignore `models[]` in probe config.
    let kimi = serde_json::json!({
        "baseUrl": "https://api.moonshot.cn/v1",
        "apiKey": "sk-kimi",
        "models": ["kimi-k2"],
    });
    assert!(safe_provider_probe_config("kimi", &kimi).saved_models.is_empty());
}
