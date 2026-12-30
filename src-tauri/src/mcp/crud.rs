use super::config::{self, read_text};
use super::sources::{
    self, write::verify_version, SOURCE_CLAUDE_LOCAL, SOURCE_CLAUDE_PROJECT, SOURCE_CLAUDE_USER,
    SOURCE_CODEX_PROJECT, SOURCE_CODEX_USER, SOURCE_OMP_PROJECT, SOURCE_OMP_USER,
};
use super::write_target::{opencode_file, workspace_config_file};
use super::{McpConfigEntry, McpCrudForm, McpError, McpServerInput, McpSourceInfo, WRITE_LOCK};
use crate::usage_limits::consent::{self, CredentialAccess};
use std::path::{Path, PathBuf};

mod json_config;
mod toml_config;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Adapter {
    Claude,
    Codex,
    Omp,
    OpenCode,
}

struct Target<'a> {
    source: &'a str,
    workspace: Option<&'a str>,
    adapter: Adapter,
    path: PathBuf,
    workspace_file: bool,
}

fn adapter_form(adapter: Adapter) -> McpCrudForm {
    McpCrudForm {
        transports: if matches!(adapter, Adapter::Claude | Adapter::Omp) {
            &["stdio", "http", "sse"]
        } else {
            &["stdio", "http"]
        },
        enabled_on_create: adapter != Adapter::Claude,
        working_directory: matches!(adapter, Adapter::Codex | Adapter::Omp),
    }
}

fn resolve<'a>(source: &'a str, workspace: Option<&'a str>) -> Result<Target<'a>, &'static str> {
    let workspace_file = matches!(
        source,
        SOURCE_CLAUDE_PROJECT | SOURCE_CODEX_PROJECT | SOURCE_OMP_PROJECT | "opencode_project"
    );
    let (adapter, path) = match source {
        SOURCE_CODEX_USER => (Adapter::Codex, config::codex_user_config_path()),
        SOURCE_CODEX_PROJECT => (
            Adapter::Codex,
            config::codex_project_config_path(Path::new(workspace.ok_or("workspace_required")?)),
        ),
        SOURCE_CLAUDE_USER => (Adapter::Claude, config::claude_user_config_path()),
        SOURCE_CLAUDE_LOCAL => {
            workspace.ok_or("workspace_required")?;
            (Adapter::Claude, config::claude_user_config_path())
        }
        SOURCE_CLAUDE_PROJECT => (
            Adapter::Claude,
            config::claude_project_config_path(Path::new(workspace.ok_or("workspace_required")?)),
        ),
        SOURCE_OMP_USER | SOURCE_OMP_PROJECT => {
            if workspace_file && workspace.is_none() {
                return Err("workspace_required");
            }
            let path = sources::candidate_paths(source, workspace)
                .into_iter()
                .next()
                .filter(|path| path.is_absolute())
                .ok_or("omp_config_path")?;
            (Adapter::Omp, path)
        }
        "opencode_user" | "opencode_project" => (Adapter::OpenCode, opencode_file(source, workspace)?),
        _ => return Err("unverified"),
    };
    let path = if workspace_file && adapter != Adapter::OpenCode {
        workspace_config_file(&path, Path::new(workspace.ok_or("workspace_required")?))?
    } else {
        path
    };
    Ok(Target {
        source,
        workspace,
        adapter,
        path,
        workspace_file,
    })
}

pub(super) fn source_info(source: &str, path: &Path, workspace: Option<&str>) -> McpSourceInfo {
    let (form, reason) = match resolve(source, workspace) {
        Ok(target) => (Some(adapter_form(target.adapter)), None),
        Err(reason) => (None, Some(reason)),
    };
    McpSourceInfo {
        source: source.to_owned(),
        path: path.to_string_lossy().into_owned(),
        exists: path.is_file(),
        creatable: form.is_some(),
        updatable: form.is_some(),
        deletable: form.is_some(),
        crud_form: form,
        crud_reason_code: reason.map(str::to_owned),
    }
}

pub(super) fn annotate_entry(entry: &mut McpConfigEntry, source: &McpSourceInfo) {
    entry.updatable = source.updatable;
    entry.deletable = source.deletable;
    entry.crud_reason_code = source.crud_reason_code.clone();
    if entry.engine == "opencode" && entry.writable {
        if let Some(reason) = &source.crud_reason_code {
            entry.writable = false;
            entry.readonly_reason_code = Some(reason.clone());
        }
    }
}

fn resolve_target<'a>(source: &'a str, workspace: Option<&'a str>) -> Result<Target<'a>, McpError> {
    resolve(source, workspace).map_err(|reason| McpError::new("readonly", reason))
}

fn entry_target<'a>(
    entry_id: &'a str,
    workspace: Option<&'a str>,
) -> Result<(Target<'a>, &'a str), McpError> {
    let (source, name) = entry_id
        .split_once(':')
        .ok_or_else(|| McpError::invalid("invalid_entry"))?;
    if name.trim().is_empty() {
        return Err(McpError::invalid("name_required"));
    }
    Ok((resolve_target(source, workspace)?, name))
}

// 增删改的错误信息都是原因码（`reason` 或 `reason:细节`），前端按
// `mcp.crudError.<reason>` 本地化。
fn missing_entry() -> McpError {
    McpError::not_found("not_found")
}

fn duplicate_entry() -> McpError {
    McpError::conflict("duplicate_name")
}

fn form_field_error(field: &str) -> McpError {
    McpError::format(format!("unsupported_field:{field}"))
}

fn changed_config() -> McpError {
    McpError::conflict("config_changed")
}

/// `expected` 可以是整个文件的版本，也可以是这一条的 `entry_version`：文件别处
/// 被改（Claude Code 运行中会频繁改写 `~/.claude.json`）但这一条没变时照常继续，
/// 写入时仍基于最新的文件内容。
fn check_version(target: &Target<'_>, raw: &str, name: &str, expected: &str) -> Result<(), McpError> {
    if expected.is_empty() {
        return Err(McpError::conflict("version_missing"));
    }
    if verify_version(raw, expected).is_ok() {
        return Ok(());
    }
    let current = match target.adapter {
        Adapter::Codex => toml_config::entry_version(raw, name)?,
        _ => json_config::entry_version(target, raw, name)?,
    };
    if current == expected {
        Ok(())
    } else {
        Err(changed_config())
    }
}

fn validate_transport(adapter: Adapter, input: &McpServerInput) -> Result<(), McpError> {
    let form = adapter_form(adapter);
    let valid = form.transports.contains(&input.transport.as_str())
        && match input.transport.as_str() {
            "stdio" => {
                !input.command.trim().is_empty()
                    && input.url.is_empty()
                    && input.headers.is_empty()
                    && (form.working_directory || input.cwd.is_empty())
            }
            _ => {
                input.command.is_empty()
                    && input.args.is_empty()
                    && input.cwd.is_empty()
                    && input.env.is_empty()
                    && reqwest::Url::parse(&input.url)
                        .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
            }
        };
    if !valid {
        return Err(McpError::invalid("invalid_transport"));
    }
    Ok(())
}

fn load_optional(path: &Path) -> Result<Option<String>, McpError> {
    match read_text(path) {
        Ok(raw) => Ok(Some(raw)),
        Err(error) if error.code == "not_found" => Ok(None),
        Err(error) => Err(error),
    }
}

impl Target<'_> {
    fn check_codex_scope_transport(&self, name: &str, transport: &str) -> Result<(), McpError> {
        let counterpart = match self.source {
            SOURCE_CODEX_PROJECT => Some(config::codex_user_config_path()),
            SOURCE_CODEX_USER => self.workspace.and_then(|workspace| {
                let root = Path::new(workspace);
                workspace_config_file(&config::codex_project_config_path(root), root).ok()
            }),
            _ => None,
        };
        if let Some(counterpart) = counterpart {
            if let Some(raw) = load_optional(&counterpart)? {
                if toml_config::has_opposite_transport_fields(&raw, name, transport)? {
                    return Err(McpError::new("readonly", "codex_scope_transport"));
                }
            }
        }
        Ok(())
    }

    fn save(&self, before: Option<&str>, updated: &str) -> Result<(), McpError> {
        let resolved = resolve_target(self.source, self.workspace)?;
        if resolved.path != self.path || load_optional(&self.path)?.as_deref() != before {
            return Err(changed_config());
        }
        if before == Some(updated) {
            return Ok(());
        }
        if self.source == SOURCE_CLAUDE_PROJECT {
            let workspace = self
                .workspace
                .ok_or_else(|| McpError::invalid("workspace_required"))?;
            config::validate_claude_project_approvals(Path::new(workspace))?;
        }
        if before.is_none() {
            if let Some(parent) = self.path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|error| McpError::from_io(error, parent))?;
            }
        }
        let write = if self.workspace_file {
            crate::settings::atomic_replace
        } else {
            crate::settings::atomic_write
        };
        write(&self.path, updated).map_err(McpError::internal)
    }

    fn entries(&self) -> Result<Vec<McpConfigEntry>, McpError> {
        match self.source {
            SOURCE_CODEX_USER | SOURCE_CODEX_PROJECT => config::read_codex_toml(&self.path, self.source),
            SOURCE_CLAUDE_USER | SOURCE_CLAUDE_LOCAL => {
                config::read_claude_json(&self.path, self.workspace)
            }
            SOURCE_CLAUDE_PROJECT => config::read_claude_project(Path::new(
                self.workspace
                    .ok_or_else(|| McpError::invalid("workspace_required"))?,
            )),
            _ => {
                let source = sources::SOURCES
                    .iter()
                    .find(|source| source.id == self.source)
                    .ok_or_else(|| McpError::invalid("unknown MCP source"))?;
                let mut entries = sources::read::read_json_source(source, &self.path)?;
                if self.adapter == Adapter::Omp {
                    if let Some(user_path) = sources::candidate_paths(SOURCE_OMP_USER, None).first() {
                        sources::apply_omp_server_lists(&mut entries, user_path);
                    }
                }
                Ok(entries)
            }
        }
    }

    fn reread(&self, name: &str) -> Result<McpConfigEntry, McpError> {
        let mut entry = self
            .entries()?
            .into_iter()
            .find(|entry| entry.source == self.source && entry.name == name)
            .ok_or_else(missing_entry)?;
        annotate_entry(
            &mut entry,
            &source_info(self.source, &self.path, self.workspace),
        );
        let mut section = super::McpConfigSection {
            entries: vec![entry],
            errors: Vec::new(),
        };
        super::launch::annotate(&mut section, self.workspace);
        section.entries.pop().ok_or_else(missing_entry)
    }
}

pub(super) fn read_raw(
    entry_id: &str,
    version: &str,
    workspace: Option<&str>,
    confirmed_path: Option<&str>,
) -> Result<McpServerInput, McpError> {
    let (mut target, name) = entry_target(entry_id, workspace)?;
    target.path = target
        .path
        .canonicalize()
        .map_err(|error| McpError::from_io(error, &target.path))?;
    consent::require(CredentialAccess::ConfigFile {
        path: &target.path,
        confirmed_path,
    })
    .map_err(|path| McpError::new("consent_required", path))?;
    let raw = read_text(&target.path)?;
    check_version(&target, &raw, name, version)?;
    match target.adapter {
        Adapter::Codex => toml_config::read(&raw, name),
        _ => json_config::read(&target, &raw, name),
    }
}

pub(super) fn create(
    source: &str,
    input: &McpServerInput,
    workspace: Option<&str>,
) -> Result<McpConfigEntry, McpError> {
    let _guard = WRITE_LOCK.lock();
    let target = resolve_target(source, workspace)?;
    let name = input.name.trim();
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(McpError::invalid("name_format"));
    }
    validate_transport(target.adapter, input)?;
    if !input.enabled && !adapter_form(target.adapter).enabled_on_create {
        return Err(McpError::invalid("disabled_create_unsupported"));
    }
    let raw = load_optional(&target.path)?;
    let updated = match target.adapter {
        Adapter::Codex => toml_config::create(raw.as_deref().unwrap_or_default(), name, input)?,
        _ => json_config::create(&target, raw.as_deref().unwrap_or("{}"), name, input)?,
    };
    target.check_codex_scope_transport(name, &input.transport)?;
    target.save(raw.as_deref(), &updated)?;
    target.reread(name)
}

pub(super) fn update(
    entry_id: &str,
    input: &McpServerInput,
    version: &str,
    workspace: Option<&str>,
) -> Result<McpConfigEntry, McpError> {
    let _guard = WRITE_LOCK.lock();
    let (target, name) = entry_target(entry_id, workspace)?;
    if name != input.name {
        return Err(McpError::invalid("name_locked"));
    }
    validate_transport(target.adapter, input)?;
    let raw = read_text(&target.path)?;
    check_version(&target, &raw, name, version)?;
    let updated = match target.adapter {
        Adapter::Codex => toml_config::update(&raw, name, input)?,
        _ => json_config::update(&target, &raw, name, input)?,
    };
    target.check_codex_scope_transport(name, &input.transport)?;
    target.save(Some(&raw), &updated)?;
    target.reread(name)
}

pub(super) fn delete(
    entry_id: &str,
    version: &str,
    workspace: Option<&str>,
) -> Result<(), McpError> {
    let _guard = WRITE_LOCK.lock();
    let (target, name) = entry_target(entry_id, workspace)?;
    let raw = read_text(&target.path)?;
    check_version(&target, &raw, name, version)?;
    let updated = match target.adapter {
        Adapter::Codex => toml_config::delete(&raw, name)?,
        _ => json_config::delete(&target, &raw, name)?,
    };
    target.save(Some(&raw), &updated)?;
    if target
        .entries()?
        .iter()
        .any(|entry| entry.source == target.source && entry.name == name)
    {
        return Err(McpError::conflict("still_present"));
    }
    Ok(())
}

#[cfg(test)]
mod regression;
