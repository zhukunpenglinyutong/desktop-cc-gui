use super::*;
use std::path::{Path, PathBuf};

fn built() -> BuiltCommand {
    BuiltCommand {
        command: tokio::process::Command::new("grok"),
        stdin_payload: None,
        keep_stdin_open: false,
        cleanup_files: Vec::new(),
        mcp_restore: None,
        preassigned_session_id: None,
    }
}

fn env_path(built: &BuiltCommand, key: &str) -> PathBuf {
    built
        .command
        .as_std()
        .get_envs()
        .find(|(name, _)| *name == key)
        .and_then(|(_, value)| value)
        .map(PathBuf::from)
        .unwrap()
}

#[test]
fn concurrent_channels_isolate_cli_config_saves_and_keep_native_files() {
    let directory =
        std::env::temp_dir().join(format!("ccgui-grok-channel-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).unwrap();
    let config = directory.join("config.toml");
    let auth = directory.join("auth.json");
    let original = "# keep this comment\n[models]\ndefault = \"native-model\"\n[model.selected-model]\napi_key = \"old-key\"\nenv_key = \"OLD_KEY\"\nbase_url = \"https://old.example\"\ncontext_window = 200000\n";
    std::fs::write(&config, original).unwrap();
    std::fs::write(&auth, "native-auth").unwrap();
    std::fs::create_dir_all(directory.join("sessions")).unwrap();
    std::fs::write(directory.join("sessions/keep.jsonl"), "history").unwrap();
    std::fs::write(directory.join("requirements.toml"), "policy = true").unwrap();
    let mut a = built();
    let mut b = built();
    for (built, key, base) in [
        (&mut a, "key-a", "https://a.example"),
        (&mut b, "key-b", "https://b.example"),
    ] {
        let provider = serde_json::json!({"apiKey":key,"baseUrl":base,"model":"channel-default"});
        stage_channel(
            built,
            &provider,
            Some("selected-model"),
            &directory,
            &directory.join("staging"),
        )
        .unwrap();
        let staged_path = env_path(built, "GROK_HOME").join("config.toml");
        assert_ne!(staged_path, config);
        let staged: toml::Value =
            toml::from_str(&std::fs::read_to_string(&staged_path).unwrap()).unwrap();
        assert_eq!(staged["models"]["default"].as_str(), Some("selected-model"));
        assert_eq!(
            staged["model"]["selected-model"]["api_key"].as_str(),
            Some(key)
        );
        assert_eq!(
            staged["model"]["selected-model"]["base_url"].as_str(),
            Some(base)
        );
        assert!(staged["model"]["selected-model"].get("env_key").is_none());
        assert_eq!(
            staged["model"]["selected-model"]["context_window"].as_integer(),
            Some(200000)
        );
        assert_eq!(staged["endpoints"]["models_base_url"].as_str(), Some(base));
        assert_eq!(
            std::fs::read_to_string(env_path(built, "GROK_HOME").join("auth.json")).unwrap(),
            "native-auth"
        );
        let home = env_path(built, "GROK_HOME");
        assert_eq!(
            std::fs::read_to_string(home.join("requirements.toml")).unwrap(),
            "policy = true"
        );
        assert_eq!(
            std::fs::read_to_string(home.join("sessions/keep.jsonl")).unwrap(),
            "history"
        );
        std::fs::write(home.join("sessions/new.jsonl"), "new history").unwrap();
        // Simulate the CLI persisting credentials and leaving a sidecar.
        std::fs::write(&staged_path, "rewritten by CLI").unwrap();
        std::fs::write(
            env_path(built, "GROK_HOME").join("auth.json"),
            "updated-auth",
        )
        .unwrap();
        std::fs::write(staged_path.with_extension("tmp"), "temporary secret").unwrap();
    }
    let a_path = env_path(&a, "GROK_HOME").join("config.toml");
    let b_path = env_path(&b, "GROK_HOME").join("config.toml");
    assert_ne!(a_path, b_path);
    super::super::cleanup_staged_files(&a.cleanup_files);
    assert!(!a_path.parent().unwrap().exists());
    assert!(b_path.exists());
    super::super::cleanup_staged_files(&b.cleanup_files);
    assert_eq!(
        std::fs::read_to_string(directory.join("sessions/keep.jsonl")).unwrap(),
        "history"
    );
    assert_eq!(
        std::fs::read_to_string(directory.join("sessions/new.jsonl")).unwrap(),
        "new history"
    );
    assert_eq!(std::fs::read_to_string(config).unwrap(), original);
    assert_eq!(std::fs::read_to_string(auth).unwrap(), "native-auth");
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
#[ignore = "requires CCGUI_TEST_GROK_BIN pointing to an installed Grok CLI"]
fn installed_grok_uses_channel_without_rewriting_native_config() {
    let binary = std::env::var("CCGUI_TEST_GROK_BIN").expect("set CCGUI_TEST_GROK_BIN");
    let directory = std::env::temp_dir().join(format!("ccgui-grok-probe-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).unwrap();
    let original = "# native comment\n[models]\ndefault = \"native-model\"\n[features]\nremote_fetch = false\n";
    std::fs::write(directory.join("config.toml"), original).unwrap();
    std::fs::write(directory.join("auth.json"), "{}").unwrap();
    let mut built = built();
    built.command = tokio::process::Command::new(binary);
    let provider = serde_json::json!({"model":"probe-model", "apiKey":"fake-probe-key", "baseUrl":"http://127.0.0.1:1"});
    for (key, value) in crate::provider_files::channel_env("grok", &provider).unwrap() {
        built.command.env(key, value);
    }
    stage_channel(
        &mut built,
        &provider,
        None,
        &directory,
        &directory.join("staging"),
    )
    .unwrap();
    built
        .command
        .args(["models"])
        .current_dir(&directory)
        .env("GROK_DISABLE_AUTOUPDATER", "1")
        .env_remove("GROK_CONFIG")
        .env_remove("GROK_CONFIG_PATH");
    let output = built.command.as_std_mut().output().unwrap();
    super::super::cleanup_staged_files(&built.cleanup_files);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("Default model: probe-model"));
    assert_eq!(
        std::fs::read_to_string(directory.join("config.toml")).unwrap(),
        original
    );
    assert_eq!(
        std::fs::read_to_string(directory.join("auth.json")).unwrap(),
        "{}"
    );
    assert!(directory.join("sessions").is_dir());
    std::fs::remove_dir_all(directory).unwrap();
}

#[cfg(unix)]
#[test]
fn staging_never_follows_symlinks_outside_the_native_home() {
    let directory =
        std::env::temp_dir().join(format!("ccgui-grok-symlink-test-{}", uuid::Uuid::new_v4()));
    let outside = directory.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), "secret").unwrap();
    let native = directory.join("native");
    std::fs::create_dir_all(native.join("skills")).unwrap();
    std::fs::write(native.join("skills/real.txt"), "real").unwrap();
    std::fs::write(native.join("config.toml"), "[models]\ndefault = \"m\"\n").unwrap();
    std::os::unix::fs::symlink(outside.join("secret.txt"), native.join("linked-secret")).unwrap();
    std::os::unix::fs::symlink(&outside, native.join("skills/linked-dir")).unwrap();
    let mut built = built();
    stage_channel(
        &mut built,
        &serde_json::json!({}),
        None,
        &native,
        &directory.join("staging"),
    )
    .unwrap();
    let home = env_path(&built, "GROK_HOME");
    assert!(!home.join("linked-secret").exists());
    assert!(!home.join("skills/linked-dir").exists());
    assert_eq!(
        std::fs::read_to_string(home.join("skills/real.txt")).unwrap(),
        "real"
    );
    super::super::cleanup_staged_files(&built.cleanup_files);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn invalid_native_config_fails_before_staging() {
    let directory =
        std::env::temp_dir().join(format!("ccgui-grok-invalid-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).unwrap();
    let config = directory.join("config.toml");
    std::fs::write(&config, "endpoints = 1").unwrap();
    let mut built = built();
    assert!(stage_channel(
        &mut built,
        &serde_json::json!({}),
        None,
        &directory,
        &directory.join("staging")
    )
    .is_err());
    assert!(built.cleanup_files.is_empty());
    assert!(!Path::new(&directory.join("staging")).exists());
    assert_eq!(std::fs::read_to_string(config).unwrap(), "endpoints = 1");
    std::fs::remove_dir_all(directory).unwrap();
}
