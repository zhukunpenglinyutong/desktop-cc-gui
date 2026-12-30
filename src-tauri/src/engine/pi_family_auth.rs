//! pi/omp provider auth + custom-provider config (供应商认证).
//!
//! Ported from the reference desktop-cc-gui's pi_auth.rs / pi_models_config.rs,
//! generalized over the pi family:
//! - pi  keeps credentials in `<agent>/auth.json` and custom providers in
//!   `<agent>/models.json` (JSONC).
//! - omp (a pi fork) keeps credentials in the SQLite `auth_credentials` table
//!   of `<agent>/agent.db` and custom providers in `<agent>/models.yml` (YAML).
//!   Writes are plain INSERT/DELETE: omp's own triggers bump
//!   `auth_change_revision`, so running omp instances pick changes up.
//!
//! Shared contract:
//! - The CLI's store is the single source of truth; unknown entries and
//!   `oauth` credentials MUST survive writes untouched.
//! - File writes are atomic (same-dir tmp + rename) with `0600` on Unix.
//! - A corrupted store fails closed: errors are returned, never overwritten.
//! - Full API keys never leave this module: list output only carries a masked
//!   display string (head(6) + tail(4); short keys fully masked; `!` command /
//!   `$` env-interpolation keys are returned verbatim — they are not secrets).

use serde::Serialize;
use std::path::PathBuf;

use super::engine_home;

mod catalog;
mod model_config;
mod omp;
mod pi;

pub(crate) use model_config::validate_models_config_text;
use model_config::{read_models_config, write_models_config};
use omp::{omp_delete_credential, omp_list, omp_set_api_key};
use pi::{pi_delete_credential, pi_list, pi_set_api_key};

fn home_dir_name(engine: &str) -> Result<&'static str, String> {
    match engine {
        "pi" => Ok(".pi"),
        "omp" => Ok(".omp"),
        _ => Err(format!(
            "[PI_FAMILY_AUTH_ENGINE] unsupported engine: {engine}"
        )),
    }
}

/// `<agent>` dir: `$PI_CODING_AGENT_DIR` when set (both CLIs honor it; omp kept
/// it from the pi fork), else `~/.pi/agent` / `~/.omp/agent`. Also the root of
/// the CLI's blob store, which history resolves `blob:sha256:` image refs
/// against (see `history::extract::pi_image_part`).
pub(crate) fn agent_dir(engine: &str) -> Result<PathBuf, String> {
    agent_dir_from(engine, std::env::var_os("PI_CODING_AGENT_DIR"))
}

fn agent_dir_from(
    engine: &str,
    override_dir: Option<std::ffi::OsString>,
) -> Result<PathBuf, String> {
    let default_home = home_dir_name(engine)?;
    if let Some(dir) = override_dir.filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    Ok(engine_home(None, default_home).join("agent"))
}

// ── shared output shapes ────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthProviderSnapshot {
    pub id: String,
    pub env_var: Option<String>,
    /// configured | none
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub masked_key: Option<String>,
    /// literal | command | envRef — how the CLI will resolve the stored key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_source: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthListResult {
    pub store: AuthStoreInfo,
    pub providers: Vec<AuthProviderSnapshot>,
    /// Provider ids holding an active OAuth credential (raw store ids — e.g.
    /// pi lands ChatGPT subscription logins under `openai-codex`).
    pub oauth_providers: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthStoreInfo {
    pub path: String,
    /// authJson | sqlite
    pub kind: String,
    pub exists: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomProviderSummary {
    pub id: String,
    pub name: Option<String>,
    pub base_url: Option<String>,
    pub api: Option<String>,
    pub model_count: usize,
    pub has_api_key: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelsConfigReadResult {
    pub file: ModelsFileInfo,
    /// Raw file text (comments included); `None` when the file does not exist.
    pub text: Option<String>,
    /// Default example for the editor when `text` is missing/blank.
    pub template: String,
    pub providers: Vec<CustomProviderSummary>,
    /// Human-readable parse error when the file is corrupted; summaries stay empty.
    pub parse_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelsFileInfo {
    pub path: String,
    /// json | yaml
    pub format: String,
    pub exists: bool,
}

/// Atomically write text: same-dir tmp file + rename, `0600` on Unix.
fn atomic_write_private(path: &std::path::Path, content: &str) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "[PI_FAMILY_AUTH_WRITE] path has no parent dir".to_string())?;
    std::fs::create_dir_all(parent).map_err(|error| {
        format!(
            "[PI_FAMILY_AUTH_WRITE] create {}: {error}",
            parent.display()
        )
    })?;

    let tmp = parent.join(format!(
        ".{}.tmp-{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("auth"),
        uuid::Uuid::new_v4()
    ));
    // Start private, and never truncate another writer's temporary file.
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&tmp)
        .map_err(|error| format!("[PI_FAMILY_AUTH_WRITE] write tmp: {error}"))?;
    let write_result = (|| {
        use std::io::Write;
        file.write_all(content.as_bytes())
            .map_err(|error| format!("[PI_FAMILY_AUTH_WRITE] write tmp: {error}"))?;
        drop(file);
        std::fs::rename(&tmp, path).map_err(|error| {
            format!(
                "[PI_FAMILY_AUTH_WRITE] rename over {}: {error}",
                path.display()
            )
        })?;
        Ok::<(), String>(())
    })();

    if write_result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    write_result
}

// ── Tauri commands ──────────────────────────────────────────────────────────

/// List the pi-family provider catalog with credential states (keys masked).
#[tauri::command]
pub fn pi_family_auth_list(engine: String) -> Result<AuthListResult, String> {
    let agent = agent_dir(&engine)?;
    match engine.as_str() {
        "pi" => pi_list(&agent),
        "omp" => omp_list(&agent),
        _ => unreachable!(),
    }
}

/// Set (create/replace) an API key credential.
#[tauri::command]
pub fn pi_family_auth_set_api_key(
    engine: String,
    provider_id: String,
    key: String,
) -> Result<(), String> {
    let agent = agent_dir(&engine)?;
    match engine.as_str() {
        "pi" => pi_set_api_key(&agent, &provider_id, &key),
        "omp" => omp_set_api_key(&agent, &provider_id, &key),
        _ => unreachable!(),
    }?;
    // Credentials decide which providers' models the CLI lists.
    super::models::invalidate_local_catalog(&engine);
    Ok(())
}

/// Delete an api_key credential (OAuth entries are refused).
#[tauri::command]
pub fn pi_family_auth_delete_credential(engine: String, provider_id: String) -> Result<(), String> {
    let agent = agent_dir(&engine)?;
    match engine.as_str() {
        "pi" => pi_delete_credential(&agent, &provider_id),
        "omp" => omp_delete_credential(&agent, &provider_id),
        _ => unreachable!(),
    }?;
    super::models::invalidate_local_catalog(&engine);
    Ok(())
}

/// Read models.json / models.yml: raw text + provider summaries + parse error.
#[tauri::command]
pub fn pi_family_models_config_read(engine: String) -> Result<ModelsConfigReadResult, String> {
    read_models_config(&agent_dir(&engine)?, &engine)
}

/// Write models.json / models.yml after loose validation. Raw text is stored
/// verbatim (comments and field order survive).
#[tauri::command]
pub fn pi_family_models_config_write(engine: String, text: String) -> Result<(), String> {
    write_models_config(&agent_dir(&engine)?, &engine, &text)
}

#[cfg(test)]
mod tests;
