use super::*;

#[test]
fn engine_bin_prefers_codex_home_bin() {
    let dir = std::env::temp_dir().join(format!("ccgui-codex-home-bin-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    let candidate = dir.join("bin").join("codex");
    std::fs::write(&candidate, "#!/bin/sh\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&candidate, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut settings = crate::settings::AppSettings::default();
    settings.codex_home = Some(dir.to_string_lossy().into_owned());
    let resolved = engine_bin(&settings, "codex");
    assert_eq!(PathBuf::from(&resolved), candidate);

    // A vanished override must not hide the newly detected binary.
    settings.bin_overrides.insert(
        "codexBin".to_string(),
        serde_json::Value::String(dir.join("gone.exe").to_string_lossy().into_owned()),
    );
    assert_eq!(configured_engine_bin(&settings, "codex"), Some(resolved));
    // An explicit codexBin override still wins over $home/bin/codex.
    #[cfg(unix)]
    {
        settings.bin_overrides.insert(
            "codexBin".to_string(),
            serde_json::Value::String("/bin/sh".to_string()),
        );
        assert_eq!(engine_bin(&settings, "codex"), "/bin/sh");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
