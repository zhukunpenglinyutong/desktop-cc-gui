use super::{authorized_state, check_absolute_path, require_permission, storage};
#[cfg(windows)]
use std::path::Component;
use std::path::{Path, PathBuf};

// Pure preflight: resolving an ungranted UNC path can itself cause network
// authentication. Only local aliases in an already-authorized namespace may
// reach filesystem checks; device namespaces are never accepted here.
pub(super) fn reveal_prefix_matches(path: &Path, root: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::Prefix;
        let (Some(Component::Prefix(path)), Some(Component::Prefix(root))) =
            (path.components().next(), root.components().next())
        else {
            return false;
        };
        match (path.kind(), root.kind()) {
            (
                Prefix::Disk(a) | Prefix::VerbatimDisk(a),
                Prefix::Disk(b) | Prefix::VerbatimDisk(b),
            ) => a.eq_ignore_ascii_case(&b),
            (
                Prefix::UNC(a_host, a_share) | Prefix::VerbatimUNC(a_host, a_share),
                Prefix::UNC(b_host, b_share) | Prefix::VerbatimUNC(b_host, b_share),
            ) => {
                a_host
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&b_host.to_string_lossy())
                    && a_share
                        .to_string_lossy()
                        .eq_ignore_ascii_case(&b_share.to_string_lossy())
            }
            _ => false,
        }
    }
    #[cfg(not(windows))]
    {
        path.starts_with(root)
    }
}

pub(super) fn reveal_target_at(
    state_path: &Path,
    roots: Option<&storage::StorageRoots>,
    id: &str,
    path: &Path,
) -> Result<PathBuf, String> {
    let state = authorized_state(state_path, id)?;
    check_absolute_path(path)?;
    let mut allowed_roots = Vec::new();
    if require_permission(&state, id, "plugin.storage").is_ok() {
        allowed_roots.push(storage::document_root_at(state_path, id, roots)?);
    }
    if require_permission(&state, id, "assets:directory").is_ok() {
        if let Some(entries) = state.asset_directories.get(id) {
            allowed_roots.extend(entries.iter().map(|entry| PathBuf::from(&entry.path)));
        }
    }
    let denied = || format!("{id}: path is outside plugin.storage and granted asset directories");
    allowed_roots.retain(|root| reveal_prefix_matches(path, root));
    if allowed_roots.is_empty() {
        return Err(denied());
    }
    // Inspect the supplied path and all its ancestors before resolving aliases.
    // Canonicalization alone would hide a symlink back into an allowed root.
    storage::confine_to_root(path, path).map_err(|_| denied())?;
    let canonical = dunce::canonicalize(path).map_err(|_| denied())?;
    for root in allowed_roots {
        if storage::confine_to_root(&root, &root).is_err() {
            continue;
        }
        let canonical_root = match dunce::canonicalize(&root) {
            Ok(root) => root,
            Err(_) => continue,
        };
        // Windows short names, case variants and verbatim paths can name the
        // same file without sharing a lexical prefix with the stored root.
        if canonical.starts_with(&canonical_root) {
            storage::confine_to_root(&canonical_root, &canonical).map_err(|_| denied())?;
            return Ok(canonical);
        }
    }
    Err(denied())
}
