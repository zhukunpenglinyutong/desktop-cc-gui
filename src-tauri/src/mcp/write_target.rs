use super::config::{
    claude_project_config_path, claude_project_settings_path, codex_project_config_path,
};
use super::{sources, McpError};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

pub(super) fn workspace_config_file(
    path: &Path,
    workspace: &Path,
) -> Result<PathBuf, &'static str> {
    let mut file = workspace
        .canonicalize()
        .map_err(|_| "unsafe_workspace_file")?;
    let relative = path
        .strip_prefix(workspace)
        .map_err(|_| "unsafe_workspace_file")?;
    if !file.is_dir() || relative.as_os_str().is_empty() {
        return Err("unsafe_workspace_file");
    }
    let mut components = relative.components().peekable();
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            return Err("unsafe_workspace_file");
        };
        file.push(name);
        match file.symlink_metadata() {
            Ok(meta) => {
                let correct_kind = if components.peek().is_some() {
                    meta.is_dir()
                } else {
                    meta.is_file()
                };
                if !correct_kind
                    || meta.file_type().is_symlink()
                    || file.canonicalize().ok().as_ref() != Some(&file)
                {
                    return Err("unsafe_workspace_file");
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            _ => return Err("unsafe_workspace_file"),
        }
    }
    Ok(file)
}

pub(super) fn project_toggle_file(source: &str, workspace: &Path) -> Result<PathBuf, McpError> {
    let check = |file: &Path| {
        workspace_config_file(file, workspace).map_err(|reason| McpError::new("readonly", reason))
    };
    match source {
        sources::SOURCE_CODEX_PROJECT => check(&codex_project_config_path(workspace)),
        sources::SOURCE_CLAUDE_PROJECT => {
            check(&claude_project_config_path(workspace))?;
            check(&claude_project_settings_path(workspace))
        }
        "omp_project" => check(&workspace.join(".omp").join("mcp.json")),
        _ => Err(McpError::invalid("unknown project MCP toggle source")),
    }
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

#[cfg(target_os = "macos")]
fn has_opencode_managed_preferences() -> bool {
    let dir = Path::new("/Library/Managed Preferences");
    let domain = "ai.opencode.managed.plist";
    has_config_file(&dir.join(domain))
        || std::env::var_os("USER")
            .filter(|user| !user.is_empty())
            .is_some_and(|user| has_config_file(&dir.join(user).join(domain)))
}

pub(super) fn opencode_file(
    source: &str,
    workspace: Option<&str>,
) -> Result<PathBuf, &'static str> {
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
    #[cfg(target_os = "macos")]
    if has_opencode_managed_preferences() {
        return Err("opencode_override");
    }
    if source == "opencode_project"
        && std::env::var("OPENCODE_DISABLE_PROJECT_CONFIG")
            .is_ok_and(|value| value.eq_ignore_ascii_case("true") || value == "1")
    {
        return Err("opencode_override");
    }

    let candidates = sources::candidate_paths(source, workspace);
    let default = candidates.first().ok_or("workspace_required")?;
    let mut existing = candidates
        .iter()
        .filter(|candidate| has_config_file(candidate));
    let plain = existing.next().unwrap_or(default);
    if existing.next().is_some() || plain.extension().is_some_and(|ext| ext == "jsonc") {
        return Err("opencode_alternate_file");
    }
    if !plain.is_absolute() {
        return Err("opencode_override");
    }
    if has_opencode_files(&crate::paths::home_dir().join(".opencode")) {
        return Err("opencode_alternate_file");
    }
    if source == "opencode_project"
        && Path::new(workspace.ok_or("workspace_required")?)
            .ancestors()
            .skip(1)
            .any(|parent| {
                has_opencode_files(parent) || has_opencode_files(&parent.join(".opencode"))
            })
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
    if source == "opencode_project" {
        workspace_config_file(plain, Path::new(workspace.ok_or("workspace_required")?))
    } else {
        Ok(plain.to_path_buf())
    }
}
