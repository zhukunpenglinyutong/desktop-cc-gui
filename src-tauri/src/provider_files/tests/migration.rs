use super::*;

fn legacy_section(provider: Value) -> crate::config::ProviderSection {
    crate::config::ProviderSection {
        providers: serde_json::Map::from_iter([("channel".into(), provider)]),
        current: Some("channel".into()),
        disabled_from: None,
    }
}

#[test]
fn legacy_migration_restores_once_and_preserves_both_recovery_files() {
    let provider = serde_json::json!({"baseUrl":"https://relay.example", "apiKey":"test-key", "model":"test-model"});
    let section = legacy_section(provider.clone());
    for (engine, filename, original) in [
        (
            "claude",
            "settings.json",
            "{\n  \"permissions\": {\"allow\": []}\n}\n",
        ),
        (
            "kimi",
            "config.toml",
            "# original settings\ndefault_model = \"user-model\"\n",
        ),
        (
            "grok",
            "config.toml",
            "# original settings\n[models]\ndefault = \"user-model\"\n",
        ),
    ] {
        let (dir, target) = fixture(engine, filename);
        std::fs::write(&target.path, original).unwrap();
        match engine {
            "claude" => apply_claude(&target, &provider),
            "kimi" => apply_kimi(&target, &provider),
            _ => apply_grok(&target, &provider),
        }
        .unwrap();
        let managed = std::fs::read_to_string(&target.path).unwrap();
        migrate_targets(engine, &section, std::slice::from_ref(&target)).unwrap();
        assert_eq!(std::fs::read_to_string(&target.path).unwrap(), original);
        assert_eq!(std::fs::read_to_string(&target.backup).unwrap(), original);
        assert_eq!(
            std::fs::read_to_string(target.backup.with_extension("pre-migration")).unwrap(),
            managed
        );
        let edited = format!("{original}\n");
        write_official(
            &target.path.canonicalize().unwrap(),
            &edited,
            &official_version(Some(original)),
        )
        .unwrap();
        migrate_targets(engine, &section, std::slice::from_ref(&target)).unwrap();
        assert_eq!(std::fs::read_to_string(&target.path).unwrap(), edited);
        assert_eq!(std::fs::read_to_string(&target.backup).unwrap(), original);
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[test]
fn legacy_migration_validates_codex_pair_before_restoring_and_can_retry() {
    let (dir, config) = fixture("migration-codex", "config.toml");
    let auth = Target {
        path: dir.join("auth.json"),
        backup: dir.join("backups/auth.json"),
    };
    let provider = serde_json::json!({"baseUrl":"https://relay.example", "apiKey":"new-key"});
    let section = legacy_section(provider.clone());
    std::fs::write(&config.path, "# original\nmodel = \"native\"\n").unwrap();
    std::fs::write(&auth.path, r#"{"OPENAI_API_KEY":"original-key"}"#).unwrap();
    apply_codex(&config, &auth, &provider).unwrap();
    let managed_config = std::fs::read_to_string(&config.path).unwrap();
    let managed_auth = std::fs::read_to_string(&auth.path).unwrap();
    std::fs::write(&auth.path, r#"{"OPENAI_API_KEY":"user-changed-key"}"#).unwrap();
    let targets = [config, auth];
    assert!(migrate_targets("codex", &section, &targets)
        .unwrap_err()
        .starts_with("CCGUI_PROVIDER_MIGRATION_CONFLICT:"));
    assert_eq!(
        std::fs::read_to_string(&targets[0].path).unwrap(),
        managed_config
    );
    assert!(!targets[0].backup.with_extension("migrated").exists());
    std::fs::write(&targets[1].path, managed_auth).unwrap();
    migrate_targets("codex", &section, &targets).unwrap();
    for target in &targets {
        assert_eq!(
            std::fs::read(&target.path).unwrap(),
            std::fs::read(&target.backup).unwrap()
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn legacy_migration_handles_absent_original_and_disabled_channel() {
    let (dir, target) = fixture("migration-absent", "settings.json");
    let provider = serde_json::json!({"apiKey":"test-key"});
    apply_claude(&target, &provider).unwrap();
    let mut section = legacy_section(provider);
    section.current = Some(DISABLED_PROVIDER_ID.into());
    section.disabled_from = Some("channel".into());
    migrate_targets("claude", &section, std::slice::from_ref(&target)).unwrap();
    assert!(!target.path.exists());
    assert!(absent_marker(&target.backup).exists());
    assert!(target.backup.with_extension("pre-migration").exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn retired_backup_never_restores_into_a_different_cli_home() {
    let (dir, target) = fixture("migration-new-home", "settings.json");
    let provider = serde_json::json!({"apiKey":"test-key"});
    apply_claude(&target, &provider).unwrap();
    let managed = std::fs::read_to_string(&target.path).unwrap();
    let section = legacy_section(provider);
    migrate_targets("claude", &section, std::slice::from_ref(&target)).unwrap();
    let other = Target {
        path: dir.join("other-settings.json"),
        backup: target.backup,
    };
    std::fs::write(&other.path, &managed).unwrap();
    migrate_targets("claude", &section, std::slice::from_ref(&other)).unwrap();
    assert_eq!(std::fs::read_to_string(&other.path).unwrap(), managed);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn legacy_migration_preserves_user_toml_edits() {
    let (dir, target) = fixture("migration-edited", "config.toml");
    let provider = serde_json::json!({"model":"channel-model"});
    std::fs::write(&target.path, "# original\n").unwrap();
    apply_kimi(&target, &provider).unwrap();
    let edited = format!(
        "{}\n# user's new comment\n",
        std::fs::read_to_string(&target.path).unwrap()
    );
    std::fs::write(&target.path, &edited).unwrap();
    assert!(migrate_targets(
        "kimi",
        &legacy_section(provider),
        std::slice::from_ref(&target)
    )
    .is_err());
    assert_eq!(std::fs::read_to_string(&target.path).unwrap(), edited);
    assert_eq!(
        std::fs::read_to_string(&target.backup).unwrap(),
        "# original\n"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn local_restores_backup_byte_for_byte() {
    let (dir, target) = fixture("restore", "settings.json");
    let original = r#"{"model":"opus","env":{"USER_KEY":"keep"}}"#;
    std::fs::write(&target.path, original).unwrap();
    let p = channel(&[("baseUrl", "https://a.example")]);
    apply_claude(&target, &p).unwrap();
    assert_ne!(std::fs::read_to_string(&target.path).unwrap(), original);
    restore(&target).unwrap();
    assert_eq!(std::fs::read_to_string(&target.path).unwrap(), original);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn restore_removes_file_we_created() {
    let (dir, target) = fixture("restore-absent", "settings.json");
    let p = channel(&[("baseUrl", "https://a.example")]);
    apply_claude(&target, &p).unwrap();
    assert!(target.path.exists());
    restore(&target).unwrap();
    assert!(!target.path.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unreadable_marker_leaves_managed_file_and_recovery_copy_retryable() {
    let (dir, target) = fixture("archive-failure", "settings.json");
    let original = r#"{"permissions":{"allow":[]}}"#;
    let provider = serde_json::json!({"apiKey": "fixture"});
    let section = legacy_section(provider.clone());
    std::fs::write(&target.path, original).unwrap();
    apply_claude(&target, &provider).unwrap();
    let managed = std::fs::read_to_string(&target.path).unwrap();
    // Simulate an invalid destination. Never overwrite a previous recovery copy.
    let archive = target.backup.with_extension("pre-migration");
    std::fs::write(&archive, "previous recovery copy").unwrap();
    let marker = target.backup.with_extension("migrated");
    std::fs::create_dir(&marker).unwrap();
    assert!(migrate_targets("claude", &section, std::slice::from_ref(&target)).is_err());
    assert_eq!(std::fs::read_to_string(&target.path).unwrap(), managed);
    std::fs::remove_dir(&marker).unwrap();
    migrate_targets("claude", &section, std::slice::from_ref(&target)).unwrap();
    assert_eq!(
        std::fs::read_to_string(&archive).unwrap(),
        "previous recovery copy"
    );
    assert_eq!(std::fs::read_to_string(&target.path).unwrap(), original);
    std::fs::remove_dir_all(dir).unwrap();
}
