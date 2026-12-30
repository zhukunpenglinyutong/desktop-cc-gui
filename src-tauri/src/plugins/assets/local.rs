use super::{
    authorized_state, denied_grant_root, require_permission, storage, AssetBytes, AssetError,
    AssetSource,
};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
/// Local cap: applies to `bundle`, `doc` and granted-directory reads, which
/// stream from disk instead of the network, so it only guards against absurd
/// files. Large texture atlases routinely exceed the remote cap (a 10 MB PNG
/// is ordinary), and rejecting them surfaced as an unloadable resource rather
/// than a size complaint. Deliberately a separate constant from
/// `MAX_ASSET_BYTES`: the two limits must never be shared.
pub(super) const MAX_LOCAL_ASSET_BYTES: usize = 64 * 1024 * 1024;

fn local_root(
    state_path: &Path,
    plugins_dir: &Path,
    roots: Option<&storage::StorageRoots>,
    id: &str,
    source: &AssetSource,
) -> Result<PathBuf, AssetError> {
    let state = authorized_state(state_path, id).map_err(|_| AssetError::Forbidden)?;
    let permission = match source {
        AssetSource::Bundle(_) => "assets:bundle",
        AssetSource::Document(_) => "plugin.storage",
        AssetSource::Directory { .. } => "assets:directory",
        AssetSource::Remote(_) => return Err(AssetError::BadRequest),
    };
    require_permission(&state, id, permission).map_err(|_| AssetError::Forbidden)?;
    match source {
        AssetSource::Bundle(_) => Ok(plugins_dir.join(id)),
        AssetSource::Document(_) => {
            storage::document_root_at(state_path, id, roots).map_err(|_| AssetError::Internal)
        }
        AssetSource::Directory { grant_id, .. } => state
            .asset_directories
            .get(id)
            .and_then(|entries| entries.iter().find(|entry| entry.grant_id == *grant_id))
            .map(|entry| PathBuf::from(&entry.path))
            .ok_or(AssetError::Forbidden),
        AssetSource::Remote(_) => Err(AssetError::BadRequest),
    }
}

fn file_error(error: std::io::Error) -> AssetError {
    match error.kind() {
        std::io::ErrorKind::NotFound => AssetError::NotFound,
        std::io::ErrorKind::PermissionDenied => AssetError::Forbidden,
        _ => AssetError::Internal,
    }
}

pub(super) fn read_local_at(
    state_path: &Path,
    plugins_dir: &Path,
    roots: Option<&storage::StorageRoots>,
    id: &str,
    source: &AssetSource,
) -> Result<AssetBytes, AssetError> {
    let relative = match source {
        AssetSource::Bundle(path) | AssetSource::Document(path) => path,
        AssetSource::Directory { relative, .. } => relative,
        AssetSource::Remote(_) => return Err(AssetError::BadRequest),
    };
    let safe = storage::safe_relative_path(relative).map_err(|_| AssetError::BadRequest)?;
    let root = local_root(state_path, plugins_dir, roots, id, source)?;
    // Defense in depth for grants recorded before the grant-time deny list
    // existed: a sensitive root is never served, however it was recorded.
    if matches!(source, AssetSource::Directory { .. }) && denied_grant_root(&root) {
        return Err(AssetError::Forbidden);
    }
    if !root.exists() {
        return Err(AssetError::NotFound);
    }
    let target = root.join(safe);
    storage::confine_to_root(&root, &target).map_err(|_| AssetError::Forbidden)?;
    let metadata = fs::metadata(&target).map_err(file_error)?;
    if !metadata.is_file() {
        return Err(AssetError::NotFound);
    }
    if metadata.len() > MAX_LOCAL_ASSET_BYTES as u64 {
        return Err(AssetError::TooLarge);
    }
    storage::confine_to_root(&root, &target).map_err(|_| AssetError::Forbidden)?;
    let file = fs::File::open(&target).map_err(file_error)?;
    if !file.metadata().map_err(file_error)?.is_file() {
        return Err(AssetError::NotFound);
    }
    let mut body = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_LOCAL_ASSET_BYTES as u64 + 1)
        .read_to_end(&mut body)
        .map_err(file_error)?;
    if body.len() > MAX_LOCAL_ASSET_BYTES {
        return Err(AssetError::TooLarge);
    }
    // A disable/revoke/storage-root switch during the read must not publish
    // bytes under an obsolete capability.
    if local_root(state_path, plugins_dir, roots, id, source)? != root {
        return Err(AssetError::Forbidden);
    }
    Ok(AssetBytes {
        body,
        mime: crate::web::content_type(relative).into(),
        bundle: matches!(source, AssetSource::Bundle(_)),
    })
}
