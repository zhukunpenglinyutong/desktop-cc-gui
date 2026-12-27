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

use serde_json::Value;
use std::path::{Path, PathBuf};
use toml_edit::{DocumentMut, Item};

mod channel;
mod migration;
mod render;

pub(crate) use channel::channel_env;
use channel::{channel_field, codex_api_key, non_empty_str};
pub(crate) use migration::migrate_legacy;
pub(crate) use render::render_grok;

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
pub fn provider_file_paths(engine: String) -> Vec<String> {
    targets(&engine)
        .iter()
        .map(|t| t.path.display().to_string())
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
}

/// Editable draft of one official file, matched back to a declared target by
/// exact path so the client can never name an arbitrary file.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct OfficialConfigDraft {
    pub path: String,
    pub content: String,
}

fn file_format(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("toml") => "toml",
        _ => "json",
    }
}

/// Files of the engine's 官方配置, in pane order. Empty for engines without
/// a native config file (pi/omp/dsh — their official state lives in auth
/// stores edited by their own sections).
#[tauri::command]
pub fn official_config_read(engine: String) -> Result<Vec<OfficialConfigFile>, String> {
    let config = crate::config::read_config()?;
    let section = config
        .section(&engine)
        .ok_or_else(|| format!("unknown engine: {engine}"))?;
    migrate_legacy(&engine, section)?;
    targets(&engine)
        .iter()
        .map(|t| {
            let content = match std::fs::read_to_string(&t.path) {
                Ok(content) => Ok(content),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
                Err(e) => Err(format!("read {}: {e}", t.path.display())),
            }?;
            Ok(OfficialConfigFile {
                path: t.path.display().to_string(),
                format: file_format(&t.path),
                content,
                exists: t.path.exists(),
            })
        })
        .collect()
}

/// Overwrite 官方配置 files. Native files stay the official configuration
/// (channels inject env at spawn and never rewrite them), so editing is
/// always allowed. Everything is validated before any write.
#[tauri::command]
pub fn official_config_write(
    store: tauri::State<'_, crate::config::ConfigStore>,
    engine: String,
    files: Vec<OfficialConfigDraft>,
) -> Result<(), String> {
    let _guard = store.0.lock().map_err(|e| e.to_string())?;
    let config = crate::config::read_config()?;
    let section = config
        .section(&engine)
        .ok_or_else(|| format!("unknown engine: {engine}"))?;
    let targets = targets(&engine);
    if targets.is_empty() {
        return Err(format!("engine {engine} has no editable official config"));
    }
    for draft in &files {
        let target = targets
            .iter()
            .find(|t| t.path.display().to_string() == draft.path)
            .ok_or_else(|| format!("{} is not an official config file of {engine}", draft.path))?;
        validate_official(target, &draft.content)?;
    }
    migrate_legacy(&engine, section)?;
    for draft in &files {
        let target = targets
            .iter()
            .find(|t| t.path.display().to_string() == draft.path)
            .expect("validated above");
        write_official(target, &draft.content)?;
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

fn write_official(target: &Target, content: &str) -> Result<(), String> {
    if let Some(dir) = target.path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
    }
    // Legacy snapshots are recovery material, never an editor write target.
    crate::settings::atomic_write(&target.path, content)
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
    let configured_model = channel_field(engine, provider, "model").or_else(|| {
        if engine != "codex" {
            return None;
        }
        provider
            .pointer("/settingsConfig/config")
            .and_then(Value::as_str)
            .and_then(|text| text.parse::<DocumentMut>().ok())
            .and_then(|doc| doc.get("model").and_then(Item::as_str).map(str::to_string))
    });
    SafeProviderProbeConfig {
        name,
        base_url: channel_field(engine, provider, "baseUrl"),
        api_key: if engine == "codex" {
            codex_api_key(provider)
        } else {
            channel_field(engine, provider, "apiKey")
        },
        configured_model,
    }
}

#[cfg(test)]
mod tests;
