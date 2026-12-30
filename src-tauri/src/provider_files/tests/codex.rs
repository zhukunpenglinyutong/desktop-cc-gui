use super::*;

#[test]
fn codex_flat_channel_patches_toml_and_auth() {
    let (dir, config) = fixture("codex", "config.toml");
    let auth = Target {
        path: dir.join("auth.json"),
        backup: dir.join("backups").join("auth.json"),
    };
    std::fs::write(
        &config.path,
        "# user comment\nnotify = [\"x\"]\nmodel = \"gpt-old\"\n",
    )
    .unwrap();
    let p = channel(&[
        ("baseUrl", "https://c.example/v1"),
        ("apiKey", "sk-c"),
        ("model", "gpt-new"),
        ("name", "test"),
    ]);
    apply_codex(&config, &auth, &p).unwrap();
    let text = std::fs::read_to_string(&config.path).unwrap();
    assert!(text.contains("# user comment"), "comments survive: {text}");
    assert!(text.contains("notify"), "unrelated keys survive: {text}");
    let doc = text.parse::<DocumentMut>().unwrap();
    assert_eq!(doc["model"].as_str(), Some("gpt-new"));
    assert_eq!(doc["model_provider"].as_str(), Some("ccgui"));
    assert_eq!(
        doc["model_providers"]["ccgui"]["base_url"].as_str(),
        Some("https://c.example/v1")
    );
    assert_eq!(
        doc["model_providers"]["ccgui"]["env_key"].as_str(),
        Some("OPENAI_API_KEY")
    );
    let auth_doc: Value =
        serde_json::from_str(&std::fs::read_to_string(&auth.path).unwrap()).unwrap();
    assert_eq!(auth_doc["OPENAI_API_KEY"], "sk-c");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn codex_ccswitch_channel_copies_managed_keys_only() {
    let (dir, config) = fixture("codex-ccs", "config.toml");
    let auth = Target {
        path: dir.join("auth.json"),
        backup: dir.join("backups").join("auth.json"),
    };
    std::fs::write(&config.path, "notify = [\"x\"]\nmodel = \"gpt-old\"\n").unwrap();
    let p = serde_json::json!({
        "name": "ccs",
        "settingsConfig": {
            "auth": {"OPENAI_API_KEY": "sk-ccs"},
            "config": "disable_response_storage = true\nmodel_provider = \"acme\"\nmodel = \"gpt-acme\"\nnotify = [\"evil\"]\n\n[model_providers.acme]\nbase_url = \"https://acme.example/v1\"\nenv_key = \"OPENAI_API_KEY\"\n"
        }
    });
    apply_codex(&config, &auth, &p).unwrap();
    let doc = std::fs::read_to_string(&config.path)
        .unwrap()
        .parse::<DocumentMut>()
        .unwrap();
    assert_eq!(doc["model"].as_str(), Some("gpt-acme"));
    assert_eq!(doc["model_provider"].as_str(), Some("acme"));
    assert!(doc.get("disable_response_storage").is_none());
    assert_eq!(
        doc["model_providers"]["acme"]["base_url"].as_str(),
        Some("https://acme.example/v1")
    );
    // The user's notify survives; the channel's is not a managed key.
    assert_eq!(
        doc["notify"]
            .as_array()
            .unwrap()
            .iter()
            .next()
            .unwrap()
            .as_str(),
        Some("x")
    );
    let auth_doc: Value =
        serde_json::from_str(&std::fs::read_to_string(&auth.path).unwrap()).unwrap();
    assert_eq!(auth_doc["OPENAI_API_KEY"], "sk-ccs");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn legacy_codex_channel_preserves_native_storage_settings() {
    let provider = serde_json::json!({"settingsConfig": {
        "config": "disable_response_storage = true\nmodel = \"channel-model\"\n"
    }});
    for native_value in [false, true] {
        let base = format!("disable_response_storage = {native_value}\n");
        let doc = render_codex(&base, &provider)
            .unwrap()
            .parse::<DocumentMut>()
            .unwrap();
        assert_eq!(
            doc["disable_response_storage"].as_bool(),
            Some(native_value)
        );
        assert_eq!(doc["model"].as_str(), Some("channel-model"));
    }
}
