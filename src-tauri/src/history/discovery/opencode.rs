use super::{same_or_child, SessionFile};
use crate::history::opencode_db::{has_table, DeletedCopies};
use std::path::{Path, PathBuf};

/// OpenCode data roots holding `storage/{session,message,part}/…` and
/// `opencode.db` (reference commands_opencode_catalog.rs
/// ::opencode_data_candidate_roots).
fn opencode_data_roots(workspace: &Path) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(home) = std::env::var_os("OPENCODE_HOME") {
        roots.push(PathBuf::from(home));
    }
    if let Some(dir) = std::env::var_os("XDG_DATA_HOME").filter(|dir| !dir.is_empty()) {
        roots.push(PathBuf::from(dir).join("opencode"));
    }
    if let Some(dir) = dirs::data_local_dir() {
        roots.push(dir.join("opencode"));
    }
    if let Some(dir) = dirs::data_dir() {
        roots.push(dir.join("opencode"));
    }
    // `dirs::home_dir()` reads the Windows Known Folder API, which ignores
    // HOME/USERPROFILE, so a scratch home never reached this root. Same split
    // `paths::home_dir` already applies for the v0.9 legacy homes; production
    // resolves identically either way.
    roots.push(
        crate::paths::home_dir()
            .join(".local")
            .join("share")
            .join("opencode"),
    );
    roots.push(workspace.join(".opencode"));
    let mut deduped: Vec<PathBuf> = Vec::new();
    for root in roots {
        if !deduped.contains(&root) {
            deduped.push(root);
        }
    }
    deduped
}

// OpenCode scan budgets. Session metadata files are ~400 bytes of pretty
// JSON; the caps exist so a bloated storage tree costs a bounded readdir
// count plus a few KB per file, never an unbounded walk (the repo has a
// 287MB-scan incident in its history).
const MAX_OPENCODE_PROJECT_DIRS: usize = 64;
const MAX_OPENCODE_SESSION_FILES: usize = 512;
const MAX_OPENCODE_META_BYTES: u64 = 64 * 1024;

/// Parse a small JSON file (opencode pretty-prints, so line readers do not
/// apply), reading at most `max_bytes`. Truncated or invalid JSON → None.
fn read_small_json(path: &Path, max_bytes: u64) -> Option<serde_json::Value> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    let mut buf = String::new();
    file.take(max_bytes).read_to_string(&mut buf).ok()?;
    serde_json::from_str(&buf).ok()
}

/// Both generations may coexist after migration. A v2 row owns that ID,
/// including when archived, so the frozen v1 copy cannot reappear.
fn opencode_session_queries(
    conn: &rusqlite::Connection,
    visible_only: bool,
) -> rusqlite::Result<Vec<String>> {
    let has_v2 = has_table(conn, "session_v2")? && has_table(conn, "session_message")?;
    let mut queries = Vec::new();
    if has_v2 {
        let filter = if visible_only {
            " WHERE time_archived IS NULL AND parent_id IS NULL AND EXISTS (
                SELECT 1 FROM session_message m WHERE m.session_id = session_v2.id
                AND m.type IN ('user', 'assistant'))"
        } else {
            ""
        };
        queries.push(format!(
            "SELECT id, directory, time_updated, 1 AS v2 FROM session_v2{filter}"
        ));
    }
    if has_table(conn, "session")? {
        let mut filter = String::from(" WHERE 1=1");
        if has_v2 {
            filter
                .push_str(" AND NOT EXISTS (SELECT 1 FROM session_v2 v2 WHERE v2.id = session.id)");
        }
        if visible_only {
            for (column, clause) in [
                ("time_archived", " AND time_archived IS NULL"),
                ("parent_id", " AND parent_id IS NULL"),
            ] {
                if conn.query_row(
                    "SELECT EXISTS (SELECT 1 FROM pragma_table_info('session') WHERE name=?1)",
                    [column],
                    |row| row.get::<_, bool>(0),
                )? {
                    filter.push_str(clause);
                }
            }
            if has_table(conn, "message")? {
                filter.push_str(
                    " AND EXISTS (SELECT 1 FROM message m WHERE m.session_id = session.id)",
                );
            }
        }
        queries.push(format!(
            "SELECT id, directory, time_updated, 0 AS v2 FROM session{filter}"
        ));
    }
    Ok(queries)
}

/// Of `session_ids`, the subset still visible in the sidebar. `None` when the
/// address is not a db one or the database can't be read — callers must then
/// leave the indexed rows alone rather than prune on a transient failure.
pub(in crate::history) fn opencode_db_visible_sessions(
    db: &Path,
    session_ids: &[String],
    deleted: &DeletedCopies,
) -> Option<std::collections::HashSet<String>> {
    if db.file_name().and_then(|n| n.to_str()) != Some("opencode.db") {
        return None;
    }
    let conn =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .ok()?;
    // 迁移中的库无法确认已索引的 2.x 会话是否仍然可见。
    if has_table(&conn, "session_v2").ok()? && !has_table(&conn, "session_message").ok()? {
        return None;
    }
    let queries = opencode_session_queries(&conn, true).ok()?;
    if queries.is_empty() {
        return None;
    }
    let mut source = queries.join(" UNION ALL ");
    // 迁移尚未写入消息时，暂留原索引和用户设置，等下一次扫描确认。
    if has_table(&conn, "session_v2").ok()? && has_table(&conn, "session").ok()? {
        source.push_str(" UNION ALL SELECT id,directory,time_updated,1 FROM session_v2 v
            WHERE parent_id IS NULL AND time_archived IS NULL AND EXISTS (SELECT 1 FROM session s WHERE s.id=v.id)
            AND NOT EXISTS(SELECT 1 FROM session_message m WHERE m.session_id=v.id)");
    }
    let mut visible = std::collections::HashSet::new();
    // Chunk to stay well under SQLite's bound-variable limit.
    for chunk in session_ids.chunks(200) {
        let placeholders = std::iter::repeat_n("?", chunk.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT id,v2,coalesce(time_updated,0) FROM ({source}) WHERE id IN ({placeholders})"
        );
        let mut stmt = conn.prepare(&sql).ok()?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, bool>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })
            .ok()?;
        for row in rows {
            let (id, v2, updated) = row.ok()?;
            if v2
                || deleted
                    .get(db)
                    .and_then(|rows| rows.get(&id))
                    .and_then(|copy| copy.sqlite)
                    != Some(updated)
            {
                visible.insert(id);
            }
        }
    }
    Some(visible)
}

/// OpenCode sessions, from either storage generation. Legacy (≤1.1.x) keeps
/// one JSON tree per data root (`<root>/storage/session/<projectId>/<id>.json`,
/// shape `{id, projectID, directory, title, time:{created,updated}}`); ≥1.18
/// keeps one SQLite database per root (`<root>/opencode.db`). Both attribute a
/// session to a workspace by its recorded `directory`.
pub(in crate::history) fn discover_opencode(
    workspace: &Path,
    deleted: &DeletedCopies,
) -> Vec<SessionFile> {
    let mut out = Vec::new();
    let mut seen_sessions = std::collections::HashSet::new();
    for root in opencode_data_roots(workspace) {
        let mut in_database = opencode_db_updated_times(&root);
        if let Some(copies) = deleted.get(&root.join("opencode.db")) {
            for (id, copy) in copies {
                if let Some(until) = copy.tree_until {
                    let updated = in_database.entry(id.clone()).or_insert(until);
                    *updated = (*updated).max(until);
                }
            }
        }
        discover_opencode_tree(&root, workspace, &in_database, &mut seen_sessions, &mut out);
        discover_opencode_db(&root, workspace, &mut seen_sessions, &mut out, deleted);
    }
    out
}

/// `time_updated` of every session row, hidden (archived / subagent) rows
/// included. Empty when the database is missing, unreadable or predates the
/// column: its sessions are not discovered either, so the tree stays in use.
pub(in crate::history) fn opencode_db_updated_times(
    root: &Path,
) -> std::collections::HashMap<String, i64> {
    let db = root.join("opencode.db");
    if !db.is_file() {
        return Default::default();
    }
    let Ok(conn) =
        rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
    else {
        return Default::default();
    };
    let Ok(queries) = opencode_session_queries(&conn, false) else {
        return Default::default();
    };
    if queries.is_empty() {
        return Default::default();
    }
    let source = queries.join(" UNION ALL ");
    let Ok(mut stmt) = conn.prepare(&format!("SELECT id, time_updated FROM ({source})")) else {
        return Default::default();
    };
    let Ok(rows) = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<i64>>(1)?.unwrap_or(0),
        ))
    }) else {
        return Default::default();
    };
    // All or nothing: a partial set would flip a session between its copies
    // from one scan to the next.
    rows.collect::<Result<_, _>>().unwrap_or_default()
}

/// OpenCode 1.2+ copies the JSON tree into `opencode.db` once, never reads the
/// tree again and leaves it on disk. The database copy wins unless the tree
/// was updated later (a 1.1 binary still writing it after trying 1.2).
fn opencode_tree_superseded(
    in_database: &std::collections::HashMap<String, i64>,
    session_id: &str,
    meta: &serde_json::Value,
) -> bool {
    let tree_updated = meta
        .get("time")
        .and_then(|time| time.get("updated"))
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0);
    in_database
        .get(session_id)
        .is_some_and(|db_updated| *db_updated >= tree_updated)
}

/// `<root>` of a tree session file `<root>/storage/session/<project>/<id>.json`.
pub(in crate::history) fn opencode_tree_root(file: &Path) -> Option<&Path> {
    let session_dir = file.parent()?.parent()?;
    let storage = session_dir.parent()?;
    (session_dir.file_name()? == "session" && storage.file_name()? == "storage")
        .then(|| storage.parent())
        .flatten()
}

/// Whether an indexed tree session file is superseded by its root's database
/// (see [`opencode_tree_superseded`]); unreadable metadata never is.
pub(in crate::history) fn opencode_tree_file_superseded(
    in_database: &std::collections::HashMap<String, i64>,
    session_id: &str,
    file: &Path,
) -> bool {
    read_small_json(file, MAX_OPENCODE_META_BYTES)
        .is_some_and(|meta| opencode_tree_superseded(in_database, session_id, &meta))
}

/// Legacy JSON storage tree: `storage/session/<projectId>/<sessionId>.json`
/// (opencode ≤1.1.x). Attribution comes from the metadata's `directory`.
fn discover_opencode_tree(
    root: &Path,
    workspace: &Path,
    in_database: &std::collections::HashMap<String, i64>,
    seen_sessions: &mut std::collections::HashSet<String>,
    out: &mut Vec<SessionFile>,
) {
    let session_root = root.join("storage").join("session");
    let Ok(projects) = std::fs::read_dir(&session_root) else {
        return;
    };
    for (index, project) in projects.flatten().enumerate() {
        if index >= MAX_OPENCODE_PROJECT_DIRS {
            break;
        }
        let project_dir = project.path();
        if !project_dir.is_dir() {
            continue;
        }
        let Ok(files) = std::fs::read_dir(&project_dir) else {
            continue;
        };
        for (index, file) in files.flatten().enumerate() {
            if index >= MAX_OPENCODE_SESSION_FILES {
                break;
            }
            let path = file.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(meta) = read_small_json(&path, MAX_OPENCODE_META_BYTES) else {
                continue;
            };
            let directory = meta.get("directory").and_then(|v| v.as_str()).unwrap_or("");
            if directory.is_empty() || !same_or_child(Path::new(directory), workspace) {
                continue;
            }
            let session_id = meta
                .get("id")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .or_else(|| {
                    path.file_stem()
                        .and_then(|s| s.to_str())
                        .map(str::to_string)
                })
                .unwrap_or_default();
            if session_id.is_empty()
                || opencode_tree_superseded(in_database, &session_id, &meta)
                || !seen_sessions.insert(session_id.clone())
            {
                continue;
            }
            out.push(SessionFile {
                engine: "opencode",
                session_id,
                workspace_path: workspace.to_string_lossy().to_string(),
                file_path: path,
            });
        }
    }
}

/// OpenCode ≥1.18 collapsed the tree into one SQLite database per data root
/// (`<root>/opencode.db`, `session`/`message`/`part` tables). Without this
/// arm a restart finds no OpenCode session at all — the old tree no longer
/// exists to scan. Each row gets a virtual [`crate::history::opencode_db_session_path`]
/// address so the path-keyed pipeline can read/delete it.
fn discover_opencode_db(
    root: &Path,
    workspace: &Path,
    seen_sessions: &mut std::collections::HashSet<String>,
    out: &mut Vec<SessionFile>,
    deleted: &DeletedCopies,
) {
    let db = root.join("opencode.db");
    if !db.is_file() {
        return;
    }
    // Read-only: a live `opencode serve` holds the database (WAL), and a scan
    // must never mutate it.
    let Ok(conn) =
        rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
    else {
        return;
    };
    let Ok(queries) = opencode_session_queries(&conn, true) else {
        return;
    };
    if queries.is_empty() {
        return;
    }
    let source = queries.join(" UNION ALL ");
    let query = format!("SELECT id, directory, v2, coalesce(time_updated,0) FROM ({source}) ORDER BY time_updated DESC, id");
    let Ok(mut stmt) = conn.prepare(&query) else {
        return;
    };
    let Ok(rows) = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, bool>(2)?,
            r.get::<_, i64>(3)?,
        ))
    }) else {
        return;
    };
    // 在工作区匹配之后再限制数量，避免其他项目占满整个配额。
    let copies = deleted.get(&db);
    let matching = rows.flatten().filter(|(id, directory, v2, updated)| {
        !id.is_empty()
            && !id.contains(crate::history::OPENCODE_DB_SEP)
            && !directory.is_empty()
            && same_or_child(Path::new(directory), workspace)
            && (*v2
                || copies
                    .and_then(|rows| rows.get(id))
                    .and_then(|copy| copy.sqlite)
                    != Some(*updated))
    });
    for (session_id, _, v2, _) in matching.take(MAX_OPENCODE_SESSION_FILES) {
        if !seen_sessions.insert(session_id.clone()) {
            continue;
        }
        let file_path = if v2 {
            crate::history::opencode_v2_db_session_path(&db, &session_id)
        } else {
            crate::history::opencode_db_session_path(&db, &session_id)
        };
        out.push(SessionFile {
            engine: "opencode",
            session_id: session_id.clone(),
            workspace_path: workspace.to_string_lossy().to_string(),
            file_path,
        });
    }
}

#[cfg(test)]
mod tests;
