use super::*;

use super::super::catalog::mask_key;
use serde_json::Value;

#[test]
fn mask_key_boundaries() {
    assert_eq!(mask_key("!op read x"), "!op read x");
    assert_eq!(mask_key("$ENV"), "$ENV");
    assert_eq!(mask_key("short"), "········");
    let masked = mask_key("sk-ant-1234567890abcd");
    assert!(masked.starts_with("sk-ant"));
    assert!(masked.ends_with("abcd"));
    assert!(masked.contains("········"));
    assert!(!masked.contains("123456"));
}

#[test]
fn pi_set_list_delete_roundtrip_preserves_oauth_and_unknown() {
    let dir = temp_dir("pi-roundtrip");
    // Pre-existing oauth + unknown entries must survive writes.
    std::fs::write(
            dir.join("auth.json"),
            r#"{"openai-codex": {"type": "oauth", "refresh": "r"}, "custom-x": {"type": "api_key", "key": "keepme", "env": {"A": "B"}}}"#,
        )
        .unwrap();

    pi_set_api_key(&dir, "anthropic", "sk-ant-test-123456").unwrap();
    let list = pi_list(&dir).unwrap();
    assert!(list.store.exists);
    let anthropic = list.providers.iter().find(|p| p.id == "anthropic").unwrap();
    assert_eq!(anthropic.state, "configured");
    assert!(anthropic
        .masked_key
        .as_deref()
        .unwrap()
        .contains("········"));
    assert_eq!(list.oauth_providers, vec!["openai-codex".to_string()]);

    // Raw file still carries the preserved entries.
    let raw: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("auth.json")).unwrap()).unwrap();
    assert_eq!(raw["openai-codex"]["type"], "oauth");
    assert_eq!(raw["custom-x"]["key"], "keepme");
    assert_eq!(raw["anthropic"]["key"], "sk-ant-test-123456");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join("auth.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    pi_delete_credential(&dir, "anthropic").unwrap();
    let list = pi_list(&dir).unwrap();
    assert_eq!(
        list.providers
            .iter()
            .find(|p| p.id == "anthropic")
            .unwrap()
            .state,
        "none"
    );

    // OAuth-only catalog entries refuse API-key writes.
    let err = pi_set_api_key(&dir, "github-copilot", "x").unwrap_err();
    assert!(err.contains("OAUTH_ONLY"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pi_corrupted_auth_fails_closed() {
    let dir = temp_dir("pi-corrupt");
    std::fs::write(dir.join("auth.json"), "{not json").unwrap();
    assert!(pi_list(&dir).unwrap_err().contains("CORRUPTED"));
    assert!(pi_set_api_key(&dir, "anthropic", "sk-test-value-1").is_err());
    // Never overwritten.
    assert_eq!(
        std::fs::read_to_string(dir.join("auth.json")).unwrap(),
        "{not json"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pi_setting_api_key_cannot_replace_same_provider_oauth() {
    let dir = temp_dir("pi-same-provider");
    let original = r#"{"anthropic":{"type":"oauth","refresh":"fixture"}}"#;
    let path = dir.join("auth.json");
    std::fs::write(&path, original).unwrap();
    let result = pi_set_api_key(&dir, "anthropic", "fixture-api-key");
    let content = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(content, original);
    assert!(result.unwrap_err().contains("OAUTH_MANAGED"));
}

#[test]
fn pi_simultaneous_provider_writes_preserve_every_entry() {
    let dir = temp_dir("pi-concurrent");
    let providers = ["openai", "anthropic", "google", "deepseek"];
    let barrier = std::sync::Barrier::new(providers.len());
    let writes = std::thread::scope(|scope| {
        let handles = providers.map(|provider| {
            let (barrier, dir) = (&barrier, &dir);
            scope.spawn(move || {
                barrier.wait();
                pi_set_api_key(dir, provider, "fixture-api-key")
            })
        });
        handles.map(|handle| handle.join().unwrap())
    });
    let listed = pi_list(&dir);
    std::fs::remove_dir_all(dir).unwrap();
    for write in writes {
        write.unwrap();
    }
    let list = listed.unwrap();
    for provider in providers {
        assert!(list
            .providers
            .iter()
            .any(|p| p.id == provider && p.state == "configured"));
    }
    assert!(!serde_json::to_string(&list)
        .unwrap()
        .contains("fixture-api-key"));
}
