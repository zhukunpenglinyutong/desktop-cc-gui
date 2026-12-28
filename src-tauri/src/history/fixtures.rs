use std::path::{Path, PathBuf};

/// Per-test storage. Canonical paths also work with the edit boundary checks.
pub(super) struct Scratch(pub(super) PathBuf);

impl Scratch {
    pub(super) fn new() -> Self {
        let path = std::env::temp_dir().join(format!("ccgui-history-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }

    pub(super) fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    pub(super) fn db(&self) -> crate::db::Db {
        crate::db::Db::open_at(&self.path("app.db")).unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 引擎自己的 home 变量：`engine_home()` / `codex_home()` **优先**读它们，
/// 读不到才回落到 HOME / USERPROFILE。
///
/// 测试要的是"整个引擎都指向临时 home"，只改 HOME 做不到：机器上设过
/// `DSH_HOME` / `CODEX_HOME` 这类变量时，扫描会落到 scratch 之外的目录，看不到
/// 测试布置的会话文件，于是同一套测试随环境变红、且只红在设过变量的机器上。
/// 所以这些变量在 `set` 时一并摘掉、`drop` 时按原样恢复。
const ENGINE_HOME_KEYS: [&str; 7] = [
    "ANTIGRAVITY_HOME",
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "KIMI_HOME",
    "DSH_HOME",
    "MINIMAX_DATA_DIR",
    "OPENCODE_HOME",
];

/// Serialize overrides, including changes to engine directories inside a HOME override.
pub(super) struct HomeGuard {
    _lock: parking_lot::MutexGuard<'static, ()>,
    previous: Vec<(&'static str, Option<std::ffi::OsString>)>,
}

impl HomeGuard {
    pub(super) fn set(home: &Path) -> Self {
        let mut guard = Self::set_var("HOME", home);
        // Windows can fall back to USERPROFILE even if HOME was originally unset.
        guard.override_path("USERPROFILE", home);
        for key in ENGINE_HOME_KEYS {
            guard.save(key);
            std::env::remove_var(key);
        }
        guard
    }

    pub(super) fn set_var(key: &'static str, dir: &Path) -> Self {
        let mut guard = Self {
            _lock: crate::paths::HOME_ENV_LOCK.lock(),
            previous: Vec::new(),
        };
        guard.override_path(key, dir);
        guard
    }

    fn save(&mut self, key: &'static str) {
        self.previous.push((key, std::env::var_os(key)));
    }

    pub(super) fn override_path(&mut self, key: &'static str, dir: &Path) {
        self.save(key);
        std::env::set_var(key, dir);
    }
}

impl Drop for HomeGuard {
    fn drop(&mut self) {
        // Restore nested overrides in reverse order before releasing the lock.
        for (key, value) in self.previous.iter().rev() {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}
