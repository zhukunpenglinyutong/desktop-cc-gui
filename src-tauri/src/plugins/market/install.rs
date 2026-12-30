use super::{
    get_capped, index_entries, is_valid_repo_slug, semver_triple, CachedEntry, MarketPlugin,
    PluginInfo,
};
use crate::plugins::fs::MAX_FILE_BYTES;
use sha2::Digest;
use std::path::Path;
use std::sync::Arc;

/// Assets run to the 16MB bundle cap; slow links need real headroom.
const ASSET_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);
/// Brand artwork is a square icon, not a screenshot gallery: 2MB bounds a
/// hostile index row while leaving room for a 1024px PNG.
const MAX_ARTWORK_BYTES: u64 = 2 * 1024 * 1024;

/// Asset file names land flat in the staging tree — no subdirectories, no
/// traversal.
fn is_valid_asset_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Download one release asset and verify it against the index-pinned hash.
/// The bytes never touch disk before the digest matches.
async fn download_asset_verified(
    repo: &str,
    version: &str,
    name: &str,
    expected_sha256: &str,
) -> Result<Vec<u8>, String> {
    let url = format!("https://github.com/{repo}/releases/download/{version}/{name}");
    let body = get_capped(&url, MAX_FILE_BYTES, ASSET_REQUEST_TIMEOUT).await?;
    verify_download(name, expected_sha256, body)
}

fn verify_download(name: &str, expected_sha256: &str, body: Vec<u8>) -> Result<Vec<u8>, String> {
    let digest = format!("{:x}", sha2::Sha256::digest(&body));
    if !digest.eq_ignore_ascii_case(expected_sha256) {
        return Err(format!(
            "{name}: SHA-256 mismatch (index pins {expected_sha256}, got {digest}) — \
             refusing to install"
        ));
    }
    Ok(body)
}

/// Manifest-declared destination for the index artwork, when it is a
/// repo-relative image path the staging tree can hold. Absolute https values
/// are loaded by the webview directly (never materialized), and unsafe
/// shapes are dropped here exactly like they are on the read side
/// (`fs::safe_artwork_path`).
fn materializable_artwork_path(raw: &str) -> Option<String> {
    let path = crate::plugins::fs::safe_artwork_path(raw)?;
    let relative = !path.starts_with("https://") && !path.contains(['?', '#']);
    relative.then_some(path)
}

fn local_artwork_path(manifest: &serde_json::Value) -> Option<String> {
    materializable_artwork_path(manifest.get("icon")?.as_str()?)
}

/// Write fetched artwork bytes into the staging tree; `rel` is validated
/// again here so the helper is safe on its own. Nested directories are
/// created on demand.
fn write_artwork(root: &Path, rel: &str, bytes: &[u8]) -> Result<(), String> {
    let rel = materializable_artwork_path(rel)
        .ok_or_else(|| format!("{rel:?}: not a materializable artwork path"))?;
    let dest = root.join(&rel);
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    std::fs::write(&dest, bytes).map_err(|e| format!("write {}: {e}", dest.display()))
}

fn validate_entry(id: &str, entry: &CachedEntry) -> Result<(), String> {
    let info = &entry.info;
    if !is_valid_repo_slug(&info.repo) {
        return Err(format!("{id}: invalid repo slug {:?}", info.repo));
    }
    if semver_triple(&info.version).is_none() {
        return Err(format!(
            "{id}: index version {:?} is not x.y.z",
            info.version
        ));
    }
    if !entry.sha256.contains_key("manifest.json") {
        return Err(format!("{id}: index pins no manifest.json hash"));
    }
    for name in entry.sha256.keys() {
        if !is_valid_asset_name(name) {
            return Err(format!("{id}: invalid asset name {name:?} in index"));
        }
    }

    Ok(())
}

fn verify_manifest(
    temp: &Path,
    id: &str,
    info: &MarketPlugin,
) -> Result<serde_json::Value, String> {
    // Cross-check: the index's id/version claims must match the manifest
    // the hash actually pins, or the market UI would show one version
    // while installing another.
    let manifest: serde_json::Value = serde_json::from_slice(
        &std::fs::read(temp.join("manifest.json")).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("{id}: downloaded manifest.json does not parse: {e}"))?;
    if manifest["id"].as_str() != Some(id) {
        return Err(format!(
            "{id}: downloaded manifest id {:?} disagrees with the index",
            manifest["id"]
        ));
    }
    if manifest["version"].as_str() != Some(info.version.as_str()) {
        return Err(format!(
            "{id}: downloaded manifest version {:?} != index version {:?}",
            manifest["version"], info.version
        ));
    }

    Ok(manifest)
}

async fn materialize_artwork(
    temp: &Path,
    id: &str,
    info: &MarketPlugin,
    manifest: &serde_json::Value,
) {
    // Release bundles are the pinned files only — no docs/ tree — so the
    // host's panel-tab fallback (`plugin_read_artwork`) would never find
    // the manifest-declared artwork. Materialize the index icon at that
    // path while the index data is at hand. Decorative: a missing icon
    // or a failed fetch only logs, the install stays intact.
    if let Some(rel) = local_artwork_path(manifest) {
        match info.icon.as_deref() {
            Some(url) => match get_capped(url, MAX_ARTWORK_BYTES, ASSET_REQUEST_TIMEOUT).await {
                Ok(bytes) => {
                    if let Err(error) = write_artwork(temp, &rel, &bytes) {
                        eprintln!("[market] {id}: artwork not materialized: {error}");
                    }
                }
                Err(error) => eprintln!("[market] {id}: artwork unavailable: {error}"),
            },
            None => eprintln!(
                "[market] {id}: manifest declares {rel:?} but the index carries no artwork"
            ),
        }
    }
}

/// install_from_marketplace with the plugins dir / state file injected, so
/// the live smoke runs the full pipeline in a throwaway directory.
pub(super) async fn install_from_marketplace_at(
    plugins_dir: &Path,
    state_path: &Path,
    sink: &Arc<crate::event_sink::EventSink>,
    id: &str,
) -> Result<PluginInfo, String> {
    crate::plugins::manifest::require_valid_id(id)?;
    let entries = index_entries(false).await?;
    let entry = entries
        .iter()
        .find(|entry| entry.info.id == id)
        .ok_or_else(|| format!("{id}: not in the marketplace index"))?;
    let info = &entry.info;
    validate_entry(id, entry)?;
    // Download + verify into a private temp tree. install_from re-walks and
    // re-validates (manifest schema, permissions, minAppVersion, size caps),
    // so a verified-but-broken bundle still fails safely there.
    let temp = std::env::temp_dir().join(format!("ccgui-market-{id}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&temp).map_err(|e| format!("mkdir {}: {e}", temp.display()))?;
    let result = async {
        let mut names: Vec<&String> = entry.sha256.keys().collect();
        names.sort();
        for name in names {
            let bytes =
                download_asset_verified(&info.repo, &info.version, name, &entry.sha256[name])
                    .await?;
            std::fs::write(temp.join(name), bytes)
                .map_err(|e| format!("write {}: {e}", temp.join(name).display()))?;
        }

        let manifest = verify_manifest(&temp, id, info)?;
        materialize_artwork(&temp, id, info, &manifest).await;
        let temp_clone = temp.clone();
        let sink = Arc::clone(sink);
        let plugins_dir = plugins_dir.to_path_buf();
        let state_path = state_path.to_path_buf();
        tauri::async_runtime::spawn_blocking(move || {
            crate::plugins::fs::install_from(
                &plugins_dir,
                &state_path,
                &temp_clone,
                "marketplace",
                |p| sink.emit_install_progress(p),
            )
        })
        .await
        .map_err(|e| e.to_string())?
    }
    .await;
    let _ = crate::plugins::fs::remove_dir_if_exists(&temp);
    result
}

#[cfg(test)]
mod tests;
