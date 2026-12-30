use super::*;
use crate::mcp::sources::REASON_NEEDS_WORKSPACE;
use serde_json::Map;

/// 路径插进 JSON 文本前按 JSON 字符串转义：Windows 路径带 `\`，直接
/// 拼接会写出非法 JSON（invalid escape）。
fn json_key(value: &str) -> String {
    serde_json::to_string(value).expect("json string")
}

#[test]
fn claude_project_toggle_writes_personal_settings_only() {
    // read_claude_project 会经 claude_user_config_path() 读进程级 env；和
    // 其它 HOME / CLAUDE_CONFIG_DIR 测试共用一把锁，避免读到切换中的值。
    let _guard = crate::paths::HOME_ENV_LOCK.lock();
    let dir = TempDir::new("claude-project-toggle");
    let mcp = dir.path().join(".mcp.json");
    let settings = dir.path().join(".claude").join("settings.local.json");
    std::fs::write(
        &mcp,
        r#"{"mcpServers":{"alpha":{"command":"npx","env":{"TOKEN":"x"}},"beta":{"url":"https://x/mcp?key=1"}}}"#,
    )
    .unwrap();
    let version = file_hash(&std::fs::read(&mcp).unwrap());

    set_claude_project_enabled(&mcp, &settings, "alpha", false, &version).unwrap();
    let written: Value =
        serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(
        written["disabledMcpjsonServers"],
        serde_json::json!(["alpha"])
    );

    let entries = read_claude_project(dir.path()).unwrap();
    let alpha = entries.iter().find(|entry| entry.name == "alpha").unwrap();
    assert!(!alpha.enabled);
    assert_eq!(alpha.env_keys, vec!["TOKEN"]);
    assert!(alpha.writable);
    let beta = entries.iter().find(|entry| entry.name == "beta").unwrap();
    assert!(beta.enabled);
    assert_eq!(beta.url.as_deref(), Some("https://x/mcp?key=***"));

    // 再次启用：disabled 列表清空，enabled 列表补上。
    let version = file_hash(&std::fs::read(&mcp).unwrap());
    set_claude_project_enabled(&mcp, &settings, "alpha", true, &version).unwrap();
    let written: Value =
        serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    assert!(written.get("disabledMcpjsonServers").is_none());
    assert_eq!(
        written["enabledMcpjsonServers"],
        serde_json::json!(["alpha"])
    );
}

#[test]
fn claude_project_missing_server_or_conflict_refuses() {
    let dir = TempDir::new("claude-refuse");
    let mcp = dir.path().join(".mcp.json");
    let settings = dir.path().join(".claude").join("settings.local.json");
    std::fs::write(&mcp, r#"{"mcpServers":{"alpha":{"command":"npx"}}}"#).unwrap();
    let version = file_hash(&std::fs::read(&mcp).unwrap());
    let error = set_claude_project_enabled(&mcp, &settings, "ghost", false, &version).unwrap_err();
    assert_eq!(error.code, "not_found");
    assert!(!settings.exists());

    let error = set_claude_project_enabled(&mcp, &settings, "alpha", false, "stale").unwrap_err();
    assert_eq!(error.code, "conflict");
}

#[test]
fn claude_json_scopes_share_the_project_disable_list() {
    let dir = TempDir::new("claude-json");
    let path = dir.path().join(".claude.json");
    let workspace = dir.path().join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let workspace_key = workspace.to_string_lossy().into_owned();
    let workspace_json = json_key(&workspace_key);
    std::fs::write(
        &path,
        format!(
            r#"{{"mcpServers":{{"user-server":{{"command":"npx"}}}},"projects":{{{workspace_json}:{{"mcpServers":{{"local-server":{{"url":"https://x/mcp"}}}},"disabledMcpServers":["user-server"]}}}}}}"#
        ),
    )
    .unwrap();
    let entries = read_claude_json(&path, Some(&workspace_key)).unwrap();
    let user = entries
        .iter()
        .find(|entry| entry.source == SOURCE_CLAUDE_USER)
        .unwrap();
    // 用户级服务被项目停用列表关掉，且现在可以就地启停。
    assert!(!user.enabled);
    assert!(user.writable);
    let local = entries
        .iter()
        .find(|entry| entry.source == SOURCE_CLAUDE_LOCAL)
        .unwrap();
    assert_eq!(local.name, "local-server");
    assert!(local.writable);
    assert!(local.enabled);

    // 无工作区：读得到但写不了（停用列表按项目存）。
    let without = read_claude_json(&path, None).unwrap();
    assert!(!without[0].writable);
    assert_eq!(
        without[0].readonly_reason_code.as_deref(),
        Some(REASON_NEEDS_WORKSPACE)
    );
}

#[test]
fn claude_user_toggle_writes_the_project_disable_list() {
    // `write_enabled` 走 claude_user_config_path()：把 CLAUDE_CONFIG_DIR 指到
    // 临时目录，既不碰真实 ~/.claude.json，也覆盖派发 + 写入 + 回读整条链。
    let _guard = crate::paths::HOME_ENV_LOCK.lock();
    let dir = TempDir::new("claude-toggle");
    let path = dir.path().join(".claude.json");
    let workspace = dir.path().join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let workspace_key = workspace.to_string_lossy().into_owned();
    let workspace_json = json_key(&workspace_key);
    let original = format!(
        "{{\n  \"mcpServers\": {{\n    \"alpha\": {{ \"command\": \"npx\" }}\n  }},\n  \"projects\": {{\n    {workspace_json}: {{}}\n  }}\n}}\n"
    );
    std::fs::write(&path, &original).unwrap();
    std::env::set_var("CLAUDE_CONFIG_DIR", dir.path());

    // 形如 Claude Code TUI 的「停用（本项目）」：写项目键里的 disabledMcpServers。
    let entry = write_enabled(
        "claude_user:alpha",
        false,
        &file_hash(original.as_bytes()),
        Some(&workspace_key),
    )
    .unwrap();
    assert!(!entry.enabled);
    let written: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        written["projects"][&workspace_key]["disabledMcpServers"],
        serde_json::json!(["alpha"])
    );
    // 服务定义本身不动：不往条目里塞 enabled 字段。
    assert!(written["mcpServers"]["alpha"]["command"] == "npx");
    assert!(written["mcpServers"]["alpha"].get("enabled").is_none());

    // 重新启用：名字从列表里消失（空列表整键删除）。
    let entry = write_enabled(
        "claude_user:alpha",
        true,
        &file_hash(&std::fs::read(&path).unwrap()),
        Some(&workspace_key),
    )
    .unwrap();
    assert!(entry.enabled);
    let written: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert!(
        written["projects"][&workspace_key]
            .get("disabledMcpServers")
            .is_none(),
        "empty list is dropped"
    );

    std::env::remove_var("CLAUDE_CONFIG_DIR");
}

#[test]
fn claude_project_keys_match_across_windows_path_spellings() {
    // Claude Code 在 Windows 上存 `S:/a/b`；本应用的工作区经 ensure_allowed
    // 后是 `\\?\S:\a\b`。两者必须指向同一个项目键，否则启停永远报「没有这个
    // 项目的记录」。返回的是文件里的原样键，写回时不改名。
    let projects: Map<String, Value> =
        serde_json::from_str(r#"{ "S:/AIWorker/Proj": {}, "/home/u/ws": {} }"#).unwrap();
    assert_eq!(
        workspace_key(&projects, r"\\?\S:\AIWorker\Proj").as_deref(),
        Some("S:/AIWorker/Proj")
    );
    assert_eq!(
        workspace_key(&projects, r"S:\AIWorker\Proj\").as_deref(),
        Some("S:/AIWorker/Proj")
    );
    assert_eq!(
        workspace_key(&projects, "/home/u/ws/").as_deref(),
        Some("/home/u/ws")
    );
    assert!(workspace_key(&projects, r"S:\AIWorker\Other").is_none());
    assert!(project_entry(&projects, r"\\?\S:\AIWorker\Proj").is_some());
    if cfg!(windows) {
        // Windows 路径不分大小写。
        assert_eq!(
            workspace_key(&projects, r"\\?\s:\aiworker\proj").as_deref(),
            Some("S:/AIWorker/Proj")
        );
    }
}

#[test]
fn claude_user_toggle_needs_a_workspace_and_a_known_server() {
    let _guard = crate::paths::HOME_ENV_LOCK.lock();
    let dir = TempDir::new("claude-toggle-guard");
    let path = dir.path().join(".claude.json");
    let workspace = dir.path().join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let workspace_key = workspace.to_string_lossy().into_owned();
    let workspace_json = json_key(&workspace_key);
    std::fs::write(
        &path,
        r#"{"mcpServers":{"alpha":{"command":"npx"}},"projects":{}}"#,
    )
    .unwrap();
    std::env::set_var("CLAUDE_CONFIG_DIR", dir.path());

    // 没有工作区：停用列表按项目存，没有写入位置。
    let error = write_enabled("claude_user:alpha", false, "", None).unwrap_err();
    assert_eq!(error.code, "invalid_input");
    // 项目记录不存在：不新建，也不写。
    let error = write_enabled("claude_user:alpha", false, "", Some(&workspace_key)).unwrap_err();
    assert_eq!(error.code, "not_found");

    std::fs::write(
        &path,
        format!(
            r#"{{"mcpServers":{{"alpha":{{"command":"npx"}}}},"projects":{{{workspace_json}:{{}}}}}}"#
        ),
    )
    .unwrap();
    // 服务不存在：拒绝。
    let error = write_enabled(
        "claude_user:ghost",
        false,
        &file_hash(&std::fs::read(&path).unwrap()),
        Some(&workspace_key),
    )
    .unwrap_err();
    assert_eq!(error.code, "not_found");
    // 版本冲突：拒绝覆盖外部改动，文件保持原样。
    let error =
        write_enabled("claude_user:alpha", false, "stale", Some(&workspace_key)).unwrap_err();
    assert_eq!(error.code, "conflict");
    assert!(std::fs::read_to_string(&path).unwrap().contains("alpha"));

    std::env::remove_var("CLAUDE_CONFIG_DIR");
}
