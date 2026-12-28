use super::*;

#[test]
fn claude_merges_env_and_preserves_unrelated_settings() {
    let (dir, target) = fixture("claude", "settings.json");
    std::fs::write(
        &target.path,
        r#"{"model":"opus","hooks":{"Stop":[]},"env":{"USER_KEY":"keep"}}"#,
    )
    .unwrap();
    let p = channel(&[
        ("baseUrl", "https://a.example"),
        ("apiKey", "sk-a"),
        ("model", "m-a"),
    ]);
    apply_claude(&target, &p).unwrap();
    let out: Value = serde_json::from_str(&std::fs::read_to_string(&target.path).unwrap()).unwrap();
    assert_eq!(out["model"], "opus");
    assert!(out["hooks"].is_object());
    assert_eq!(out["env"]["USER_KEY"], "keep");
    assert_eq!(out["env"]["ANTHROPIC_BASE_URL"], "https://a.example");
    assert_eq!(out["env"]["ANTHROPIC_AUTH_TOKEN"], "sk-a");
    assert_eq!(out["env"]["ANTHROPIC_MODEL"], "m-a");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn claude_second_switch_drops_first_channels_keys() {
    let (dir, target) = fixture("claude-switch", "settings.json");
    std::fs::write(&target.path, r#"{"env":{"USER_KEY":"keep"}}"#).unwrap();
    let a = channel(&[("baseUrl", "https://a.example")]);
    let b = channel(&[("baseUrl", "https://b.example"), ("model", "m-b")]);
    apply_claude(&target, &a).unwrap();
    apply_claude(&target, &b).unwrap();
    let out: Value = serde_json::from_str(&std::fs::read_to_string(&target.path).unwrap()).unwrap();
    assert_eq!(out["env"]["ANTHROPIC_BASE_URL"], "https://b.example");
    assert_eq!(out["env"]["ANTHROPIC_MODEL"], "m-b");
    assert_eq!(out["env"]["USER_KEY"], "keep");
    // A leftover from the first channel must not survive the second.
    let mut c = channel(&[("model", "m-c")]);
    c["settingsConfig"] = serde_json::json!({"env": {"EXTRA_A": "x"}});
    apply_claude(&target, &c).unwrap();
    let d = channel(&[("model", "m-d")]);
    apply_claude(&target, &d).unwrap();
    let out: Value = serde_json::from_str(&std::fs::read_to_string(&target.path).unwrap()).unwrap();
    assert!(out["env"].get("EXTRA_A").is_none());
    assert_eq!(out["env"]["ANTHROPIC_MODEL"], "m-d");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn claude_snapshot_provider_keys_are_not_resurrected() {
    let (dir, target) = fixture("claude-residue", "settings.json");
    // The pre-cc-gui file was last written by another provider manager:
    // its endpoint/credential/model-routing keys sit in the snapshot.
    let original = r#"{"model":"opus","env":{"USER_KEY":"keep","ANTHROPIC_BASE_URL":"https://old.example","ANTHROPIC_AUTH_TOKEN":"sk-old","ANTHROPIC_DEFAULT_OPUS_MODEL":"kimi-k3","ANTHROPIC_DEFAULT_SONNET_MODEL":"kimi-k3","ANTHROPIC_DEFAULT_HAIKU_MODEL":"kimi-k3","ANTHROPIC_DEFAULT_FABLE_MODEL":"kimi-k3","ANTHROPIC_SMALL_FAST_MODEL":"kimi-k3-mini"}}"#;
    std::fs::write(&target.path, original).unwrap();
    let p = channel(&[("baseUrl", "https://a.example"), ("apiKey", "sk-a")]);
    apply_claude(&target, &p).unwrap();
    let out: Value = serde_json::from_str(&std::fs::read_to_string(&target.path).unwrap()).unwrap();
    assert_eq!(out["env"]["USER_KEY"], "keep");
    assert_eq!(out["env"]["ANTHROPIC_BASE_URL"], "https://a.example");
    assert_eq!(out["env"]["ANTHROPIC_AUTH_TOKEN"], "sk-a");
    for key in [
        "ANTHROPIC_MODEL",
        "ANTHROPIC_DEFAULT_OPUS_MODEL",
        "ANTHROPIC_DEFAULT_SONNET_MODEL",
        "ANTHROPIC_DEFAULT_HAIKU_MODEL",
        "ANTHROPIC_DEFAULT_FABLE_MODEL",
        "ANTHROPIC_SMALL_FAST_MODEL",
    ] {
        assert!(out["env"].get(key).is_none(), "{key} must not survive");
    }
    // 官方配置 restore still returns the polluted original byte-for-byte.
    restore(&target).unwrap();
    assert_eq!(std::fs::read_to_string(&target.path).unwrap(), original);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn claude_strip_drops_emptied_env_object() {
    let (dir, target) = fixture("claude-strip-empty", "settings.json");
    std::fs::write(&target.path, r#"{"env":{"ANTHROPIC_MODEL":"m-old"}}"#).unwrap();
    apply_claude(&target, &channel(&[])).unwrap();
    let out: Value = serde_json::from_str(&std::fs::read_to_string(&target.path).unwrap()).unwrap();
    assert!(out.get("env").is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn claude_blocked_env_keys_never_written() {
    let (dir, target) = fixture("claude-blocked", "settings.json");
    let mut p = channel(&[]);
    p["env"] = serde_json::json!({"DYLD_INSERT_LIBRARIES": "/evil.dylib", "OK": "1"});
    apply_claude(&target, &p).unwrap();
    let out: Value = serde_json::from_str(&std::fs::read_to_string(&target.path).unwrap()).unwrap();
    assert!(out["env"].get("DYLD_INSERT_LIBRARIES").is_none());
    assert_eq!(out["env"]["OK"], "1");
    let _ = std::fs::remove_dir_all(&dir);
}
