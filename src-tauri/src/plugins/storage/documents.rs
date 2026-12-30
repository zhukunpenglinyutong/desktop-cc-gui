//! Versioned document operations. Always acquire the state lock before the document lock.
use super::{
    authorize, confine_to_root, is_reparse_point, lock_document_root, plugin_root, safe_prefix,
    safe_relative_path, selected_base, RemoveResult, StorageRoots, StoredText, WriteResult,
};
use crate::plugins::state;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
fn version_of(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn backup_path(target: &Path) -> PathBuf {
    target.with_file_name(format!(
        "{}.bak",
        target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("document")
    ))
}

fn checked_target(root: &Path, relative: &str, create_parents: bool) -> Result<PathBuf, String> {
    let relative = safe_relative_path(relative)?;
    if create_parents {
        fs::create_dir_all(root).map_err(|e| format!("mkdir {}: {e}", root.display()))?;
    }
    if !root.exists() {
        return Ok(root.join(relative));
    }
    let target = root.join(&relative);
    confine_to_root(root, &target)?;
    if create_parents {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
    }
    Ok(target)
}

fn read_bytes(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("read {}: {error}", path.display())),
    }
}
pub(super) fn read_text_at(
    state_path: &Path,
    roots: &StorageRoots,
    id: &str,
    relative: &str,
) -> Result<Option<StoredText>, String> {
    let _state_guard = state::lock_state(state_path)?;
    authorize(state_path, id)?;
    let (_, base) = selected_base(state_path, roots, id)?;
    let _root_guard = lock_document_root(&base, id)?;
    let target = checked_target(&plugin_root(&base, id), relative, false)?;
    let Some(bytes) = read_bytes(&target)? else {
        return Ok(None);
    };
    let version = version_of(&bytes);
    let content =
        String::from_utf8(bytes).map_err(|e| format!("{} is not UTF-8: {e}", target.display()))?;
    Ok(Some(StoredText { content, version }))
}

fn current_version(path: &Path) -> Result<Option<String>, String> {
    read_bytes(path).map(|bytes| bytes.map(|bytes| version_of(&bytes)))
}

pub(crate) fn write_text_at(
    state_path: &Path,
    roots: &StorageRoots,
    id: &str,
    relative: &str,
    content: &str,
    expected_version: Option<String>,
) -> Result<WriteResult, String> {
    let _state_guard = state::lock_state(state_path)?;
    authorize(state_path, id)?;
    let (_, base) = selected_base(state_path, roots, id)?;
    let _root_guard = lock_document_root(&base, id)?;
    let root = plugin_root(&base, id);
    let target = checked_target(&root, relative, true)?;
    let current = current_version(&target)?;
    if current != expected_version {
        return Ok(WriteResult::Conflict {
            current_version: current,
        });
    }

    let tmp = target.with_file_name(format!(
        ".{}.{}.tmp",
        target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("document"),
        uuid::Uuid::new_v4()
    ));
    // Re-validate immediately before mutating: the parent chain may have been
    // swapped for a junction since `checked_target` ran.
    confine_to_root(&root, &target)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| format!("write {}: {e}", tmp.display()))?;
    file.write_all(content.as_bytes())
        .and_then(|_| file.flush())
        .and_then(|_| file.sync_all())
        .map_err(|e| format!("flush {}: {e}", tmp.display()))?;
    drop(file);

    let backup = backup_path(&target);
    if target.exists() {
        if backup.exists() {
            fs::remove_file(&backup).map_err(|e| format!("remove {}: {e}", backup.display()))?;
        }
        fs::rename(&target, &backup).map_err(|e| format!("backup {}: {e}", target.display()))?;
    }
    if let Err(error) = fs::rename(&tmp, &target) {
        if backup.exists() && !target.exists() {
            let _ = fs::rename(&backup, &target);
        }
        let _ = fs::remove_file(&tmp);
        return Err(format!("replace {}: {error}", target.display()));
    }
    if let Some(parent) = target.parent() {
        if let Ok(directory) = File::open(parent) {
            let _ = directory.sync_all();
        }
    }
    Ok(WriteResult::Written {
        version: version_of(content.as_bytes()),
    })
}

pub(super) fn list_at(
    state_path: &Path,
    roots: &StorageRoots,
    id: &str,
    prefix: Option<&str>,
) -> Result<Vec<String>, String> {
    let _state_guard = state::lock_state(state_path)?;
    authorize(state_path, id)?;
    let (_, base) = selected_base(state_path, roots, id)?;
    let _root_guard = lock_document_root(&base, id)?;
    let root = plugin_root(&base, id);
    let prefix = safe_prefix(prefix)?;
    let start = prefix
        .as_ref()
        .map_or_else(|| root.clone(), |prefix| root.join(prefix));
    if is_reparse_point(&start)? {
        return Err(format!("path crosses a reparse point: {}", start.display()));
    }
    if !start.exists() {
        return Ok(Vec::new());
    }
    let canonical_root =
        fs::canonicalize(&root).map_err(|e| format!("canonicalize {}: {e}", root.display()))?;
    let mut stack = vec![start];
    let mut output = Vec::new();
    while let Some(dir) = stack.pop() {
        if is_reparse_point(&dir)? {
            return Err(format!("path crosses a reparse point: {}", dir.display()));
        }
        let canonical =
            fs::canonicalize(&dir).map_err(|e| format!("canonicalize {}: {e}", dir.display()))?;
        if !canonical.starts_with(&canonical_root) {
            return Err(format!("path escapes plugin storage: {}", dir.display()));
        }
        if canonical.is_file() {
            let relative = dir.strip_prefix(&root).map_err(|e| e.to_string())?;
            output.push(relative.to_string_lossy().replace('\\', "/"));
            continue;
        }
        for entry in fs::read_dir(&dir).map_err(|e| format!("list {}: {e}", dir.display()))? {
            let entry = entry.map_err(|e| e.to_string())?;
            let path = entry.path();
            if path.extension().and_then(|x| x.to_str()) == Some("tmp") {
                continue;
            }
            stack.push(path);
        }
    }
    output.sort();
    Ok(output)
}

pub(super) fn remove_with_version_at(
    state_path: &Path,
    roots: &StorageRoots,
    plugin_id: &str,
    relative_path: &str,
    expected_version: Option<&str>,
) -> Result<RemoveResult, String> {
    let _state_guard = state::lock_state(state_path)?;
    authorize(state_path, plugin_id)?;
    let (_, base) = selected_base(state_path, roots, plugin_id)?;
    let _root_guard = lock_document_root(&base, plugin_id)?;
    let root = plugin_root(&base, plugin_id);
    let target = checked_target(&root, relative_path, false)?;
    // Confine before reading through the path: a junction planted under the
    // root must fail here rather than be read or unlinked.
    if root.exists() {
        confine_to_root(&root, &target)?;
    }
    let current = current_version(&target)?;
    if let Some(expected) = expected_version {
        if current.as_deref() != Some(expected) {
            return Ok(RemoveResult::Conflict {
                current_version: current,
            });
        }
    }
    // Re-validate immediately before mutating (TOCTOU: the parent chain may
    // have become a junction since `checked_target` ran).
    if root.exists() {
        confine_to_root(&root, &target)?;
    }
    match fs::remove_file(&target) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("remove {}: {error}", target.display())),
    }
    // The rolling backup must never outlive the document it backs up: leaving
    // it behind would let a later read resurrect removed content.
    let backup = backup_path(&target);
    match fs::remove_file(&backup) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("remove {}: {error}", backup.display())),
    }
    Ok(RemoveResult::Removed)
}
