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
fn safe_provider_probe_config_matrix_across_all_13_engines() {
    for engine in crate::config::ENGINES {
        match engine {
            "claude" | "kimi" | "grok" | "codebuddy" => {
                let (url_key, api_key, model_key) = match engine {
                    "claude" => ("ANTHROPIC_BASE_URL", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_MODEL"),
                    "kimi" => ("KIMI_BASE_URL", "KIMI_API_KEY", "KIMI_MODEL_NAME"),
                    "grok" => ("GROK_BASE_URL", "GROK_API_KEY", "GROK_MODEL"),
                    "codebuddy" => ("CODEBUDDY_BASE_URL", "CODEBUDDY_API_KEY", "CODEBUDDY_MODEL"),
                    _ => unreachable!(),
                };
                let provider = serde_json::json!({
                    "name": format!("{engine}-relay"),
                    "baseUrl": format!("https://flat-{engine}.example.invalid/v1"),
                    "apiKey": "mock-flat-token",
                    "model": format!("{engine}-flat-model"),
                    "env": {
                        url_key: format!("https://env-{engine}.example.invalid/v1"),
                        api_key: "mock-env-token",
                        model_key: format!("{engine}-env-model"),
                    },
                    "settingsConfig": {
                        "env": {
                            url_key: format!("https://nested-{engine}.example.invalid/v1"),
                            api_key: "mock-nested-token",
                            model_key: format!("{engine}-nested-model"),
                        }
                    }
                });
                let probe = safe_provider_probe_config(engine, &provider);
                assert_eq!(
                    probe.base_url.as_deref(),
                    Some(format!("https://nested-{engine}.example.invalid/v1").as_str()),
                    "{engine} probe base_url must prefer settingsConfig.env over flat"
                );
                assert_eq!(
                    probe.api_key.as_deref(),
                    Some("mock-nested-token"),
                    "{engine} probe api_key must prefer settingsConfig.env over flat"
                );
                assert_eq!(
                    probe.configured_model.as_deref(),
                    Some(format!("{engine}-nested-model").as_str()),
                    "{engine} probe model must prefer settingsConfig.env over flat"
                );
            }
            "codex" => {
                let provider = serde_json::json!({
                    "name": "codex-relay",
                    "baseUrl": "https://flat-codex.example.invalid/v1",
                    "apiKey": "mock-flat-token",
                    "model": "codex-flat-model",
                    "settingsConfig": {
                        "config": concat!(
                            "model = \"codex-toml-model\"\n",
                            "model_provider = \"relay\"\n",
                            "[model_providers.relay]\n",
                            "base_url = \"https://toml-codex.example.invalid/v1\"\n"
                        ),
                        "auth": { "OPENAI_API_KEY": "mock-auth-token" }
                    }
                });
                let probe = safe_provider_probe_config(engine, &provider);
                assert_eq!(
                    probe.base_url.as_deref(),
                    Some("https://toml-codex.example.invalid/v1")
                );
                assert_eq!(probe.api_key.as_deref(), Some("mock-auth-token"));
                assert_eq!(probe.configured_model.as_deref(), Some("codex-toml-model"));
            }
            _ => {
                let provider = serde_json::json!({
                    "name": format!("{engine}-relay"),
                    "baseUrl": format!("https://flat-{engine}.example.invalid/v1"),
                    "apiKey": "mock-flat-token",
                    "model": format!("{engine}-flat-model"),
                });
                let probe = safe_provider_probe_config(engine, &provider);
                assert_eq!(
                    probe.base_url.as_deref(),
                    Some(format!("https://flat-{engine}.example.invalid/v1").as_str()),
                    "{engine} flat base_url"
                );
                assert_eq!(probe.api_key.as_deref(), Some("mock-flat-token"));
                assert_eq!(
                    probe.configured_model.as_deref(),
                    Some(format!("{engine}-flat-model").as_str()),
                    "{engine} flat model"
                );
            }
        }
    }

    // Claude-specific fallbacks: ANTHROPIC_API_KEY and settingsConfig.model.
    let claude_fallback = serde_json::json!({
        "name": "claude-fallback",
        "baseUrl": "https://claude-fb.example.invalid",
        "settingsConfig": {
            "model": "claude-settings-model",
            "env": { "ANTHROPIC_API_KEY": "mock-api-key-placeholder" }
        }
    });
    let probe = safe_provider_probe_config("claude", &claude_fallback);
    assert_eq!(probe.base_url.as_deref(), Some("https://claude-fb.example.invalid"));
    assert_eq!(probe.api_key.as_deref(), Some("mock-api-key-placeholder"));
    assert_eq!(probe.configured_model.as_deref(), Some("claude-settings-model"));
}
