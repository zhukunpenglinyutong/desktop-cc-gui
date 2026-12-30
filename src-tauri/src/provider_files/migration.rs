//! Retire old managed files once. Plan every file of an engine before
//! touching any of them, then re-check the live bytes immediately before use.

use super::render::{render_claude, render_codex, render_codex_auth, render_grok, render_kimi};
use super::{absent_marker, file_format, targets, Target};
use crate::config::{DISABLED_PROVIDER_ID, LEGACY_LOCAL_CONFIG_TOML_ID, LOCAL_PROVIDER_ID};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Retire the old file-materialization state before its provider records can
/// change. Only an identified legacy rendering is restored. All originals
/// and the pre-migration live files remain available for recovery.
pub(crate) fn migrate_legacy(
    engine: &str,
    section: &crate::config::ProviderSection,
) -> Result<(), String> {
    migrate_targets(engine, section, &targets(engine))
}

pub(super) fn read_optional(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("read {}: {e}", path.display())),
    }
}

struct Migration<'a> {
    target: &'a Target,
    marker: PathBuf,
    live: Option<String>,
    original: Option<String>,
    restore_original: bool,
}

pub(super) fn migrate_targets(
    engine: &str,
    section: &crate::config::ProviderSection,
    targets: &[Target],
) -> Result<(), String> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock().map_err(|e| e.to_string())?;
    let mut plans = Vec::new();
    for target in targets {
        if let Some(plan) = plan_migration(target, engine, section)? {
            plans.push(plan);
        }
    }
    // Validate the whole engine (including Codex auth) before any restore.
    for plan in plans {
        plan.apply()?;
    }
    Ok(())
}

fn plan_migration<'a>(
    target: &'a Target,
    engine: &str,
    section: &crate::config::ProviderSection,
) -> Result<Option<Migration<'a>>, String> {
    let marker = target.backup.with_extension("migrated");
    // Once retired, this backup must never be applied to a subsequently
    // selected CLI home. The marker keeps the old path for recovery only.
    if read_optional(&marker)?.is_some() {
        return Ok(None);
    }
    let original = read_optional(&target.backup)?;
    if original.is_none() && !absent_marker(&target.backup).exists() {
        return Ok(None);
    }
    let live = read_optional(&target.path)?;
    let changed = live != original;
    let restore_original = changed
        && live.as_deref().is_some_and(|text| {
            matches_legacy_rendering(target, engine, section, original.as_deref(), text)
        });
    if changed && !restore_original && !uses_official_config(section) {
        return Err(format!(
            "CCGUI_PROVIDER_MIGRATION_CONFLICT:{}",
            serde_json::json!({
                "path": target.path.to_string_lossy(),
                "backup": target.backup.to_string_lossy(),
            })
        ));
    }
    Ok(Some(Migration {
        target,
        marker,
        live,
        original,
        restore_original,
    }))
}

fn uses_official_config(section: &crate::config::ProviderSection) -> bool {
    let current = if section.current.as_deref() == Some(DISABLED_PROVIDER_ID) {
        section.disabled_from.as_deref()
    } else {
        section.current.as_deref()
    };
    matches!(
        current,
        None | Some("") | Some(LOCAL_PROVIDER_ID) | Some(LEGACY_LOCAL_CONFIG_TOML_ID)
    )
}

fn matches_legacy_rendering(
    target: &Target,
    engine: &str,
    section: &crate::config::ProviderSection,
    original: Option<&str>,
    live: &str,
) -> bool {
    let json = file_format(&target.path) == "json";
    let base = original.unwrap_or(if json { "{}" } else { "" });
    let actual = json
        .then(|| serde_json::from_str::<Value>(live).ok())
        .flatten();
    section.providers.values().any(|provider| {
        let rendered = match engine {
            "claude" => render_claude(base, provider),
            "codex"
                if target
                    .path
                    .file_name()
                    .is_some_and(|name| name == "auth.json") =>
            {
                render_codex_auth(base, provider)
            }
            "codex" => render_codex(base, provider),
            "kimi" => render_kimi(base, provider),
            "grok" => render_grok(base, provider),
            _ => return false,
        };
        let Ok(expected) = rendered else {
            return false;
        };
        // JSON property order was not stable in the old writer.
        // For TOML require exact bytes, including user comments.
        if json {
            actual.as_ref().is_some_and(|value| {
                serde_json::from_str::<Value>(&expected).as_ref().ok() == Some(value)
            })
        } else {
            live == expected
        }
    })
}

impl Migration<'_> {
    fn apply(self) -> Result<(), String> {
        let Self {
            target,
            marker,
            live,
            original,
            restore_original,
        } = self;
        if read_optional(&target.path)? != live {
            return Err(format!(
                "{} changed during provider migration; retry",
                target.path.display()
            ));
        }
        if restore_original {
            if let Some(live) = live.as_deref() {
                let archive = target.backup.with_extension("pre-migration");
                // Never overwrite an earlier recovery copy after a failed run.
                if !archive.exists() {
                    crate::settings::atomic_write(&archive, live)?;
                }
            }
            if let Some(original) = original.as_deref() {
                crate::settings::atomic_write(&target.path, original)?;
            } else if target.path.exists() {
                std::fs::remove_file(&target.path)
                    .map_err(|e| format!("remove {}: {e}", target.path.display()))?;
            }
        }
        crate::settings::atomic_write(&marker, &target.path.to_string_lossy())?;
        Ok(())
    }
}
