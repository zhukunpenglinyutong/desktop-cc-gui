//! Reconcile indexed sessions against current sources, including detached storage.

use super::Candidate;
use crate::history::discovery::{
    is_codex_subagent_file, is_dsh_subagent_file, opencode_db_updated_times,
    opencode_db_visible_sessions, opencode_tree_file_superseded, opencode_tree_root, path_is_under,
    qoder_transcript_conflicts_with_workspace,
};
use crate::history::split_opencode_db_path;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Drop Codex / DSH subagent sessions that were indexed as top-level chats.
/// Returns true when any row was removed.
fn prune_hidden_subagent_sessions(db: &crate::db::Db) -> Result<bool, String> {
    let a = prune_engine_subagent_sessions(db, "codex", is_codex_subagent_file)?;
    let b = prune_engine_subagent_sessions(db, "dsh", is_dsh_subagent_file)?;
    Ok(a || b)
}

fn prune_engine_subagent_sessions(
    db: &crate::db::Db,
    engine: &str,
    is_subagent: fn(&Path) -> bool,
) -> Result<bool, String> {
    let paths: Vec<(String, String)> = {
        let conn = db.0.lock();
        let mut stmt = conn
            .prepare("SELECT session_id, file_path FROM sessions WHERE engine=?1")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([engine], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            match row {
                Ok(pair) => out.push(pair),
                Err(e) => eprintln!("[scanner] skipping undecodable {engine} session row: {e}"),
            }
        }
        out
    };
    let dead: Vec<String> = paths
        .into_iter()
        .filter(|(_, path)| is_subagent(Path::new(path)))
        .map(|(id, _)| id)
        .collect();
    if dead.is_empty() {
        return Ok(false);
    }
    let conn = db.0.lock();
    for id in &dead {
        conn.execute(
            "DELETE FROM sessions WHERE engine=?1 AND session_id=?2",
            rusqlite::params![engine, id],
        )
        .map_err(|e| e.to_string())?;
        crate::engine::plan_review::delete_reviews_for_session(&conn, engine, id)?;
    }
    Ok(true)
}

/// Drop Codex rows indexed from a previous CODEX_HOME after the user points
/// CLI 管理 at another directory. Returns true when any row was removed.
///
/// No custom home → no-op. Default `~/.codex` users must not lose history
/// because of a path-prefix mismatch (symlink, case, missing file).
fn prune_codex_sessions_outside_home(db: &crate::db::Db) -> Result<bool, String> {
    #[cfg(not(test))]
    {
        let custom = crate::settings::read_settings()
            .ok()
            .and_then(|s| s.codex_home)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if custom.is_none() {
            return Ok(false);
        }
    }
    let home = crate::engine::codex_home();
    // v0.9 provider-home sessions live outside any codex home but stay
    // valid history; pruning them would re-hide upgraded users' sessions.
    let legacy_root = crate::paths::legacy_home().join("codex-provider-homes");
    let paths: Vec<(String, String)> = {
        let conn = db.0.lock();
        let mut stmt = conn
            .prepare("SELECT session_id, file_path FROM sessions WHERE engine='codex'")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            match row {
                Ok(pair) => out.push(pair),
                Err(e) => eprintln!("[scanner] skipping undecodable codex session row: {e}"),
            }
        }
        out
    };
    let dead: Vec<String> = paths
        .into_iter()
        .filter(|(_, path)| !path_is_under(path, &home) && !path_is_under(path, &legacy_root))
        .map(|(id, _)| id)
        .collect();
    if dead.is_empty() {
        return Ok(false);
    }
    let mut conn = db.0.lock();
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    for id in &dead {
        tx.execute(
            "DELETE FROM sessions WHERE engine='codex' AND session_id=?1",
            rusqlite::params![id],
        )
        .map_err(|e| e.to_string())?;
        crate::engine::plan_review::delete_reviews_for_session(&tx, "codex", id)?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(true)
}

/// Drop OpenCode subagent (child) and never-messaged sessions that an earlier
/// scan indexed before `discover_opencode` learned to filter them. The flat
/// file check used for codex/dsh can't inspect a virtual db address, so this
/// re-asks the shared database which indexed sessions are still visible.
fn prune_opencode_hidden_sessions(db: &crate::db::Db) -> Result<bool, String> {
    let grouped: std::collections::HashMap<PathBuf, Vec<String>> = {
        let conn = db.0.lock();
        let mut stmt = conn
            .prepare("SELECT session_id, file_path FROM sessions WHERE engine='opencode'")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| e.to_string())?;
        let mut grouped: std::collections::HashMap<PathBuf, Vec<String>> =
            std::collections::HashMap::new();
        let mut trees: std::collections::HashMap<PathBuf, Vec<(String, PathBuf)>> =
            std::collections::HashMap::new();
        for row in rows.flatten() {
            let (session_id, path) = row;
            let path = PathBuf::from(path);
            if let Some((db_path, _)) = split_opencode_db_path(&path) {
                grouped.entry(db_path).or_default().push(session_id);
            } else if let Some(root) = opencode_tree_root(&path).map(Path::to_path_buf) {
                trees.entry(root).or_default().push((session_id, path));
            }
        }
        drop(stmt);
        drop(conn);
        // A tree row indexed before its session moved into opencode.db is
        // judged by the database row, as discovery now resolves it: a visible
        // one is re-pointed by the upsert, a hidden one (archived) is dropped.
        for (root, rows) in trees {
            let in_database = opencode_db_updated_times(&root);
            if in_database.is_empty() {
                continue;
            }
            let db_path = root.join("opencode.db");
            for (session_id, file) in rows {
                if opencode_tree_file_superseded(&in_database, &session_id, &file) {
                    grouped.entry(db_path.clone()).or_default().push(session_id);
                }
            }
        }
        grouped
    };
    let mut dead: Vec<String> = Vec::new();
    let deleted = crate::history::opencode_db::deleted_copies(db)?;
    for (db_path, session_ids) in grouped {
        // Unreadable db (missing/locked): leave every indexed row alone.
        let Some(visible) = opencode_db_visible_sessions(&db_path, &session_ids, &deleted) else {
            continue;
        };
        dead.extend(session_ids.into_iter().filter(|id| !visible.contains(id)));
    }
    if dead.is_empty() {
        return Ok(false);
    }
    let conn = db.0.lock();
    for id in &dead {
        conn.execute(
            "DELETE FROM sessions WHERE engine='opencode' AND session_id=?1",
            rusqlite::params![id],
        )
        .map_err(|e| e.to_string())?;
        crate::engine::plan_review::delete_reviews_for_session(&conn, "opencode", id)?;
    }
    Ok(true)
}

/// Conservative existence check: only NotFound counts as gone, and only on
/// storage that is attached right now. Permission errors, device-not-ready,
/// offline SMB roots and similar failures must never wipe indexed history.
/// Storage is probed first so a detached drive costs one probe per pass
/// rather than one per row.
fn definitely_missing(path: &Path, attached: &mut HashMap<PathBuf, bool>) -> bool {
    let Some(dir) = path.parent() else {
        return false;
    };
    storage_attached(dir, attached)
        && std::fs::symlink_metadata(path)
            .err()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// A detached volume answers NotFound too: Rust maps Windows
/// ERROR_INVALID_DRIVE / ERROR_BAD_NETPATH / ERROR_BAD_NET_NAME to NotFound,
/// and an unmounted macOS volume leaves `/Volumes/<name>` absent. Dropping
/// those rows would lose their pin, custom title and plan reviews, which a
/// rescan after re-attaching cannot restore. So a NotFound counts only when
/// the nearest existing ancestor is a real directory: one must exist at all
/// (a gone Windows drive has none, not even its root), it must not be a
/// dangling symlink (an engine home linked onto a detached disk), and it must
/// not be a bare mount container. Verdicts are memoized per directory for one
/// GC pass.
fn storage_attached(dir: &Path, verdicts: &mut HashMap<PathBuf, bool>) -> bool {
    // Settle the volume root first: a gone drive fails here once per pass.
    if let Some(root) = dir.ancestors().last().filter(|root| *root != dir) {
        if !storage_attached(root, verdicts) {
            return false;
        }
    }
    let mut visited: Vec<&Path> = Vec::new();
    let mut verdict = false;
    for ancestor in dir.ancestors() {
        if let Some(&known) = verdicts.get(ancestor) {
            verdict = known;
            break;
        }
        visited.push(ancestor);
        // A relative path's walk ends at "", the working directory.
        let probe = if ancestor.as_os_str().is_empty() {
            Path::new(".")
        } else {
            ancestor
        };
        match std::fs::symlink_metadata(probe) {
            Ok(meta) => {
                let dangling = meta.file_type().is_symlink() && std::fs::metadata(probe).is_err();
                verdict = !dangling && !is_mount_container(ancestor);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            // Unreadable ancestor: existence below it is unknowable.
            Err(_) => break,
        }
    }
    for path in visited {
        verdicts.insert(path.to_path_buf(), verdict);
    }
    verdict
}

/// Directories that only hold mount points (macOS `/Volumes`, Linux `/mnt`,
/// `/media`, `/run/media`) and their direct children (the per-volume or
/// per-user level). As the nearest existing ancestor they mean the volume
/// beneath unmounted, not that the transcript was deleted.
fn is_mount_container(dir: &Path) -> bool {
    ["/Volumes", "/mnt", "/media", "/run/media"]
        .iter()
        .map(Path::new)
        .any(|container| dir == container || dir.parent() == Some(container))
}

/// UNC roots (`\\server\share`, `\\wsl.localhost\...`) have unreliable
/// existence semantics from the host. `\\?\C:\...` is a local extended-length
/// path and must NOT be treated as remote; `\\?\UNC\...` is UNC again.
fn is_remote_path(path: &str) -> bool {
    if path.starts_with("\\\\?\\UNC\\") {
        return true;
    }
    if path.starts_with("\\\\?\\") {
        return false;
    }
    path.starts_with("\\\\")
}

/// Codex can compress a closed rollout or expand it again when resumed.
/// Until the replacement is readable, keep the old index and its user data.
pub(in crate::history) fn alternate_rollout(engine: &str, path: &Path) -> Option<PathBuf> {
    if engine != "codex" {
        return None;
    }
    if crate::engine::codex_usage::compressed_rollout(path) {
        Some(path.with_extension(""))
    } else {
        (path.extension()? == "jsonl").then(|| path.with_extension("jsonl.zst"))
    }
}

/// Phase B follow-up: drop rows whose transcript file is definitely gone.
/// Files deleted outside the app (CLI-side cleanup, engine-home migration,
/// leftovers from older versions) used to stay in `sessions` forever, listed
/// as unopenable ghost sessions (upstream #1083 / #1086 / #1103 / #1104).
///
/// Deletion is conservative on purpose:
/// - only rows whose file_path is not in this scan's FULL candidate set
///   (reused/unchanged candidates must not be dropped: the reparsed rows are
///   only a subset);
/// - the file must be NotFound, never another error, and its storage must be
///   attached (see [`storage_attached`]);
/// - remote UNC paths are skipped, and OpenCode's synthetic
///   `opencode.db#session-id` addresses are skipped too — they are not real
///   files, so metadata on them is always NotFound (their row-level lifecycle
///   is handled by explicit opencode deletion, not file GC).
pub(super) fn prune_missing_file_sessions(
    db: &crate::db::Db,
    candidates: &[Candidate],
) -> Result<bool, String> {
    let live: HashSet<PathBuf> = candidates.iter().map(|c| c.path.clone()).collect();
    // Short lock for the row read; all file probing happens outside the lock
    // so metadata I/O cannot stretch the write-side critical section.
    let rows: Vec<(String, String, String, String)> = {
        let conn = db.0.lock();
        let mut stmt = conn
            .prepare(
                "SELECT engine, session_id, file_path, workspace_path
                 FROM sessions WHERE file_path <> ''",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            match row {
                Ok(row) => out.push(row),
                Err(e) => eprintln!("[scanner] skipping undecodable session row in file GC: {e}"),
            }
        }
        out
    };
    let mut attached: HashMap<PathBuf, bool> = HashMap::new();
    let mut dead: Vec<(String, String)> = Vec::new();
    for (engine, session_id, file_path, workspace_path) in rows {
        let path = PathBuf::from(&file_path);
        if live.contains(&path)
            || alternate_rollout(&engine, &path).is_some_and(|other| live.contains(&other))
            || is_remote_path(&file_path)
            || split_opencode_db_path(&path).is_some()
        {
            continue;
        }
        // A previous Qoder discovery build could persist a colliding bucket's
        // file under the wrong workspace. The file still exists, so missing-
        // file GC alone would never repair it. Delete only positive conflicts;
        // unreadable/unknown cwd must not destroy an indexed custom title.
        if matches!(engine.as_str(), "qoder" | "qoder-cn")
            && qoder_transcript_conflicts_with_workspace(&path, Path::new(&workspace_path))
        {
            dead.push((engine, session_id));
            continue;
        }
        if definitely_missing(&path, &mut attached) {
            dead.push((engine, session_id));
        }
    }
    if dead.is_empty() {
        return Ok(false);
    }
    let conn = db.0.lock();
    for (engine, id) in &dead {
        conn.execute(
            "DELETE FROM sessions WHERE engine=?1 AND session_id=?2",
            rusqlite::params![engine, id],
        )
        .map_err(|e| e.to_string())?;
        crate::engine::plan_review::delete_reviews_for_session(&conn, engine, id)?;
    }
    Ok(true)
}

pub(super) fn prune_stale_sessions(db: &crate::db::Db) -> Result<bool, String> {
    let outside = prune_codex_sessions_outside_home(db)?;
    let subagent = prune_hidden_subagent_sessions(db)?;
    let opencode = prune_opencode_hidden_sessions(db)?;
    Ok(outside || subagent || opencode)
}

#[cfg(test)]
mod tests;
