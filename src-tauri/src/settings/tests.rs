use super::model::bin_override_key;
use super::paths::validate_home_override;
use super::*;
use serde_json::Value;

mod atomic;
mod legacy_groups;

#[test]
fn prompt_suggestions_default_off_and_round_trip() {
    let settings: AppSettings = serde_json::from_str("{}").unwrap();
    assert_eq!(settings.prompt_suggestions, None);
    let settings: AppSettings = serde_json::from_str(r#"{"promptSuggestions":true}"#).unwrap();
    assert_eq!(settings.prompt_suggestions, Some(true));
    assert_eq!(serde_json::to_value(settings).unwrap()["promptSuggestions"], true);
}

#[test]
fn workspace_default_engines_round_trip_and_default_empty() {
    let mut value = serde_json::to_value(AppSettings::default()).unwrap();
    let object = value.as_object_mut().unwrap();
    assert!(object.remove("workspaceDefaultEngines").is_some());
    let mut settings: AppSettings = serde_json::from_value(value).unwrap();
    assert!(settings.workspace_default_engines.is_empty());
    settings
        .workspace_default_engines
        .insert("a".into(), "codex".into());
    settings
        .workspace_default_engines
        .insert("b".into(), "claude".into());
    let decoded: AppSettings =
        serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
    assert_eq!(
        decoded.workspace_default_engines,
        settings.workspace_default_engines
    );
}

#[test]
fn workspace_extensions_ignore_legacy_keys_and_late_full_settings_writes() {
    use crate::workspace_extensions::{omp_enabled, save_omp, save_pi, trusted_pi_root};
    let scratch = Scratch::new();
    let root = scratch.path("registered");
    std::fs::create_dir(&root).unwrap();
    let path = root.to_str().unwrap();
    let db_path = scratch.path("app.db");
    let db = crate::db::Db::open_at(&db_path).unwrap();
    insert_workspace(&db, "w", path);
    let settings_path = scratch.path("settings.json");
    let old = serde_json::json!({
        "piApprovedWorkspacePaths": [path], "piWorkspaceExtensions": true,
        "ompWorkspaceExtensions": true, "claudeBin": scratch.path("missing-bin"),
        "unrelatedExtra": true
    });
    std::fs::write(&settings_path, old.to_string()).unwrap();
    let mut late: AppSettings = serde_json::from_value(old).unwrap();
    assert!(!omp_enabled(&db).unwrap());
    assert!(trusted_pi_root(&db, path, None).unwrap().is_none());
    assert!(save_pi(&db, "w", path, true).unwrap());
    assert!(save_omp(&db, true).unwrap());
    assert!(trusted_pi_root(&db, path, None).unwrap().is_some());
    assert!(omp_enabled(&db).unwrap());
    assert!(!save_pi(&db, "w", path, false).unwrap());
    assert!(!save_omp(&db, false).unwrap());
    late.language = "en".into();
    let warning = persist_settings_to(&mut late, &settings_path)
        .unwrap()
        .unwrap();
    assert!(warning.contains("claudeBin"));
    let disk: Value = serde_json::from_slice(&std::fs::read(settings_path).unwrap()).unwrap();
    assert_eq!(disk["language"], "en");
    assert_eq!(disk["unrelatedExtra"], true);
    for key in [
        "piApprovedWorkspacePaths",
        "piWorkspaceExtensions",
        "ompWorkspaceExtensions",
    ] {
        assert!(disk.get(key).is_none());
    }
    drop(db);
    let db = crate::db::Db::open_at(&db_path).unwrap();
    assert!(!omp_enabled(&db).unwrap());
    assert!(trusted_pi_root(&db, path, None).unwrap().is_none());
}

#[test]
fn full_update_without_the_analytics_choice_keeps_the_stored_one() {
    let mut stored = AppSettings::default();
    stored.analytics_enabled = Some(false);
    // A full-object write from a surface that never saw the field.
    let mut incoming = AppSettings::default();
    preserve_dedicated_fields(&mut incoming, &stored);
    assert_eq!(incoming.analytics_enabled, Some(false));

    // An explicit value is never overridden.
    let mut explicit = AppSettings::default();
    explicit.analytics_enabled = Some(true);
    preserve_dedicated_fields(&mut explicit, &stored);
    assert_eq!(explicit.analytics_enabled, Some(true));
}

#[test]
fn full_update_requires_a_readable_settings_file() {
    let mut incoming = AppSettings::default();
    incoming.prompt_suggestions = Some(true);

    // A normal file keeps command-owned fields and workspace defaults.
    let mut stored = AppSettings::default();
    stored.prompt_suggestions = Some(false);
    stored
        .workspace_default_engines
        .insert("ws".into(), "claude".into());
    let (merged, home) = merge_full_settings_for_write(incoming.clone(), Ok(stored), None).unwrap();
    assert_eq!(merged.prompt_suggestions, Some(false));
    assert_eq!(
        merged
            .workspace_default_engines
            .get("ws")
            .map(String::as_str),
        Some("claude")
    );
    assert_eq!(home, None);

    // A corrupt file aborts before the stale object can re-enable the field.
    let error =
        merge_full_settings_for_write(incoming, Err("parse error at settings.json:1".into()), None)
            .unwrap_err();
    assert!(error.starts_with("read settings:"), "{error}");
}

#[test]
fn full_update_cannot_toggle_the_prompt_suggestion_command_field() {
    let mut stored = AppSettings::default();
    stored.prompt_suggestions = Some(false);

    // A Web client that missed settings://changed saves an old theme with
    // promptSuggestions: true; the dedicated command remains authoritative.
    let mut stale = AppSettings::default();
    stale.prompt_suggestions = Some(true);
    preserve_dedicated_fields(&mut stale, &stored);
    assert_eq!(stale.prompt_suggestions, Some(false));

    // An absent field must not turn the switch off either.
    let mut absent = AppSettings::default();
    preserve_dedicated_fields(&mut absent, &stored);
    assert_eq!(absent.prompt_suggestions, Some(false));
}

#[test]
fn bin_override_key_camel_cases_hyphenated_engine_ids() {
    assert_eq!(bin_override_key("claude"), "claudeBin");
    assert_eq!(bin_override_key("qoder"), "qoderBin");
    assert_eq!(bin_override_key("qoder-cn"), "qoderCnBin");
}

struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new() -> Self {
        let dir =
            std::env::temp_dir().join(format!("ccgui-next-settings-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn path(&self, name: &str) -> std::path::PathBuf {
        self.0.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn legacy_relay_switch_is_discarded_when_settings_are_saved() {
    let scratch = Scratch::new();
    let path = scratch.path("settings.json");
    for enabled in [true, false] {
        let mut settings: AppSettings = serde_json::from_value(serde_json::json!({
            "webRelayOn": enabled,
            "webRelayUnattended": enabled,
            "webRelayUrl": "https://relay.example",
            "webRelayKey": "SAVED_KEY"
        }))
        .unwrap();

        persist_settings_to(&mut settings, &path).unwrap();
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(
            saved.get("webRelayOn").is_none(),
            "the switch is session-only"
        );
        assert_eq!(
            saved["webRelayUnattended"].as_bool(),
            Some(enabled),
            "无人值守 is a setting and round-trips"
        );
        assert_eq!(saved["webRelayUrl"], "https://relay.example");
        assert_eq!(saved["webRelayKey"], "SAVED_KEY");
    }
}

#[test]
fn committed_settings_warning_is_distinct_from_precommit_failure() {
    let scratch = Scratch::new();
    let path = scratch.path("settings.json");
    let missing_bin = scratch.path("missing-claude");
    let mut settings = AppSettings {
        web_relay_url: Some("https://relay.example".to_string()),
        web_relay_key: Some("SAVED_KEY".to_string()),
        ..AppSettings::default()
    };
    settings.bin_overrides.insert(
        "claudeBin".to_string(),
        Value::String(missing_bin.to_string_lossy().into_owned()),
    );

    let warning = persist_settings_to(&mut settings, &path)
        .expect("a rejected binary is a committed warning")
        .expect("the rejected field is reported");
    assert!(warning.contains("claudeBin"));
    let saved: AppSettings =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert!(!saved.bin_overrides.contains_key("claudeBin"));
    assert_eq!(
        saved.web_relay_url.as_deref(),
        Some("https://relay.example"),
        "the committed relay address survives the warning"
    );
    assert_eq!(saved.web_relay_key.as_deref(), Some("SAVED_KEY"));
}

#[test]
fn titlebar_defaults_to_native_and_round_trips() {
    assert_eq!(AppSettings::default().titlebar, "native");
    let parsed: AppSettings = serde_json::from_str("{}").unwrap();
    assert_eq!(
        parsed.titlebar, "native",
        "旧设置文件没有 titlebar 字段 → 视为 native，不能崩"
    );
    let mac: AppSettings = serde_json::from_str(r#"{"titlebar":"mac"}"#).unwrap();
    assert_eq!(mac.titlebar, "mac");
    assert!(serde_json::to_string(&mac)
        .unwrap()
        .contains("\"titlebar\":\"mac\""));
}

/// 宽幕布（设置 → 通用 → 外观）：缺字段 / false 都是默认列宽，true 才会占满窗格，
/// 且 camelCase 键名要能往返（前端 `AppSettings.chatWideLayout` 直接读写）。
#[test]
fn chat_wide_layout_defaults_to_narrow_and_round_trips() {
    assert_eq!(AppSettings::default().chat_wide_layout, None);
    let parsed: AppSettings = serde_json::from_str("{}").unwrap();
    assert_eq!(
        parsed.chat_wide_layout, None,
        "旧设置文件没有 chatWideLayout → 保持默认列宽，不能崩"
    );
    let wide: AppSettings = serde_json::from_str(r#"{"chatWideLayout":true}"#).unwrap();
    assert_eq!(wide.chat_wide_layout, Some(true));
    assert!(serde_json::to_string(&wide)
        .unwrap()
        .contains("\"chatWideLayout\":true"));
    let narrow: AppSettings = serde_json::from_str(r#"{"chatWideLayout":false}"#).unwrap();
    assert_eq!(narrow.chat_wide_layout, Some(false));
}

/// 始终显示回复明细（设置 → 通用 → 行为）：缺字段 / false 都是悬停显示，
/// true 才常驻显示；camelCase 键名要能往返。
#[test]
fn always_show_reply_details_defaults_to_hover_and_round_trips() {
    assert_eq!(AppSettings::default().always_show_reply_details, None);
    let parsed: AppSettings = serde_json::from_str("{}").unwrap();
    assert_eq!(
        parsed.always_show_reply_details, None,
        "旧设置文件没有 alwaysShowReplyDetails → 保持悬停显形，不能崩"
    );
    let always: AppSettings = serde_json::from_str(r#"{"alwaysShowReplyDetails":true}"#).unwrap();
    assert_eq!(always.always_show_reply_details, Some(true));
    assert!(serde_json::to_string(&always)
        .unwrap()
        .contains("\"alwaysShowReplyDetails\":true"));
    let hover: AppSettings = serde_json::from_str(r#"{"alwaysShowReplyDetails":false}"#).unwrap();
    assert_eq!(hover.always_show_reply_details, Some(false));
}
/// 文件树隐藏 Git 忽略项（设置 → 通用 → 行为）：缺字段 / false 都是照常列出
/// （浅色显示），true 才隐藏；camelCase 键名要能往返。
#[test]
fn file_tree_hide_ignored_defaults_to_shown_and_round_trips() {
    assert_eq!(AppSettings::default().file_tree_hide_ignored, None);
    let parsed: AppSettings = serde_json::from_str("{}").unwrap();
    assert_eq!(
        parsed.file_tree_hide_ignored, None,
        "旧设置文件没有 fileTreeHideIgnored → 照常显示忽略项，不能崩"
    );
    let hide: AppSettings = serde_json::from_str(r#"{"fileTreeHideIgnored":true}"#).unwrap();
    assert_eq!(hide.file_tree_hide_ignored, Some(true));
    assert!(serde_json::to_string(&hide)
        .unwrap()
        .contains("\"fileTreeHideIgnored\":true"));
}

#[test]
fn font_fields_default_to_bundled_and_round_trip_camel_case() {
    let parsed: AppSettings = serde_json::from_str("{}").unwrap();
    assert_eq!(
        parsed.font_family, "",
        "旧设置文件没有 fontFamily 字段 → 视为内置字体，不能崩"
    );
    assert_eq!(parsed.font_file, "");
    assert_eq!(parsed.ui_font_size, 16);
    assert_eq!(parsed.content_font_size, 14);
    assert_eq!(parsed.code_font_size, 13);
    assert_eq!(parsed.ui_font_weight, "standard");
    assert_eq!(parsed.code_font_family, "");
    assert_eq!(parsed.code_font_file, "");
    let custom: AppSettings = serde_json::from_str(
        r#"{"fontFamily":"custom","fontFile":"/tmp/My Font.ttf","codeFontFamily":"system","uiFontSize":18,"contentFontSize":20,"codeFontSize":15,"uiFontWeight":"medium"}"#,
    )
    .unwrap();
    assert_eq!(custom.font_family, "custom");
    assert_eq!(custom.ui_font_size, 18);
    assert_eq!(custom.content_font_size, 20);
    assert_eq!(custom.code_font_size, 15);
    assert_eq!(custom.ui_font_weight, "medium");
    assert_eq!(custom.font_file, "/tmp/My Font.ttf");
    assert_eq!(custom.code_font_family, "system");
    let json = serde_json::to_string(&custom).unwrap();
    assert!(json.contains("\"uiFontSize\":18"));
    assert!(json.contains("\"uiFontWeight\":\"medium\""));
    assert!(json.contains("\"fontFamily\":\"custom\""));
    assert!(json.contains("\"fontFile\":\"/tmp/My Font.ttf\""));
    assert!(json.contains("\"codeFontFamily\":\"system\""));
}

#[test]
fn invalid_proxy_is_reported_before_settings_are_committed() {
    let scratch = Scratch::new();
    let path = scratch.path("settings.json");
    let mut settings = AppSettings {
        system_proxy_enabled: true,
        system_proxy_url: Some("file:///not-a-network-proxy".to_string()),
        ..AppSettings::default()
    };

    let error = persist_settings_to(&mut settings, &path).unwrap_err();
    assert!(error.contains("unsupported scheme"));
    assert!(
        !path.exists(),
        "pre-commit validation must not write settings"
    );
}

#[test]
fn home_override_expands_tilde_and_rejects_temp() {
    // Tilde expansion is race-safe to assert directly: parallel scanner
    // tests mutate HOME, so validating `~/...` here can spuriously hit
    // the temp-root rejection.
    let expanded = crate::open_app::expand_user_path("~/.codex-cli").unwrap();
    assert!(expanded.is_absolute());
    assert!(expanded.ends_with(".codex-cli"));

    // A fixed absolute path outside any temp root validates as-is.
    let ok = if cfg!(windows) {
        r"C:\ccgui-codex-home-probe"
    } else {
        "/opt/ccgui-codex-home-probe"
    };
    assert_eq!(
        validate_home_override(ok).unwrap(),
        std::path::PathBuf::from(ok)
    );
    assert!(validate_home_override("/tmp/codex-home").is_err());
    assert!(validate_home_override("relative/codex").is_err());
}

#[test]
fn system_theme_never_pins_the_native_window() {
    // "system" must reach tao as None so the window keeps following the OS;
    // pinning either scheme is what froze 跟随系统 to dark on Windows
    // (issue #1553). Each explicit mode pins exactly itself.
    assert_eq!(preferred_window_theme("system"), None);
    assert_eq!(preferred_window_theme("dark"), Some(tauri::Theme::Dark));
    assert_eq!(preferred_window_theme("light"), Some(tauri::Theme::Light));
    // Unknown values follow the OS instead of freezing a scheme.
    assert_eq!(preferred_window_theme(""), None);
}

fn insert_workspace(db: &crate::db::Db, id: &str, path: &str) {
    let conn = db.0.lock();
    conn.execute(
        "INSERT INTO workspaces(id, path, name) VALUES(?1, ?2, ?3)",
        rusqlite::params![id, path, path.rsplit('/').next().unwrap_or(path)],
    )
    .unwrap();
}

#[test]
fn failed_settings_write_preserves_the_blocking_file() {
    let scratch = Scratch::new();
    let blocker = scratch.path("file");
    std::fs::write(&blocker, "original").unwrap();
    let result = persist_settings_to(&mut AppSettings::default(), &blocker.join("settings.json"));
    assert!(result.is_err());
    assert_eq!(std::fs::read_to_string(blocker).unwrap(), "original");
}

#[test]
fn concurrent_settings_writers_preserve_both_changes_under_the_shared_lock() {
    let scratch = Scratch::new();
    let path = scratch.path("settings.json");
    atomic_write(&path, "{}").unwrap();
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for key in ["first", "second"] {
            let path = &path;
            let barrier = &barrier;
            scope.spawn(move || {
                barrier.wait();
                let _guard = settings_write_lock();
                let mut value: Value =
                    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
                value[key] = Value::Bool(true);
                atomic_write(path, &value.to_string()).unwrap();
            });
        }
    });
    let saved: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(saved, serde_json::json!({"first":true,"second":true}));
}

#[test]
fn access_edits_and_ordinary_settings_cannot_overwrite_each_other() {
    let mut current = AppSettings {
        web_relay_unattended: Some(true),
        web_relay_key: Some("new".into()),
        web_relay_url: Some("https://new.example".into()),
        ..AppSettings::default()
    };
    let stale = AppSettings {
        web_auth_enabled: true,
        web_auth_key: Some("spent".into()),
        web_relay_unattended: Some(false),
        web_relay_key: Some("old".into()),
        web_relay_url: Some("https://old.example".into()),
        ..AppSettings::default()
    };
    let mut ordinary = stale.clone();
    preserve_dedicated_fields(&mut ordinary, &current);
    assert!(!ordinary.web_auth_enabled);
    assert_eq!(ordinary.web_auth_key, None);
    assert_eq!(ordinary.web_relay_unattended, Some(true));
    assert_eq!(ordinary.web_relay_key, current.web_relay_key);
    assert_eq!(ordinary.web_relay_url, current.web_relay_url);

    AccessEdit::Pairing.apply(&mut current, stale.clone());
    assert!(current.web_auth_enabled);
    assert_eq!(current.web_auth_key, None);
    assert_eq!(current.web_relay_key.as_deref(), Some("new"));
    let scratch = Scratch::new();
    persist_settings_to(&mut current, &scratch.path("pair.json")).unwrap();
    let fresh = current.web_auth_key.clone().unwrap();
    assert_ne!(fresh, "spent");
    AccessEdit::Pairing.apply(&mut current, stale.clone());
    AccessEdit::RelayTarget.apply(&mut current, stale);
    assert_eq!(current.web_auth_key.as_deref(), Some(fresh.as_str()));
    assert_eq!(current.web_relay_key.as_deref(), Some("old"));
    assert_eq!(current.web_relay_unattended, Some(true));
}
