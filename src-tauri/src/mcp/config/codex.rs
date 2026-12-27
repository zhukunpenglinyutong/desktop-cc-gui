use super::{
    file_hash, read_text, redact_url, source_spec, toml_entry_version, McpConfigEntry, McpError,
};
use std::path::Path;
use toml_edit::{value as toml_value, DocumentMut};

/// Codex 的 HTTP 请求头不叫 `headers`：静态值在 `http_headers`，值取自环境变量的
/// 在 `env_http_headers`（请求头名 -> 变量名），`bearer_token_env_var` 指向装
/// Bearer 令牌的变量。后两者转成 `${VAR}` 占位，沿用探测里已有的展开规则
/// （工作区文件里的条目不展开，原样发送占位）。返回按请求头名排序、去重的键值对。
pub(in crate::mcp) fn codex_http_headers(
    table: &dyn toml_edit::TableLike,
) -> Vec<(String, String)> {
    let strings = |key: &str| -> Vec<(String, String)> {
        table
            .get(key)
            .and_then(|item| item.as_table_like())
            .map(|map| {
                map.iter()
                    .filter_map(|(name, item)| {
                        item.as_str()
                            .map(|value| (name.to_string(), value.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut headers = strings("http_headers");
    for (name, var) in strings("env_http_headers") {
        headers.push((name, format!("${{{var}}}")));
    }
    if let Some(var) = table
        .get("bearer_token_env_var")
        .and_then(|item| item.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        headers.push(("Authorization".to_string(), format!("Bearer ${{{var}}}")));
    }
    headers.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
    headers.dedup_by(|a, b| a.0.eq_ignore_ascii_case(&b.0));
    headers
}

pub(crate) fn read_codex_toml(path: &Path, source: &str) -> Result<Vec<McpConfigEntry>, McpError> {
    let spec = source_spec(source).ok_or_else(|| McpError::internal("unknown MCP source"))?;
    let raw = read_text(path)?;
    let version = file_hash(raw.as_bytes());
    let document = raw
        .parse::<DocumentMut>()
        .map_err(|error| McpError::format(format!("{}: invalid TOML: {error}", path.display())))?;
    let mut entries = Vec::new();
    let Some(servers) = document
        .get("mcp_servers")
        .and_then(|item| item.as_table_like())
    else {
        return Ok(entries);
    };
    for (name, item) in servers.iter() {
        if name.trim().is_empty() {
            continue;
        }
        let Some(table) = item.as_table_like() else {
            continue;
        };
        let enabled = table
            .get("enabled")
            .and_then(|item| item.as_bool())
            .unwrap_or(true);
        let command = table
            .get("command")
            .and_then(|item| item.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        let url = table
            .get("url")
            .and_then(|item| item.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(redact_url);
        let transport = match (command.is_some(), url.is_some()) {
            (true, false) => Some("stdio".to_owned()),
            (false, true) => Some("http".to_owned()),
            _ => None,
        };
        let args_count = table
            .get("args")
            .and_then(|item| item.as_array())
            .map(|items| items.len())
            .unwrap_or(0);
        let env_keys: Vec<String> = table
            .get("env")
            .and_then(|item| item.as_table_like())
            .map(|table| table.iter().map(|(key, _)| key.to_string()).collect())
            .unwrap_or_default();
        let mut entry = McpConfigEntry {
            id: format!("{}:{}", spec.id, name),
            engine: spec.engine.to_string(),
            name: name.to_string(),
            source: spec.id.to_string(),
            scope: spec.scope.to_string(),
            workspace_file: crate::mcp::source_in_workspace(spec.id),
            path: path.to_string_lossy().into_owned(),
            format: "toml".to_string(),
            enabled,
            transport,
            command,
            args_count,
            url,
            env_keys,
            header_keys: codex_http_headers(table)
                .into_iter()
                .map(|(key, _)| key)
                .collect(),
            writable: spec.writable,
            readonly_reason: spec.readonly_reason.map(str::to_string),
            readonly_reason_code: spec.readonly_reason_code.map(str::to_string),
            version: version.clone(),
            entry_version: toml_entry_version(item),
            launch_mode: crate::mcp::launch::EAGER.to_string(),
            launch_mode_unsupported: None,
            ..McpConfigEntry::default()
        };
        entry.env_keys.sort();
        entries.push(entry);
    }
    Ok(entries)
}

/// Codex：`[mcp_servers.<name>] enabled = <bool>`。表不存在 / 服务不存在
/// 都按 not_found 返回，绝不新建服务或整表。
pub(super) fn set_codex_enabled_in(
    path: &Path,
    name: &str,
    enabled: bool,
    expected_version: &str,
    project_file: bool,
) -> Result<(), McpError> {
    let raw = read_text(path)?;
    let current = file_hash(raw.as_bytes());
    if !expected_version.is_empty() && current != expected_version {
        return Err(McpError::conflict("配置文件已被外部修改，请刷新后重试"));
    }
    let mut document = raw
        .parse::<DocumentMut>()
        .map_err(|error| McpError::format(format!("{}: invalid TOML: {error}", path.display())))?;
    let Some(servers) = document
        .get_mut("mcp_servers")
        .and_then(|item| item.as_table_like_mut())
    else {
        return Err(McpError::not_found("配置文件中没有 mcp_servers 表"));
    };
    let Some(server) = servers
        .get_mut(name)
        .and_then(|item| item.as_table_like_mut())
    else {
        return Err(McpError::not_found(format!(
            "配置文件中不存在 MCP 服务「{name}」"
        )));
    };
    server.insert("enabled", toml_value(enabled));
    let write = if project_file {
        crate::settings::atomic_replace
    } else {
        crate::settings::atomic_write
    };
    write(path, &document.to_string()).map_err(McpError::internal)
}
