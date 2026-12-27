use super::*;
use crate::history::scanner::tests::{scratch_dir, write_zstd_jsonl, HomeGuard, HOME_LOCK};

/// Env-mutating guard for CLAUDE_CONFIG_DIR; shares HOME_LOCK so every
/// env-dependent scanner test stays serialized.
struct ClaudeConfigDirGuard {
    _lock: parking_lot::MutexGuard<'static, ()>,
    prev: Option<std::ffi::OsString>,
}
impl ClaudeConfigDirGuard {
    fn set(dir: &Path) -> Self {
        let lock = HOME_LOCK.lock();
        let prev = std::env::var_os("CLAUDE_CONFIG_DIR");
        std::env::set_var("CLAUDE_CONFIG_DIR", dir);
        Self { _lock: lock, prev }
    }
}
impl Drop for ClaudeConfigDirGuard {
    fn drop(&mut self) {
        match &self.prev {
            Some(value) => std::env::set_var("CLAUDE_CONFIG_DIR", value),
            None => std::env::remove_var("CLAUDE_CONFIG_DIR"),
        }
    }
}

mod directories;
mod headers;
