//! Skills hub 回归测试。
//!
//! 目录与环境注入策略：SSOT 经 `CCGUI_SKILLS_HUB_HOME` 指向临时目录；
//! 引擎 home 经 HOME 注入（`engine::fallback_home` 在测试下读 HOME），并持有
//! `paths::HOME_ENV_LOCK`（全 crate 共享的 HOME 串行锁）。全部写入发生在
//! 临时目录，绝不触碰真实 HOME。

use super::*;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// env 修改是进程级共享状态，所有改 env 的测试必须串行；复用 paths 的
/// 全 crate HOME 锁，避免与其它模块的 HOME 测试互相踩。
struct EnvGuard {
    saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    _lock: parking_lot::MutexGuard<'static, ()>,
}

static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

impl EnvGuard {
    fn new(vars: &[(&'static str, &Path)]) -> Self {
        let lock = crate::paths::HOME_ENV_LOCK.lock();
        let mut saved = Vec::new();
        // SSOT 根默认指到本应用的 app_home（~/.ccgui-next）；测试里显式
        // 覆盖，未覆盖的测试（如只改 HOME 的引擎目录测试）也不会碰到
        // 真实用户数据。
        for (key, value) in vars {
            saved.push((*key, std::env::var_os(key)));
            std::env::set_var(key, value);
        }
        Self { saved, _lock: lock }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, value) in self.saved.drain(..) {
            match value {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
    }
}

/// 临时目录，Drop 时清理。
pub(super) struct TestDir(PathBuf);

impl TestDir {
    pub(super) fn new(tag: &str) -> Self {
        let unique = format!(
            "ccgui-skills-hub-test-{}-{}-{}",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed),
            tag
        );
        let path = std::env::temp_dir().join(unique);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    pub(super) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// 同时隔离 SSOT 和 HOME 的测试环境。
pub(super) struct Sandbox {
    home: TestDir,
    _store: TestDir,
    _env: EnvGuard,
}

impl Sandbox {
    pub(super) fn new(tag: &str) -> Self {
        let home = TestDir::new(&format!("{tag}-home"));
        let store = TestDir::new(&format!("{tag}-store"));
        let env = EnvGuard::new(&[
            ("HOME", home.path()),
            ("CCGUI_SKILLS_HUB_HOME", store.path()),
            // 引擎 home / skills 根的 env 全部清空：开发机上真实设置的
            // CLAUDE_CONFIG_DIR、GROK_HOME 等不能把测试写入引到 sandbox 之外。
            ("CLAUDE_CONFIG_DIR", &PathBuf::new()),
            ("CODEX_HOME", &PathBuf::new()),
            ("KIMI_CODE_HOME", &PathBuf::new()),
            ("GROK_HOME", &PathBuf::new()),
            ("PI_CODING_AGENT_DIR", &PathBuf::new()),
            ("OMP_CODING_AGENT_DIR", &PathBuf::new()),
            ("DSH_HOME", &PathBuf::new()),
            ("ANTIGRAVITY_HOME", &PathBuf::new()),
            ("GEMINI_DIR", &PathBuf::new()),
            ("XDG_CONFIG_HOME", &PathBuf::new()),
            ("HERMES_HOME", &PathBuf::new()),
        ]);
        Self {
            home,
            _store: store,
            _env: env,
        }
    }
}

/// 在 sandbox 的某个引擎 skills 根下写一个 skill。
fn write_skill(root: &Path, directory: &str, name: &str) -> PathBuf {
    let dir = root.join(directory);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: test skill\n---\nbody\n"),
    )
    .unwrap();
    dir
}

mod discovery;
mod lifecycle;
mod targets;
mod usage;
