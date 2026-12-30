use super::*;

#[test]
fn kimi_writes_provider_alias_and_default() {
    let (dir, target) = fixture("kimi", "config.toml");
    std::fs::write(
        &target.path,
        "default_model = \"kimi-code/k3\"\n\n[[hooks]]\nevent = \"Stop\"\n",
    )
    .unwrap();
    let p = channel(&[
        ("baseUrl", "https://k.example/v1"),
        ("apiKey", "sk-k"),
        ("model", "k2"),
    ]);
    apply_kimi(&target, &p).unwrap();
    let text = std::fs::read_to_string(&target.path).unwrap();
    let doc = text.parse::<DocumentMut>().unwrap();
    assert_eq!(doc["default_model"].as_str(), Some("ccgui"));
    assert_eq!(doc["providers"]["ccgui"]["type"].as_str(), Some("openai"));
    assert_eq!(
        doc["providers"]["ccgui"]["base_url"].as_str(),
        Some("https://k.example/v1")
    );
    assert_eq!(doc["providers"]["ccgui"]["api_key"].as_str(), Some("sk-k"));
    assert_eq!(doc["models"]["ccgui"]["provider"].as_str(), Some("ccgui"));
    assert_eq!(doc["models"]["ccgui"]["model"].as_str(), Some("k2"));
    assert!(text.contains("[[hooks]]"), "user hooks survive: {text}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn kimi_model_only_sets_default_verbatim() {
    let (dir, target) = fixture("kimi-model", "config.toml");
    let p = channel(&[("model", "kimi-code/k3")]);
    apply_kimi(&target, &p).unwrap();
    let doc = std::fs::read_to_string(&target.path)
        .unwrap()
        .parse::<DocumentMut>()
        .unwrap();
    assert_eq!(doc["default_model"].as_str(), Some("kimi-code/k3"));
    assert!(doc.get("providers").is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn grok_writes_endpoints_default_and_key() {
    let (dir, target) = fixture("grok", "config.toml");
    std::fs::write(
        &target.path,
        "[model.\"grok-4.6\"]\nname = \"Grok 4.6\"\ncontext_window = 200000\n",
    )
    .unwrap();
    let p = channel(&[
        ("baseUrl", "https://g.example/v1/"),
        ("apiKey", "sk-g"),
        ("model", "grok-4.6"),
    ]);
    apply_grok(&target, &p).unwrap();
    let doc = std::fs::read_to_string(&target.path)
        .unwrap()
        .parse::<DocumentMut>()
        .unwrap();
    assert_eq!(
        doc["endpoints"]["models_base_url"].as_str(),
        Some("https://g.example/v1")
    );
    assert_eq!(
        doc["endpoints"]["models_list_url"].as_str(),
        Some("https://g.example/v1/models")
    );
    assert_eq!(doc["models"]["default"].as_str(), Some("grok-4.6"));
    let table = &doc["model"]["grok-4.6"];
    assert_eq!(table["api_key"].as_str(), Some("sk-g"));
    // Pre-existing fields of the model table survive.
    assert_eq!(table["context_window"].as_integer(), Some(200000));
    let _ = std::fs::remove_dir_all(&dir);
}
