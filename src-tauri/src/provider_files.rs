//! Channel env injection, official-file editing, and safe retirement of old
//! file-materialization backups. Switches never materialize a new channel.
//!
//! Switching a channel stores the id in our config (`section.current`) and
//! applies process-scoped channel env/config to that send. Native CLI files
//! (`~/.claude/settings.json`, `~/.codex/config.toml`, …) stay the official
//! configuration: concurrent sessions of the same engine can run different
//! channels without clobbering each other, and `--resume` still finds history
//! in the CLI's real home.
//!
//! OpenCode and Qoder keep their native configuration and authentication;
//! these engines declare no file targets for channel switching.
//!
//! Legacy renderers identify old managed content before one-time restoration.
//! Unknown edits stop migration; the original and pre-migration files survive.

use crate::usage_limits::consent::{self, CredentialAccess};
use serde_json::Value;
use std::path::{Path, PathBuf};
use toml_edit::{DocumentMut, Item};

mod channel;
mod migration;
mod render;

use channel::{channel_field, codex_api_key, non_empty_str, probe_field, raw_env_value};
pub(crate) use migration::migrate_legacy;
pub(crate) use render::render_grok;

pub(crate) fn channel_env(
    engine: &str,
    provider: &Value,
) -> Result<std::collections::HashMap<String, String>, String> {
    let mut env = channel::channel_env(engine, provider)?;
    if engine == "codex" {
        let config = crate::engine::codex::channel_document(provider)?;
        if config.contains_key("model_provider") || config.contains_key("model_providers") {
            if let Some((_, url)) = crate::engine::codex::channel_endpoint(&config, Some(&env))? {
                env.retain(|key, _| !key.eq_ignore_ascii_case("OPENAI_BASE_URL"));
                env.insert("OPENAI_BASE_URL".into(), url);
            }
        }
    }
    Ok(env)
}

// ── File targets & backups ──────────────────────────────────────────────────

struct Target {
    path: PathBuf,
    backup: PathBuf,
}

/// Native files exposed by the official editor, with legacy backup paths.
fn targets(engine: &str) -> Vec<Target> {
    let home = |env_key: Option<&str>, default: &str| crate::engine::engine_home(env_key, default);
    let backup_dir = crate::paths::app_home()
        .join("provider-backups")
        .join(engine);
    let target = |path: PathBuf, name: &str| Target {
        path,
        backup: backup_dir.join(name),
    };
    match engine {
        "claude" => vec![target(
            home(Some("CLAUDE_CONFIG_DIR"), ".claude").join("settings.json"),
            "settings.json",
        )],
        "codex" => {
            let home = crate::engine::codex_home();
            vec![
                target(home.join("config.toml"), "config.toml"),
                target(home.join("auth.json"), "auth.json"),
            ]
        }
        "kimi" => vec![target(
            home(Some("KIMI_CODE_HOME"), ".kimi-code").join("config.toml"),
            "config.toml",
        )],
        "grok" => vec![target(
            home(Some("GROK_HOME"), ".grok").join("config.toml"),
            "config.toml",
        )],
        "codebuddy" => vec![target(
            home(Some("CODEBUDDY_CONFIG_DIR"), ".codebuddy").join("settings.json"),
            "settings.json",
        )],
        "agy" => vec![target(
            crate::engine::agy::agy_home().join("settings.json"),
            "settings.json",
        )],
        _ => Vec::new(),
    }
}

fn absent_marker(backup: &Path) -> PathBuf {
    backup.with_extension("absent")
}

/// Native config files of `engine` (the 官方配置 editor's pane list). Empty for
/// engines whose official state lives in auth stores (pi/omp/dsh).
#[tauri::command]
pub fn provider_file_paths(engine: String) -> Result<Vec<String>, String> {
    targets(&engine)
        .iter()
        .map(|target| {
            crate::files::canonicalize_lenient(&target.path)?
                .into_os_string()
                .into_string()
                .map_err(|_| "official config path is not valid UTF-8".to_string())
        })
        .collect()
}

// ── 官方配置 editing ────────────────────────────────────────────────────────

/// One editable file of an engine's 官方配置 (the CLI's own config), one pane
/// of the edit dialog.
#[derive(Debug, Clone, serde::Serialize)]
pub struct OfficialConfigFile {
    /// Absolute path — the pane label, and the write-back key.
    pub path: String,
    /// Editor language mode, derived from the extension.
    pub format: &'static str,
    /// Live file content; "" when absent (`exists` distinguishes).
    pub content: String,
    pub exists: bool,
    pub version: String,
}

/// Editable draft of one official file, matched back to a declared target by
/// exact path so the client can never name an arbitrary file.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct OfficialConfigDraft {
    pub path: String,
    pub content: String,
    pub version: String,
}

fn file_format(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("toml") => "toml",
        _ => "json",
    }
}

const CONFIG_CHANGED: &str = "CCGUI_OFFICIAL_CONFIG_CHANGED";
const ABSENT: &str = "absent";

fn official_version(content: Option<&str>) -> String {
    use sha2::{Digest, Sha256};
    match content {
        Some(text) => format!("{:x}", Sha256::digest(text.as_bytes())),
        None => ABSENT.into(),
    }
}

/// The desktop user confirms the actual files, including symlink destinations.
/// Check the whole set before migration can inspect a single native file.
fn confirmed_targets(engine: &str, confirmed_paths: &[String]) -> Result<Vec<Target>, String> {
    let targets = targets(engine);
    if targets.len() != confirmed_paths.len() {
        return Err(CONFIG_CHANGED.into());
    }
    for (target, path) in targets.iter().zip(confirmed_paths) {
        let resolved = crate::files::canonicalize_lenient(&target.path)?;
        consent::require(CredentialAccess::ConfigFile {
            path: &resolved,
            confirmed_path: Some(path),
        })
        .map_err(|_| CONFIG_CHANGED.to_string())?;
    }
    Ok(targets)
}

fn prepare_editor(engine: &str, targets: &[Target]) -> Result<(), String> {
    let config = crate::config::read_config()?;
    let section = config
        .section(engine)
        .ok_or_else(|| format!("unknown engine: {engine}"))?;
    if section.current.as_deref() == Some(crate::config::DISABLED_PROVIDER_ID) {
        return Err(format!("engine {engine} is disabled"));
    }
    migration::migrate_targets(engine, section, targets)
}

#[tauri::command]
pub fn official_config_read(
    engine: String,
    confirmed_paths: Vec<String>,
) -> Result<Vec<OfficialConfigFile>, String> {
    let targets = confirmed_targets(&engine, &confirmed_paths)?;
    prepare_editor(&engine, &targets)?;
    targets
        .iter()
        .zip(confirmed_paths)
        .map(|(target, path)| {
            let content = migration::read_optional(Path::new(&path))?;
            Ok(OfficialConfigFile {
                path,
                format: file_format(&target.path),
                version: official_version(content.as_deref()),
                exists: content.is_some(),
                content: content.unwrap_or_default(),
            })
        })
        .collect()
}

#[tauri::command]
pub fn official_config_write(
    store: tauri::State<'_, crate::config::ConfigStore>,
    engine: String,
    files: Vec<OfficialConfigDraft>,
    confirmed_paths: Vec<String>,
) -> Result<(), String> {
    let _guard = store.0.lock().map_err(|e| e.to_string())?;
    let targets = confirmed_targets(&engine, &confirmed_paths)?;
    if targets.is_empty() {
        return Err(format!("engine {engine} has no editable official config"));
    }
    let mut seen = std::collections::HashSet::new();
    for draft in &files {
        let index = confirmed_paths
            .iter()
            .position(|path| path == &draft.path)
            .ok_or_else(|| format!("not an official config file of {engine}"))?;
        if !seen.insert(index) {
            return Err("duplicate official config draft".into());
        }
        validate_official(&targets[index], &draft.content)?;
    }
    prepare_editor(&engine, &targets)?;
    // Reject an already stale multi-file edit before publishing any part.
    for draft in &files {
        check_version(Path::new(&draft.path), &draft.version)?;
    }
    for draft in &files {
        write_official(Path::new(&draft.path), &draft.content, &draft.version)?;
    }
    Ok(())
}

fn check_version(path: &Path, expected: &str) -> Result<(), String> {
    if crate::files::canonicalize_lenient(path)? != path
        || official_version(migration::read_optional(path)?.as_deref()) != expected
    {
        return Err(CONFIG_CHANGED.into());
    }
    Ok(())
}

fn validate_official(target: &Target, content: &str) -> Result<(), String> {
    match file_format(&target.path) {
        "toml" => {
            content
                .parse::<DocumentMut>()
                .map_err(|e| format!("invalid TOML in {}: {e}", target.path.display()))?;
        }
        _ => {
            let value: Value = serde_json::from_str(content)
                .map_err(|e| format!("invalid JSON in {}: {e}", target.path.display()))?;
            if !value.is_object() {
                return Err(format!("{} must be a JSON object", target.path.display()));
            }
        }
    }
    Ok(())
}

fn write_official(path: &Path, content: &str, expected: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
    }
    crate::settings::publish_staged(path, content, |tmp| {
        // Never replace a file the CLI created while the editor was open.
        if expected == ABSENT {
            return crate::files::rename_exclusive(tmp, path).map_err(|e| {
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    CONFIG_CHANGED.to_string()
                } else {
                    format!("create {}: {e}", path.display())
                }
            });
        }
        check_version(path, expected)?;
        std::fs::rename(tmp, path).map_err(|e| format!("rename {}: {e}", path.display()))
    })
}

/// Minimal channel fields needed by the internal model-catalog service. This
/// type must never be serialized into a plugin DTO: endpoint and credential
/// values are used only to perform an explicitly requested refresh.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SafeProviderProbeConfig {
    pub name: String,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub configured_model: Option<String>,
}

pub(crate) fn safe_provider_probe_config(
    engine: &str,
    provider: &Value,
) -> SafeProviderProbeConfig {
    let name = non_empty_str(provider.get("name")).unwrap_or_else(|| "Provider".to_string());
    let configured_model = if engine == "codex" {
        provider
            .pointer("/settingsConfig/config")
            .and_then(Value::as_str)
            .and_then(|text| text.parse::<DocumentMut>().ok())
            .and_then(|doc| {
                doc.get("model")
                    .and_then(Item::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .or_else(|| channel_field(engine, provider, "model"))
    } else if engine == "claude" {
        probe_field(engine, provider, "model")
            .or_else(|| non_empty_str(provider.pointer("/settingsConfig/model")))
    } else {
        probe_field(engine, provider, "model")
    };
    SafeProviderProbeConfig {
        name,
        base_url: if engine == "codex" {
            // Invalid or ambiguous documents have no safe probe destination.
            channel_env(engine, provider)
                .ok()
                .and_then(|mut env| env.remove("OPENAI_BASE_URL"))
        } else {
            probe_field(engine, provider, "baseUrl")
        },
        api_key: if engine == "codex" {
            codex_api_key(provider)
        } else if engine == "claude" {
            probe_field(engine, provider, "apiKey")
                .or_else(|| raw_env_value(provider, "ANTHROPIC_API_KEY"))
        } else {
            probe_field(engine, provider, "apiKey")
        },
        configured_model,
    }
}

#[cfg(test)]
mod tests;
