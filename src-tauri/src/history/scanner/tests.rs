use super::candidates::{gather_candidates, stat_all};
use super::*;
use crate::history::stat_signature;
use std::path::Path;

/// Point HOME at a scratch dir for the duration of a test.
/// Serialized: two tests mutating HOME in parallel would clobber each other.
pub(crate) use crate::paths::HOME_ENV_LOCK as HOME_LOCK;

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

pub struct HomeGuard {
    _lock: parking_lot::MutexGuard<'static, ()>,
    prev: HomeEnvPair,
    engine_homes: Vec<(&'static str, Option<std::ffi::OsString>)>,
}
impl HomeGuard {
    pub fn set(home: &Path) -> Self {
        let lock = HOME_LOCK.lock();
        let prev = std::env::var_os("HOME");
        std::env::set_var("HOME", home);
        // engine_home's test fallback reads HOME, then USERPROFILE on
        // Windows — both must point at the scratch home, and BOTH must
        // be restored on drop even when HOME was unset before (the
        // typical Windows case).
        let prev_profile = std::env::var_os("USERPROFILE");
        std::env::set_var("USERPROFILE", home);
        // 摘掉引擎级变量：它们排在 HOME / USERPROFILE 之前生效。
        let engine_homes = ENGINE_HOME_KEYS
            .into_iter()
            .map(|key| {
                let previous = std::env::var_os(key);
                std::env::remove_var(key);
                (key, previous)
            })
            .collect();
        Self {
            _lock: lock,
            prev: HomeEnvPair(prev, prev_profile),
            engine_homes,
        }
    }
}

struct HomeEnvPair(Option<std::ffi::OsString>, Option<std::ffi::OsString>);

impl Drop for HomeGuard {
    fn drop(&mut self) {
        let HomeEnvPair(home, profile) = &self.prev;
        match home {
            Some(value) => std::env::set_var("HOME", value),
            None => std::env::remove_var("HOME"),
        }
        match profile {
            Some(value) => std::env::set_var("USERPROFILE", value),
            None => std::env::remove_var("USERPROFILE"),
        }
        // 引擎级变量按原样恢复：原本没设的保持"没设"。
        for (key, value) in &self.engine_homes {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

pub fn scratch_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ccgui-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

pub fn write_zstd_jsonl(path: &Path, lines: &[&str]) {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let file = std::fs::File::create(path).unwrap();
    let mut encoder = zstd::stream::write::Encoder::new(file, 0).unwrap();
    for line in lines {
        encoder.write_all(line.as_bytes()).unwrap();
        encoder.write_all(b"\n").unwrap();
    }
    encoder.finish().unwrap();
}

pub(super) fn session_count(db: &crate::db::Db, engine: &str, session_id: &str) -> i64 {
    db.0.lock()
        .query_row(
            "SELECT COUNT(*) FROM sessions WHERE engine=?1 AND session_id=?2",
            rusqlite::params![engine, session_id],
            |r| r.get(0),
        )
        .unwrap_or(-1)
}

/// Restores CODEX_HOME on drop (HomeGuard only covers HOME/USERPROFILE).
pub(super) struct CodexHomeEnv(Option<std::ffi::OsString>);
impl Drop for CodexHomeEnv {
    fn drop(&mut self) {
        match &self.0 {
            Some(value) => std::env::set_var("CODEX_HOME", value),
            None => std::env::remove_var("CODEX_HOME"),
        }
    }
}

/// A db with one registered workspace and CODEX_HOME at `codex_home`.
pub(super) fn codex_gc_fixture(
    home: &Path,
    codex_home: &Path,
) -> Result<(HomeGuard, CodexHomeEnv, PathBuf, crate::db::Db), String> {
    let guard = HomeGuard::set(home);
    let env = CodexHomeEnv(std::env::var_os("CODEX_HOME"));
    std::env::set_var("CODEX_HOME", codex_home);
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
    let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
    db.0.lock()
        .execute(
            "INSERT INTO workspaces(id, path, name) VALUES('w1', ?1, 'ws')",
            [workspace.to_string_lossy().to_string()],
        )
        .map_err(|e| e.to_string())?;
    Ok((guard, env, workspace, db))
}

pub(super) fn write_codex_rollout(
    codex_home: &Path,
    workspace: &Path,
    id: &str,
) -> Result<PathBuf, String> {
    let path = codex_home
        .join("sessions")
        .join("2026")
        .join("10")
        .join("26")
        .join(format!("rollout-2026-10-26T00-00-00-{id}.jsonl"));
    std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    let text = serde_json::json!({"type": "session_meta", "payload": {
        "id": id, "cwd": workspace.to_string_lossy()
    }})
    .to_string()
        + "\n";
    std::fs::write(&path, text).map_err(|e| e.to_string())?;
    Ok(path)
}

fn register_workspace(db: &crate::db::Db, id: &str, path: &Path) {
    db.0.lock()
        .execute(
            "INSERT INTO workspaces(id, path, name) VALUES(?1, ?2, ?1)",
            rusqlite::params![id, path.to_string_lossy()],
        )
        .unwrap();
}

mod deletion;
mod qoder;
mod retitle;
mod sources;
mod upgrades;
mod visibility;

#[cfg(windows)]
mod agy;
