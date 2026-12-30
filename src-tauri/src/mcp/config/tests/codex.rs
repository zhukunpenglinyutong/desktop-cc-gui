use super::*;

#[test]
fn codex_toml_roundtrip_preserves_comments_and_unrelated_fields() {
    let dir = TempDir::new("codex-toggle");
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "# keep me\ntop_level = 1\n\n[mcp_servers.alpha]\ncommand = \"npx\"\nargs = [\"-y\", \"pkg\"]\nenv = { API_KEY = \"secret\", PLAIN = \"x\" }\n\n[other]\nvalue = true\n",
    )
    .unwrap();
    let version = file_hash(&std::fs::read(&path).unwrap());

    let before = read_codex_toml(&path, SOURCE_CODEX_USER).unwrap();
    assert_eq!(before.len(), 1);
    assert!(before[0].enabled);
    assert_eq!(before[0].env_keys, vec!["API_KEY", "PLAIN"]);
    assert_eq!(before[0].args_count, 2);

    set_codex_enabled_in(&path, "alpha", false, &version, false).unwrap();
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(raw.contains("# keep me"), "comment preserved: {raw}");
    assert!(raw.contains("top_level = 1"));
    assert!(raw.contains("[other]"));
    let disabled = read_codex_toml(&path, SOURCE_CODEX_USER).unwrap();
    assert!(!disabled[0].enabled);

    let version = file_hash(raw.as_bytes());
    set_codex_enabled_in(&path, "alpha", true, &version, false).unwrap();
    let enabled = read_codex_toml(&path, SOURCE_CODEX_USER).unwrap();
    assert!(enabled[0].enabled);
}

#[test]
fn codex_version_conflict_blocks_write() {
    let dir = TempDir::new("codex-conflict");
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[mcp_servers.alpha]\ncommand = \"npx\"\n").unwrap();
    let error = set_codex_enabled_in(&path, "alpha", false, "stale-hash", false).unwrap_err();
    assert_eq!(error.code, "conflict");
    // 文件未被改写。
    assert!(std::fs::read_to_string(&path).unwrap().contains("command"));
}

#[test]
fn codex_missing_server_and_table_are_not_found_without_writing() {
    let dir = TempDir::new("codex-missing");
    let path = dir.path().join("config.toml");
    let original = "[mcp_servers.alpha]\ncommand = \"npx\"\n";
    std::fs::write(&path, original).unwrap();
    let version = file_hash(original.as_bytes());
    let error = set_codex_enabled_in(&path, "ghost", false, &version, false).unwrap_err();
    assert_eq!(error.code, "not_found");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

    std::fs::write(&path, "top = 1\n").unwrap();
    let version = file_hash(b"top = 1\n");
    let error = set_codex_enabled_in(&path, "alpha", false, &version, false).unwrap_err();
    assert_eq!(error.code, "not_found");
}

#[test]
fn codex_invalid_toml_is_format_error_without_writing() {
    let dir = TempDir::new("codex-broken");
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "not = [valid").unwrap();
    let error = read_codex_toml(&path, SOURCE_CODEX_USER).unwrap_err();
    assert_eq!(error.code, "format");
    let version = file_hash(b"not = [valid");
    let error = set_codex_enabled_in(&path, "alpha", false, &version, false).unwrap_err();
    assert_eq!(error.code, "format");
}
