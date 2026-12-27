use super::candidates::{gather_candidates, stat_all};
use super::*;
use crate::history::stat_signature;
use std::path::Path;

pub(in crate::history) use crate::history::fixtures::HomeGuard;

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

/// A db with one registered workspace and CODEX_HOME at `codex_home`.
pub(super) fn codex_gc_fixture(
    home: &Path,
    codex_home: &Path,
) -> Result<(HomeGuard, PathBuf, crate::db::Db), String> {
    let mut guard = HomeGuard::set(home);
    guard.override_path("CODEX_HOME", codex_home);
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
    let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
    db.0.lock()
        .execute(
            "INSERT INTO workspaces(id, path, name) VALUES('w1', ?1, 'ws')",
            [workspace.to_string_lossy().to_string()],
        )
        .map_err(|e| e.to_string())?;
    Ok((guard, workspace, db))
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
