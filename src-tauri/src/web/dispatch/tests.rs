use super::*;

#[test]
fn remote_access_management_is_refused_with_a_desktop_only_error() {
    for cmd in [
        "web_relay_start",
        "web_relay_stop",
        "web_relay_unattended",
        "web_relay_unattended_set",
        "relay_deploy_pack",
        "relay_deploy",
        "web_device_approve",
        "prepare_pi_workspace_trust",
        "get_pi_workspace_trust",
        "set_pi_workspace_trust",
        "get_omp_workspace_extensions",
        "set_omp_workspace_extensions",
    ] {
        let error = desktop_only_refusal(cmd).unwrap_or_else(|| panic!("{cmd} must be refused"));
        assert_eq!(resolve(cmd), Err(error.clone()));
        assert!(error.starts_with(DESKTOP_ONLY_PREFIX), "{error}");
    }
    // Reading status and revoking a device stay available to phones.
    for cmd in [
        "web_relay_status",
        "web_devices",
        "web_device_revoke",
        "send_message",
    ] {
        assert!(desktop_only_refusal(cmd).is_none(), "{cmd}");
    }
}

#[test]
fn remote_settings_updates_keep_the_desktop_owned_fields() {
    let mut current = crate::settings::AppSettings::default();
    current.web_auth_enabled = true;
    current.web_auth_key = Some("desktop-key".into());
    current.web_relay_url = Some("https://relay.example".into());
    current.web_relay_key = Some("relay-secret".into());
    current.web_relay_unattended = Some(false);
    current.web_access_auto_start = Some(false);
    current.web_access_port = Some(8765);
    current.web_access_token = Some("lan-token".into());
    current.analytics_enabled = Some(false);
    current.prompt_suggestions = Some(false);

    let mut incoming = crate::settings::AppSettings::default();
    incoming.language = "en".into();
    incoming.web_auth_enabled = false;
    incoming.web_auth_key = None;
    incoming.web_relay_url = Some("https://attacker.example".into());
    incoming.web_relay_key = Some("attacker".into());
    incoming.web_relay_unattended = Some(true);
    incoming.web_access_auto_start = Some(true);
    incoming.web_access_port = Some(1);
    incoming.web_access_token = Some("attacker".into());
    incoming.analytics_enabled = Some(true);
    incoming.prompt_suggestions = Some(true);

    let merged = keep_desktop_owned_settings(incoming, &current);
    assert_eq!(
        merged.language, "en",
        "ordinary fields still follow the client"
    );
    assert!(merged.web_auth_enabled);
    assert_eq!(merged.web_auth_key.as_deref(), Some("desktop-key"));
    assert_eq!(
        merged.web_relay_url.as_deref(),
        Some("https://relay.example")
    );
    assert_eq!(merged.web_relay_key.as_deref(), Some("relay-secret"));
    assert_eq!(merged.web_relay_unattended, Some(false));
    assert_eq!(merged.web_access_auto_start, Some(false));
    assert_eq!(merged.web_access_port, Some(8765));
    assert_eq!(merged.web_access_token.as_deref(), Some("lan-token"));
    assert_eq!(merged.analytics_enabled, Some(false));
    assert_eq!(merged.prompt_suggestions, Some(false));
}

#[test]
fn workspace_extensions_remote_preferences_cannot_change_desktop_grants() {
    use crate::workspace_extensions::{omp_enabled, save_omp, save_pi, trusted_pi_root};
    let scratch = crate::plugins::test_support::Scratch::new();
    let db = crate::db::Db::open_at(&scratch.path("app.db")).unwrap();
    let path = scratch.0.to_str().unwrap();
    db.0.lock()
        .execute(
            "INSERT INTO workspaces(id,path,name) VALUES('w',?1,'w')",
            [path],
        )
        .unwrap();
    for enabled in [false, true] {
        save_omp(&db, enabled).unwrap();
        save_pi(&db, "w", path, enabled).unwrap();
        for incoming in [
            serde_json::json!({"language":"en"}),
            serde_json::json!({"language":"en", "ompWorkspaceExtensions":!enabled,
                    "piApprovedWorkspacePaths": if enabled { vec![] } else { vec![path] }}),
        ] {
            let merged = keep_desktop_owned_settings(
                serde_json::from_value(incoming).unwrap(),
                &crate::settings::AppSettings::default(),
            );
            assert_eq!(merged.language, "en");
            assert!(!merged.bin_overrides.contains_key("ompWorkspaceExtensions"));
            assert!(!merged
                .bin_overrides
                .contains_key("piApprovedWorkspacePaths"));
            assert_eq!(omp_enabled(&db).unwrap(), enabled);
            assert_eq!(trusted_pi_root(&db, path, None).unwrap().is_some(), enabled);
        }
    }
}

#[test]
fn remote_sends_never_mount_the_computer_use_driver() {
    assert_eq!(remote_computer_use(Some(true)), None);
    assert_eq!(remote_computer_use(None), None);
}

#[test]
fn route_names_are_unique_and_match_only_as_complete_commands() {
    let mut names = std::collections::HashSet::new();
    let mut actions = Vec::new();
    for &(name, action) in GROUPS.iter().flat_map(|group| group.iter()) {
        assert!(names.insert(name), "duplicate Web command: {name}");
        assert!(
            !actions.contains(&action),
            "duplicate Web action: {action:?}"
        );
        actions.push(action);
        assert_eq!(resolve(name), Ok(action));
        for variant in [name.to_uppercase(), format!(" {name}"), format!("{name}_")] {
            assert_eq!(
                resolve(&variant),
                Err(format!("unknown command: {variant}"))
            );
        }
    }
}

#[test]
fn omitted_desktop_capabilities_keep_the_unknown_command_error() {
    for cmd in [
        "",
        "grant_scope",
        "grant_root",
        "revoke_granted_root",
        "cli_credential_consent_get",
        "cli_credential_consent_set",
        "cli_credential_sources",
        "provider_file_paths",
        "official_config_read",
        "official_config_write",
        "plugin_install_from_marketplace",
        "plugin_uninstall",
        "plugin_set_enabled",
        "web_access_start",
        "web_access_stop",
        "web_access_rotate_token",
        "rotate_web_pair_key",
        "mcp_server_set_enabled",
        "mcp_server_rotate_token",
    ] {
        assert_eq!(resolve(cmd), Err(format!("unknown command: {cmd}")));
    }
}

#[test]
fn web_clipboard_commands_report_only_browser_state() {
    use serde_json::json;
    for (cmd, expected) in [
        (
            "clipboard_file_snapshot",
            json!({"paths":[],"changeCount":null}),
        ),
        ("clipboard_change_count", Value::Null),
        ("clipboard_set_file_paths", Value::Null),
        ("paste_clipboard_items", json!({"created":[],"failed":[]})),
    ] {
        let Route::Attachments(action) = resolve(cmd).unwrap() else {
            panic!("unexpected clipboard route for {cmd}");
        };
        let actual = attachments::invoke(action, json!({"paths":["example"]})).unwrap();
        assert_eq!(actual, expected, "{cmd}");
    }
}

#[test]
fn argument_decoding_reuses_owned_strings_and_rejects_wrong_types() {
    let raw = serde_json::json!({"paths": ["目录/🚀".repeat(1024)]});
    let address = raw["paths"][0].as_str().unwrap().as_ptr();
    let args: PathsArgs = parse_args(raw).unwrap();
    assert_eq!(args.paths[0].as_ptr(), address);
    for invalid in [Value::Null, serde_json::json!({"paths":[false]})] {
        let Err(message) = parse_args::<PathsArgs>(invalid) else {
            panic!("invalid argument accepted");
        };
        assert!(message.starts_with("invalid args: "), "{message}");
    }
}

#[test]
fn malformed_args_fail_before_attachment_io() {
    let Route::Attachments(action) = resolve("import_attachments").unwrap() else {
        panic!("wrong attachment route");
    };
    let error = attachments::invoke(action, serde_json::json!({})).unwrap_err();
    assert!(error.starts_with("invalid args: "), "{error}");
    assert!(error.contains("paths"), "{error}");
}
