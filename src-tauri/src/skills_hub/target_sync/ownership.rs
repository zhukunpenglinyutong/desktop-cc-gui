//! Only replace a target linked to this managed directory or an unchanged
//! fallback copy from a previously selected target. An installed name alone
//! does not establish ownership of an engine directory.
use super::*;

#[derive(Clone, Copy, Default)]
pub(in crate::skills_hub) struct TargetOwner<'a> {
    previous: Option<&'a Value>,
    pub(super) preserved: Option<&'a Path>,
}

impl<'a> TargetOwner<'a> {
    pub(in crate::skills_hub) fn existing(skill: &'a Value) -> Self {
        Self {
            previous: Some(skill),
            preserved: imported_source(skill),
        }
    }

    pub(in crate::skills_hub) fn importing(source: &'a Path) -> Self {
        Self {
            previous: None,
            preserved: Some(source),
        }
    }

    pub(super) fn owns(&self, source: &Path, dest: &Path, target_id: &str) -> bool {
        if self.preserved == Some(dest) || source == dest {
            return false;
        }
        if let Ok(link) = fs::read_link(dest) {
            return link == source;
        }
        let Some(previous) = self.previous else {
            return false;
        };
        let selected = previous
            .get("targets")
            .and_then(Value::as_array)
            .is_some_and(|ids| ids.iter().any(|id| id == target_id));
        selected
            && !is_symlink(dest)
            && find_skill_marker(dest).is_some()
            && previous
                .get("contentHash")
                .and_then(Value::as_str)
                .is_some_and(|hash| complete_directory_hash(dest).as_deref() == Some(hash))
    }

    pub(super) fn check(&self, source: &Path, dest: &Path, target_id: &str) -> SkillResult<()> {
        if self.preserved == Some(dest) {
            return Ok(());
        }
        if (dest.try_exists()? || is_symlink(dest)) && !self.owns(source, dest, target_id) {
            return Err(SkillError::coded(
                "stale_install",
                format!(
                    "Cannot replace an unmanaged or modified skill in {target_id}: {}",
                    dest.display()
                ),
            ));
        }
        Ok(())
    }

    /// Reject conflicts before writing the registry. Sync also checks the
    /// specific destination again immediately before changing it.
    pub(in crate::skills_hub) fn validate(
        self,
        directory: &str,
        targets: &[String],
    ) -> SkillResult<()> {
        validate_targets(targets)?;
        let source = managed_skill_path(directory)?;
        for target in TARGETS
            .iter()
            .filter(|t| targets.iter().any(|id| id == t.id))
        {
            for base in target_dirs(target) {
                let dest = target_skill_path(&base, directory)
                    .ok_or_else(|| SkillError::coded("stale_install", "Invalid skill directory"))?;
                self.check(&source, &dest, target.id)?;
            }
        }
        Ok(())
    }
}
