use super::*;

#[test]
fn validate_official_rejects_malformed_content() {
    let (_, json_target) = fixture("validate-json", "settings.json");
    let (_, toml_target) = fixture("validate-toml", "config.toml");
    assert!(validate_official(&json_target, r#"{"env":{}}"#).is_ok());
    assert!(validate_official(&json_target, "{not json").is_err());
    // Scalars/arrays parse as JSON but are not a usable settings file.
    assert!(validate_official(&json_target, "[1,2]").is_err());
    assert!(validate_official(&toml_target, "[providers]\nx=1").is_ok());
    assert!(validate_official(&toml_target, "key = = 1").is_err());
}

#[test]
fn write_official_preserves_legacy_snapshot() {
    let (dir, target) = fixture("official-sync", "settings.json");
    std::fs::create_dir_all(target.backup.parent().unwrap()).unwrap();
    std::fs::write(&target.path, r#"{"a":1}"#).unwrap();
    std::fs::write(&target.backup, r#"{"a":1}"#).unwrap();
    write_official(
        &target.path.canonicalize().unwrap(),
        r#"{"a":2}"#,
        &official_version(Some(r#"{"a":1}"#)),
    )
    .unwrap();
    assert_eq!(std::fs::read_to_string(&target.path).unwrap(), r#"{"a":2}"#);
    assert_eq!(
        std::fs::read_to_string(&target.backup).unwrap(),
        r#"{"a":1}"#
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn write_official_preserves_legacy_absent_marker() {
    let (dir, target) = fixture("official-absent", "settings.json");
    std::fs::create_dir_all(target.backup.parent().unwrap()).unwrap();
    std::fs::write(absent_marker(&target.backup), "").unwrap();
    write_official(&target.path, r#"{"b":1}"#, ABSENT).unwrap();
    assert!(absent_marker(&target.backup).exists());
    assert!(!target.backup.exists());
    assert_eq!(std::fs::read_to_string(&target.path).unwrap(), r#"{"b":1}"#);
    let _ = std::fs::remove_dir_all(&dir);
}

struct ScratchHome {
    dir: PathBuf,
    saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    _lock: parking_lot::MutexGuard<'static, ()>,
}

impl ScratchHome {
    fn new() -> Self {
        let lock = crate::paths::HOME_ENV_LOCK.lock();
        let dir = std::env::temp_dir().join(format!(
            "ccgui-codebuddy-official-config-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let config_home = dir.join("codebuddy-home");
        let codex_home = dir.join("codex-home");
        let mut saved = Vec::new();
        for (key, value) in [
            ("HOME", &dir),
            ("USERPROFILE", &dir),
            ("CODEBUDDY_CONFIG_DIR", &config_home),
            ("CODEX_HOME", &codex_home),
        ] {
            saved.push((key, std::env::var_os(key)));
            std::env::set_var(key, value);
        }
        Self {
            dir,
            saved,
            _lock: lock,
        }
    }
}

impl Drop for ScratchHome {
    fn drop(&mut self) {
        for (key, value) in self.saved.drain(..) {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn codebuddy_native_settings_are_editable_at_the_configured_home() {
    use tauri::Manager;
    let home = ScratchHome::new();
    let path = home
        .dir
        .canonicalize()
        .unwrap()
        .join("codebuddy-home")
        .join("settings.json");
    let paths = provider_file_paths("codebuddy".into()).unwrap();
    assert_eq!(paths, vec![path.to_string_lossy().into_owned()]);

    let missing = official_config_read("codebuddy".into(), paths.clone()).unwrap();
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].path, path.to_string_lossy());
    assert_eq!(missing[0].format, "json");
    assert!(!missing[0].exists);
    assert_eq!(missing[0].content, "");

    let app = tauri::test::mock_builder()
        .manage(crate::config::ConfigStore::default())
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    let content = r#"{"model":"native-model","env":{"CUSTOM":"kept"}}"#;
    official_config_write(
        app.state(),
        "codebuddy".into(),
        vec![OfficialConfigDraft {
            path: path.to_string_lossy().into_owned(),
            content: content.into(),
            version: missing[0].version.clone(),
        }],
        paths.clone(),
    )
    .unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), content);

    let read = official_config_read("codebuddy".into(), paths.clone()).unwrap();
    assert_eq!(read.len(), 1);
    assert!(read[0].exists);
    assert_eq!(read[0].content, content);
}

#[test]
fn pseudo_ids_and_display_only_engines_touch_nothing() {
    let (dir, _t) = fixture("noop", "settings.json");
    let p = channel(&[("baseUrl", "https://x.example")]);
    apply("claude", DISABLED_PROVIDER_ID, Some(&p)).unwrap();
    assert!(dir.read_dir().unwrap().next().is_none());
    apply("pi", "some-id", Some(&p)).unwrap();
    assert!(dir.read_dir().unwrap().next().is_none());
    apply("agy", "some-id", Some(&p)).unwrap();
    assert!(dir.read_dir().unwrap().next().is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn official_editor_requires_all_current_paths_before_reading() {
    let home = ScratchHome::new();
    let paths = provider_file_paths("codex".into()).unwrap();
    assert_eq!(paths.len(), 2);
    assert!(paths[1].ends_with("auth.json"));
    assert!(official_config_read("codex".into(), vec![]).is_err());
    assert!(official_config_read("codex".into(), vec![paths[0].clone()]).is_err());
    let other = home.dir.join("new-home");
    std::env::set_var("CODEX_HOME", &other);
    assert!(official_config_read("codex".into(), paths).is_err());
    assert!(!other.exists());
}

#[test]
fn changed_login_blocks_entire_edit_and_unconfirmed_writes() {
    use tauri::Manager;
    let _home = ScratchHome::new();
    let app = tauri::test::mock_builder()
        .manage(crate::config::ConfigStore::default())
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    let paths = provider_file_paths("codex".into()).unwrap();
    let config = Path::new(&paths[0]);
    let login = Path::new(&paths[1]);
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(config, "model = 'first'").unwrap();
    for original in [None, Some(r#"{"state":"old"}"#)] {
        if let Some(text) = original {
            std::fs::write(login, text).unwrap();
        }
        let before = official_config_read("codex".into(), paths.clone()).unwrap();
        let drafts = vec![
            OfficialConfigDraft {
                path: paths[0].clone(),
                version: before[0].version.clone(),
                content: "model = 'edited'".into(),
            },
            OfficialConfigDraft {
                path: paths[1].clone(),
                version: before[1].version.clone(),
                content: "{}".into(),
            },
        ];
        assert!(
            official_config_write(app.state(), "codex".into(), drafts.clone(), vec![]).is_err()
        );
        std::fs::write(login, r#"{"state":"new"}"#).unwrap();
        assert_eq!(
            official_config_write(app.state(), "codex".into(), drafts, paths.clone()).unwrap_err(),
            CONFIG_CHANGED
        );
        assert_eq!(std::fs::read_to_string(config).unwrap(), "model = 'first'");
        assert_eq!(
            std::fs::read_to_string(login).unwrap(),
            r#"{"state":"new"}"#
        );
    }
}

#[test]
fn newly_created_file_is_never_replaced_even_after_version_check() {
    let (dir, target) = fixture("create-race", "auth.json");
    let path = crate::files::canonicalize_lenient(&target.path).unwrap();
    check_version(&path, ABSENT).unwrap();
    std::fs::write(&path, "fresh").unwrap();
    assert!(write_official(&path, "{}", ABSENT).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "fresh");
    assert_eq!(dir.read_dir().unwrap().count(), 1);
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn official_editor_discloses_symlink_target_and_rejects_retargeting() {
    use std::os::unix::fs::symlink;
    let home = ScratchHome::new();
    let path = home.dir.join("codebuddy-home").join("settings.json");
    let actual = home.dir.join("resolved");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&actual, "{}").unwrap();
    symlink(&actual, &path).unwrap();
    let paths = provider_file_paths("codebuddy".into()).unwrap();
    assert_eq!(paths[0], actual.canonicalize().unwrap().to_string_lossy());
    let read = official_config_read("codebuddy".into(), paths.clone()).unwrap();
    assert_eq!(read[0].format, "json");
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, "{}").unwrap();
    assert!(official_config_read("codebuddy".into(), paths).is_err());
}
