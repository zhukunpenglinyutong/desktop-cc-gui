use super::*;
use serde_json::{json, Value};
use std::ffi::{OsStr, OsString};
use std::sync::Arc;
use tauri::test::{get_ipc_response, mock_builder, mock_context, noop_assets, MockRuntime};
use tauri::Manager;
use toml_edit::{value, Array, DocumentMut};

fn invoke(
    webview: &tauri::WebviewWindow<MockRuntime>,
    operation: &str,
    request: Value,
) -> Result<Value, Value> {
    get_ipc_response(
        webview,
        tauri::webview::InvokeRequest {
            cmd: operation.into(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: if cfg!(windows) {
                "http://tauri.localhost"
            } else {
                "tauri://localhost"
            }
            .parse()
            .unwrap(),
            body: tauri::ipc::InvokeBody::Json(json!({ "request": request })),
            headers: Default::default(),
            invoke_key: tauri::test::INVOKE_KEY.into(),
        },
    )
    .map(|response| response.deserialize().unwrap())
}

struct TestHome {
    path: std::path::PathBuf,
    previous: Vec<(&'static str, Option<OsString>)>,
}

impl TestHome {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("ccgui-mcp-ipc-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        let mut home = Self {
            path,
            previous: Vec::new(),
        };
        let root = home.path.clone();
        home.set("CODEX_HOME", Some(root.as_os_str()));
        home
    }

    fn set(&mut self, key: &'static str, value: Option<&OsStr>) {
        self.previous.push((key, std::env::var_os(key)));
        if let Some(value) = value {
            std::env::set_var(key, value);
        } else {
            std::env::remove_var(key);
        }
    }
}

impl Drop for TestHome {
    fn drop(&mut self) {
        for (key, previous) in self.previous.iter().rev() {
            if let Some(previous) = previous {
                std::env::set_var(key, previous);
            } else {
                std::env::remove_var(key);
            }
        }
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn desktop(home: &Path, workspaces: &[&Path]) -> tauri::App<MockRuntime> {
    let app = mock_builder()
        .invoke_handler(tauri::generate_handler![
            crate::mcp::mcp_get_raw_entry,
            crate::mcp::mcp_create_entry,
            crate::mcp::mcp_update_entry,
            crate::mcp::mcp_delete_entry
        ])
        .build(mock_context(noop_assets()))
        .unwrap();
    let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
    for (index, path) in workspaces.iter().enumerate() {
        db.0.lock()
            .execute(
                "INSERT INTO workspaces(id, path, name) VALUES (?1, ?2, ?3)",
                rusqlite::params![
                    format!("workspace-{index}"),
                    path.to_string_lossy(),
                    "MCP test"
                ],
            )
            .unwrap();
    }
    app.manage(Arc::new(db));
    app
}

fn check_codex_cli(home: &Path, present: bool) {
    let Some(binary) = std::env::var_os("CCGUI_TEST_CODEX_BIN") else {
        return;
    };
    let output = std::process::Command::new(binary)
        .env("CODEX_HOME", home)
        .current_dir(home)
        .args(["mcp", "list", "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let servers: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    let example = servers.iter().find(|server| server["name"] == "example");
    assert_eq!(example.is_some(), present);
    if let Some(example) = example {
        assert_eq!(example["enabled"], false);
    }
    assert!(servers.iter().any(|server| server["name"] == "sibling"));
}

#[test]
fn codex_crud_through_desktop_commands() {
    let _lock = crate::paths::HOME_ENV_LOCK.lock();
    let home = TestHome::new();
    let config = home.path.join("config.toml");
    let original = "# config note\n[mcp_servers.sibling]\ncommand = 'npx'\nenabled = false\n";
    std::fs::write(&config, original).unwrap();

    let app = desktop(&home.path, &[]);
    let webview = tauri::WebviewWindowBuilder::new(&app, "mcp", Default::default())
        .build()
        .unwrap();
    let remote = json!({ "name": "example", "transport": "http", "url": "http://127.0.0.1:1/mcp", "enabled": false });
    let created = invoke(
        &webview,
        "mcp_create_entry",
        json!({ "source": "codex_user", "entry": remote }),
    )
    .unwrap();
    assert_eq!(created["enabled"], false);
    check_codex_cli(&home.path, true);

    let text = std::fs::read_to_string(&config).unwrap()
        + "bearer_token_env_var = 'EXAMPLE_TOKEN'\nenv_http_headers = { X-Team = 'EXAMPLE_TEAM' }\nstartup_timeout_sec = 9\n";
    std::fs::write(&config, &text).unwrap();
    let version = crate::mcp::config::file_hash(text.as_bytes());
    let resolved = config.canonicalize().unwrap();
    for confirmed_path in [None, Some("different/config.toml")] {
        let denied = invoke(
            &webview,
            "mcp_get_raw_entry",
            json!({ "entryId": "codex_user:example", "version": &version, "confirmedPath": confirmed_path }),
        )
        .unwrap_err();
        assert_eq!(denied["code"], "consent_required");
        assert_eq!(denied["message"], resolved.to_string_lossy().as_ref());
    }
    let raw = invoke(
        &webview,
        "mcp_get_raw_entry",
        json!({ "entryId": "codex_user:example", "version": &version, "confirmedPath": &resolved }),
    )
    .unwrap();
    assert_eq!(raw["transport"], "http");
    assert_eq!(raw["headers"], json!([]));

    let mut edit_headers = raw;
    edit_headers["headers"] = json!([{"key": "X-Client", "value": "demo"}]);
    let updated = invoke(
        &webview,
        "mcp_update_entry",
        json!({ "entryId": "codex_user:example", "version": version, "entry": edit_headers }),
    )
    .unwrap();
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(text.contains("bearer_token_env_var = 'EXAMPLE_TOKEN'"));
    assert!(text.contains("env_http_headers = { X-Team = 'EXAMPLE_TEAM' }"));
    assert!(text.contains("http_headers = { X-Client = \"demo\" }"));
    check_codex_cli(&home.path, true);

    let local = json!({ "name": "example", "transport": "stdio", "command": "npx", "args": ["", " value "], "env": [{"key":"VALUE","value":"line1\nline2 "}] });
    let updated = invoke(
        &webview,
        "mcp_update_entry",
        json!({ "entryId": "codex_user:example", "version": updated["version"], "entry": local }),
    )
    .unwrap();
    assert_eq!(updated["enabled"], false);
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(!text.contains("bearer_token_env_var"));
    assert!(!text.contains("http_headers"));
    assert!(text.contains("startup_timeout_sec = 9"));
    check_codex_cli(&home.path, true);

    let mut document: DocumentMut = text.parse().unwrap();
    let mut vars = Array::new();
    vars.push("PATH");
    document["mcp_servers"]["example"]["env_vars"] = value(vars);
    let text = document.to_string();
    std::fs::write(&config, &text).unwrap();
    let version = crate::mcp::config::file_hash(text.as_bytes());
    let raw = invoke(
        &webview,
        "mcp_get_raw_entry",
        json!({ "entryId": "codex_user:example", "version": &version, "confirmedPath": &resolved }),
    )
    .unwrap();
    assert_eq!(raw["args"], json!(["", " value "]));
    assert_eq!(raw["env"][0]["value"], "line1\nline2 ");
    invoke(
        &webview,
        "mcp_update_entry",
        json!({ "entryId": "codex_user:example", "version": &version, "entry": raw }),
    )
    .unwrap();
    assert_eq!(std::fs::read_to_string(&config).unwrap(), text);
    for version in ["", "stale"] {
        let conflict = invoke(
            &webview,
            "mcp_get_raw_entry",
            json!({ "entryId": "codex_user:example", "version": version, "confirmedPath": &resolved }),
        )
        .unwrap_err();
        assert_eq!(conflict["code"], "conflict");
    }

    let updated = invoke(
        &webview,
        "mcp_update_entry",
        json!({ "entryId": "codex_user:example", "version": &version, "entry": remote }),
    )
    .unwrap();
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(!text.contains("env_vars"));
    assert!(text.contains("startup_timeout_sec = 9"));
    check_codex_cli(&home.path, true);

    let conflict = invoke(
        &webview,
        "mcp_delete_entry",
        json!({ "entryId": "codex_user:example", "version": version }),
    )
    .unwrap_err();
    assert_eq!(conflict["code"], "conflict");
    assert_eq!(std::fs::read_to_string(&config).unwrap(), text);
    invoke(
        &webview,
        "mcp_delete_entry",
        json!({ "entryId": "codex_user:example", "version": updated["version"] }),
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(&config).unwrap().trim_end(),
        original.trim_end()
    );
    check_codex_cli(&home.path, false);
}

#[test]
fn other_sources_reject_every_crud_operation() {
    let input: McpServerInput = serde_json::from_value(
        json!({ "name": "example", "transport": "stdio", "command": "npx" }),
    )
    .unwrap();
    for source in [
        "kimi_user",
        "kimi_project",
        "qoder_user",
        "qoder_cn_project",
        "codebuddy_user",
        "agy_user",
        "dsh_profile",
        "grok_user",
        "grok_project",
        "other",
    ] {
        let entry_id = format!("{source}:example");
        let info = source_info(source, Path::new("unused"), None);
        assert!(!info.creatable && !info.updatable && !info.deletable && info.crud_form.is_none());
        assert_eq!(
            create(source, &input, None).unwrap_err().code,
            "readonly"
        );
        assert_eq!(
            read_raw(&entry_id, "unused", None, None).unwrap_err().code,
            "readonly"
        );
        assert_eq!(
            update(&entry_id, &input, "unused", None).unwrap_err().code,
            "readonly"
        );
        assert_eq!(
            delete(&entry_id, "unused", None).unwrap_err().code,
            "readonly"
        );
    }
}

#[test]
fn create_initializes_codex_home_and_rejects_duplicate_without_writing() {
    let _lock = crate::paths::HOME_ENV_LOCK.lock();
    let home = TestHome::new();
    std::fs::remove_dir(&home.path).unwrap();
    let input: McpServerInput = serde_json::from_value(json!({
        "name": "example", "transport": "stdio", "command": "npx", "enabled": false,
    }))
    .unwrap();
    let entry = create(SOURCE_CODEX_USER, &input, None).unwrap();
    assert!(!entry.enabled);
    let path = home.path.join("config.toml");
    let before = std::fs::read(&path).unwrap();
    assert_eq!(
        create(SOURCE_CODEX_USER, &input, None)
            .unwrap_err()
            .code,
        "conflict"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn malformed_form_fields_are_not_silently_discarded() {
    for field in ["args = [42]", "env = { PORT = 42 }"] {
        let raw = format!("[mcp_servers.example]\ncommand = 'npx'\n{field}");
        assert!(toml_config::read(&raw, "example").is_err());
    }
}

fn stdio(name: &str, args: &[&str]) -> McpServerInput {
    serde_json::from_value(json!({ "name": name, "transport": "stdio", "command": "node", "args": args }))
        .unwrap()
}

/// Claude Code 运行时会改写 `~/.claude.json` 的其它键；只要目标条目没变，
/// 用条目版本编辑和删除就不算冲突，写入保留别处的新内容。
#[test]
fn unrelated_writes_elsewhere_do_not_block_editing_or_deleting_an_entry() {
    let _lock = crate::paths::HOME_ENV_LOCK.lock();
    let mut home = TestHome::new();
    let claude = home.path.join("claude");
    std::fs::create_dir(&claude).unwrap();
    let config = claude.join(".claude.json");
    std::fs::write(
        &config,
        r#"{"numStartups":1,"mcpServers":{"a":{"command":"node"},"b":{"command":"node"}}}"#,
    )
    .unwrap();
    home.set("CLAUDE_CONFIG_DIR", Some(claude.as_os_str()));
    let confirmed = config.canonicalize().unwrap();
    let confirmed = confirmed.to_str();
    let entry = |name: &str| {
        crate::mcp::config::read_claude_json(&config, None)
            .unwrap()
            .into_iter()
            .find(|entry| entry.name == name)
            .unwrap()
    };
    let bump = |startups: u32| {
        let mut root: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        root["numStartups"] = json!(startups);
        std::fs::write(&config, root.to_string()).unwrap();
    };
    let (a, b) = (entry("a"), entry("b"));

    bump(2);
    let stale_file = read_raw("claude_user:a", &a.version, None, confirmed).unwrap_err();
    assert_eq!(stale_file.code, "conflict");
    read_raw("claude_user:a", &a.entry_version, None, confirmed).unwrap();
    let updated = update("claude_user:a", &stdio("a", &["--edited"]), &a.entry_version, None).unwrap();
    let root: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
    assert_eq!(root["numStartups"], 2);
    assert_eq!(root["mcpServers"]["a"]["args"], json!(["--edited"]));

    bump(3);
    delete("claude_user:b", &b.entry_version, None).unwrap();
    let root: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
    assert_eq!(root["numStartups"], 3);
    assert!(root["mcpServers"].get("b").is_none());

    // 这一条本身被别处改过：仍按冲突拒绝，文件不动。
    let mut root: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
    root["mcpServers"]["a"]["command"] = json!("changed-elsewhere");
    std::fs::write(&config, root.to_string()).unwrap();
    let before = std::fs::read(&config).unwrap();
    for error in [
        update("claude_user:a", &stdio("a", &["--mine"]), &updated.entry_version, None).unwrap_err(),
        delete("claude_user:a", &updated.entry_version, None).unwrap_err(),
    ] {
        assert_eq!(error.code, "conflict");
        assert_eq!(error.message, "config_changed");
    }
    assert_eq!(std::fs::read(&config).unwrap(), before);
}

#[test]
fn codex_entry_version_ignores_other_tables_but_tracks_its_own() {
    let _lock = crate::paths::HOME_ENV_LOCK.lock();
    let home = TestHome::new();
    let config = home.path.join("config.toml");
    let version = |name: &str| {
        crate::mcp::config::read_codex_toml(&config, SOURCE_CODEX_USER)
            .unwrap()
            .into_iter()
            .find(|entry| entry.name == name)
            .unwrap()
            .entry_version
    };
    std::fs::write(&config, "[mcp_servers.a]\ncommand = 'node'\n").unwrap();
    let original = version("a");
    std::fs::write(
        &config,
        "model = 'x'\n[mcp_servers.z]\ncommand = 'other'\n[mcp_servers.a]\ncommand = 'node'\n",
    )
    .unwrap();
    assert_eq!(version("a"), original);
    update("codex_user:a", &stdio("a", &["--edited"]), &original, None).unwrap();
    let edited = version("a");
    assert_ne!(edited, original);

    std::fs::write(
        &config,
        "model = 'y'\n[mcp_servers.z]\ncommand = 'other'\n[mcp_servers.a]\ncommand = 'changed'\n",
    )
    .unwrap();
    assert_eq!(delete("codex_user:a", &edited, None).unwrap_err().message, "config_changed");
    delete("codex_user:z", &version("z"), None).unwrap();
    assert!(std::fs::read_to_string(&config).unwrap().contains("command = 'changed'"));
}

#[test]
fn claude_switch_to_stdio_drops_remote_only_keys() {
    let _lock = crate::paths::HOME_ENV_LOCK.lock();
    let home = TestHome::new();
    let workspace = home.path.to_string_lossy().into_owned();
    let manifest = home.path.join(".mcp.json");
    std::fs::write(
        &manifest,
        r#"{"mcpServers":{"web":{"type":"http","url":"http://127.0.0.1:1/x","headers":{"A":"b"},"headersHelper":"echo {}","oauth":{"clientId":"x"},"timeout":5}}}"#,
    )
    .unwrap();
    let version = crate::mcp::config::file_hash(&std::fs::read(&manifest).unwrap());
    update("claude_project:web", &stdio("web", &[]), &version, Some(&workspace)).unwrap();
    let root: Value = serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    let web = &root["mcpServers"]["web"];
    assert_eq!(web["type"], "stdio");
    assert_eq!(web["command"], "node");
    assert_eq!(web["timeout"], 5);
    for key in ["url", "headers", "headersHelper", "oauth"] {
        assert!(web.get(key).is_none(), "{key}: {web}");
    }
}

#[path = "scoped_regression.rs"]
mod scoped;
