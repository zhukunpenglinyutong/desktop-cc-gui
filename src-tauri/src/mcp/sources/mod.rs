//! MCP 来源注册表 + 其余 CLI 的声明式配置读写。
//!
//! Claude / Codex 的读写在 `config.rs`（两者的作用域规则特殊）；这里用一张
//! 声明表覆盖其他引擎：文件位置、服务器表键名、字段名与启停语义都在表里，
//! 读取只解析文件、绝不启动 CLI。
//!
//! 读取（read）与写入（write）分文件；写入只对在真实 CLI 上验证过语义的来源开放（grok：`enabled` +
//! `disabled_mcp_servers`；opencode：`enabled`），其余来源返回 `writable=false`
//! 与原因码，由 UI 本地化展示，不提供会写坏别人配置的假开关。

use super::{parse_json, McpConfigEntry, McpConfigSection, McpSourceError, McpSourceInfo};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub(crate) mod read;
pub(crate) mod write;

pub(super) use read::{probe_target_from_json, probe_target_from_toml};
pub(super) use write::write_enabled;
use read::{read_dsh_profile, read_json_source, read_toml_source};

#[cfg(test)]
mod tests;

// ===== 来源注册表 =====

pub(super) const SOURCE_CLAUDE_USER: &str = "claude_user";
pub(super) const SOURCE_CLAUDE_LOCAL: &str = "claude_local";
pub(super) const SOURCE_CLAUDE_PROJECT: &str = "claude_project";
pub(super) const SOURCE_CODEX_USER: &str = "codex_user";
pub(super) const SOURCE_CODEX_PROJECT: &str = "codex_project";
pub(super) const SOURCE_OMP_USER: &str = "omp_user";
pub(super) const SOURCE_OMP_PROJECT: &str = "omp_project";

pub(super) fn entry_name_for_source<'a>(source: &str, name: &'a str) -> &'a str {
    match source {
        SOURCE_CODEX_USER | SOURCE_CODEX_PROJECT | SOURCE_CLAUDE_USER | SOURCE_CLAUDE_LOCAL
        | SOURCE_CLAUDE_PROJECT | SOURCE_OMP_USER | SOURCE_OMP_PROJECT | "opencode_user"
        | "opencode_project" | "grok_user" => name,
        _ => name.trim(),
    }
}

/// 只读原因码：UI 按 `mcp.readonlyReason.<code>` 本地化。
pub(super) const REASON_UNVERIFIED_WRITE: &str = "unverified_write";
pub(super) const REASON_SHARED_PROJECT_FILE: &str = "shared_project_file";
pub(super) const REASON_GROK_PROJECT: &str = "grok_project_toggle";
pub(super) const REASON_DSH_PLUGIN: &str = "dsh_plugin";
pub(super) const REASON_JSONC_READONLY: &str = "jsonc_readonly";
/// 启停写按项目存（Claude 用户/local），没有活动工作区就没有写入位置。
pub(super) const REASON_NEEDS_WORKSPACE: &str = "needs_workspace";
/// OMP 用户级 mcp.json 的 `disabledServers` / `enabledServers` 名单里有这个名字：
/// 实际启停以名单为准，只改条目的 `enabled` 字段不一定生效。
pub(super) const REASON_OMP_SERVER_LIST: &str = "omp_server_list";

/// 一个配置来源：条目标识前缀、引擎、作用域与写入能力。
pub(crate) struct SourceSpec {
    pub(crate) id: &'static str,
    pub(crate) engine: &'static str,
    pub(crate) scope: &'static str,
    pub(crate) writable: bool,
    /// 旧来源的说明文案（保留原样，不翻译）。
    pub(crate) readonly_reason: Option<&'static str>,
    /// 新来源的原因码（UI 本地化）。
    pub(crate) readonly_reason_code: Option<&'static str>,
}

/// 服务器表里的字段名（不同 CLI 的写法差异都收在这里；`*_alt` 是同一含义
/// 的第二个键名，先看 `x` 再看 `x_alt`）。
#[derive(Clone, Copy)]
pub(crate) struct Fields {
    pub(crate) command: &'static str,
    pub(crate) args: &'static str,
    pub(crate) env: &'static str,
    pub(crate) cwd: &'static str,
    pub(crate) url: &'static str,
    pub(crate) url_alt: &'static str,
    pub(crate) headers: &'static str,
    pub(crate) transport: &'static str,
    pub(crate) transport_alt: &'static str,
}

/// Claude 形状：`command` 字符串 + `args` 数组。
pub(crate) const CLAUDE_FIELDS: Fields = Fields {
    command: "command",
    args: "args",
    env: "env",
    cwd: "cwd",
    url: "url",
    url_alt: "",
    headers: "headers",
    transport: "type",
    transport_alt: "",
};
/// Codex：服务器表没有 `type`（有 `command` 即 stdio，有 `url` 即 streamable
/// HTTP），静态请求头叫 `http_headers`。`env_http_headers` / `bearer_token_env_var`
/// 不在表单管理范围内，更新时原样保留。
pub(crate) const CODEX_FIELDS: Fields = Fields {
    headers: "http_headers",
    transport: "",
    ..CLAUDE_FIELDS
};
/// Kimi CLI：传输方式键叫 `transport`（`type` 也兼容）。
pub(super) const KIMI_FIELDS: Fields = Fields {
    transport: "transport",
    transport_alt: "type",
    ..CLAUDE_FIELDS
};
/// Antigravity CLI：远程地址必须是 `serverUrl`（文档明确不支持 `url`）。
pub(super) const AGY_FIELDS: Fields = Fields {
    url: "serverUrl",
    url_alt: "url",
    ..CLAUDE_FIELDS
};
/// OpenCode：`command` 是数组（首个元素是命令），环境变量键叫 `environment`。
pub(super) const OPENCODE_FIELDS: Fields = Fields {
    command: "command",
    args: "args",
    env: "environment",
    cwd: "cwd",
    url: "url",
    url_alt: "",
    headers: "headers",
    transport: "type",
    transport_alt: "",
};

/// 原生启停语义：`enabled` 缺省 true；`disabled` 缺省 false。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Toggle {
    Enabled,
    Disabled,
}

pub(crate) struct Source {
    pub(crate) id: &'static str,
    pub(crate) engine: &'static str,
    pub(crate) scope: &'static str,
    /// json | toml | yaml
    pub(crate) format: &'static str,
    pub(crate) servers_key: &'static str,
    pub(crate) fields: Fields,
    /// `command` 是数组（opencode local 形式）。
    pub(crate) command_is_array: bool,
    pub(crate) toggle: Option<Toggle>,
    pub(crate) writable: bool,
    pub(crate) readonly_reason_code: &'static str,
}

macro_rules! json_source {
    ($id:literal, $engine:literal, $scope:literal, $toggle:expr, $array:expr, $writable:expr, $reason:expr) => {
        Source {
            id: $id,
            engine: $engine,
            scope: $scope,
            format: "json",
            servers_key: "mcpServers",
            fields: CLAUDE_FIELDS,
            command_is_array: $array,
            toggle: $toggle,
            writable: $writable,
            readonly_reason_code: $reason,
        }
    };
}

/// 新来源表。`paths()` 负责把每个来源解析成候选文件（第一个存在的生效）。
pub(crate) const SOURCES: &[Source] = &[
    Source {
        id: "kimi_user",
        engine: "kimi",
        scope: "user",
        format: "json",
        servers_key: "mcpServers",
        fields: KIMI_FIELDS,
        command_is_array: false,
        toggle: Some(Toggle::Enabled),
        writable: false,
        readonly_reason_code: REASON_UNVERIFIED_WRITE,
    },
    Source {
        id: "kimi_local",
        engine: "kimi",
        scope: "project",
        format: "json",
        servers_key: "mcpServers",
        fields: KIMI_FIELDS,
        command_is_array: false,
        toggle: Some(Toggle::Enabled),
        writable: false,
        readonly_reason_code: REASON_UNVERIFIED_WRITE,
    },
    Source {
        id: "kimi_project",
        engine: "kimi",
        scope: "project",
        format: "json",
        servers_key: "mcpServers",
        fields: KIMI_FIELDS,
        command_is_array: false,
        toggle: Some(Toggle::Enabled),
        writable: false,
        readonly_reason_code: REASON_SHARED_PROJECT_FILE,
    },
    Source {
        id: "grok_user",
        engine: "grok",
        scope: "user",
        format: "toml",
        servers_key: "mcp_servers",
        fields: CLAUDE_FIELDS,
        command_is_array: false,
        toggle: Some(Toggle::Enabled),
        writable: true,
        readonly_reason_code: "",
    },
    Source {
        id: "grok_project",
        engine: "grok",
        scope: "project",
        format: "toml",
        servers_key: "mcp_servers",
        fields: CLAUDE_FIELDS,
        command_is_array: false,
        toggle: Some(Toggle::Enabled),
        writable: false,
        readonly_reason_code: REASON_GROK_PROJECT,
    },
    // OMP 自己的 mcp.json：`enabled: false` 即停用（与 `/mcp disable` 写的同一字段，
    // 文档 mcp-config「Server fields」），可以就地启停。
    json_source!(
        "omp_user",
        "omp",
        "user",
        Some(Toggle::Enabled),
        false,
        true,
        ""
    ),
    json_source!(
        "omp_project",
        "omp",
        "project",
        Some(Toggle::Enabled),
        false,
        true,
        ""
    ),
    Source {
        id: "opencode_user",
        engine: "opencode",
        scope: "user",
        format: "json",
        servers_key: "mcp",
        fields: OPENCODE_FIELDS,
        command_is_array: true,
        toggle: Some(Toggle::Enabled),
        writable: true,
        readonly_reason_code: "",
    },
    Source {
        id: "opencode_project",
        engine: "opencode",
        scope: "project",
        format: "json",
        servers_key: "mcp",
        fields: OPENCODE_FIELDS,
        command_is_array: true,
        toggle: Some(Toggle::Enabled),
        writable: true,
        readonly_reason_code: "",
    },
    Source {
        id: "agy_user",
        engine: "agy",
        scope: "user",
        format: "json",
        servers_key: "mcpServers",
        fields: AGY_FIELDS,
        command_is_array: false,
        toggle: Some(Toggle::Disabled),
        writable: false,
        readonly_reason_code: REASON_UNVERIFIED_WRITE,
    },
    Source {
        id: "agy_project",
        engine: "agy",
        scope: "project",
        format: "json",
        servers_key: "mcpServers",
        fields: AGY_FIELDS,
        command_is_array: false,
        toggle: Some(Toggle::Disabled),
        writable: false,
        readonly_reason_code: REASON_UNVERIFIED_WRITE,
    },
    json_source!(
        "qoder_user",
        "qoder",
        "user",
        Some(Toggle::Disabled),
        false,
        false,
        REASON_UNVERIFIED_WRITE
    ),
    json_source!(
        "qoder_local",
        "qoder",
        "project",
        Some(Toggle::Disabled),
        false,
        false,
        REASON_UNVERIFIED_WRITE
    ),
    json_source!(
        "qoder_project",
        "qoder",
        "project",
        Some(Toggle::Disabled),
        false,
        false,
        REASON_SHARED_PROJECT_FILE
    ),
    json_source!(
        "qoder_cn_user",
        "qoder-cn",
        "user",
        Some(Toggle::Disabled),
        false,
        false,
        REASON_UNVERIFIED_WRITE
    ),
    json_source!(
        "qoder_cn_local",
        "qoder-cn",
        "project",
        Some(Toggle::Disabled),
        false,
        false,
        REASON_UNVERIFIED_WRITE
    ),
    json_source!(
        "qoder_cn_project",
        "qoder-cn",
        "project",
        Some(Toggle::Disabled),
        false,
        false,
        REASON_SHARED_PROJECT_FILE
    ),
    Source {
        id: "dsh_profile",
        engine: "dsh",
        scope: "user",
        format: "yaml",
        servers_key: "",
        fields: CLAUDE_FIELDS,
        command_is_array: false,
        toggle: Some(Toggle::Disabled),
        writable: false,
        readonly_reason_code: REASON_DSH_PLUGIN,
    },
    // CodeBuddy natively supports MCP (官方 .codebuddy 目录文档：
    // ~/.codebuddy/mcp.json 与项目 .mcp.json，CLI 有 codebuddy mcp 子命令)。
    // 写语义尚未在真实 CLI 上对拍，先只读接入。
    json_source!(
        "codebuddy_user",
        "codebuddy",
        "user",
        Some(Toggle::Enabled),
        false,
        false,
        REASON_UNVERIFIED_WRITE
    ),
    json_source!(
        "codebuddy_local",
        "codebuddy",
        "project",
        Some(Toggle::Enabled),
        false,
        false,
        REASON_UNVERIFIED_WRITE
    ),
    json_source!(
        "codebuddy_project",
        "codebuddy",
        "project",
        Some(Toggle::Enabled),
        false,
        false,
        REASON_SHARED_PROJECT_FILE
    ),
];

/// dsh 里一个 MCP 服务 = 一个 `dsh-mcp-client` 插件实例。
const DSH_MCP_PLUGIN: &str = "@deepseek-ai/dsh-mcp-client";

/// 全部来源（Claude / Codex 的特殊来源 + 声明表）。
pub(crate) fn source_spec(id: &str) -> Option<SourceSpec> {
    match id {
        SOURCE_CLAUDE_USER => Some(SourceSpec {
            id: SOURCE_CLAUDE_USER,
            engine: "claude",
            scope: "user",
            // 启停写进 `~/.claude.json` 的 `projects[<ws>].disabledMcpServers`
            // （TUI 的「停用（本项目）」用同一把开关，已用 `claude mcp list` 对拍），
            // 因此需要一个工作区才能确定写入位置。
            writable: true,
            readonly_reason: None,
            readonly_reason_code: None,
        }),
        SOURCE_CLAUDE_LOCAL => Some(SourceSpec {
            id: SOURCE_CLAUDE_LOCAL,
            engine: "claude",
            scope: "project",
            writable: true,
            readonly_reason: None,
            readonly_reason_code: None,
        }),
        SOURCE_CLAUDE_PROJECT => Some(SourceSpec {
            id: SOURCE_CLAUDE_PROJECT,
            engine: "claude",
            scope: "project",
            writable: true,
            readonly_reason: None,
            readonly_reason_code: None,
        }),
        SOURCE_CODEX_USER => Some(SourceSpec {
            id: SOURCE_CODEX_USER,
            engine: "codex",
            scope: "user",
            writable: true,
            readonly_reason: None,
            readonly_reason_code: None,
        }),
        SOURCE_CODEX_PROJECT => Some(SourceSpec {
            id: SOURCE_CODEX_PROJECT,
            engine: "codex",
            scope: "project",
            writable: true,
            readonly_reason: None,
            readonly_reason_code: None,
        }),
        _ => SOURCES.iter().find(|source| source.id == id).map(|source| {
            SourceSpec {
                id: source.id,
                engine: source.engine,
                scope: source.scope,
                writable: source.writable,
                readonly_reason: None,
                readonly_reason_code: if source.readonly_reason_code.is_empty() {
                    None
                } else {
                    Some(source.readonly_reason_code)
                },
            }
        }),
    }
}

pub(super) fn engine_of_source(id: &str) -> Option<&'static str> {
    source_spec(id).map(|spec| spec.engine)
}

/// 连接检测的目标：重新读文件拿原始条目（未脱敏，仅后端使用）。
pub(super) fn probe_target(
    source_id: &str,
    name: &str,
    workspace: Option<&str>,
) -> Result<super::probe::ProbeTarget, super::McpError> {
    let source = SOURCES
        .iter()
        .find(|source| source.id == source_id)
        .ok_or_else(|| super::McpError::invalid("unknown MCP source"))?;
    read::probe_target_for_source(source, name, workspace)
}

/// 某个引擎实际会被读取的来源文件（含尚未创建的首选路径），用于空状态
/// 解释「本页看的是哪些文件」。
pub(super) fn engine_source_infos(engine: &str, workspace: Option<&str>) -> Vec<McpSourceInfo> {
    SOURCES
        .iter()
        .filter(|source| source.engine == engine)
        .filter_map(|source| {
            let candidates = candidate_paths(source.id, workspace);
            // 展示实际生效的候选（第一个存在的），否则第一个预期位置。
            let path = first_existing(candidates.clone())
                .or_else(|| candidates.into_iter().next())?;
            Some(super::crud::source_info(source.id, &path, workspace))
        })
        .collect()
}

/// 该引擎是否提供 MCP 配置：native（原生）/ plugin（插件提供）/ none。
pub(super) fn engine_support(id: &str) -> &'static str {
    match id {
        // PI CLI 明确不内置 MCP（上游文档：No MCP），本项目不伪造来源。
        "pi" => "none",
        "dsh" => "plugin",
        // mcode 自己的 MCP 配置在 ~/.minimax/config.yaml 里管理；本项目尚未
        // 接管其读写，先如实标 none，不要让它以 native 身份顶着空来源列表。
        "minimax" => "none",
        _ => "native",
    }
}

// ===== 路径解析 =====

fn kimi_home() -> PathBuf {
    crate::engine::engine_home(Some("KIMI_CODE_HOME"), ".kimi-code")
}
fn grok_home() -> PathBuf {
    crate::engine::engine_home(Some("GROK_HOME"), ".grok")
}
fn omp_profile_name() -> Option<String> {
    let selected = std::env::var("OMP_PROFILE")
        .or_else(|_| std::env::var("PI_PROFILE"))
        .ok()?;
    let name = selected.trim();
    let alphanumeric = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    let valid_name = name != "default"
        && !name.ends_with('.')
        && name.len() <= 64
        && name.bytes().next().is_some_and(alphanumeric)
        && name.bytes().all(|byte| alphanumeric(byte) || matches!(byte, b'.' | b'_' | b'-'));
    if !valid_name {
        return None;
    }
    let stem = name.split('.').next()?;
    let reserved = matches!(stem, "con" | "prn" | "aux" | "nul")
        || (stem.len() == 4
            && (stem.starts_with("com") || stem.starts_with("lpt"))
            && stem.as_bytes()[3].is_ascii_digit());
    (!reserved).then(|| name.to_owned())
}

/// OMP 的 agent 目录（用户级 mcp.json 就在其下）。
fn omp_agent_dir() -> Option<PathBuf> {
    let profile = omp_profile_name();
    if profile.is_none() {
        for key in ["PI_CODING_AGENT_DIR", "OMP_CODING_AGENT_DIR"] {
            if let Some(dir) = std::env::var_os(key).filter(|value| !value.is_empty()) {
                return Some(PathBuf::from(dir));
            }
        }
    }
    let config = std::env::var_os("PI_CONFIG_DIR")
        .filter(|value| !value.is_empty())
        .map_or_else(|| PathBuf::from(".omp"), PathBuf::from);
    if config.has_root()
        || matches!(config.components().next(), Some(std::path::Component::Prefix(_)))
    {
        return None;
    }
    let root = crate::paths::home_dir().join(config);
    Some(match profile {
        Some(profile) => root.join("profiles").join(profile).join("agent"),
        None => root.join("agent"),
    })
}
fn opencode_home() -> PathBuf {
    crate::engine::engine_home(Some("XDG_CONFIG_HOME"), ".config").join("opencode")
}
fn antigravity_home() -> PathBuf {
    crate::engine::engine_home(Some("ANTIGRAVITY_HOME"), ".gemini/antigravity-cli")
}
fn qoder_home(cn: bool) -> PathBuf {
    crate::engine::engine_home(None, if cn { ".qoder-cn" } else { ".qoder" })
}
fn dsh_home() -> PathBuf {
    crate::engine::engine_home(Some("DSH_HOME"), ".dsh")
}

fn codebuddy_home() -> PathBuf {
    crate::engine::engine_home(Some("CODEBUDDY_CONFIG_DIR"), ".codebuddy")
}

fn join_all(home: PathBuf, names: &[&str]) -> Vec<PathBuf> {
    names.iter().map(|name| home.join(name)).collect()
}

/// 一个来源的候选文件（按优先级；读取时取第一个存在的）。
pub(super) fn candidate_paths(id: &str, workspace: Option<&str>) -> Vec<PathBuf> {
    let workspace_path = workspace.map(PathBuf::from);
    match id {
        "kimi_user" => vec![kimi_home().join("mcp.json")],
        "kimi_local" => workspace_path
            .map(|path| vec![path.join(".kimi-code").join("mcp.json")])
            .unwrap_or_default(),
        "kimi_project" | "qoder_project" | "qoder_cn_project" | "codebuddy_project" => {
            workspace_path
                .map(|path| vec![path.join(".mcp.json")])
                .unwrap_or_default()
        }
        "codebuddy_user" => vec![codebuddy_home().join("mcp.json")],
        "codebuddy_local" => workspace_path
            .map(|path| vec![path.join(".codebuddy").join("mcp.json")])
            .unwrap_or_default(),
        "grok_user" => vec![grok_home().join("config.toml")],
        "grok_project" => workspace_path
            .map(|path| vec![path.join(".grok").join("config.toml")])
            .unwrap_or_default(),
        SOURCE_OMP_USER => omp_agent_dir()
            .into_iter()
            .map(|dir| dir.join("mcp.json"))
            .collect(),
        SOURCE_OMP_PROJECT => workspace_path
            .map(|path| vec![path.join(".omp").join("mcp.json")])
            .unwrap_or_default(),
        "opencode_user" => join_all(opencode_home(), &["opencode.json", "opencode.jsonc"]),
        "opencode_project" => workspace_path
            .map(|path| {
                let mut paths = join_all(path.clone(), &["opencode.json", "opencode.jsonc"]);
                paths.extend(join_all(path.join(".opencode"), &["opencode.json", "opencode.jsonc"]));
                paths
            })
            .unwrap_or_default(),
        "agy_user" => {
            let mut paths = vec![crate::engine::engine_home(None, ".gemini")
                .join("config")
                .join("mcp_config.json")];
            paths.push(antigravity_home().join("config").join("mcp_config.json"));
            paths
        }
        "agy_project" => workspace_path
            .map(|path| vec![path.join(".agents").join("mcp_config.json")])
            .unwrap_or_default(),
        "qoder_user" => vec![qoder_home(false).join("settings.json")],
        "qoder_local" => workspace_path
            .map(|path| vec![path.join(".qoder").join("settings.local.json")])
            .unwrap_or_default(),
        "qoder_cn_user" => vec![qoder_home(true).join("settings.json")],
        "qoder_cn_local" => workspace_path
            .map(|path| vec![path.join(".qoder-cn").join("settings.local.json")])
            .unwrap_or_default(),
        "dsh_profile" => join_all(
            dsh_home().join("profiles").join("web"),
            &["cordis.yml", "cordis.patch.yml"],
        ),
        _ => Vec::new(),
    }
}

fn first_existing(paths: Vec<PathBuf>) -> Option<PathBuf> {
    paths.into_iter().find(|path| path.is_file())
}

// ===== 读取 =====

pub(super) fn append_entries(section: &mut McpConfigSection, workspace: Option<&str>) {
    for source in SOURCES {
        let Some(path) = first_existing(candidate_paths(source.id, workspace)) else {
            continue;
        };
        let result = match source.format {
            "toml" => read_toml_source(source, &path),
            "yaml" => read_dsh_profile(&path),
            _ => read_json_source(source, &path),
        };
        match result {
            Ok(mut entries) => section.entries.append(&mut entries),
            Err(error) => section.errors.push(McpSourceError {
                source: source.id.to_string(),
                path: path.to_string_lossy().into_owned(),
                message: error.message,
            }),
        }
    }
    if let Some(path) = first_existing(candidate_paths("omp_user", workspace)) {
        apply_omp_server_lists(&mut section.entries, &path);
    }
}

/// OMP 判断停用不只看条目的 `enabled`（omp 18.12 `mcp/config.ts` 的 suppress
/// 规则，对用户级与工作区条目都生效）：用户级 mcp.json 的 `disabledServers`
/// 名单直接停用；`enabled: false` 的条目在 `enabledServers` 名单里时仍启用。
/// 名单里出现的名字按这条规则显示真实状态，并改成只读：只改 `enabled` 字段
/// 改不动名单，开关会看起来没反应。读不到 / 解析失败时不动（错误已由来源本身上报）。
pub(super) fn apply_omp_server_lists(entries: &mut [McpConfigEntry], user_path: &Path) {
    let (disabled, enabled) = omp_server_lists(user_path);
    if disabled.is_empty() && enabled.is_empty() {
        return;
    }
    for entry in entries.iter_mut().filter(|entry| entry.engine == "omp") {
        let in_disabled = disabled.contains(&entry.name);
        let in_enabled = enabled.contains(&entry.name);
        if !in_disabled && !in_enabled {
            continue;
        }
        entry.enabled = !in_disabled && (entry.enabled || in_enabled);
        entry.writable = false;
        entry.readonly_reason = None;
        entry.readonly_reason_code = Some(REASON_OMP_SERVER_LIST.to_string());
    }
}

/// OMP 用户级 mcp.json 的 `(disabledServers, enabledServers)`；读不到即两张空表。
pub(super) fn omp_server_lists(user_path: &Path) -> (Vec<String>, Vec<String>) {
    let root = std::fs::read_to_string(user_path)
        .ok()
        .and_then(|raw| parse_json(&raw, &user_path.to_string_lossy()).ok());
    let names = |key: &str| -> Vec<String> {
        root.as_ref()
            .and_then(|root| root.get(key))
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default()
    };
    (names("disabledServers"), names("enabledServers"))
}

