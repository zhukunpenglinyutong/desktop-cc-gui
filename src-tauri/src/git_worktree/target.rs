use super::{fail, CreateFailure};
use parking_lot::Mutex;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::LazyLock,
};

// One target across all windows, MCP and plugins. This is not proof of
// ownership: an external Git client can still win the race during fetch.
static ACTIVE_TARGETS: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Default::default);

pub(super) struct TargetLease(PathBuf);

impl TargetLease {
    pub(super) fn acquire(target: &Path) -> Result<Self, CreateFailure> {
        if !target.is_absolute() {
            return Err(fail("invalid_args", "worktree path must be absolute"));
        }
        let key = normalize_lexically(&canonical_lossy(target));
        #[cfg(any(windows, target_os = "macos"))]
        let key = PathBuf::from(key.to_string_lossy().to_lowercase());
        if !ACTIVE_TARGETS.lock().insert(key.clone()) {
            return Err(fail("dir_exists", "worktree target is in use"));
        }
        Ok(Self(key))
    }
}

impl Drop for TargetLease {
    fn drop(&mut self) {
        ACTIVE_TARGETS.lock().remove(&self.0);
    }
}

/// Use the same key before and after Git creates the worktree directory.
fn canonical_lossy(path: &Path) -> PathBuf {
    let mut existing = path.to_path_buf();
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(real) = std::fs::canonicalize(&existing) {
            return rest.iter().rev().fold(real, |acc, part| acc.join(part));
        }
        match (
            existing.file_name().map(|n| n.to_os_string()),
            existing.parent(),
        ) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                existing = parent.to_path_buf();
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// Resolve dot segments in the not-yet-created part of a target path.
fn normalize_lexically(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub(super) fn is_plain_dir(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir)
        .map(|m| m.is_dir())
        .unwrap_or(false)
}
