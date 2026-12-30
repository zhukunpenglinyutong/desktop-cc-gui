//! Move a tree under both document locks and retain recovery paths until the state commit.
use super::{is_reparse_point, scan_for_reparse_points};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

struct MigrationPlan {
    old_exists: bool,
    target_exists: bool,
    needs_install: bool,
}

fn plan(old_root: &Path, new_root: &Path) -> Result<MigrationPlan, String> {
    if old_root.exists() {
        scan_for_reparse_points(old_root)?;
    }
    if new_root.exists() {
        scan_for_reparse_points(new_root)?;
    }

    let old_exists = old_root.exists();
    let target_exists = new_root.exists();
    let target_empty = target_exists && tree_is_empty(new_root)?;
    let target_identical =
        old_exists && target_exists && !target_empty && trees_are_identical(old_root, new_root)?;
    if target_exists && !target_empty && !target_identical {
        return Err(format!(
            "storage migration conflict: target {} contains a different document tree",
            new_root.display()
        ));
    }

    Ok(MigrationPlan {
        old_exists,
        target_exists,
        needs_install: old_exists && !target_identical,
    })
}

pub(super) fn migrate_tree(
    old_root: &Path,
    new_root: &Path,
    commit: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let MigrationPlan {
        old_exists,
        target_exists,
        needs_install,
    } = plan(old_root, new_root)?;
    let transaction_id = uuid::Uuid::new_v4();
    let old_hidden = sibling_transaction_path(old_root, "old", transaction_id);
    let target_saved = sibling_transaction_path(new_root, "target", transaction_id);
    let target_staged = sibling_transaction_path(new_root, "stage", transaction_id);

    if needs_install {
        let target_parent = new_root
            .parent()
            .ok_or_else(|| format!("{} has no parent", new_root.display()))?;
        fs::create_dir_all(target_parent)
            .map_err(|e| format!("mkdir {}: {e}", target_parent.display()))?;
        if let Err(error) = copy_tree(old_root, &target_staged) {
            remove_tree_if_exists(&target_staged);
            return Err(error);
        }
    }

    let mut old_is_hidden = false;
    let mut target_is_saved = false;
    let mut target_is_installed = false;
    let migration_result = (|| {
        if old_exists {
            fs::rename(old_root, &old_hidden)
                .map_err(|e| format!("hide {}: {e}", old_root.display()))?;
            old_is_hidden = true;
        }
        if needs_install {
            if target_exists {
                fs::rename(new_root, &target_saved)
                    .map_err(|e| format!("stage existing target {}: {e}", new_root.display()))?;
                target_is_saved = true;
            }
            fs::rename(&target_staged, new_root)
                .map_err(|e| format!("install target {}: {e}", new_root.display()))?;
            target_is_installed = true;
        }
        commit()
    })();

    if let Err(error) = migration_result {
        let mut rollback_errors = Vec::new();
        if target_is_installed {
            if let Err(rollback) = fs::rename(new_root, &target_staged) {
                rollback_errors.push(format!("remove installed target: {rollback}"));
            }
        }
        if target_is_saved {
            if let Err(rollback) = fs::rename(&target_saved, new_root) {
                rollback_errors.push(format!("restore target: {rollback}"));
            }
        }
        if old_is_hidden {
            if let Err(rollback) = fs::rename(&old_hidden, old_root) {
                rollback_errors.push(format!("restore old root: {rollback}"));
            }
        }
        remove_tree_if_exists(&target_staged);
        let rollback = if rollback_errors.is_empty() {
            String::new()
        } else {
            format!("; rollback failed: {}", rollback_errors.join("; "))
        };
        return Err(format!("{error}{rollback}"));
    }

    remove_tree_if_exists(&old_hidden);
    remove_tree_if_exists(&target_saved);
    remove_tree_if_exists(&target_staged);
    Ok(())
}

fn sibling_transaction_path(root: &Path, label: &str, id: uuid::Uuid) -> PathBuf {
    root.with_file_name(format!(
        ".{}.ccgui-{label}-{id}",
        root.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("plugin")
    ))
}

fn tree_is_empty(root: &Path) -> Result<bool, String> {
    Ok(fs::read_dir(root)
        .map_err(|e| format!("list {}: {e}", root.display()))?
        .next()
        .is_none())
}

fn trees_are_identical(left: &Path, right: &Path) -> Result<bool, String> {
    let left_meta =
        fs::symlink_metadata(left).map_err(|e| format!("stat {}: {e}", left.display()))?;
    let right_meta =
        fs::symlink_metadata(right).map_err(|e| format!("stat {}: {e}", right.display()))?;
    if left_meta.is_dir() != right_meta.is_dir() || left_meta.is_file() != right_meta.is_file() {
        return Ok(false);
    }
    if left_meta.is_file() {
        if left_meta.len() != right_meta.len() {
            return Ok(false);
        }
        return files_are_identical(left, right);
    }
    let mut left_entries = fs::read_dir(left)
        .map_err(|e| format!("list {}: {e}", left.display()))?
        .map(|entry| {
            entry
                .map(|entry| entry.file_name())
                .map_err(|e| e.to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut right_entries = fs::read_dir(right)
        .map_err(|e| format!("list {}: {e}", right.display()))?
        .map(|entry| {
            entry
                .map(|entry| entry.file_name())
                .map_err(|e| e.to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    left_entries.sort();
    right_entries.sort();
    if left_entries != right_entries {
        return Ok(false);
    }
    for name in left_entries {
        if !trees_are_identical(&left.join(&name), &right.join(name))? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn files_are_identical(left: &Path, right: &Path) -> Result<bool, String> {
    let mut left = File::open(left).map_err(|e| e.to_string())?;
    let mut right = File::open(right).map_err(|e| e.to_string())?;
    let mut left_buffer = [0_u8; 8192];
    let mut right_buffer = [0_u8; 8192];
    loop {
        let left_read = left.read(&mut left_buffer).map_err(|e| e.to_string())?;
        let right_read = right.read(&mut right_buffer).map_err(|e| e.to_string())?;
        if left_read != right_read || left_buffer[..left_read] != right_buffer[..right_read] {
            return Ok(false);
        }
        if left_read == 0 {
            return Ok(true);
        }
    }
}

fn copy_tree(source: &Path, destination: &Path) -> Result<(), String> {
    if is_reparse_point(source)? {
        return Err(format!(
            "refusing storage migration: {} is a reparse point",
            source.display()
        ));
    }
    let metadata =
        fs::symlink_metadata(source).map_err(|e| format!("stat {}: {e}", source.display()))?;
    if metadata.is_dir() {
        fs::create_dir(destination).map_err(|e| format!("mkdir {}: {e}", destination.display()))?;
        for entry in fs::read_dir(source).map_err(|e| format!("list {}: {e}", source.display()))? {
            let entry = entry.map_err(|e| e.to_string())?;
            copy_tree(&entry.path(), &destination.join(entry.file_name()))?;
        }
        return Ok(());
    }
    if !metadata.is_file() {
        return Err(format!(
            "refusing storage migration: unsupported file type at {}",
            source.display()
        ));
    }
    fs::copy(source, destination).map(|_| ()).map_err(|e| {
        format!(
            "copy {} to {}: {e}",
            source.display(),
            destination.display()
        )
    })
}

fn remove_tree_if_exists(path: &Path) {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => {
            let _ = fs::remove_dir_all(path);
        }
        Ok(_) => {
            let _ = fs::remove_file(path);
        }
        Err(_) => {}
    }
}
