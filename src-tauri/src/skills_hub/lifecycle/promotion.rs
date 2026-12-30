//! Keep the previous directory until both promotion and registry publication succeed.
use super::super::{core::*, fsutil::*};
use std::fs;
use std::path::Path;

pub(super) fn staging_name() -> String {
    // The install name itself may already use the full filename limit.
    format!("stage-{}", uuid::Uuid::new_v4())
}

pub(super) struct StagingDir<'a>(&'a Path);

impl<'a> StagingDir<'a> {
    pub(super) fn new(temp: &'a Path) -> SkillResult<Self> {
        if let Some(parent) = temp.parent() {
            ensure_dir(parent)?;
        }
        fs::create_dir(temp)?;
        Ok(Self(temp))
    }
}

impl Drop for StagingDir<'_> {
    fn drop(&mut self) {
        // Also runs when cancellation drops the transfer before it returns.
        remove_path(self.0);
    }
}

/// Caller holds the registry writer lock. For restore, temp is the trash path:
/// returning the new tree there on failure keeps the restore window usable.
pub(super) fn promote_install(
    temp: &Path,
    dest: &Path,
    persist: impl FnOnce() -> SkillResult<()>,
) -> SkillResult<()> {
    if let Some(parent) = dest.parent() {
        ensure_dir(parent)?;
    }
    let backup = dest.with_file_name(format!(".backup-{}", uuid::Uuid::new_v4()));
    let previous = match fs::rename(dest, &backup) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };
    let result = match fs::rename(temp, dest) {
        Ok(()) => persist().map_err(|error| {
            if let Err(rollback) = fs::rename(dest, temp) {
                return SkillError::other(format!(
                    "Cannot save install ({error}) or revert promotion ({rollback}), previous copy: {}",
                    backup.display()
                ));
            }
            error
        }),
        Err(error) => Err(error.into()),
    };
    if let Err(error) = result {
        if previous {
            fs::rename(&backup, dest).map_err(|rollback| {
                SkillError::other(format!(
                    "Skill install failed ({error}), restore failed ({rollback}), backup: {}",
                    backup.display()
                ))
            })?;
        }
        return Err(error);
    }
    if previous {
        remove_path(&backup);
    }
    Ok(())
}
