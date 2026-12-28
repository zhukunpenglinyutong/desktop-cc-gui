//! Permissioned byte resources. Caller-supplied plugin ids follow the existing
//! same-origin plugin trust model; they are not an identity sandbox.

mod local;
mod remote;
mod reveal;

use local::read_local_at;
use reveal::reveal_target_at;
use std::path::{Component, Path, PathBuf};

use axum::http::StatusCode;
use reqwest::Url;
use serde::{Deserialize, Serialize};

use super::{state, storage};

/// Remote proxy cap: applies only to `remote` sources, mirroring
/// `plugin_http_request` (documented in the SDK guide as the network-request
/// limit). Never used for on-disk reads.
pub(super) const MAX_ASSET_BYTES: usize = 8 * 1024 * 1024;
const MAX_DIRECTORIES: usize = 16;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetDirectoryGrant {
    pub grant_id: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetFileGrant {
    pub grant_id: String,
    pub path: String,
    pub relative_path: String,
}

#[derive(Debug, Clone)]
pub(super) enum AssetSource {
    Bundle(String),
    Document(String),
    Directory { grant_id: String, relative: String },
    Remote(Url),
}

#[derive(Debug)]
pub(super) struct AssetBytes {
    pub body: Vec<u8>,
    pub mime: String,
    pub bundle: bool,
}

#[derive(Debug)]
pub(super) enum AssetContent {
    Bytes(AssetBytes),
    Redirect(Url),
}

#[derive(Debug)]
pub(super) enum AssetError {
    BadRequest,
    Forbidden,
    NotFound,
    TooLarge,
    BadGateway,
    Timeout,
    Internal,
}

impl AssetError {
    pub(super) fn status(&self) -> StatusCode {
        match self {
            Self::BadRequest => StatusCode::BAD_REQUEST,
            Self::Forbidden => StatusCode::FORBIDDEN,
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::BadGateway => StatusCode::BAD_GATEWAY,
            Self::Timeout => StatusCode::GATEWAY_TIMEOUT,
            Self::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

fn authorized_state(path: &Path, id: &str) -> Result<state::PluginsState, String> {
    super::manifest::require_valid_id(id)?;
    let state = state::read_state(path)?;
    let record = state
        .plugins
        .get(id)
        .ok_or_else(|| format!("{id}: plugin is not installed"))?;
    if !record.enabled || record.quarantined {
        return Err(format!("{id}: plugin is disabled or quarantined"));
    }
    Ok(state)
}

fn require_permission(
    state: &state::PluginsState,
    id: &str,
    permission: &str,
) -> Result<(), String> {
    if state
        .plugins
        .get(id)
        .is_some_and(|record| record.permissions.iter().any(|p| p == permission))
    {
        Ok(())
    } else {
        Err(format!("{id}: missing {permission} permission"))
    }
}

fn check_absolute_path(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("an absolute existing path is required".into());
    }
    for component in path.components() {
        match component {
            Component::ParentDir => return Err("parent traversal is forbidden".into()),
            Component::Normal(name) => {
                storage::safe_relative_path(name.to_str().ok_or("path must be UTF-8")?)?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Directories a plugin must never hold as a grant root, matching the scope
/// the rest of the app already enforces (tauri.conf.json assetProtocol.deny
/// and web.rs read_scoped_file): the credential/app-data dirs under $HOME,
/// $HOME itself, and the filesystem root. Compared in both directions —
/// granting an ancestor of a denied dir exposes it just as surely as
/// granting the denied dir itself.
pub(super) fn denied_grant_root(canonical: &Path) -> bool {
    if canonical.parent().is_none() {
        return true;
    }
    let Some(home) = dirs::home_dir() else {
        return false;
    };
    // Resolve the home the same way as the candidate: a symlinked $HOME would
    // otherwise make both the equality check and the credential-dir prefixes
    // miss against an already-canonical path.
    let home = dunce::canonicalize(&home).unwrap_or(home);
    if canonical == home {
        return true;
    }
    [".ssh", ".aws", ".gnupg", ".ccgui-next"]
        .iter()
        .any(|denied| {
            let denied = home.join(denied);
            canonical.starts_with(&denied) || denied.starts_with(canonical)
        })
}

fn grant_directory_at(
    state_path: &Path,
    id: &str,
    path: &Path,
) -> Result<AssetDirectoryGrant, String> {
    let initial = authorized_state(state_path, id)?;
    require_permission(&initial, id, "assets:directory")?;
    check_absolute_path(path)?;
    storage::confine_to_root(path, path)?;
    if !path.is_dir() {
        return Err("asset directory must be an existing directory".into());
    }
    let canonical = dunce::canonicalize(path).map_err(|e| e.to_string())?;
    // The SDK routes grants through the host's directory picker, but the IPC
    // boundary is the real edge: a plugin invoking this command directly must
    // not be able to self-authorize a credential directory.
    if denied_grant_root(&canonical) {
        return Err(format!(
            "refusing to grant a sensitive directory: {}",
            canonical.display()
        ));
    }
    let _guard = state::lock_state(state_path)?;
    let mut state = authorized_state(state_path, id)?;
    require_permission(&state, id, "assets:directory")?;
    let entries = state.asset_directories.entry(id.into()).or_default();
    if let Some(entry) = entries
        .iter()
        .find(|entry| Path::new(&entry.path) == canonical)
    {
        return Ok(entry.clone());
    }
    if entries.len() >= MAX_DIRECTORIES {
        return Err(format!(
            "{id}: at most {MAX_DIRECTORIES} asset directories may be granted"
        ));
    }
    let grant = AssetDirectoryGrant {
        grant_id: uuid::Uuid::new_v4().to_string(),
        path: canonical.to_str().ok_or("path must be UTF-8")?.into(),
    };
    entries.push(grant.clone());
    state::write_state(state_path, &state)?;
    Ok(grant)
}

fn grant_file_at(state_path: &Path, id: &str, path: &Path) -> Result<AssetFileGrant, String> {
    let initial = authorized_state(state_path, id)?;
    require_permission(&initial, id, "assets:directory")?;
    check_absolute_path(path)?;
    storage::confine_to_root(path, path)?;
    if !path.is_file() {
        return Err("asset file must be an existing regular file".into());
    }
    let filename = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("file name must be UTF-8")?;
    storage::safe_relative_path(filename)?;
    if filename.bytes().any(|byte| byte.is_ascii_control()) {
        return Err("asset file name must not contain ASCII control characters".into());
    }
    let parent = path
        .parent()
        .ok_or("asset file must have a parent directory")?;
    // Validate the selected file before granting anything. Reuse directory
    // grants for canonical roots, sensitive-directory refusal and the locked
    // permission recheck, deduplication and cap.
    let grant = grant_directory_at(state_path, id, parent)?;
    Ok(AssetFileGrant {
        grant_id: grant.grant_id,
        path: grant.path,
        relative_path: filename.into(),
    })
}

fn list_directories_at(state_path: &Path, id: &str) -> Result<Vec<AssetDirectoryGrant>, String> {
    let state = authorized_state(state_path, id)?;
    require_permission(&state, id, "assets:directory")?;
    Ok(state.asset_directories.get(id).cloned().unwrap_or_default())
}

fn revoke_directory_at(state_path: &Path, id: &str, grant_id: &str) -> Result<(), String> {
    let _guard = state::lock_state(state_path)?;
    let mut state = authorized_state(state_path, id)?;
    require_permission(&state, id, "assets:directory")?;
    if let Some(entries) = state.asset_directories.get_mut(id) {
        entries.retain(|entry| entry.grant_id != grant_id);
        if entries.is_empty() {
            state.asset_directories.remove(id);
        }
    }
    state::write_state(state_path, &state)
}

#[tauri::command]
pub async fn plugin_asset_grant_directory(
    plugin_id: String,
    path: String,
) -> Result<AssetDirectoryGrant, String> {
    tokio::task::spawn_blocking(move || {
        grant_directory_at(&state::state_path(), &plugin_id, Path::new(&path))
    })
    .await
    .map_err(|error| format!("asset directory validation failed: {error}"))?
}

#[tauri::command]
pub async fn plugin_asset_grant_file(
    plugin_id: String,
    path: String,
) -> Result<AssetFileGrant, String> {
    tokio::task::spawn_blocking(move || {
        grant_file_at(&state::state_path(), &plugin_id, Path::new(&path))
    })
    .await
    .map_err(|error| format!("asset file validation failed: {error}"))?
}

#[tauri::command]
pub fn plugin_asset_list_directories(
    plugin_id: String,
) -> Result<Vec<AssetDirectoryGrant>, String> {
    list_directories_at(&state::state_path(), &plugin_id)
}

#[tauri::command]
pub fn plugin_asset_revoke_directory(plugin_id: String, grant_id: String) -> Result<(), String> {
    revoke_directory_at(&state::state_path(), &plugin_id, &grant_id)
}

#[tauri::command]
pub async fn plugin_reveal_path(plugin_id: String, path: String) -> Result<(), String> {
    let target = tokio::task::spawn_blocking(move || {
        reveal_target_at(&state::state_path(), None, &plugin_id, Path::new(&path))
    })
    .await
    .map_err(|error| format!("asset reveal validation failed: {error}"))??;
    crate::open_app::reveal_in_file_manager(target.to_string_lossy().into_owned()).await
}

pub(super) fn authorize_remote(state_path: &Path, id: &str, url: &Url) -> Result<(), AssetError> {
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(AssetError::BadRequest);
    }
    let state = authorized_state(state_path, id).map_err(|_| AssetError::Forbidden)?;
    let host = url.host_str().ok_or(AssetError::BadRequest)?;
    if !crate::plugin_caps::network_grant_allows(
        &state.plugins[id].permissions,
        host,
        url.port_or_known_default(),
    ) {
        return Err(AssetError::Forbidden);
    }
    Ok(())
}

pub(super) async fn read_asset(
    id: String,
    source: AssetSource,
) -> Result<AssetContent, AssetError> {
    if let AssetSource::Remote(url) = &source {
        return remote::read(&state::state_path(), &id, url).await;
    }
    tauri::async_runtime::spawn_blocking(move || {
        read_local_at(
            &state::state_path(),
            &state::plugins_dir(),
            None,
            &id,
            &source,
        )
        .map(AssetContent::Bytes)
    })
    .await
    .map_err(|_| AssetError::Internal)?
}

#[cfg(test)]
mod tests;
