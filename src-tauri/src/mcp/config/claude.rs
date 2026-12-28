use super::{
    claude_project_config_path, claude_project_settings_path, claude_user_config_path, file_hash,
    json_entry_version, object_keys, parse_json, read_text, redact_url, source_spec,
    McpConfigEntry, McpError, SOURCE_CLAUDE_LOCAL, SOURCE_CLAUDE_PROJECT, SOURCE_CLAUDE_USER,
};
use crate::mcp::sources::{SourceSpec, REASON_NEEDS_WORKSPACE};
use serde_json::{Map, Value};
use std::path::Path;

/// `~/.claude.json`：顶层 user 服务 + 当前工作区 local 服务。停用状态来自
/// `projects[<workspace>].disabledMcpServers`（Claude Code TUI 的「停用（本项目）」
/// 就是写这个键，已用 `claude mcp list` 对拍：列表里显示 ⊘ Disabled）。
pub(crate) fn read_claude_json(
    path: &Path,
    workspace: Option<&str>,
) -> Result<Vec<McpConfigEntry>, McpError> {
    let raw = read_text(path)?;
    let version = file_hash(raw.as_bytes());
    let root = parse_json(&raw, &path.to_string_lossy())?;
    let project = workspace.and_then(|workspace| {
        root.get("projects")
            .and_then(Value::as_object)
            .and_then(|projects| project_entry(projects, workspace))
    });
    let project_disabled =
        disabled_names(project.and_then(|entry| entry.get("disabledMcpServers")));
    let mut entries = parse_claude_servers(
        root.get("mcpServers"),
        path,
        SOURCE_CLAUDE_USER,
        &version,
        &[],
        &project_disabled,
        workspace.is_some(),
    )?;
    // local 作用域：projects[<workspace>].mcpServers，只属于当前工作区。
    if let Some(entry) = project {
        let mut local = parse_claude_servers(
            entry.get("mcpServers"),
            path,
            SOURCE_CLAUDE_LOCAL,
            &version,
            &[],
            &project_disabled,
            true,
        )?;
        entries.append(&mut local);
    }
    Ok(entries)
}

/// 项目键可能是规范化路径（Claude Code 用 realpath 作键）：先按原样查，
/// 再试 canonicalize，避免符号链接路径读不到 local 配置。
pub(super) fn project_entry<'a>(
    projects: &'a Map<String, Value>,
    workspace: &str,
) -> Option<&'a Value> {
    workspace_key(projects, workspace).and_then(|key| projects.get(&key))
}

fn disabled_names(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// 工作区 `.mcp.json`：project 服务，启用状态来自 `.claude/settings.local.json`
/// 的审批列表与 `.claude.json` 的项目停用列表。
pub(crate) fn read_claude_project(workspace: &Path) -> Result<Vec<McpConfigEntry>, McpError> {
    let path = claude_project_config_path(workspace);
    let raw = read_text(&path)?;
    let version = file_hash(raw.as_bytes());
    let root = parse_json(&raw, &path.to_string_lossy())?;
    let settings_path = claude_project_settings_path(workspace);
    let settings = read_approval_lists(&settings_path)?;
    let disabled = read_project_disabled(&claude_user_config_path(), workspace);
    parse_claude_servers(
        root.get("mcpServers"),
        &path,
        SOURCE_CLAUDE_PROJECT,
        &version,
        &settings,
        &disabled,
        true,
    )
}

/// `.claude.json` 里该工作区的 `disabledMcpServers`（读不到就是空列表）。
fn read_project_disabled(claude_json_path: &Path, workspace: &Path) -> Vec<String> {
    let Some(workspace) = workspace.to_str() else {
        return Vec::new();
    };
    let Ok(raw) = read_text(claude_json_path) else {
        return Vec::new();
    };
    let Ok(root) = parse_json(&raw, &claude_json_path.to_string_lossy()) else {
        return Vec::new();
    };
    root.get("projects")
        .and_then(Value::as_object)
        .and_then(|projects| project_entry(projects, workspace))
        .map(|entry| disabled_names(entry.get("disabledMcpServers")))
        .unwrap_or_default()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn parse_claude_servers(
    servers: Option<&Value>,
    path: &Path,
    source: &str,
    version: &str,
    approval: &[Value],
    project_disabled: &[String],
    has_workspace: bool,
) -> Result<Vec<McpConfigEntry>, McpError> {
    let spec = source_spec(source).ok_or_else(|| McpError::internal("unknown MCP source"))?;
    let mut entries = Vec::new();
    let Some(Value::Object(servers)) = servers else {
        // 缺失或非对象：没有可展示条目，也不算文件损坏（其它键仍可用）。
        return Ok(entries);
    };
    let disabled_list = approval.get(1);
    let listed = |list: Option<&Value>, name: &str| {
        list.and_then(Value::as_array)
            .map(|items| items.iter().any(|item| item.as_str() == Some(name)))
            .unwrap_or(false)
    };
    for (name, raw_spec) in servers {
        if name.trim().is_empty() {
            continue;
        }
        let Some(spec_object) = raw_spec.as_object() else {
            continue;
        };
        // 停用列表优先；未登记的服务保持 Claude Code 的项目服务默认（可用），
        // `enableAllProjectMcpServers` 与显式启用列表都不改变这一点。项目键里的
        // `disabledMcpServers` 对任何作用域都生效（TUI 的「停用（本项目）」）。
        let enabled = if project_disabled.iter().any(|item| item == name) {
            false
        } else if source == SOURCE_CLAUDE_PROJECT {
            !listed(disabled_list, name)
        } else {
            true
        };
        let mut entry = build_entry(&spec, name, path, version, enabled, spec_object);
        // 用户 / local 作用域的启停写按项目存的列表：没有工作区就没有写入位置。
        if matches!(source, SOURCE_CLAUDE_USER | SOURCE_CLAUDE_LOCAL) && !has_workspace {
            entry.writable = false;
            entry.readonly_reason_code = Some(REASON_NEEDS_WORKSPACE.to_string());
        }
        entries.push(entry);
    }
    Ok(entries)
}

fn build_entry(
    spec: &SourceSpec,
    name: &str,
    path: &Path,
    version: &str,
    enabled: bool,
    spec_object: &Map<String, Value>,
) -> McpConfigEntry {
    let transport = spec_object
        .get("type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let command = spec_object
        .get("command")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let url = spec_object
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(redact_url);
    let args_count = spec_object
        .get("args")
        .and_then(Value::as_array)
        .map(|items| items.len())
        .unwrap_or(0);
    let env_keys = object_keys(spec_object.get("env"));
    let header_keys = object_keys(spec_object.get("headers"));
    McpConfigEntry {
        id: format!("{}:{}", spec.id, name),
        engine: spec.engine.to_string(),
        name: name.to_string(),
        source: spec.id.to_string(),
        scope: spec.scope.to_string(),
        workspace_file: crate::mcp::source_in_workspace(spec.id),
        path: path.to_string_lossy().into_owned(),
        format: "json".to_string(),
        enabled,
        transport,
        command,
        args_count,
        url,
        env_keys,
        header_keys,
        writable: spec.writable,
        readonly_reason: spec.readonly_reason.map(str::to_string),
        readonly_reason_code: spec.readonly_reason_code.map(str::to_string),
        version: version.to_string(),
        entry_version: json_entry_version(spec_object),
        launch_mode: crate::mcp::launch::EAGER.to_string(),
        launch_mode_unsupported: None,
        ..McpConfigEntry::default()
    }
}

/// 读取 Claude 项目设置里的三个审批字段，返回 `[enabled, disabled, enableAll]`。
pub(super) fn read_approval_lists(path: &Path) -> Result<Vec<Value>, McpError> {
    if !path.is_file() {
        return Ok(vec![Value::Null, Value::Null, Value::Bool(false)]);
    }
    let raw = read_text(path)?;
    let root = parse_json(&raw, &path.to_string_lossy())?;
    Ok(vec![
        root.get("enabledMcpjsonServers")
            .cloned()
            .unwrap_or(Value::Null),
        root.get("disabledMcpjsonServers")
            .cloned()
            .unwrap_or(Value::Null),
        root.get("enableAllProjectMcpServers")
            .cloned()
            .unwrap_or(Value::Bool(false)),
    ])
}

pub(in crate::mcp) fn validate_claude_project_approvals(workspace: &Path) -> Result<(), McpError> {
    read_approval_lists(&claude_project_settings_path(workspace)).map(|_| ())
}

/// Claude 用户 / local 作用域的启停：写 `~/.claude.json` 里该项目的
/// `disabledMcpServers` 列表（与 Claude Code TUI 的「停用（本项目）」同一把开关；
/// 已用 `claude mcp list` 对拍：列表里显示 µDisable）。服务定义本身不动；
/// 项目记录不存在时不新建（用户可能从未在该目录启动过 CLI）。
pub(super) fn set_claude_disabled_in(
    path: &Path,
    workspace: &str,
    name: &str,
    enabled: bool,
    expected_version: &str,
) -> Result<(), McpError> {
    let raw = read_text(path)?;
    let current = file_hash(raw.as_bytes());
    if !expected_version.is_empty() && current != expected_version {
        return Err(McpError::conflict("配置文件已被外部修改，请刷新后重试"));
    }
    let mut root = parse_json(&raw, &path.to_string_lossy())?;
    let exists = root
        .get("mcpServers")
        .and_then(Value::as_object)
        .map(|servers| servers.contains_key(name))
        .unwrap_or(false)
        || root
            .get("projects")
            .and_then(Value::as_object)
            .and_then(|projects| project_entry(projects, workspace))
            .and_then(|entry| entry.get("mcpServers"))
            .and_then(Value::as_object)
            .map(|servers| servers.contains_key(name))
            .unwrap_or(false);
    if !exists {
        return Err(McpError::not_found(format!(
            "配置文件中不存在 MCP 服务「{name}」"
        )));
    }
    let projects = root
        .get_mut("projects")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| McpError::not_found("配置文件中没有这个项目的记录，未做修改"))?;
    let key = workspace_key(projects, workspace)
        .ok_or_else(|| McpError::not_found("配置文件中没有这个项目的记录，未做修改"))?;
    let project = projects
        .get_mut(&key)
        .and_then(Value::as_object_mut)
        .ok_or_else(|| McpError::format("projects 条目不是对象，未做修改"))?;
    let mut disabled = match project.get("disabledMcpServers") {
        None => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        Some(_) => return Err(McpError::format("disabledMcpServers 不是数组，未做修改")),
    };
    disabled.retain(|item| item != name);
    if !enabled {
        disabled.push(name.to_string());
    }
    if disabled.is_empty() {
        project.remove("disabledMcpServers");
    } else {
        project.insert(
            "disabledMcpServers".to_string(),
            Value::Array(disabled.into_iter().map(Value::String).collect()),
        );
    }
    let mut text = serde_json::to_string_pretty(&root)
        .map_err(|error| McpError::internal(error.to_string()))?;
    text.push('\n');
    crate::settings::atomic_write(path, &text).map_err(McpError::internal)
}

/// 找出 `projects` 里对应 `workspace` 的那个键（返回文件里的原样键，写回时不改名）。
/// 两边写法不同：Claude Code 在 Windows 上存 `S:/a/b`，本应用传来的工作区经
/// `ensure_allowed` 规范化后是 `\\?\S:\a\b`。比较前统一去掉 `\\?\` 前缀、分隔符
/// 换成 `/`、去尾部分隔符，Windows 上再忽略大小写；仍对不上时用 canonicalize
/// 兜底（符号链接）。
pub(crate) fn workspace_key(projects: &Map<String, Value>, workspace: &str) -> Option<String> {
    if projects.contains_key(workspace) {
        return Some(workspace.to_string());
    }
    let find = |target: &str| {
        let wanted = comparable_path(target);
        projects
            .keys()
            .find(|key| comparable_path(key) == wanted)
            .cloned()
    };
    find(workspace).or_else(|| {
        let canonical = std::fs::canonicalize(workspace).ok()?;
        find(&canonical.to_string_lossy())
    })
}

/// 只用于比较的路径形式：不落盘、不回写。
fn comparable_path(path: &str) -> String {
    let normalized = claude_workspace_path(path);
    let trimmed = normalized.trim_end_matches('/');
    let trimmed = if trimmed.is_empty() {
        normalized.as_str()
    } else {
        trimmed
    };
    if cfg!(windows) {
        trimmed.to_lowercase()
    } else {
        trimmed.to_string()
    }
}

pub(in crate::mcp) fn claude_workspace_path(path: &str) -> String {
    let path = path
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .unwrap_or_else(|| path.strip_prefix(r"\\?\").unwrap_or(path).to_string());
    path.replace('\\', "/")
}

/// Claude 项目级：服务定义留在 `.mcp.json`，启停写入
/// `.claude/settings.local.json` 的 enabled/disabled 列表（个人文件，
/// 不改团队共享的 `settings.json`）。
pub(super) fn set_claude_project_enabled(
    config_path: &Path,
    settings_path: &Path,
    name: &str,
    enabled: bool,
    expected_version: &str,
) -> Result<(), McpError> {
    let raw = read_text(config_path)?;
    let current = file_hash(raw.as_bytes());
    if !expected_version.is_empty() && current != expected_version {
        return Err(McpError::conflict("配置文件已被外部修改，请刷新后重试"));
    }
    let root = parse_json(&raw, &config_path.to_string_lossy())?;
    let exists = root
        .get("mcpServers")
        .and_then(Value::as_object)
        .map(|servers| servers.contains_key(name))
        .unwrap_or(false);
    if !exists {
        return Err(McpError::not_found(format!(
            "配置文件中不存在 MCP 服务「{name}」"
        )));
    }

    let mut settings: Value = if settings_path.is_file() {
        let settings_raw = read_text(settings_path)?;
        parse_json(&settings_raw, &settings_path.to_string_lossy())?
    } else {
        Value::Object(Map::new())
    };
    let object = settings
        .as_object_mut()
        .ok_or_else(|| McpError::format("settings.local.json 根节点不是对象"))?;

    let list = |key: &str| -> Result<Vec<String>, McpError> {
        match object.get(key) {
            None => Ok(Vec::new()),
            Some(Value::Array(items)) => Ok(items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()),
            Some(_) => Err(McpError::format(format!("{key} 不是数组，未做修改"))),
        }
    };
    let mut enabled_list = list("enabledMcpjsonServers")?;
    let mut disabled_list = list("disabledMcpjsonServers")?;
    enabled_list.retain(|item| item != name);
    disabled_list.retain(|item| item != name);
    if enabled {
        enabled_list.push(name.to_string());
    } else {
        disabled_list.push(name.to_string());
    }
    let write_list = |object: &mut Map<String, Value>, key: &str, items: Vec<String>| {
        if items.is_empty() {
            object.remove(key);
        } else {
            object.insert(
                key.to_string(),
                Value::Array(items.into_iter().map(Value::String).collect()),
            );
        }
    };
    write_list(object, "enabledMcpjsonServers", enabled_list);
    write_list(object, "disabledMcpjsonServers", disabled_list);

    if let Some(parent) = settings_path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| McpError::from_io(error, parent))?;
    }
    let mut text = serde_json::to_string_pretty(&settings)
        .map_err(|error| McpError::internal(error.to_string()))?;
    text.push('\n');
    crate::settings::atomic_replace(settings_path, &text).map_err(McpError::internal)
}
