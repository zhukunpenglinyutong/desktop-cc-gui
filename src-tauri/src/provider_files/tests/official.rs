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
    write_official(&target, r#"{"a":2}"#).unwrap();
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
    write_official(&target, r#"{"b":1}"#).unwrap();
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
        let mut saved = Vec::new();
        for (key, value) in [
            ("HOME", &dir),
            ("USERPROFILE", &dir),
            ("CODEBUDDY_CONFIG_DIR", &config_home),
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
    let path = home.dir.join("codebuddy-home").join("settings.json");
    assert_eq!(
        provider_file_paths("codebuddy".into()),
        vec![path.to_string_lossy().into_owned()]
    );

    let missing = official_config_read("codebuddy".into()).unwrap();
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
        }],
    )
    .unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), content);

    let read = official_config_read("codebuddy".into()).unwrap();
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
