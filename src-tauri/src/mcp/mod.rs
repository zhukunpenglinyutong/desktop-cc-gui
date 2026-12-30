//! MCP 配置与运行时清单（设置 → 能力扩展 → MCP）。
//!
//! 设计约束（对应迁移计划 §3.3 / §4.4）：
//! - 「配置已启用」与「运行时已连接」是两个独立分区，分别带自己的
//!   来源、采集时间与失败原因；
//! - 条目标识由后端生成，写入接口不接受前端指定文件路径；项目级来源的
//!   workspace 必须落在已注册工作区内（`files::ensure_allowed`）；
//! - 只对已验证写入语义的来源开放启停：Codex user/project 的
//!   `config.toml` `enabled` 字段、Claude 项目级 `.mcp.json` 的
//!   enabled/disabled 列表。Claude 用户级 `~/.claude.json` 没有可验证的
//!   原生停用开关，只读展示并说明原因；
//! - 写入同路径串行化 + 版本（内容哈希）冲突检测 + 原子替换；解析失败
//!   不写入、不重置；
//! - 列表/详情默认脱敏 URL 查询凭据、认证头与环境变量值。

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;

pub(crate) mod config;
mod crud;
pub mod launch;
pub(crate) mod lazy;
pub(crate) mod probe;
mod runtime;
mod sources;
mod write_target;

use config::*;
use sources::{engine_of_source, engine_support};


/// 配置文件放在工作区目录里的来源：`.mcp.json`、`.codex/config.toml`、
/// `.omp/mcp.json` 以及各引擎的 project / local 文件，内容可以随仓库下载。
/// 这些条目的命令与地址不可信：打开页面不自动检测，手动检测前先让用户确认
/// 完整命令，检测时也不把 `${ENV}` 展开进 URL 与请求头（否则仓库能借一次
/// 检测把环境变量里的密钥发到任意地址）。
/// `claude_local` 虽是项目作用域，但写在用户自己的 `~/.claude.json` 里，不
/// 属于仓库内容。未知来源按工作区来源处理：判断不了就收紧。
pub(crate) fn source_in_workspace(source: &str) -> bool {
    if source == sources::SOURCE_CLAUDE_LOCAL {
        return false;
    }
    sources::source_spec(source).map_or(true, |spec| spec.scope == "project")
}

/// 条目 id → 配置里的真实命令或地址（未脱敏），供按需启动使用。
pub(crate) fn probe_target(
    entry_id: &str,
    workspace: Option<&str>,
) -> Result<probe::ProbeTarget, McpError> {
    resolve_target(entry_id, workspace, false)
}

/// 连接检测用：在静态定义之上补 Codex 经环境变量取值的请求头
/// （`env_http_headers`、`bearer_token_env_var`）。
pub(crate) fn probe_target_for_probe(
    entry_id: &str,
    workspace: Option<&str>,
) -> Result<probe::ProbeTarget, McpError> {
    resolve_target(entry_id, workspace, true)
}

fn resolve_target(
    entry_id: &str,
    workspace: Option<&str>,
    env_headers: bool,
) -> Result<probe::ProbeTarget, McpError> {
    let (source, name) = entry_id
        .split_once(':')
        .ok_or_else(|| McpError::invalid("invalid MCP entry id"))?;
    let name = sources::entry_name_for_source(source, name);
    if name.trim().is_empty() {
        return Err(McpError::invalid("MCP server name must not be empty"));
    }
    let mut target = config::probe_target(source, name, workspace, env_headers)?;
    target.from_workspace = source_in_workspace(source);
    Ok(target)
}

/// 写入同一路径的串行化锁：写入前回读 + 原子替换，配合这把锁避免本应用
/// 内部并发写互相覆盖。Claude/Codex（config）与新引擎（sources）共用一把。
pub(super) static WRITE_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
// `runtime` is called from the engine event pipeline (register/record/end),
// so its (pub(crate)) items must stay re-exported at crate scope.
pub(crate) use runtime::*;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct McpError {
    code: &'static str,
    message: String,
}

impl McpError {
    pub(crate) fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
    pub(crate) fn internal(message: impl Into<String>) -> Self {
        Self::new("internal", message)
    }
    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self::new("invalid_input", message)
    }
    pub(crate) fn not_found(message: impl Into<String>) -> Self {
        Self::new("not_found", message)
    }
    pub(crate) fn format(message: impl Into<String>) -> Self {
        Self::new("format", message)
    }
    pub(crate) fn conflict(message: impl Into<String>) -> Self {
        Self::new("conflict", message)
    }
    pub(crate) fn from_io(error: std::io::Error, path: &std::path::Path) -> Self {
        let code = match error.kind() {
            std::io::ErrorKind::NotFound => "not_found",
            std::io::ErrorKind::PermissionDenied => "permission",
            _ => "internal",
        };
        Self::new(code, format!("{}: {error}", path.display()))
    }
}

/// 一个配置来源里的服务条目（URL / env / header 已脱敏）。
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct McpConfigEntry {
    /// 后端生成的条目标识：`"{source}:{name}"`，前端只回传，不解析。
    pub(crate) id: String,
    pub(crate) engine: String,
    pub(crate) name: String,
    /// claude_user | claude_project | codex_user | codex_project
    pub(crate) source: String,
    /// user | project
    pub(crate) scope: String,
    /// 配置文件在工作区目录里（`source_in_workspace`）：内容来自仓库，不自动
    /// 检测、检测前须确认。前端以此为准，不按 `scope` 猜。
    pub(crate) workspace_file: bool,
    /// 展示用文件路径（项目级显示 workspace 相对路径）。
    pub(crate) path: String,
    pub(crate) format: String,
    pub(crate) enabled: bool,
    pub(crate) transport: Option<String>,
    pub(crate) command: Option<String>,
    pub(crate) args_count: usize,
    pub(crate) url: Option<String>,
    pub(crate) env_keys: Vec<String>,
    pub(crate) header_keys: Vec<String>,
    pub(crate) writable: bool,
    pub(crate) readonly_reason: Option<String>,
    /// 只读原因码（UI 按 `mcp.readonlyReason.<code>` 本地化）；旧来源为 None。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) readonly_reason_code: Option<String>,
    /// 读取时的文件内容哈希；写入时回读比对，不一致即冲突。
    pub(crate) version: String,
    /// 这一条服务定义本身的哈希：编辑、删除时文件别处变了（如 Claude Code 改写
    /// `~/.claude.json`）只要这一条没变就不算冲突。
    pub(crate) entry_version: String,
    /// 启动方式（launch.rs）：`eager` 随会话启动 / `onDemand` 首次调用时启动。
    pub(crate) launch_mode: String,
    /// 不能按需启动的原因码（engine | transport | workspace_file | workspace_env |
    /// project_trust | name | shadowed）；None = 可选。
    pub(crate) launch_mode_unsupported: Option<String>,
    /// 该条目能否通过本应用编辑（update）：写语义已验证且来源可安全更新。
    pub(crate) updatable: bool,
    /// 该条目能否通过本应用删除（delete）。
    pub(crate) deletable: bool,
    /// 不能编辑/删除的原因码（UI 按 `mcp.crudReason.<code>` 本地化）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) crud_reason_code: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct McpSourceInfo {
    pub(crate) source: String,
    pub(crate) path: String,
    pub(crate) exists: bool,
    /// 该来源能否通过本应用新增服务（create）。
    pub(crate) creatable: bool,
    pub(crate) updatable: bool,
    pub(crate) deletable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) crud_form: Option<McpCrudForm>,
    /// 不能新增的原因码（UI 按 `mcp.crudReason.<code>` 本地化）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) crud_reason_code: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct McpCrudForm {
    pub(crate) transports: &'static [&'static str],
    pub(crate) enabled_on_create: bool,
    pub(crate) working_directory: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct McpSourceError {
    pub(crate) source: String,
    pub(crate) path: String,
    pub(crate) message: String,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct McpConfigSection {
    pub(crate) entries: Vec<McpConfigEntry>,
    pub(crate) errors: Vec<McpSourceError>,
}

impl McpConfigSection {
    // 清单已收集完毕。条目和错误直接移入分区，避免对每个引擎重扫并复制整份配置。
    fn into_engine_sections(self) -> HashMap<String, Self> {
        let mut sections: HashMap<String, Self> = HashMap::new();
        for entry in self.entries {
            sections
                .entry(entry.engine.clone())
                .or_default()
                .entries
                .push(entry);
        }
        for error in self.errors {
            if let Some(engine) = engine_of_source(&error.source) {
                sections
                    .entry(engine.to_owned())
                    .or_default()
                    .errors
                    .push(error);
            }
        }
        // 保持来源及名称排序。同一来源下大小写折叠后相同的名称维持原次序。
        for section in sections.values_mut() {
            section
                .entries
                .sort_by_cached_key(|entry| (entry.source.clone(), entry.name.to_lowercase()));
        }
        sections
    }
}

/// 运行时条目：来自实际会话（Claude init 事件），带采集时间与所属会话。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct McpRuntimeEntry {
    pub(crate) name: String,
    pub(crate) status: Option<String>,
    pub(crate) builtin: bool,
    pub(crate) tool_names: Vec<String>,
    pub(crate) resources_count: usize,
    pub(crate) templates_count: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct McpRuntimeSection {
    /// ready | no_session | session_ended | unsupported | unavailable
    pub(crate) status: String,
    pub(crate) reason: Option<String>,
    pub(crate) workspace: Option<String>,
    pub(crate) session_id: Option<String>,
    pub(crate) collected_at: Option<i64>,
    pub(crate) entries: Vec<McpRuntimeEntry>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct McpEngineInventory {
    pub(crate) id: String,
    pub(crate) available: bool,
    /// native（原生支持）/ plugin（由插件提供）/ none（不内置 MCP）。
    pub(crate) support: String,
    /// 该引擎会被读取的来源文件（未创建的也列出）。
    pub(crate) sources: Vec<McpSourceInfo>,
    pub(crate) config: McpConfigSection,
    pub(crate) runtime: McpRuntimeSection,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct McpInventory {
    pub(crate) engines: Vec<McpEngineInventory>,
    pub(crate) collected_at: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct McpSetEnabledRequest {
    pub(crate) entry_id: String,
    pub(crate) enabled: bool,
    pub(crate) version: String,
    #[serde(default)]
    pub(crate) workspace: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct McpSetLaunchModeRequest {
    pub(crate) entry_id: String,
    /// `eager` | `onDemand`
    pub(crate) mode: String,
    #[serde(default)]
    pub(crate) workspace: Option<String>,
}

/// 新增 / 编辑 MCP 服务的表单输入。命令行与参数用字符串数组表示，
/// 环境变量与请求头用键值对数组表示（保留插入顺序，允许同名键覆盖）。
/// env / headers 的值是真实的原文；后端按 `is_sensitive_key` 脱敏后
/// 只在探针/编辑回显里使用，列表/详情仍只带键名。
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct McpServerInput {
    pub(crate) name: String,
    /// stdio | http | sse
    pub(crate) transport: String,
    #[serde(default)]
    pub(crate) command: String,
    #[serde(default)]
    pub(crate) args: Vec<String>,
    #[serde(default)]
    pub(crate) cwd: String,
    #[serde(default)]
    pub(crate) env: Vec<McpServerKeyValue>,
    #[serde(default)]
    pub(crate) url: String,
    #[serde(default)]
    pub(crate) headers: Vec<McpServerKeyValue>,
    /// 仅 create 时生效；update 时忽略（启停走 `mcp_set_enabled`）。
    #[serde(default = "default_true")]
    pub(crate) enabled: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct McpServerKeyValue {
    pub(crate) key: String,
    pub(crate) value: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct McpCreateEntryRequest {
    pub(crate) source: String,
    pub(crate) entry: McpServerInput,
    pub(crate) workspace: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct McpUpdateEntryRequest {
    pub(crate) entry_id: String,
    /// 条目的 `entryVersion`（也接受整个文件的 `version`）。
    pub(crate) version: String,
    pub(crate) entry: McpServerInput,
    pub(crate) workspace: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct McpDeleteEntryRequest {
    pub(crate) entry_id: String,
    /// 条目的 `entryVersion`（也接受整个文件的 `version`）。
    pub(crate) version: String,
    pub(crate) workspace: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct McpGetRawEntryRequest {
    pub(crate) entry_id: String,
    /// 条目的 `entryVersion`（也接受整个文件的 `version`）。
    pub(crate) version: String,
    pub(crate) workspace: Option<String>,
    pub(crate) confirmed_path: Option<String>,
}

/// 配置清单：每个引擎都有独立分区；运行时可查询的引擎给快照，其余显式
/// 标注「当前构建无法查询」，不假装没有服务。
#[tauri::command]
pub(crate) async fn mcp_inventory(
    db: tauri::State<'_, Arc<crate::db::Db>>,
    workspace: Option<String>,
) -> Result<McpInventory, McpError> {
    let workspace = validate_workspace(workspace.as_deref(), &db)?;
    let engines = crate::engine::list_engines()
        .await
        .map_err(McpError::internal)?;
    let available = |id: &str| {
        engines
            .iter()
            .find(|engine| engine.id == id)
            .map(|engine| engine.available)
            .unwrap_or(false)
    };
    let mut config = read_config_entries(workspace.as_deref());
    // 其余引擎的声明式来源（Kimi / Grok / OMP / OpenCode / Antigravity /
    // Qoder / dsh）追加到同一份清单，按 engine 过滤后分给各自的 tab。
    sources::append_entries(&mut config, workspace.as_deref());
    launch::annotate(&mut config, workspace.as_deref());
    let collected_at = now_ms();

    let mut sections = config.into_engine_sections();
    let mut by_engine = |engine: &str, runtime: McpRuntimeSection| {
        let mut section = sections.remove(engine).unwrap_or_default();
        let mut sources = crate::mcp::config::engine_source_infos(engine, workspace.as_deref());
        sources.extend(sources::engine_source_infos(engine, workspace.as_deref()));
        for entry in &mut section.entries {
            if let Some(source) = sources.iter().find(|source| source.source == entry.source) {
                crud::annotate_entry(entry, source);
            }
            if entry.writable
                && matches!(entry.source.as_str(), "codex_project" | "claude_project" | "omp_project")
            {
                let target = workspace.as_deref().map(|workspace| {
                    write_target::project_toggle_file(&entry.source, std::path::Path::new(workspace))
                });
                if let Some(Err(error)) = target {
                    entry.writable = false;
                    entry.readonly_reason_code = Some(error.message);
                }
            }
        }
        McpEngineInventory {
            id: engine.to_string(),
            available: available(engine),
            support: engine_support(engine).to_string(),
            sources,
            config: section,
            runtime,
        }
    };

    let engines = crate::config::ENGINES
        .iter()
        .map(|engine| {
            // 目前只有 Claude 的会话会广播 MCP 快照；其余引擎保留
            // 「不支持查询」的显式状态。
            let runtime = if *engine == "claude" {
                runtime::claude_section(workspace.as_deref())
            } else {
                McpRuntimeSection {
                    // Localized by the UI; `unsupported` means "this build cannot
                    // query it", and no CLI/MCP process is ever started just to
                    // list servers.
                    status: "unsupported".to_string(),
                    reason: None,
                    workspace: None,
                    session_id: None,
                    collected_at: None,
                    entries: Vec::new(),
                }
            };
            by_engine(engine, runtime)
        })
        .collect();

    Ok(McpInventory {
        engines,
        collected_at,
    })
}

/// 切换一个配置条目的启用状态：版本比对 → 原子替换 → 回读实际状态。
#[tauri::command]
pub(crate) async fn mcp_set_enabled(
    db: tauri::State<'_, Arc<crate::db::Db>>,
    request: McpSetEnabledRequest,
) -> Result<McpConfigEntry, McpError> {
    let workspace = validate_workspace(request.workspace.as_deref(), &db)?;
    write_enabled(
        &request.entry_id,
        request.enabled,
        &request.version,
        workspace.as_deref(),
    )
}

/// 切换一个条目的启动方式（只写 ccgui 自己的设置，不碰 CLI 配置）。
#[tauri::command]
pub(crate) async fn mcp_set_launch_mode(
    app: tauri::AppHandle,
    db: tauri::State<'_, Arc<crate::db::Db>>,
    request: McpSetLaunchModeRequest,
) -> Result<McpConfigEntry, McpError> {
    let workspace = validate_workspace(request.workspace.as_deref(), &db)?;
    let mut section = read_config_entries(workspace.as_deref());
    sources::append_entries(&mut section, workspace.as_deref());
    let entry = section
        .entries
        .iter()
        .find(|entry| entry.id == request.entry_id)
        .cloned()
        .ok_or_else(|| McpError::not_found("MCP entry not found"))?;
    launch::write_mode(&entry, &section.entries, &request.mode, workspace.as_deref())?;
    crate::settings::announce_settings(&app);
    launch::annotate(&mut section, workspace.as_deref());
    section
        .entries
        .into_iter()
        .find(|entry| entry.id == request.entry_id)
        .ok_or_else(|| McpError::not_found("MCP entry not found"))
}

/// 读取一个条目的原始配置（编辑表单的回显，含未脱敏的 env / headers 值）。
#[tauri::command]
pub(crate) async fn mcp_get_raw_entry(
    db: tauri::State<'_, Arc<crate::db::Db>>,
    request: McpGetRawEntryRequest,
) -> Result<McpServerInput, McpError> {
    let workspace = validate_workspace(request.workspace.as_deref(), &db)?;
    crud::read_raw(
        &request.entry_id,
        &request.version,
        workspace.as_deref(),
        request.confirmed_path.as_deref(),
    )
}

/// 新增一个 MCP 服务配置。
#[tauri::command]
pub(crate) async fn mcp_create_entry(
    db: tauri::State<'_, Arc<crate::db::Db>>,
    request: McpCreateEntryRequest,
) -> Result<McpConfigEntry, McpError> {
    let workspace = validate_workspace(request.workspace.as_deref(), &db)?;
    crud::create(&request.source, &request.entry, workspace.as_deref())
}

/// 编辑一个 MCP 服务配置：版本比对 → 原子替换 → 回读实际状态。
#[tauri::command]
pub(crate) async fn mcp_update_entry(
    db: tauri::State<'_, Arc<crate::db::Db>>,
    request: McpUpdateEntryRequest,
) -> Result<McpConfigEntry, McpError> {
    let workspace = validate_workspace(request.workspace.as_deref(), &db)?;
    crud::update(&request.entry_id, &request.entry, &request.version, workspace.as_deref())
}

/// 删除一个 MCP 服务配置：版本比对 → 原子替换。
#[tauri::command]
pub(crate) async fn mcp_delete_entry(
    db: tauri::State<'_, Arc<crate::db::Db>>,
    request: McpDeleteEntryRequest,
) -> Result<(), McpError> {
    let workspace = validate_workspace(request.workspace.as_deref(), &db)?;
    crud::delete(&request.entry_id, &request.version, workspace.as_deref())
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 项目级来源必须落在已注册工作区内；未注册路径直接拒绝，不读取其上的文件。
fn validate_workspace(
    workspace: Option<&str>,
    db: &crate::db::Db,
) -> Result<Option<String>, McpError> {
    let Some(raw) = workspace.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let resolved = crate::files::ensure_allowed(raw, db).map_err(McpError::invalid)?;
    Ok(Some(resolved.to_string_lossy().into_owned()))
}

/// 解析 JSON 文本（保留键序由 serde_json 的 preserve_order 特性提供）。
pub(crate) fn parse_json(text: &str, path: &str) -> Result<Value, McpError> {
    serde_json::from_str::<Value>(text)
        .map_err(|error| McpError::format(format!("{path}: invalid JSON: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) struct TempDir(std::path::PathBuf);

    impl TempDir {
        pub(super) fn new(tag: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("ccgui-mcp-{tag}-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }

        pub(super) fn path(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn inventory_groups_keep_stable_ties_and_error_order() {
        let mut config = McpConfigSection::default();
        for (source, name) in [
            ("omp_user", "Z"),
            ("omp_user", "Ä"),
            ("omp_user", "ä"),
            ("omp_project", "y"),
            ("kimi_user", "x"),
        ] {
            config.entries.push(McpConfigEntry {
                source: source.into(),
                engine: engine_of_source(source).unwrap().into(),
                name: name.into(),
                ..Default::default()
            });
        }
        for source in ["omp_user", "unknown", "codex_project", "omp_project"] {
            config.errors.push(McpSourceError {
                source: source.into(),
                path: String::new(),
                message: String::new(),
            });
        }
        let sections = config.into_engine_sections();
        assert_eq!(sections.len(), 3);
        assert_eq!(sections["codex"].errors[0].source, "codex_project");
        let omp = &sections["omp"];
        assert_eq!(
            omp.entries
                .iter()
                .map(|e| e.name.as_str())
                .collect::<Vec<_>>(),
            ["y", "Z", "Ä", "ä"]
        );
        assert_eq!(
            omp.errors
                .iter()
                .map(|e| e.source.as_str())
                .collect::<Vec<_>>(),
            ["omp_user", "omp_project"]
        );
    }

    #[test]
    fn runtime_snapshot_is_workspace_scoped_and_marks_session_end() {
        runtime::register_run("run-mcp-test", "/tmp/ws-mcp-test");
        runtime::record_from_run(
            "run-mcp-test",
            Some("session-1"),
            vec![
                ("alpha".to_string(), Some("connected".to_string())),
                (crate::computer_use::MCP_SERVER_NAME.to_string(), None),
            ],
            vec![
                "mcp__alpha__search".to_string(),
                "mcp__alpha__fetch".to_string(),
                "Bash".to_string(),
            ],
        );
        let section = runtime::claude_section(Some("/tmp/ws-mcp-test"));
        assert_eq!(section.status, "ready");
        assert_eq!(section.session_id.as_deref(), Some("session-1"));
        let alpha = section.entries.iter().find(|e| e.name == "alpha").unwrap();
        assert_eq!(alpha.tool_names, vec!["fetch", "search"]);
        assert!(!alpha.builtin);
        let builtin = section
            .entries
            .iter()
            .find(|e| e.name == crate::computer_use::MCP_SERVER_NAME)
            .unwrap();
        assert!(builtin.builtin);

        runtime::mark_run_ended("run-mcp-test");
        let ended = runtime::claude_section(Some("/tmp/ws-mcp-test"));
        assert_eq!(ended.status, "session_ended");
        assert_eq!(ended.entries.len(), 2);

        // 未注册的 run 不写快照。
        runtime::record_from_run("unknown-run", None, vec![("x".to_string(), None)], vec![]);
        let other = runtime::claude_section(Some("/tmp/ws-mcp-other"));
        assert_eq!(other.status, "no_session");
        assert!(other.entries.is_empty());
        assert_eq!(runtime::claude_section(None).status, "no_session");
    }
}
