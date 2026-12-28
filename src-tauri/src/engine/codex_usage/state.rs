//! Read-only state DB lookups. Usage can fall back on older data,
//! but a rewrite may only use a verified record from the newest DB.

use std::path::{Path, PathBuf};

/// Codex's state DB stores the selected rollout path. This is authoritative
/// after `thread/revert`, which keeps the thread id stable but switches to a
/// new immutable `..._<rollout_id>.jsonl` file.
pub(super) fn state_db_rollout_path(home: &Path, thread_id: &str) -> Option<PathBuf> {
    state_db_rollout_path_records(home, thread_id)
        .into_iter()
        .find(|path| path.is_file())
}

pub(crate) fn state_databases(home: &Path) -> std::io::Result<Vec<(u64, PathBuf)>> {
    let mut databases = Vec::new();
    for entry in std::fs::read_dir(home)? {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(version) = name
            .to_str()
            .and_then(|s| s.strip_prefix("state_"))
            .and_then(|s| s.strip_suffix(".sqlite"))
            .and_then(|s| s.parse::<u64>().ok())
        {
            databases.push((version, entry.path()));
        }
    }
    databases.sort_by_key(|(version, _)| std::cmp::Reverse(*version));
    Ok(databases)
}

/// For writes only the newest database is authoritative. Absence permits
/// unique filename lookup; busy, unreadable and incompatible do not.
pub(super) fn rewrite_record(home: &Path, thread_id: &str) -> Result<Option<PathBuf>, ()> {
    use rusqlite::OptionalExtension;
    let dbs = state_databases(home).map_err(|_| ())?;
    let Some((version, path)) = dbs.first() else {
        return Ok(None);
    };
    if dbs.get(1).is_some_and(|(other, _)| other == version)
        || !path.symlink_metadata().is_ok_and(|m| m.is_file())
    {
        return Err(());
    }
    let conn =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|_| ())?;
    conn.busy_timeout(std::time::Duration::ZERO)
        .map_err(|_| ())?;
    let selected: Option<String> = conn
        .query_row(
            "SELECT rollout_path FROM threads WHERE id=?1",
            [thread_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|_| ())?;
    match selected {
        Some(path) if path.trim().is_empty() => Err(()),
        Some(path) => Ok(Some(PathBuf::from(path))),
        None => Ok(None),
    }
}

fn state_db_rollout_path_records(home: &Path, thread_id: &str) -> Vec<PathBuf> {
    let databases = state_databases(home).unwrap_or_default();
    let mut records = Vec::new();
    for (_, path) in databases {
        let Ok(conn) = rusqlite::Connection::open_with_flags(
            &path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        ) else {
            continue;
        };
        let selected: Option<String> = conn
            .query_row(
                "SELECT rollout_path FROM threads WHERE id=?1 LIMIT 1",
                rusqlite::params![thread_id],
                |row| row.get(0),
            )
            .ok();
        if let Some(selected) = selected.filter(|path| !path.trim().is_empty()) {
            let selected = PathBuf::from(selected);
            records.push(selected);
        }
    }
    records
}
