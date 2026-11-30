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
        "omp_user",
        "grok_user",
        "grok_project",
        "codex_project",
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

#[path = "scoped_regression.rs"]
mod scoped;
