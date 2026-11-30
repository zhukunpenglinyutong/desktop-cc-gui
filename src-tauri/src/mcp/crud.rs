use super::config::{self, read_text};
use super::sources::{
    self, write::verify_version, SOURCE_CLAUDE_LOCAL, SOURCE_CLAUDE_PROJECT, SOURCE_CLAUDE_USER,
    SOURCE_CODEX_USER,
};
use super::{McpConfigEntry, McpCrudForm, McpError, McpServerInput, McpSourceInfo, WRITE_LOCK};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

mod json_config;
mod toml_config;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Adapter {
    Claude,
    Codex,
    OpenCode,
    Grok,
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
        transports: if adapter == Adapter::Claude {
            &["stdio", "http", "sse"]
        } else {
            &["stdio", "http"]
        },
        enabled_on_create: adapter != Adapter::Claude,
        working_directory: adapter == Adapter::Codex,
    }
}

fn resolve<'a>(source: &'a str, workspace: Option<&'a str>) -> Result<Target<'a>, &'static str> {
    let workspace_file = matches!(source, SOURCE_CLAUDE_PROJECT | "opencode_project");
    let (adapter, path) = match source {
        SOURCE_CODEX_USER => (Adapter::Codex, config::codex_user_config_path()),
        SOURCE_CLAUDE_USER => (Adapter::Claude, config::claude_user_config_path()),
        SOURCE_CLAUDE_LOCAL => {
            workspace.ok_or("workspace_required")?;
            (Adapter::Claude, config::claude_user_config_path())
        }
        SOURCE_CLAUDE_PROJECT => (
            Adapter::Claude,
            config::claude_project_config_path(Path::new(workspace.ok_or("workspace_required")?)),
        ),
        "opencode_user" | "opencode_project" => {
            (Adapter::OpenCode, opencode_path(source, workspace)?)
        }
        "grok_user" => (
            Adapter::Grok,
            sources::candidate_paths(source, None)
                .into_iter()
                .next()
                .ok_or("unverified")?,
        ),
        _ => return Err("unverified"),
    };
    let path = if workspace_file {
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

fn workspace_config_file(path: &Path, workspace: &Path) -> Result<PathBuf, &'static str> {
    let root = workspace
        .canonicalize()
        .map_err(|_| "unsafe_workspace_file")?;
    let parent = path
        .parent()
        .ok_or("unsafe_workspace_file")?
        .canonicalize()
        .map_err(|_| "unsafe_workspace_file")?;
    if !root.is_dir() || !parent.starts_with(&root) {
        return Err("unsafe_workspace_file");
    }
    let file = parent.join(path.file_name().ok_or("unsafe_workspace_file")?);
    match file.symlink_metadata() {
        Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => {
            if file.canonicalize().ok().as_ref() != Some(&file) {
                return Err("unsafe_workspace_file");
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        _ => return Err("unsafe_workspace_file"),
    }
    Ok(file)
}

fn env_is_set(key: &str) -> bool {
    std::env::var_os(key).is_some_and(|value| !value.is_empty())
}

fn has_config_file(path: &Path) -> bool {
    path.symlink_metadata()
        .err()
        .is_none_or(|error| error.kind() != ErrorKind::NotFound)
}

fn has_opencode_files(dir: &Path) -> bool {
    ["opencode.json", "opencode.jsonc"]
        .iter()
        .any(|name| has_config_file(&dir.join(name)))
}

fn opencode_managed_dir() -> PathBuf {
    if cfg!(windows) {
        let program_data = std::env::var_os("ProgramData").filter(|value| !value.is_empty());
        return program_data
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
            .join("opencode");
    }
    if cfg!(target_os = "macos") {
        PathBuf::from("/Library/Application Support/opencode")
    } else {
        PathBuf::from("/etc/opencode")
    }
}

fn opencode_path(source: &str, workspace: Option<&str>) -> Result<PathBuf, &'static str> {
    if [
        "OPENCODE_CONFIG",
        "OPENCODE_CONFIG_DIR",
        "OPENCODE_CONFIG_CONTENT",
        "OPENCODE_MANAGED_CONFIG_DIR",
        "OPENCODE_TEST_MANAGED_CONFIG_DIR",
    ]
    .into_iter()
    .any(env_is_set)
    {
        return Err("opencode_override");
    }
    if has_opencode_files(&opencode_managed_dir()) {
        return Err("opencode_override");
    }
    if source == "opencode_project"
        && std::env::var("OPENCODE_DISABLE_PROJECT_CONFIG")
            .is_ok_and(|value| value.eq_ignore_ascii_case("true") || value == "1")
    {
        return Err("opencode_override");
    }

    let candidates = sources::candidate_paths(source, workspace);
    let mut candidates = candidates.into_iter();
    let plain = candidates.next().ok_or("workspace_required")?;
    if candidates.any(|candidate| has_config_file(&candidate)) {
        return Err("opencode_alternate_file");
    }
    if has_opencode_files(&crate::paths::home_dir().join(".opencode")) {
        return Err("opencode_alternate_file");
    }
    if source == "opencode_project"
        && Path::new(workspace.ok_or("workspace_required")?)
            .ancestors()
            .skip(1)
            .any(|parent| has_opencode_files(&parent.join(".opencode")))
    {
        return Err("opencode_alternate_file");
    }
    if source == "opencode_user"
        && [
            plain.with_file_name("config.json"),
            plain.with_file_name("config"),
        ]
        .iter()
        .any(|candidate| has_config_file(candidate))
    {
        return Err("opencode_alternate_file");
    }
    Ok(plain)
}

pub(super) fn source_info(source: &str, path: &Path, workspace: Option<&str>) -> McpSourceInfo {
    let (form, reason, updatable) = match resolve(source, workspace) {
        Ok(target) if target.adapter == Adapter::Grok => (
            Some(adapter_form(target.adapter)),
            Some("grok_edit_unverified"),
            false,
        ),
        Ok(target) => (Some(adapter_form(target.adapter)), None, true),
        Err(reason) => (None, Some(reason), false),
    };
    McpSourceInfo {
        source: source.to_owned(),
        path: path.to_string_lossy().into_owned(),
        exists: path.is_file(),
        creatable: form.is_some(),
        updatable,
        crud_form: form,
        crud_reason_code: reason.map(str::to_owned),
    }
}

pub(super) fn annotate_entry(entry: &mut McpConfigEntry, source: &McpSourceInfo) {
    entry.updatable = source.updatable;
    entry.deletable = source.creatable;
    entry.crud_reason_code = source.crud_reason_code.clone();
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
        .ok_or_else(|| McpError::invalid("invalid MCP entry id"))?;
    if name.trim().is_empty() {
        return Err(McpError::invalid("MCP server name must not be empty"));
    }
    Ok((resolve_target(source, workspace)?, name))
}

fn missing_entry() -> McpError {
    McpError::not_found("MCP server not found")
}

fn duplicate_entry() -> McpError {
    McpError::conflict("An MCP server with this name already exists")
}

fn form_field_error(field: &str) -> McpError {
    McpError::format(format!(
        "MCP configuration field '{field}' cannot be edited in this form"
    ))
}

fn check_version(raw: &str, expected: &str) -> Result<(), McpError> {
    if expected.is_empty() {
        return Err(McpError::conflict(
            "MCP configuration version is missing; refresh and try again",
        ));
    }
    verify_version(raw, expected)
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
        return Err(McpError::invalid(
            "Specify a supported MCP transport with a command or HTTP(S) URL",
        ));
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
    fn save(&self, before: Option<&str>, updated: &str) -> Result<(), McpError> {
        let resolved = resolve_target(self.source, self.workspace)?;
        if resolved.path != self.path || load_optional(&self.path)?.as_deref() != before {
            return Err(McpError::conflict(
                "MCP configuration changed; refresh and try again",
            ));
        }
        if before == Some(updated) {
            return Ok(());
        }
        if self.source == SOURCE_CLAUDE_PROJECT {
            let workspace = self
                .workspace
                .ok_or_else(|| McpError::invalid("Workspace required"))?;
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
            SOURCE_CODEX_USER => config::read_codex_toml(&self.path, self.source),
            SOURCE_CLAUDE_USER | SOURCE_CLAUDE_LOCAL => {
                config::read_claude_json(&self.path, self.workspace)
            }
            SOURCE_CLAUDE_PROJECT => config::read_claude_project(Path::new(
                self.workspace
                    .ok_or_else(|| McpError::invalid("Workspace required"))?,
            )),
            _ => {
                let source = sources::SOURCES
                    .iter()
                    .find(|source| source.id == self.source)
                    .ok_or_else(|| McpError::invalid("unknown MCP source"))?;
                if self.adapter == Adapter::Grok {
                    sources::read::read_toml_source(source, &self.path)
                } else {
                    sources::read::read_json_source(source, &self.path)
                }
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
) -> Result<McpServerInput, McpError> {
    let (target, name) = entry_target(entry_id, workspace)?;
    if target.adapter == Adapter::Grok {
        return Err(McpError::new("readonly", "grok_edit_unverified"));
    }
    let raw = read_text(&target.path)?;
    check_version(&raw, version)?;
    match target.adapter {
        Adapter::Codex => toml_config::read(&raw, name),
        _ => json_config::read(&target, &raw, name),
    }
}

pub(super) fn create(
    source: &str,
    input: &McpServerInput,
    workspace: Option<&str>,
    grok_workspaces: &[String],
) -> Result<McpConfigEntry, McpError> {
    let _guard = WRITE_LOCK.lock();
    let target = resolve_target(source, workspace)?;
    let name = input.name.trim();
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(McpError::invalid(
            "Use letters, digits, hyphens, or underscores for the MCP server name",
        ));
    }
    validate_transport(target.adapter, input)?;
    if !input.enabled && !adapter_form(target.adapter).enabled_on_create {
        return Err(McpError::invalid(
            "This source does not support creating a disabled MCP server",
        ));
    }
    let raw = load_optional(&target.path)?;
    let updated = match target.adapter {
        Adapter::Codex | Adapter::Grok => toml_config::create(
            raw.as_deref().unwrap_or_default(),
            target.adapter,
            name,
            input,
        )?,
        _ => json_config::create(&target, raw.as_deref().unwrap_or("{}"), name, input)?,
    };
    if target.adapter == Adapter::Grok {
        toml_config::check_grok_shared_name(
            raw.as_deref().unwrap_or_default(),
            &updated,
            name,
            workspace,
            grok_workspaces,
        )?;
    }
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
    if target.adapter == Adapter::Grok {
        return Err(McpError::new("readonly", "grok_edit_unverified"));
    }
    if name != input.name {
        return Err(McpError::invalid("The MCP server name cannot be changed"));
    }
    validate_transport(target.adapter, input)?;
    let raw = read_text(&target.path)?;
    check_version(&raw, version)?;
    let updated = match target.adapter {
        Adapter::Codex => toml_config::update(&raw, name, input)?,
        _ => json_config::update(&target, &raw, name, input)?,
    };
    target.save(Some(&raw), &updated)?;
    target.reread(name)
}

pub(super) fn delete(
    entry_id: &str,
    version: &str,
    workspace: Option<&str>,
    grok_workspaces: &[String],
) -> Result<(), McpError> {
    let _guard = WRITE_LOCK.lock();
    let (target, name) = entry_target(entry_id, workspace)?;
    let raw = read_text(&target.path)?;
    check_version(&raw, version)?;
    let updated = match target.adapter {
        Adapter::Codex | Adapter::Grok => toml_config::delete(&raw, target.adapter, name)?,
        _ => json_config::delete(&target, &raw, name)?,
    };
    if target.adapter == Adapter::Grok {
        toml_config::check_grok_shared_name(&raw, &updated, name, workspace, grok_workspaces)?;
    }
    target.save(Some(&raw), &updated)?;
    if target
        .entries()?
        .iter()
        .any(|entry| entry.source == target.source && entry.name == name)
    {
        return Err(McpError::conflict(
            "MCP server is still present; refresh and try again",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod regression;
