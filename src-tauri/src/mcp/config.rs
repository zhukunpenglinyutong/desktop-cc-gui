//! MCP 配置来源的读取、脱敏与安全写入。
//!
//! 来源与作用域对齐两个 CLI 的原生文件：
//! - Claude `~/.claude.json` 顶层 `mcpServers`（user）与
//!   `projects.<workspace>.mcpServers`（local）——都只读；
//! - Claude 工作区 `.mcp.json`（project）——经 `.claude/settings.local.json`
//!   的 `enabledMcpjsonServers` / `disabledMcpjsonServers` 启停；
//! - Codex `$CODEX_HOME/config.toml` 与工作区 `.codex/config.toml` 的
//!   `[mcp_servers.<name>] enabled`——直接改字段。
//!
//! 写入端不重建整份文件：TOML 走 toml_edit（保留注释与无关字段），JSON
//! 走 serde_json 的 preserve_order（保留键序），再经 `settings::atomic_write`
//! 原子替换。所有写入先做内容哈希比对，外部修改后拒绝覆盖。

mod claude;
mod codex;
mod redaction;
mod version;

pub(super) use claude::{claude_workspace_path, validate_claude_project_approvals};
use claude::{
    parse_claude_servers, project_entry, read_approval_lists, set_claude_disabled_in,
    set_claude_project_enabled,
};
pub(crate) use claude::{read_claude_json, read_claude_project, workspace_key};
pub(super) use codex::codex_http_headers;
pub(crate) use codex::read_codex_toml;
use codex::set_codex_enabled_in;
pub(super) use redaction::redact_url;
pub(crate) use version::{file_hash, json_entry_version, toml_entry_version};

use super::probe::ProbeTarget;
use super::sources::{
    probe_target_from_json, probe_target_from_toml, source_spec, CLAUDE_FIELDS, CODEX_FIELDS,
    SOURCE_CLAUDE_LOCAL, SOURCE_CLAUDE_PROJECT, SOURCE_CLAUDE_USER, SOURCE_CODEX_PROJECT,
    SOURCE_CODEX_USER,
};
use super::write_target::project_toggle_file;
use super::{parse_json, McpConfigEntry, McpConfigSection, McpError, McpSourceError, WRITE_LOCK};
use serde_json::Value;
use std::path::{Path, PathBuf};
use toml_edit::DocumentMut;

fn read_bytes(path: &Path) -> Result<Vec<u8>, McpError> {
    std::fs::read(path).map_err(|error| McpError::from_io(error, path))
}

pub(crate) fn read_text(path: &Path) -> Result<String, McpError> {
    let bytes = read_bytes(path)?;
    String::from_utf8(bytes)
        .map_err(|error| McpError::format(format!("{}: invalid UTF-8: {error}", path.display())))
}

/// 用户级 Claude 配置：`CLAUDE_CONFIG_DIR` 覆盖默认目录，包括首次创建。
pub(crate) fn claude_user_config_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|value| !value.is_empty()) {
        return PathBuf::from(dir).join(".claude.json");
    }
    crate::paths::home_dir().join(".claude.json")
}

pub(crate) fn codex_user_config_path() -> PathBuf {
    crate::engine::codex_home().join("config.toml")
}

pub(crate) fn claude_project_config_path(workspace: &Path) -> PathBuf {
    workspace.join(".mcp.json")
}
pub(super) fn claude_project_settings_path(workspace: &Path) -> PathBuf {
    workspace.join(".claude").join("settings.local.json")
}
pub(crate) fn codex_project_config_path(workspace: &Path) -> PathBuf {
    workspace.join(".codex").join("config.toml")
}

// ===== 读取与解析 =====

/// Claude / Codex 的来源文件清单（含尚未创建的首选路径）。
pub(super) fn engine_source_infos(
    engine: &str,
    workspace: Option<&str>,
) -> Vec<super::McpSourceInfo> {
    let info = |source: &str, path: PathBuf| super::crud::source_info(source, &path, workspace);
    match engine {
        "claude" => {
            let user_path = claude_user_config_path();
            let mut sources = vec![
                info(SOURCE_CLAUDE_USER, user_path.clone()),
                info(SOURCE_CLAUDE_LOCAL, user_path),
            ];
            if let Some(workspace) = workspace {
                sources.push(info(
                    SOURCE_CLAUDE_PROJECT,
                    claude_project_config_path(Path::new(workspace)),
                ));
            }
            sources
        }
        "codex" => {
            let mut sources = vec![info(SOURCE_CODEX_USER, codex_user_config_path())];
            if let Some(workspace) = workspace {
                sources.push(info(
                    SOURCE_CODEX_PROJECT,
                    codex_project_config_path(Path::new(workspace)),
                ));
            }
            sources
        }
        _ => Vec::new(),
    }
}

/// 连接检测用：重新读配置取原始条目（未脱敏，只在本后端使用）。
pub(super) fn probe_target(
    source: &str,
    name: &str,
    workspace: Option<&str>,
    // 连接检测需包含 Codex 的环境变量请求头，按需启动使用静态定义。
    env_headers: bool,
) -> Result<ProbeTarget, McpError> {
    let missing = || McpError::not_found(format!("配置文件中不存在 MCP 服务「{name}」"));
    match source {
        SOURCE_CLAUDE_USER | SOURCE_CLAUDE_LOCAL => {
            let path = claude_user_config_path();
            let raw = read_text(&path)?;
            let root = parse_json(&raw, &path.to_string_lossy())?;
            let servers = if source == SOURCE_CLAUDE_USER {
                root.get("mcpServers")
            } else {
                let workspace = require_workspace(workspace)?;
                root.get("projects")
                    .and_then(Value::as_object)
                    .and_then(|projects| project_entry(projects, workspace))
                    .and_then(|entry| entry.get("mcpServers"))
            };
            let object = servers
                .and_then(Value::as_object)
                .and_then(|servers| servers.get(name))
                .and_then(Value::as_object)
                .ok_or_else(missing)?;
            Ok(probe_target_from_json(object, false, CLAUDE_FIELDS))
        }
        SOURCE_CLAUDE_PROJECT => {
            let workspace = require_workspace(workspace)?;
            let path = claude_project_config_path(Path::new(workspace));
            let raw = read_text(&path)?;
            let root = parse_json(&raw, &path.to_string_lossy())?;
            let object = root
                .get("mcpServers")
                .and_then(Value::as_object)
                .and_then(|servers| servers.get(name))
                .and_then(Value::as_object)
                .ok_or_else(missing)?;
            Ok(probe_target_from_json(object, false, CLAUDE_FIELDS))
        }
        SOURCE_CODEX_USER | SOURCE_CODEX_PROJECT => {
            let path = if source == SOURCE_CODEX_USER {
                codex_user_config_path()
            } else {
                let workspace = require_workspace(workspace)?;
                codex_project_config_path(Path::new(workspace))
            };
            let raw = read_text(&path)?;
            let document = raw.parse::<DocumentMut>().map_err(|error| {
                McpError::format(format!("{}: invalid TOML: {error}", path.display()))
            })?;
            let table = document
                .get("mcp_servers")
                .and_then(|item| item.as_table_like())
                .and_then(|servers| servers.get(name))
                .and_then(|item| item.as_table_like())
                .ok_or_else(missing)?;
            let mut target = probe_target_from_toml(table, CODEX_FIELDS);
            if env_headers {
                target.headers = codex_http_headers(table);
            }
            Ok(target)
        }
        _ => super::sources::probe_target(source, name, workspace),
    }
}

pub(crate) fn read_config_entries(workspace: Option<&str>) -> McpConfigSection {
    let mut section = McpConfigSection {
        entries: Vec::new(),
        errors: Vec::new(),
    };

    let claude_user_path = claude_user_config_path();
    if claude_user_path.is_file() {
        match read_claude_json(&claude_user_path, workspace) {
            Ok(mut entries) => section.entries.append(&mut entries),
            Err(error) => section.errors.push(McpSourceError {
                source: SOURCE_CLAUDE_USER.to_string(),
                path: claude_user_path.to_string_lossy().into_owned(),
                message: error.message,
            }),
        }
    }

    if let Some(workspace) = workspace {
        let workspace_path = PathBuf::from(workspace);
        let project_path = claude_project_config_path(&workspace_path);
        if project_path.is_file() {
            match read_claude_project(&workspace_path) {
                Ok(mut entries) => section.entries.append(&mut entries),
                Err(error) => section.errors.push(McpSourceError {
                    source: SOURCE_CLAUDE_PROJECT.to_string(),
                    path: project_path.to_string_lossy().into_owned(),
                    message: error.message,
                }),
            }
        }
    }

    let codex_user_path = codex_user_config_path();
    if codex_user_path.is_file() {
        match read_codex_toml(&codex_user_path, SOURCE_CODEX_USER) {
            Ok(mut entries) => section.entries.append(&mut entries),
            Err(error) => section.errors.push(McpSourceError {
                source: SOURCE_CODEX_USER.to_string(),
                path: codex_user_path.to_string_lossy().into_owned(),
                message: error.message,
            }),
        }
    }

    if let Some(workspace) = workspace {
        let project_path = codex_project_config_path(Path::new(workspace));
        if project_path.is_file() {
            match read_codex_toml(&project_path, SOURCE_CODEX_PROJECT) {
                Ok(mut entries) => section.entries.append(&mut entries),
                Err(error) => section.errors.push(McpSourceError {
                    source: SOURCE_CODEX_PROJECT.to_string(),
                    path: project_path.to_string_lossy().into_owned(),
                    message: error.message,
                }),
            }
        }
    }

    section
}

pub(super) fn object_keys(value: Option<&Value>) -> Vec<String> {
    let mut keys: Vec<String> = value
        .and_then(Value::as_object)
        .map(|object| object.keys().cloned().collect())
        .unwrap_or_default();
    keys.sort();
    keys
}

// ===== 写入 =====

pub(super) fn write_enabled(
    entry_id: &str,
    enabled: bool,
    expected_version: &str,
    workspace: Option<&str>,
) -> Result<McpConfigEntry, McpError> {
    let (source, name) = entry_id
        .split_once(':')
        .ok_or_else(|| McpError::invalid("invalid MCP entry id"))?;
    let spec = source_spec(source).ok_or_else(|| McpError::invalid("unknown MCP source"))?;
    if !spec.writable {
        return Err(McpError::new(
            "readonly",
            spec.readonly_reason
                .or(spec.readonly_reason_code)
                .unwrap_or("this MCP source is read-only"),
        ));
    }
    let name = super::sources::entry_name_for_source(source, name);
    if name.trim().is_empty() {
        return Err(McpError::invalid("MCP server name must not be empty"));
    }

    // 新引擎来源由 sources::write_enabled 自己拿 WRITE_LOCK；这把锁不可重入，
    // 先拿再转交会让 grok / opencode / omp 的开关永远卡住。
    if !matches!(
        source,
        SOURCE_CODEX_USER
            | SOURCE_CODEX_PROJECT
            | SOURCE_CLAUDE_PROJECT
            | SOURCE_CLAUDE_USER
            | SOURCE_CLAUDE_LOCAL
    ) {
        return super::sources::write_enabled(source, name, enabled, expected_version, workspace);
    }
    let _guard = WRITE_LOCK.lock();
    match source {
        SOURCE_CODEX_USER => {
            let path = codex_user_config_path();
            set_codex_enabled_in(&path, name, enabled, expected_version, false)?;
            reread_entry(&path, source, name, None)
        }
        SOURCE_CODEX_PROJECT => {
            let workspace = Path::new(require_workspace(workspace)?);
            let path = project_toggle_file(source, workspace)?;
            set_codex_enabled_in(&path, name, enabled, expected_version, true)?;
            reread_entry(&path, source, name, Some(workspace))
        }
        SOURCE_CLAUDE_PROJECT => {
            let workspace = require_workspace(workspace)?;
            let workspace_path = Path::new(workspace);
            let config_path = claude_project_config_path(workspace_path);
            let settings_path = project_toggle_file(source, workspace_path)?;
            set_claude_project_enabled(
                &config_path,
                &settings_path,
                name,
                enabled,
                expected_version,
            )?;
            reread_entry(&config_path, source, name, Some(workspace_path))
        }
        SOURCE_CLAUDE_USER | SOURCE_CLAUDE_LOCAL => {
            let workspace = require_workspace(workspace)?;
            let path = claude_user_config_path();
            set_claude_disabled_in(&path, workspace, name, enabled, expected_version)?;
            reread_entry(&path, source, name, Some(Path::new(workspace)))
        }
        _ => unreachable!("new-engine sources returned above"),
    }
}

fn require_workspace(workspace: Option<&str>) -> Result<&str, McpError> {
    workspace
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| McpError::invalid("a workspace is required for project-scoped MCP config"))
}

fn reread_entry(
    config_path: &Path,
    source: &str,
    name: &str,
    workspace: Option<&Path>,
) -> Result<McpConfigEntry, McpError> {
    let entries = if config_path
        .extension()
        .map(|ext| ext.eq_ignore_ascii_case("toml"))
        .unwrap_or(false)
    {
        read_codex_toml(config_path, source)?
    } else if matches!(source, SOURCE_CLAUDE_USER | SOURCE_CLAUDE_LOCAL) {
        // `.claude.json`：写入的是项目停用列表，回读 user + local 两个作用域。
        read_claude_json(config_path, workspace.and_then(|path| path.to_str()))?
    } else {
        let raw = read_text(config_path)?;
        let version = file_hash(raw.as_bytes());
        let root = parse_json(&raw, &config_path.to_string_lossy())?;
        if root
            .get("mcpServers")
            .and_then(Value::as_object)
            .map(|servers| servers.contains_key(name))
            .unwrap_or(false)
        {
            let settings_path = config_path
                .parent()
                .map(|workspace| workspace.join(".claude").join("settings.local.json"));
            let settings = settings_path
                .as_deref()
                .map(read_approval_lists)
                .transpose()?
                .unwrap_or_default();
            parse_claude_servers(
                root.get("mcpServers"),
                config_path,
                source,
                &version,
                &settings,
                &[],
                true,
            )?
        } else {
            Vec::new()
        }
    };
    entries
        .into_iter()
        .find(|entry| entry.name == name && entry.source == source)
        .ok_or_else(|| McpError::not_found(format!("MCP server \"{name}\" not found after write")))
}

#[cfg(test)]
mod tests;
