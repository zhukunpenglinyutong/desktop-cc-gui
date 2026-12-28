use super::*;
use std::sync::atomic::{AtomicU32, Ordering};

use super::migration::migrate_targets;
use super::render::{render_claude, render_codex, render_codex_auth, render_kimi};
use crate::config::{DISABLED_PROVIDER_ID, LEGACY_LOCAL_CONFIG_TOML_ID, LOCAL_PROVIDER_ID};

static SEQ: AtomicU32 = AtomicU32::new(0);

/// Isolated (target, backup) pair in a fresh temp dir.
fn fixture(name: &str, file: &str) -> (PathBuf, Target) {
    let dir = std::env::temp_dir().join(format!(
        "ccgui-provider-files-{name}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    (
        dir.clone(),
        Target {
            path: dir.join(file),
            backup: dir.join("backups").join(file),
        },
    )
}

fn channel(fields: &[(&str, &str)]) -> Value {
    fields
        .iter()
        .map(|(k, v)| (k.to_string(), Value::String(v.to_string())))
        .collect::<serde_json::Map<String, Value>>()
        .into()
}

/// Legacy writer retained only to build migration regression fixtures.
/// `provider` is `None` for the pseudo ids (官方配置 / 停用).
fn apply(engine: &str, id: &str, provider: Option<&Value>) -> Result<(), String> {
    if id == DISABLED_PROVIDER_ID {
        // 停用 gates sending only; the CLI's files stay as they are.
        return Ok(());
    }
    let targets = targets(engine);
    if id == LOCAL_PROVIDER_ID || id == LEGACY_LOCAL_CONFIG_TOML_ID || id.is_empty() {
        for target in &targets {
            restore(target)?;
        }
        return Ok(());
    }
    let provider = provider.ok_or_else(|| format!("provider {id} not found for {engine}"))?;
    match engine {
        "claude" => apply_claude(&targets[0], provider),
        "codex" => apply_codex(&targets[0], &targets[1], provider),
        "kimi" => apply_kimi(&targets[0], provider),
        "grok" => apply_grok(&targets[0], provider),
        // pi/omp/dsh/agy/opencode/qoder/qoder-cn providers are display-only (see the
        // module header for why opencode/qoder declare no file target).
        _ => Ok(()),
    }
}

/// Snapshot the file before the first managed write. An existing backup wins
/// (it is the pre-cc-gui original); a missing file is recorded with an
/// `.absent` marker so restore can remove what we created.
fn snapshot_once(target: &Target) -> Result<(), String> {
    if target.backup.exists() || absent_marker(&target.backup).exists() {
        return Ok(());
    }
    let dir = target
        .backup
        .parent()
        .ok_or_else(|| "backup path has no parent".to_string())?;
    std::fs::create_dir_all(dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
    if target.path.exists() {
        std::fs::copy(&target.path, &target.backup)
            .map_err(|e| format!("backup {}: {e}", target.path.display()))?;
    } else {
        std::fs::write(absent_marker(&target.backup), "")
            .map_err(|e| format!("mark {} absent: {e}", target.path.display()))?;
    }
    Ok(())
}

/// 官方配置: put the pre-cc-gui file back. No backup and no marker means we
/// never managed the file — leave it alone.
fn restore(target: &Target) -> Result<(), String> {
    if target.backup.exists() {
        let content = std::fs::read_to_string(&target.backup)
            .map_err(|e| format!("read backup {}: {e}", target.backup.display()))?;
        crate::settings::atomic_write(&target.path, &content)?;
    } else if absent_marker(&target.backup).exists() && target.path.exists() {
        std::fs::remove_file(&target.path)
            .map_err(|e| format!("remove {}: {e}", target.path.display()))?;
    }
    Ok(())
}

/// Content to patch: the pristine backup when we already manage the file
/// (managed keys never accumulate), else the live file, else `default`.
fn base_content(target: &Target, default: &str) -> Result<String, String> {
    let source = if target.backup.exists() {
        &target.backup
    } else {
        &target.path
    };
    match std::fs::read_to_string(source) {
        Ok(content) => Ok(content),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(default.to_string()),
        Err(e) => Err(format!("read {}: {e}", source.display())),
    }
}

fn apply_claude(target: &Target, provider: &Value) -> Result<(), String> {
    snapshot_once(target)?;
    let base = base_content(target, "{}")?;
    crate::settings::atomic_write(&target.path, &render_claude(&base, provider)?)
}

fn apply_codex(config: &Target, auth: &Target, provider: &Value) -> Result<(), String> {
    if codex_api_key(provider).is_some() {
        snapshot_once(auth)?;
        let base = base_content(auth, "{}")?;
        crate::settings::atomic_write(&auth.path, &render_codex_auth(&base, provider)?)?;
    }
    snapshot_once(config)?;
    let base = base_content(config, "")?;
    crate::settings::atomic_write(&config.path, &render_codex(&base, provider)?)
}

fn apply_kimi(target: &Target, provider: &Value) -> Result<(), String> {
    snapshot_once(target)?;
    let base = base_content(target, "")?;
    crate::settings::atomic_write(&target.path, &render_kimi(&base, provider)?)
}

fn apply_grok(target: &Target, provider: &Value) -> Result<(), String> {
    snapshot_once(target)?;
    let base = base_content(target, "")?;
    crate::settings::atomic_write(&target.path, &render_grok(&base, provider)?)
}

mod claude;
mod codex;
mod environment;
mod kimi_grok;
mod migration;
mod official;
