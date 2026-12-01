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
    // OpenCode 2.x 的 `mcp list` 走本机后台服务（可能正被用户占用），且不列出这里
    // 的配置；改用私有服务打印实际加载的配置（无效条目会被丢弃）。
    let version = Command::new(command.get_program()).arg("--version").output().unwrap();
    let major = String::from_utf8_lossy(&version.stdout)
        .trim()
        .trim_start_matches(|c: char| !c.is_ascii_digit())
        .split('.')
        .next()
        .and_then(|major| major.parse::<u32>().ok());
    let operation: &[&str] = if major.is_some_and(|major| major >= 2) {
        &["debug", "config", "--standalone"]
    } else {
        &operation
    };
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

fn check_codex_project_cli(home: &Path, work: &Path, expected: Option<&str>) {
    let Some(mut command) = cli("CCGUI_TEST_CODEX_BIN", home, work) else {
        return;
    };
    let output = command
        .env("CODEX_HOME", home)
        .env("CODEX_DISABLE_TELEMETRY", "1")
        .env_remove("OPENAI_API_KEY")
        .env_remove("CODEX_API_KEY")
        .args(["mcp", "list", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let servers: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    assert!(servers.iter().any(|server| server["name"] == "user_only"));
    let server = servers.iter().find(|server| server["name"] == "project_only");
    match expected {
        Some(expected) => assert!(server.is_some_and(|server| server["transport"].to_string().contains(expected))),
        None => assert!(server.is_none()),
    }
}

fn check_omp_native_loader(home: &Path, agent: &Path, work: &Path) {
    let (Some(bun), Some(source)) = (
        std::env::var_os("CCGUI_TEST_OMP_BUN"),
        std::env::var_os("CCGUI_TEST_OMP_SRC"),
    ) else {
        return;
    };
    let mut command = Command::new(bun);
    command.env_clear().current_dir(work);
    for key in ["SystemRoot", "WINDIR"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    let output = command
        .envs(["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME", "XDG_DATA_HOME"]
            .into_iter().map(|key| (key, home)))
        .env("PI_CODING_AGENT_DIR", agent)
        .env("CCGUI_TEST_OMP_SRC", source)
        .args(["--eval", r#"
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import assert from "node:assert/strict";
const file = relative => pathToFileURL(join(process.env.CCGUI_TEST_OMP_SRC, relative)).href;
const { readMCPConfigFile } = await import(file("mcp/config-writer.ts"));
const { validateServerConfig, loadAllMCPConfigs } = await import(file("mcp/config.ts"));
const user = await readMCPConfigFile(join(process.env.PI_CODING_AGENT_DIR, "mcp.json"));
const project = await readMCPConfigFile(join(process.cwd(), ".omp", "mcp.json"));
assert.deepEqual(validateServerConfig("user_only", user.mcpServers.user_only), []);
assert.deepEqual(validateServerConfig("project_only", project.mcpServers.project_only), []);
assert.equal(user.mcpServers.user_only.type, "sse");
assert.equal(project.mcpServers.project_only.cwd, process.cwd());
const { configs } = await loadAllMCPConfigs(process.cwd());
assert.deepEqual(Object.keys(configs), ["sibling"]);
"#])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}

#[test]
fn codex_project_crud_through_desktop_commands_keeps_user_config() {
    let _guard = crate::paths::HOME_ENV_LOCK.lock();
    let home = TestHome::new();
    let work = home.path.join("workspace");
    let work_arg = workspace(&work);
    let config = work.join(".codex").join("config.toml");
    let user = home.path.join("config.toml");
    // Codex 按规范化路径找信任记录（macOS 的临时目录 /var 实为 /private/var）。
    let mut trusted = vec![work_arg.clone()];
    let canonical = work.canonicalize().unwrap().to_string_lossy().into_owned();
    if canonical != work_arg {
        trusted.push(canonical);
    }
    let trust: String = trusted
        .iter()
        .map(|path| format!("[projects.{}]\ntrust_level = 'trusted'\n", serde_json::to_string(path).unwrap()))
        .collect();
    let original = format!("# user config\n{trust}[mcp_servers.user_only]\ncommand = 'unchanged'\n");
    std::fs::write(&user, &original).unwrap();

    let sources = config::engine_source_infos("codex", Some(&work_arg));
    assert_eq!(sources.len(), 2);
    assert!(sources.iter().all(|source| source.creatable && source.crud_reason_code.is_none()));

    let app = desktop(&home.path, &[&work]);
    let view = tauri::WebviewWindowBuilder::new(&app, "mcp", Default::default()).build().unwrap();
    let created = invoke(&view, "mcp_create_entry", json!({
        "source": "codex_project", "workspace": &work_arg,
        "entry": http("project_only", "project", false),
    })).unwrap();
    assert_eq!(created["id"], "codex_project:project_only");
    assert_eq!(created["workspaceFile"], true);
    assert_eq!(created["updatable"], true);
    assert_eq!(created["deletable"], true);
    assert!(config.is_file());
    check_codex_project_cli(&home.path, &work, Some("http://127.0.0.1:1/project"));

    let mut read = json!({"workspace": &work_arg, "entryId": created["id"], "version": created["version"]});
    let consent = invoke(&view, "mcp_get_raw_entry", read.clone()).unwrap_err();
    assert_eq!(consent["code"], "consent_required");
    read["confirmedPath"] = consent["message"].clone();
    let body = invoke(&view, "mcp_get_raw_entry", read).unwrap();
    assert_eq!(body["url"], "http://127.0.0.1:1/project");

    let updated = invoke(&view, "mcp_update_entry", json!({
        "workspace": &work_arg, "entryId": created["id"], "version": created["version"],
        "entry": local("project_only", true),
    })).unwrap();
    assert_eq!(updated["transport"], "stdio");
    assert_eq!(updated["enabled"], false);
    let doc = std::fs::read_to_string(&config).unwrap().parse::<DocumentMut>().unwrap();
    assert_eq!(doc["mcp_servers"]["project_only"]["command"].as_str(), Some("node"));
    check_codex_project_cli(&home.path, &work, Some("node"));
    invoke(&view, "mcp_delete_entry", json!({
        "workspace": &work_arg, "entryId": updated["id"], "version": updated["version"],
    })).unwrap();
    assert!(config::read_codex_toml(&config, "codex_project").unwrap().is_empty());
    assert_eq!(std::fs::read_to_string(&user).unwrap(), original);
    check_codex_project_cli(&home.path, &work, None);
}

#[test]
fn codex_same_name_transport_conflicts_leave_both_files_untouched() {
    let _guard = crate::paths::HOME_ENV_LOCK.lock();
    let home = TestHome::new();
    let work = home.path.join("workspace");
    let work_arg = workspace(&work);
    let project = work.join(".codex").join("config.toml");
    let user = home.path.join("config.toml");
    let original_user = "[mcp_servers.shared]\ncommand = 'user-command'\n";
    std::fs::write(&user, original_user).unwrap();
    let incompatible = http("shared", "remote", false);
    let failed_create = create(SOURCE_CODEX_PROJECT, &incompatible, Some(&work_arg)).unwrap_err();
    assert_eq!(failed_create.message, "codex_scope_transport");
    assert!(!project.exists());

    let entry = create(SOURCE_CODEX_PROJECT, &local("shared", false), Some(&work_arg)).unwrap();
    let original_project = std::fs::read(&project).unwrap();
    for error in [
        update(&entry.id, &incompatible, &entry.version, Some(&work_arg)).unwrap_err(),
        update("codex_user:shared", &incompatible, &hash(&user), Some(&work_arg)).unwrap_err(),
    ] {
        assert_eq!(error.code, "readonly");
        assert_eq!(error.message, "codex_scope_transport");
    }
    assert_eq!(std::fs::read_to_string(&user).unwrap(), original_user);
    assert_eq!(std::fs::read(&project).unwrap(), original_project);
}

#[test]
fn omp_native_crud_keeps_entries_and_overrides_in_their_files() {
    let _guard = crate::paths::HOME_ENV_LOCK.lock();
    let mut home = TestHome::new();
    let agent = home.path.join("agent");
    home.set("PI_CODING_AGENT_DIR", Some(agent.as_os_str()));
    home.set("OMP_CODING_AGENT_DIR", None);
    home.set("OMP_PROFILE", None);
    home.set("PI_PROFILE", None);
    std::fs::create_dir(&agent).unwrap();
    let user = agent.join("mcp.json");
    let user_original = json!({
        "mcpServers": { "sibling": { "type": "stdio", "command": "other" } },
        "disabledServers": ["project_only"], "enabledServers": ["other_entry"],
        "extra": {"keep": true},
    });
    std::fs::write(&user, user_original.to_string()).unwrap();
    let work = home.path.join("workspace");
    let work_arg = workspace(&work);
    let project = work.join(".omp").join("mcp.json");
    let app = desktop(&home.path, &[&work]);
    let view = tauri::WebviewWindowBuilder::new(&app, "mcp", Default::default()).build().unwrap();

    let infos = sources::engine_source_infos("omp", Some(&work_arg));
    assert_eq!(infos.len(), 2);
    assert!(infos.iter().all(|info| info.creatable && info.updatable && info.deletable));
    let mut remote = http("user_only", "omp-user", false);
    remote.transport = "sse".to_owned();
    let created = invoke(&view, "mcp_create_entry", json!({"source": "omp_user", "entry": remote})).unwrap();
    assert_eq!(raw_json(&user)["mcpServers"]["user_only"]["type"], "sse");
    let user_before_project = std::fs::read(&user).unwrap();
    let mut project_input = local("project_only", true);
    project_input.cwd = work_arg.clone();
    let project_entry = invoke(&view, "mcp_create_entry", json!({
        "source": "omp_project", "workspace": &work_arg, "entry": project_input,
    })).unwrap();
    assert_eq!(project_entry["enabled"], false);
    assert_eq!(project_entry["writable"], false);
    assert_eq!(project_entry["updatable"], true);
    assert_eq!(raw_json(&project)["mcpServers"]["project_only"]["cwd"], work_arg);
    assert_eq!(std::fs::read(&user).unwrap(), user_before_project);
    check_omp_native_loader(&home.path, &agent, &work);

    let mut read = json!({"entryId": created["id"], "version": created["version"]});
    let consent = invoke(&view, "mcp_get_raw_entry", read.clone()).unwrap_err();
    assert_eq!(consent["code"], "consent_required");
    read["confirmedPath"] = consent["message"].clone();
    assert_eq!(invoke(&view, "mcp_get_raw_entry", read).unwrap()["transport"], "sse");
    let updated = invoke(&view, "mcp_update_entry", json!({
        "entryId": created["id"], "version": created["version"], "entry": local("user_only", true),
    })).unwrap();
    let written = raw_json(&user);
    assert_eq!(written["mcpServers"]["user_only"]["type"], "stdio");
    assert_eq!(written["mcpServers"]["user_only"]["enabled"], false);
    assert!(written["mcpServers"]["user_only"].get("url").is_none());
    invoke(&view, "mcp_delete_entry", json!({"entryId": updated["id"], "version": updated["version"]})).unwrap();
    assert_eq!(raw_json(&user), user_original);
    assert_eq!(raw_json(&project)["mcpServers"]["project_only"]["cwd"], work_arg);
}

#[test]
fn omp_uses_the_active_profile_instead_of_the_default_agent_directory() {
    let _guard = crate::paths::HOME_ENV_LOCK.lock();
    let mut home = TestHome::new();
    let root = home.path.clone();
    let default_agent = root.join("default-agent");
    home.set("HOME", Some(root.as_os_str()));
    home.set("PI_CONFIG_DIR", Some(OsStr::new("omp-config")));
    home.set("PI_CODING_AGENT_DIR", Some(default_agent.as_os_str()));
    home.set("PI_PROFILE", Some(OsStr::new("legacy-profile")));
    home.set("OMP_PROFILE", Some(OsStr::new("team-1")));
    let expected = root.join("omp-config").join("profiles").join("team-1").join("agent").join("mcp.json");
    let entry = create(SOURCE_OMP_USER, &local("example", false), None).unwrap();
    assert_eq!(Path::new(&entry.path), expected);
    assert!(!default_agent.exists());
    home.set("OMP_PROFILE", Some(OsStr::new("default")));
    assert_eq!(sources::candidate_paths(SOURCE_OMP_USER, None), [default_agent.join("mcp.json")]);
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
        if directory != ".claude" {
            let (source, name) = entry_id.split_once(':').unwrap();
            let input = local(name, true);
            for error in [
                create(source, &input, Some(&work_arg)).unwrap_err(),
                update(entry_id, &input, &version, Some(&work_arg)).unwrap_err(),
                delete(entry_id, &version, Some(&work_arg)).unwrap_err(),
            ] {
                assert_eq!(error.code, "readonly");
                assert_eq!(error.message, "unsafe_workspace_file");
            }
            assert_eq!(std::fs::read_to_string(&target).unwrap(), original);
        }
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
