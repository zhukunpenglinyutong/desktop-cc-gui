use super::*;

/// Private files and workspace injections belong to one launch. Hold them
/// until the reader or host driver explicitly takes over on the success path.
pub(in crate::engine) struct LaunchArtifacts {
    pub(super) files: Vec<PathBuf>,
    pub(super) restore: Option<crate::computer_use::McpRestore>,
}

impl LaunchArtifacts {
    pub(in crate::engine) fn take(built: &mut BuiltCommand) -> Self {
        Self {
            files: std::mem::take(&mut built.cleanup_files),
            restore: built.mcp_restore.take(),
        }
    }

    pub(super) fn transfer(&mut self, built: &mut BuiltCommand) {
        built.cleanup_files = std::mem::take(&mut self.files);
        built.mcp_restore = self.restore.take();
    }

    pub(super) fn handoff(&mut self, mut built: BuiltCommand) -> BuiltCommand {
        self.transfer(&mut built);
        built
    }

    pub(super) fn cleanup(&mut self) {
        if let Some(restore) = self.restore.take() {
            restore.restore();
        }
        cleanup_staged_files(&self.files);
        self.files.clear();
    }
}

impl Drop for LaunchArtifacts {
    fn drop(&mut self) {
        self.cleanup();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn launch_files_are_removed_on_drop_or_owned_by_the_driver_after_transfer() {
        let root = std::env::temp_dir().join(format!("ccgui-launch-{}", uuid::Uuid::new_v4()));
        let file = root.join("nested").join("staged");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"fixture").unwrap();
        let mut built = BuiltCommand {
            command: Command::new("fixture-never-spawned"),
            stdin_payload: None,
            keep_stdin_open: false,
            cleanup_files: vec![root],
            mcp_restore: None,
            preassigned_session_id: None,
        };
        {
            let mut guard = LaunchArtifacts::take(&mut built);
            assert!(built.cleanup_files.is_empty());
            guard.transfer(&mut built);
        }
        assert!(file.is_file());
        drop(LaunchArtifacts::take(&mut built));
        assert!(!file.exists());
    }
}
