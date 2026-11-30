use super::*;
use std::process::Command;

fn cli(binary: &str, home: &Path, work: &Path) -> Option<Command> {
    let mut command = Command::new(std::env::var_os(binary)?);
    command
        .current_dir(work)
        .envs(
            ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"]
                .into_iter()
                .map(|key| (key, home)),
        )
        .env("NO_COLOR", "1");
    Some(command)
}

fn check_claude(home: &Path, work: &Path, name: &str, expected_path: &str) {
    let Some(mut command) = cli("CCGUI_TEST_CLAUDE_BIN", home, work) else {
        return;
    };
    let output = command
        .env("CLAUDE_CONFIG_DIR", home.join("claude"))
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("DISABLE_AUTOUPDATER", "1")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .args(["mcp", "get", name])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout)
        .contains(&format!("http://127.0.0.1:1/{expected_path}")));
}

fn cli_opencode(home: &Path, work: &Path, operation: [&str; 2]) -> Option<String> {
    let mut command = cli("CCGUI_TEST_OPENCODE_BIN", home, work)?;
    if !work.join(".git").exists() {
        git2::Repository::init_opts(
            work,
            git2::RepositoryInitOptions::new().external_template(false),
        )
        .unwrap();
    }
    let output = command
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env("BUN_INSTALL_CACHE_DIR", home.join("bun"))
        .env("OPENCODE_DISABLE_AUTOUPDATE", "true")
        .env("OPENCODE_DISABLE_MODELS_FETCH", "true")
        .env("OPENCODE_DISABLE_DEFAULT_PLUGINS", "true")
        .env("OPENCODE_TEST_MANAGED_CONFIG_DIR", home.join("managed"))
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .args(operation)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Some(String::from_utf8(output.stdout).unwrap())
}

fn workspace(path: &Path) -> String {
    std::fs::create_dir_all(path).unwrap();
    path.to_string_lossy().into_owned()
}

fn raw_json(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn hash(path: &Path) -> String {
    config::file_hash(&std::fs::read(path).unwrap())
}

fn local(name: &str, enabled: bool) -> McpServerInput {
    serde_json::from_value(json!({"name": name, "transport":"stdio", "command":"node", "args":["-e", "0", ""], "enabled":enabled})).unwrap()
}

fn http(name: &str, entry: &str, enabled: bool) -> McpServerInput {
    serde_json::from_value(json!({"name": name, "transport":"http", "url":format!("http://127.0.0.1:1/{entry}"), "enabled":enabled})).unwrap()
}

#[test]
fn claude_desktop_commands_do_not_cross_scopes_or_require_workspace_for_user() {
    let _guard = crate::paths::HOME_ENV_LOCK.lock();
    let mut home = TestHome::new();
    let claude = home.path.join("claude");
    home.set("CLAUDE_CONFIG_DIR", Some(claude.as_os_str()));
    let work = home.path.join("workspace");
    let work_arg = workspace(&work);
    let other = home.path.join("other");
    let other_arg = workspace(&other);
    let config = claude.join(".claude.json");
    let app = desktop(&home.path, &[&work, &other]);
    let view = tauri::WebviewWindowBuilder::new(&app, "mcp", Default::default())
        .build()
        .unwrap();

    let rejected = invoke(
        &view,
        "mcp_create_entry",
        json!({"source":"claude_user", "entry":http("api", "user", false)}),
    )
    .unwrap_err();
    assert_eq!(rejected["code"], "invalid_input");
    assert!(!config.exists());
    let user = invoke(
        &view,
        "mcp_create_entry",
        json!({"source":"claude_user", "entry":http("api", "user", true)}),
    )
    .unwrap();
    assert_eq!(user["source"], "claude_user");
    assert_eq!(user["updatable"], true);
    assert_eq!(user["writable"], false);
    check_claude(&home.path, &work, "api", "user");

    invoke(&view, "mcp_create_entry", json!({"source":"claude_local", "workspace": &work_arg, "entry":http("api", "local", true)})).unwrap();
    invoke(&view, "mcp_create_entry", json!({"source":"claude_local", "workspace": &other_arg, "entry":http("api", "other", true)})).unwrap();
    check_claude(&home.path, &work, "api", "local");
    let sibling = raw_json(&config);
    let raw = invoke(
        &view,
        "mcp_get_raw_entry",
        json!({"entryId":"claude_local:api", "workspace": &work_arg, "version":hash(&config),
            "confirmedPath": config.canonicalize().unwrap()}),
    )
    .unwrap();
    assert_eq!(raw["url"], "http://127.0.0.1:1/local");
    let update = invoke(
        &view,
        "mcp_update_entry",
        json!({"entryId":"claude_local:api", "workspace": &work_arg,
        "version":hash(&config), "entry": http("api", "edited", true)}),
    )
    .unwrap();
    assert_eq!(update["source"], "claude_local");
    check_claude(&home.path, &work, "api", "edited");
    check_claude(&home.path, &other, "api", "other");
    assert_eq!(raw_json(&config)["mcpServers"], sibling["mcpServers"]);
    invoke(
        &view,
        "mcp_delete_entry",
        json!({"entryId":"claude_local:api", "workspace": &work_arg, "version":hash(&config)}),
    )
    .unwrap();
    check_claude(&home.path, &work, "api", "user");

    std::fs::create_dir(work.join(".claude")).unwrap();
    std::fs::write(
        work.join(".claude/settings.local.json"),
        r#"{"enableAllProjectMcpServers":true}"#,
    )
    .unwrap();
    let project = invoke(&view, "mcp_create_entry", json!({"source":"claude_project", "workspace": &work_arg, "entry": http("shared", "project", true)})).unwrap();
    assert_eq!(project["source"], "claude_project");
    let project_path = work.join(".mcp.json");
    assert_eq!(
        raw_json(&project_path)["mcpServers"]["shared"]["url"],
        "http://127.0.0.1:1/project"
    );
    check_claude(&home.path, &work, "shared", "project");
    let edited = invoke(
        &view,
        "mcp_update_entry",
        json!({"entryId":"claude_project:shared", "workspace": &work_arg,
        "version":project["version"], "entry": http("shared", "project-edited", true)}),
    )
    .unwrap();
    check_claude(&home.path, &work, "shared", "project-edited");
    invoke(&view, "mcp_delete_entry", json!({"entryId":"claude_project:shared", "workspace": &work_arg, "version": edited["version"]})).unwrap();
    assert_eq!(raw_json(&project_path)["mcpServers"], json!({}));
    assert_eq!(raw_json(&config)["mcpServers"], sibling["mcpServers"]);
}

#[test]
fn opencode_writes_native_types_preserves_fields_and_refuses_alternate_configs() {
    let _guard = crate::paths::HOME_ENV_LOCK.lock();
    let mut home = TestHome::new();
    let xdg = home.path.join("config");
    home.set("XDG_CONFIG_HOME", Some(xdg.as_os_str()));
    let root = home.path.clone();
    home.set("HOME", Some(root.as_os_str()));
    home.set("ProgramData", Some(root.as_os_str()));
    for key in [
        "OPENCODE_CONFIG",
        "OPENCODE_CONFIG_DIR",
        "OPENCODE_CONFIG_CONTENT",
        "OPENCODE_MANAGED_CONFIG_DIR",
        "OPENCODE_TEST_MANAGED_CONFIG_DIR",
        "OPENCODE_DISABLE_PROJECT_CONFIG",
    ] {
        home.set(key, None);
    }
    let work = home.path.join("workspace");
    let work_arg = workspace(&work);
    let user = xdg.join("opencode").join("opencode.json");
    let nested_work = home.path.join("nested-workspace");
    let nested_work_arg = workspace(&nested_work);
    let nested_dir = nested_work.join(".opencode");
    std::fs::create_dir(&nested_dir).unwrap();
    let nested_config = nested_dir.join("opencode.json");
    std::fs::write(&nested_config, "{}").unwrap();
    for (source, path, work_arg, cli_work) in [
        ("opencode_user", user.as_path(), None, work.as_path()),
        (
            "opencode_project",
            work.join("opencode.json").as_path(),
            Some(work_arg.as_str()),
            work.as_path(),
        ),
        (
            "opencode_project",
            nested_config.as_path(),
            Some(nested_work_arg.as_str()),
            nested_work.as_path(),
        ),
    ] {
        let local_input = local("local_test", false);
        let remote_input = http("remote_test", "remote", false);
        create(source, &local_input, work_arg).unwrap();
        create(source, &remote_input, work_arg).unwrap();
        let raw = raw_json(path);
        assert_eq!(raw["mcp"]["local_test"]["type"], "local");
        assert_eq!(
            raw["mcp"]["local_test"]["command"],
            json!(["node", "-e", "0", ""])
        );
        assert_eq!(raw["mcp"]["remote_test"]["type"], "remote");
        let mut amended = raw.clone();
        amended["mcp"]["remote_test"]["timeout"] = json!(4500);
        amended["mcp"]["remote_test"]["oauth"] = json!(false);
        std::fs::write(path, serde_json::to_vec_pretty(&amended).unwrap()).unwrap();
        let id = format!("{source}:remote_test");
        let resolved = path.canonicalize().unwrap();
        let mut current = read_raw(&id, &hash(path), work_arg, resolved.to_str()).unwrap();
        assert_eq!(current.transport, "http");
        current.url = "http://127.0.0.1:1/edited".to_owned();
        update(&id, &current, &hash(path), work_arg).unwrap();
        let saved = raw_json(path);
        assert_eq!(saved["mcp"]["remote_test"]["oauth"], false);
        assert_eq!(saved["mcp"]["remote_test"]["timeout"], 4500);
        assert_eq!(saved["mcp"]["remote_test"]["enabled"], false);
        let enabled = config::write_enabled(&id, true, &hash(path), work_arg).unwrap();
        assert!(enabled.enabled);
        let disabled = config::write_enabled(&id, false, &enabled.version, work_arg).unwrap();
        assert!(!disabled.enabled);
        if let Some(native) = cli_opencode(&home.path, cli_work, ["mcp", "list"]) {
            assert!(
                native.contains("local_test")
                    && native.contains("remote_test")
                    && native.contains("/edited")
            );
        }

        let before_alternate = std::fs::read(path).unwrap();
        let alternate = path.with_extension("jsonc");
        std::fs::write(&alternate, "// Alternate OpenCode configuration\n{}").unwrap();
        let readonly = source_info(source, path, work_arg);
        assert!(!readonly.creatable && !readonly.updatable && !readonly.deletable);
        assert_eq!(
            readonly.crud_reason_code.as_deref(),
            Some("opencode_alternate_file")
        );
        let mut blocked_entry = disabled;
        annotate_entry(&mut blocked_entry, &readonly);
        assert!(!blocked_entry.writable);
        assert_eq!(blocked_entry.readonly_reason_code.as_deref(), Some("opencode_alternate_file"));
        assert_eq!(config::write_enabled(&id, true, &hash(path), work_arg).unwrap_err().message, "opencode_alternate_file");
        assert_eq!(
            delete(&id, &hash(path), work_arg).unwrap_err().code,
            "readonly"
        );
        assert_eq!(std::fs::read(path).unwrap(), before_alternate);
        std::fs::remove_file(alternate).unwrap();
        delete(&id, &hash(path), work_arg).unwrap();
        if let Some(native) = cli_opencode(&home.path, cli_work, ["mcp", "list"]) {
            assert!(native.contains("local_test") && !native.contains("remote_test"));
        }
    }
}

#[test]
fn json_form_rejects_non_string_values_without_writing() {
    let _guard = crate::paths::HOME_ENV_LOCK.lock();
    let mut home = TestHome::new();
    let claude = home.path.clone();
    home.set("CLAUDE_CONFIG_DIR", Some(claude.as_os_str()));
    let path = claude.join(".claude.json");
    let invalid =
        r#"{"mcpServers":{"example":{"command":"node","args":["-p",42],"env":{"A":true}}}}"#;
    std::fs::write(&path, invalid).unwrap();
    assert_eq!(
        read_raw("claude_user:example", &hash(&path), None, path.canonicalize().unwrap().to_str())
            .unwrap_err()
            .code,
        "format"
    );
    assert_eq!(
        update(
            "claude_user:example",
            &local("example", true),
            &hash(&path),
            None
        )
        .unwrap_err()
        .code,
        "format"
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), invalid);
}


#[test]
fn project_config_writes_reject_symlinks_to_another_file() {
    let _guard = crate::paths::HOME_ENV_LOCK.lock();
    let home = TestHome::new();
    let work = home.path.join("workspace");
    let work_arg = workspace(&work);
    let outside = home.path.join("outside.json");
    std::fs::write(&outside, "{}").unwrap();
    let path = work.join(".mcp.json");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, &path).unwrap();
    #[cfg(windows)]
    if let Err(error) = std::os::windows::fs::symlink_file(&outside, &path) {
        assert_eq!(error.raw_os_error(), Some(1314));
        std::fs::create_dir(&path).unwrap();
    }
    assert_eq!(
        create("claude_project", &local("example", true), Some(&work_arg))
            .unwrap_err()
            .message,
        "unsafe_workspace_file"
    );
    assert_eq!(std::fs::read_to_string(outside).unwrap(), "{}");
}

fn link_config_directory(link: &Path, target: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        let output = Command::new("pwsh")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                concat!(
                    "$ErrorActionPreference = 'Stop'; ",
                    "New-Item -ItemType Junction -Path $env:CCGUI_TEST_LINK ",
                    "-Target $env:CCGUI_TEST_TARGET | Out-Null",
                ),
            ])
            .env("CCGUI_TEST_LINK", link)
            .env("CCGUI_TEST_TARGET", target)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert_eq!(link.canonicalize().unwrap(), target.canonicalize().unwrap());
}

#[test]
fn project_toggles_reject_config_directories_linked_outside_workspace() {
    let _guard = crate::paths::HOME_ENV_LOCK.lock();
    let mut home = TestHome::new();
    let root = home.path.clone();
    home.set("HOME", Some(root.as_os_str()));
    home.set("CLAUDE_CONFIG_DIR", Some(root.as_os_str()));
    home.set("OMP_CODING_AGENT_DIR", Some(root.as_os_str()));
    let work = root.join("workspace");
    let work_arg = workspace(&work);
    let claude_manifest = work.join(".mcp.json");
    let manifest = r#"{"mcpServers":{"example":{"type":"stdio","command":"node"}}}"#;
    std::fs::write(&claude_manifest, manifest).unwrap();

    for (entry_id, directory, file, original) in [
        (
            "codex_project:example",
            ".codex",
            "config.toml",
            "[mcp_servers.example]\ncommand = \"node\"\nenabled = true\n",
        ),
        (
            "claude_project:example",
            ".claude",
            "settings.local.json",
            r#"{"enabledMcpjsonServers":["example"]}"#,
        ),
        (
            "omp_project:example",
            ".omp",
            "mcp.json",
            r#"{"mcpServers":{"example":{"command":"node","enabled":true}}}"#,
        ),
    ] {
        let outside = root.join(directory);
        std::fs::create_dir(&outside).unwrap();
        let target = outside.join(file);
        std::fs::write(&target, original).unwrap();
        link_config_directory(&work.join(directory), &outside);
        let version = hash(if directory == ".claude" {
            &claude_manifest
        } else {
            &target
        });

        let result = config::write_enabled(entry_id, false, &version, Some(&work_arg));
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            original,
            "{entry_id}"
        );
        let error = result.unwrap_err();
        assert_eq!(error.code, "readonly", "{entry_id}");
        assert_eq!(error.message, "unsafe_workspace_file", "{entry_id}");
    }
    assert_eq!(std::fs::read_to_string(claude_manifest).unwrap(), manifest);
}

#[test]
fn opencode_toggles_lone_nested_config_until_ancestor_config_exists() {
    let _guard = crate::paths::HOME_ENV_LOCK.lock();
    let mut home = TestHome::new();
    let root = home.path.clone();
    let xdg = root.join("config");
    home.set("XDG_CONFIG_HOME", Some(xdg.as_os_str()));
    home.set("HOME", Some(root.as_os_str()));
    home.set("ProgramData", Some(root.as_os_str()));
    for key in [
        "OPENCODE_CONFIG",
        "OPENCODE_CONFIG_DIR",
        "OPENCODE_CONFIG_CONTENT",
        "OPENCODE_MANAGED_CONFIG_DIR",
        "OPENCODE_TEST_MANAGED_CONFIG_DIR",
        "OPENCODE_DISABLE_PROJECT_CONFIG",
    ] {
        home.set(key, None);
    }

    let ancestor = root.join("project");
    let work = ancestor.join("workspace");
    let work_arg = workspace(&work);
    let nested = work.join(".opencode");
    std::fs::create_dir(&nested).unwrap();
    let path = nested.join("opencode.json");
    let fixture = r#"{"mcp":{"example":{"type":"local","command":["node"],"enabled":false}}}"#;
    std::fs::write(&path, fixture).unwrap();
    let entry_id = "opencode_project:example";

    let enabled = config::write_enabled(entry_id, true, &hash(&path), Some(&work_arg)).unwrap();
    assert!(enabled.enabled);
    assert_eq!(raw_json(&path)["mcp"]["example"]["enabled"], true);
    let before = std::fs::read(&path).unwrap();

    let alternate = ancestor.join("opencode.json");
    std::fs::write(&alternate, fixture).unwrap();
    let result = config::write_enabled(entry_id, false, &hash(&path), Some(&work_arg));
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(std::fs::read_to_string(&alternate).unwrap(), fixture);
    let error = result.unwrap_err();
    assert_eq!(error.code, "readonly");
    assert_eq!(error.message, "opencode_alternate_file");
}
