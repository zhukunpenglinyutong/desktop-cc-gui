use super::*;

/// Remove the session's on-disk file/dir. kimi/grok/dsh transcripts live
/// under a per-session dir — validated against the engine's anchor roots
/// before removal so a corrupt/stale db row can never point remove_dir_all
/// at an arbitrary tree. Returns Ok when the disk state is gone (or wisely
/// skipped), Err when the removal failed — callers keep the db row on Err
/// so a session cannot "delete then resurrect" on the next scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DeleteOutcome {
    Deleted,
    AlreadyAbsent,
    Refused,
}

#[cfg(test)]
pub(super) fn delete_session_disk(engine: &str, path: &Path) -> Result<DeleteOutcome, String> {
    delete_source(None, engine, path)
}

fn delete_source(
    app: Option<&crate::db::Db>,
    engine: &str,
    path: &Path,
) -> Result<DeleteOutcome, String> {
    match engine {
        "claude" | "codex" | "pi" | "omp" | "agy" | "qoder" | "qoder-cn" => {
            if engine == "claude" {
                return match std::fs::symlink_metadata(path) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        Ok(DeleteOutcome::AlreadyAbsent)
                    }
                    Err(e) => Err(format!("stat {}: {e}", path.display())),
                    Ok(_) => {
                        crate::history::claude_sessions::delete(path)?;
                        Ok(DeleteOutcome::Deleted)
                    }
                };
            }
            match std::fs::remove_file(path) {
                Ok(()) => Ok(DeleteOutcome::Deleted),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    Ok(DeleteOutcome::AlreadyAbsent)
                }
                Err(e) => Err(format!("remove {}: {e}", path.display())),
            }
        }
        // codebuddy: a session id can exist under more than one project dir
        // (resume/move). The scan keeps the newest copy, so removing only the
        // recorded path would let a sibling resurrect the session.
        "codebuddy" => delete_codebuddy_session_disk(path),
        // opencode: the db row points at `storage/session/<project>/<id>.json`;
        // the transcript also lives in `storage/message/<id>/` and one
        // `storage/part/<msg>/` dir per message — all under the same storage root.
        "opencode" => delete_opencode_session_disk(app, path),
        "kimi" | "grok" | "dsh" | "minimax" => delete_dir_session_disk(engine, path),
        // 未知引擎硬失败:宁可删除报错,也不能静默跳过磁盘删除让会话在下次
        // 扫描"复活"(dsh 曾落进 kimi/grok 兜底 arm,锚定校验必失败而删不掉)。
        _ => Err(format!("delete_session: unknown engine {engine}")),
    }
}

/// codebuddy: single-file transcripts under CLI-private project dirs. Resolve
/// the session id from the recorded file, then remove every copy before
/// reporting success. A missing or confirmed-damaged recorded copy can use its
/// filename stem; an unreadable copy cannot, because its real id is unknown.
pub(super) fn delete_codebuddy_session_disk(path: &Path) -> Result<DeleteOutcome, String> {
    let mut paths = vec![path.to_path_buf()];
    let stem = || {
        path.file_stem()
            .and_then(|stem| stem.to_str())
            .map(str::to_string)
    };
    let session_id = match crate::history::discovery::codebuddy_session_id(path) {
        Ok(Some(session_id)) => Some(session_id),
        Ok(None) => stem(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => stem(),
        Err(_) => None,
    };
    if let Some(session_id) = session_id {
        for sibling in crate::history::discovery::codebuddy_session_paths(&session_id) {
            if !paths.contains(&sibling) {
                paths.push(sibling);
            }
        }
    }
    let mut removed = false;
    for candidate in paths {
        match std::fs::remove_file(&candidate) {
            Ok(()) => removed = true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("remove {}: {e}", candidate.display())),
        }
    }
    Ok(if removed {
        DeleteOutcome::Deleted
    } else {
        DeleteOutcome::AlreadyAbsent
    })
}

/// kimi/grok/dsh:db 行指向会话目录内的主转录本,删除整个会话目录
/// (subagent 日志等随目录一起清)。锚定根与扫描器
/// dir_session_anchor_roots 同源——扫得到的会话必然删得掉(含 v0.9
/// legacy/provider home),stale/损坏的 db 行也无法把 remove_dir_all
/// 指向任意目录树。
fn delete_dir_session_disk(engine: &str, path: &Path) -> Result<DeleteOutcome, String> {
    delete_dir_session_disk_anchored(
        engine,
        path,
        &crate::history::discovery::dir_session_anchor_roots(engine),
    )
}

/// 根列表可注入:单测不依赖 HOME/DSH_HOME 等进程级环境变量。
pub(super) fn delete_dir_session_disk_anchored(
    engine: &str,
    path: &Path,
    roots: &[PathBuf],
) -> Result<DeleteOutcome, String> {
    // kimi: .../<sessionDir>/agents/main/wire.jsonl -> <sessionDir>
    // grok: .../<sessionDir>/chat_history.jsonl -> <sessionDir>
    // dsh:  .../<sessionDir>/session*.jsonl.zstd -> <sessionDir>
    let Some(session_dir) = (if engine == "kimi" {
        path.parent()
            .and_then(|p| p.parent())
            .and_then(|a| a.parent())
    } else {
        path.parent()
    }) else {
        return Err(format!("no session dir for {}", path.display()));
    };
    let anchored = roots.iter().any(|root| {
        crate::files::canonicalize_lenient(session_dir)
            .map(|resolved| {
                crate::files::canonicalize_lenient(root)
                    .map(|base| resolved.starts_with(base))
                    .unwrap_or(false)
            })
            .unwrap_or(false)
    });
    let structure_ok = match engine {
        // Kimi dirs must show the expected agents/main/wire.jsonl shape.
        "kimi" => session_dir
            .join("agents")
            .join("main")
            .join("wire.jsonl")
            .is_file(),
        "grok" => session_dir.join("chat_history.jsonl").is_file(),
        // minimax 会话目录 = manifest.json + messages.jsonl 的 dated dir。
        "minimax" => path.is_file() && session_dir.join("manifest.json").is_file(),
        // dsh 主转录本的世代文件名即结构标记(db 路径本就来自同名规则的扫描)。
        _ => {
            path.is_file()
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| {
                        crate::history::discovery::dsh_log_generation(name).is_some()
                    })
        }
    };
    if !anchored || !structure_ok {
        eprintln!(
            "[history] refusing disk delete outside {} home or unexpected layout: {}",
            engine,
            session_dir.display()
        );
        return Ok(DeleteOutcome::Refused);
    }
    match std::fs::remove_dir_all(session_dir) {
        Ok(()) => Ok(DeleteOutcome::Deleted),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(DeleteOutcome::AlreadyAbsent),
        Err(e) => Err(format!("remove {}: {e}", session_dir.display())),
    }
}

/// Remove one OpenCode session's storage tree: the metadata file (`path` =
/// `…/storage/session/<project>/<id>.json`), the `storage/message/<id>/`
/// dir, and the `storage/part/<msg>/` dirs of its messages. The layout check
/// (`…/storage/session/*/*.json`) anchors the removal so a corrupt db row
/// can never point remove_dir_all at an arbitrary tree — same guard as the
/// kimi/grok arm above.
fn delete_opencode_session_disk(
    app: Option<&crate::db::Db>,
    path: &Path,
) -> Result<DeleteOutcome, String> {
    // OpenCode ≥1.18: one SQLite file holds every session; the virtual address
    // carries the session id. Delete the row (FK cascades clear message/part).
    if let Some((db, session_id)) = crate::history::split_opencode_db_path(path) {
        return delete_opencode_db_session(
            app,
            &db,
            &session_id,
            crate::history::is_opencode_v2_address(path),
        );
    }
    let session_id = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let storage = path
        .parent()
        .and_then(|project| project.parent())
        .filter(|session_root| session_root.file_name().and_then(|n| n.to_str()) == Some("session"))
        .and_then(|session_root| session_root.parent());
    let structure_ok = session_id.starts_with("ses_")
        && path.extension().and_then(|e| e.to_str()) == Some("json")
        && storage.is_some_and(|root| root.join("session").is_dir());
    let Some(storage) = storage.filter(|_| structure_ok) else {
        eprintln!(
            "[history] refusing opencode disk delete outside storage/session layout: {}",
            path.display()
        );
        return Ok(DeleteOutcome::Refused);
    };
    // Part dirs are keyed by message id, so collect them before the message
    // dir goes away.
    let message_dir = storage.join("message").join(session_id);
    let mut message_ids: Vec<std::ffi::OsString> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&message_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) == Some("json") {
                if let Some(stem) = p.file_stem() {
                    message_ids.push(stem.to_os_string());
                }
            }
        }
    }
    let mut removed = false;
    match std::fs::remove_file(path) {
        Ok(()) => removed = true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("remove {}: {e}", path.display())),
    }
    if message_dir.is_dir() {
        std::fs::remove_dir_all(&message_dir)
            .map_err(|e| format!("remove {}: {e}", message_dir.display()))?;
        removed = true;
    }
    for id in message_ids {
        let part_dir = storage.join("part").join(&id);
        if part_dir.is_dir() {
            std::fs::remove_dir_all(&part_dir)
                .map_err(|e| format!("remove {}: {e}", part_dir.display()))?;
            removed = true;
        }
    }
    Ok(if removed {
        DeleteOutcome::Deleted
    } else {
        DeleteOutcome::AlreadyAbsent
    })
}

/// Delete only the addressed generation. SQLite cascades handle related rows;
/// 2.x messages and parts are also removed on schemas without those cascades.
/// The filename + id-shape guard mirrors the storage
/// arm so a corrupt history row can never point a delete at an arbitrary db.
fn delete_opencode_db_session(
    app: Option<&crate::db::Db>,
    db: &Path,
    session_id: &str,
    v2: bool,
) -> Result<DeleteOutcome, String> {
    let structure_ok = session_id.starts_with("ses_")
        && !session_id.contains(['/', '\\'])
        && db.file_name().and_then(|n| n.to_str()) == Some("opencode.db");
    if !structure_ok {
        eprintln!(
            "[history] refusing opencode db delete outside opencode.db layout: {}#{}",
            db.display(),
            session_id
        );
        return Ok(DeleteOutcome::Refused);
    }
    match std::fs::metadata(db) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(DeleteOutcome::AlreadyAbsent)
        }
        Err(e) => return Err(format!("stat {}: {e}", db.display())),
        Ok(_) => {}
    }
    let mut conn =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
            .map_err(|e| format!("open {}: {e}", db.display()))?;
    // Cascades are off by default per connection; without this the child rows
    // would orphan rather than follow the session.
    conn.execute_batch("PRAGMA foreign_keys=ON;")
        .map_err(|e| e.to_string())?;
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let has_v2 =
        crate::history::opencode_db::has_v2_session(&tx, session_id).map_err(|e| e.to_string())?;
    use crate::history::opencode_db::{
        column, has_table, release_media, require_idle, LegacyCopies,
    };
    let err = |e: rusqlite::Error| e.to_string();
    if !v2 && has_v2 {
        return Ok(DeleteOutcome::Refused);
    }
    if v2 && !has_v2 {
        // 仅允许重试本应用已记录的删除，外部删除后不替用户隐藏 1.x 副本。
        if let Some(app) = app {
            let previous = crate::history::opencode_db::deleted_copies(app)?;
            let known = previous.get(db).and_then(|m| m.get(session_id));
            let legacy = has_table(&tx, "session").map_err(err)?
                && tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM session WHERE id=?1)",
                        [session_id],
                        |r| r.get::<_, bool>(0),
                    )
                    .map_err(err)?;
            if legacy {
                let Some(saved) = known.and_then(|copy| copy.sqlite) else {
                    return Ok(DeleteOutcome::Refused);
                };
                let current: i64 = tx
                    .query_row(
                        "SELECT coalesce(time_updated,0) FROM session WHERE id=?1",
                        [session_id],
                        |r| r.get(0),
                    )
                    .map_err(err)?;
                if current != saved {
                    return Ok(DeleteOutcome::Refused);
                }
            }
            if db.with_file_name("storage").join("session").is_dir()
                && known.and_then(|copy| copy.tree_until).is_none()
            {
                return Ok(DeleteOutcome::Refused);
            }
        }
        return Ok(DeleteOutcome::AlreadyAbsent);
    }
    let mut child_backups = Vec::new();
    let deleted = if v2 {
        if !has_table(&tx, "session_message").map_err(err)? {
            return Ok(DeleteOutcome::Refused);
        }
        let ids = if column(&tx, "session_v2", "parent_id").map_err(err)? {
            let mut stmt = tx
                .prepare(
                    "WITH RECURSIVE family(id) AS (
                SELECT id FROM session_v2 WHERE id=?1 AND parent_id IS NULL
                UNION SELECT s.id FROM session_v2 s JOIN family f ON s.parent_id=f.id
            ) SELECT id FROM family",
                )
                .map_err(err)?;
            let rows = stmt
                .query_map([session_id], |r| r.get::<_, String>(0))
                .map_err(err)?;
            rows.collect::<rusqlite::Result<Vec<_>>>().map_err(err)?
        } else {
            vec![session_id.to_string()]
        };
        if ids.is_empty() {
            return Ok(DeleteOutcome::Refused);
        }
        let split = has_table(&tx, "session_part").map_err(err)?;
        let mut copies = Vec::new();
        for id in ids.iter().rev() {
            if id != session_id {
                if !id.starts_with("ses_")
                    || !id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                {
                    return Ok(DeleteOutcome::Refused);
                }
                let path = crate::history::opencode_v2_db_session_path(db, id);
                child_backups.extend(crate::history::edit::session_backup_files(
                    "opencode", &path,
                ));
            }
            require_idle(&tx, id)?;
            copies.push((id, LegacyCopies::snapshot(&tx, db, id).map_err(err)?));
            if split {
                let foreign: bool = tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM session_part p LEFT JOIN session_message m ON m.id=p.message_id
                     WHERE (m.session_id=?1 AND p.session_id IS NOT ?1)
                        OR (p.session_id=?1 AND m.session_id IS NOT ?1))",
                    [id], |r|r.get(0),
                ).map_err(err)?;
                if foreign {
                    return Ok(DeleteOutcome::Refused);
                }
                tx.execute("DELETE FROM session_part WHERE session_id=?1", [id])
                    .map_err(err)?;
            }
            release_media(&tx, id, None).map_err(err)?;
            tx.execute("DELETE FROM session_message WHERE session_id=?1", [id])
                .map_err(err)?;
            if tx
                .execute("DELETE FROM session_v2 WHERE id=?1", [id])
                .map_err(err)?
                != 1
            {
                return Ok(DeleteOutcome::Refused);
            }
        }
        if let Some(app) = app {
            for (id, copy) in copies {
                copy.remember(app, db, id)?;
            }
        }
        ids.len()
    } else {
        tx.execute("DELETE FROM session WHERE id=?1", [session_id])
            .map_err(err)?
    };
    tx.commit().map_err(|e| e.to_string())?;
    remove_session_backup_files(&child_backups)?;
    Ok(if deleted > 0 {
        DeleteOutcome::Deleted
    } else {
        DeleteOutcome::AlreadyAbsent
    })
}

#[cfg(test)]
/// A deleted transcript must not survive as its editor backup. Only once the
/// source is really gone: the layout guards above may refuse a delete.
pub(super) fn delete_session_backups(engine: &str, path: &Path) -> Result<(), String> {
    let gone = crate::history::split_opencode_db_path(path).is_some()
        || matches!(std::fs::symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
    if !gone {
        return Ok(());
    }
    remove_session_backup_files(&crate::history::edit::session_backup_files(engine, path))
}

fn remove_session_backup_files(backups: &[std::path::PathBuf]) -> Result<(), String> {
    for backup in backups {
        match std::fs::remove_file(&backup) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("remove session backup {}: {e}", backup.display())),
        }
    }
    Ok(())
}

/// Resolve every backup this session owns before deleting the source: a
/// reverted rollout's `history_base` is only readable while the file exists.
pub(super) fn delete_session_with_backups(
    app: &crate::db::Db,
    engine: &str,
    session_id: &str,
    path: &Path,
) -> Result<(), String> {
    if engine == "opencode"
        && crate::history::split_opencode_db_path(path)
            .is_some_and(|(_, stored_id)| stored_id != session_id)
    {
        return Err("CCGUI_SESSION_DELETE_REFUSED".into());
    }
    let alternate = crate::history::scanner::alternate_rollout(engine, path);
    // Codex may be packing or resuming a rollout independently of SCAN_LOCK.
    // Never report success while another form can bring the session back.
    let check_sibling = || -> Result<(), String> {
        if let Some(other) = &alternate {
            if !matches!(other.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
            {
                return Err("CCGUI_SESSION_DELETE_REFUSED".into());
            }
        }
        Ok(())
    };
    check_sibling()?;
    let backups = match alternate.as_deref() {
        Some(plain) if crate::engine::codex_usage::compressed_rollout(path) => {
            // The image trimmer only handles plain files. Never feed its
            // byte-offset readers compressed data. Only claim the previous
            // sidecars when the remaining rollout identifies this row.
            let mut backups = vec![crate::history::edit::backup_path(
                path,
                crate::history::edit::BackupName::Beside,
            )?];
            match path.symlink_metadata() {
                Ok(meta)
                    if meta.is_file()
                        && crate::history::discovery::identify_head("codex", path)
                            .is_some_and(|(id, _)| id == session_id) =>
                {
                    backups.extend(crate::history::edit::session_backup_files(engine, plain));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                _ => return Err("CCGUI_SESSION_DELETE_REFUSED".into()),
            }
            backups
        }
        _ => crate::history::edit::session_backup_files(engine, path),
    };
    check_sibling()?;
    match delete_source(Some(app), engine, path)? {
        DeleteOutcome::Deleted | DeleteOutcome::AlreadyAbsent => {
            check_sibling()?;
            remove_session_backup_files(&backups)
        }
        DeleteOutcome::Refused => Err("CCGUI_SESSION_DELETE_REFUSED".into()),
    }
}

/// Only compare against the index under SCAN_LOCK. Never use this path for I/O.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteTarget {
    workspace_path: String,
    file_path: String,
}

#[cfg(test)]
pub(in crate::history) fn delete_session_blocking(
    db: &crate::db::Db,
    engine: &str,
    session_id: &str,
) -> Result<(), String> {
    delete_confirmed_session(db, engine, session_id, None)
}

pub(super) fn delete_confirmed_session(
    db: &crate::db::Db,
    engine: &str,
    session_id: &str,
    expected: Option<DeleteTarget>,
) -> Result<(), String> {
    // A failed first turn can announce an id before its transcript is indexed.
    // Hold the scan lock through deletion so an older scan cannot reinsert it.
    if !crate::config::ENGINES.contains(&engine) {
        return Err(format!("delete_session: unknown engine {engine}"));
    }
    let scan_guard = crate::history::scanner::SCAN_LOCK.lock();
    let mut path = find_session_file_path(db, engine, session_id)?;
    if path.is_none() {
        crate::history::scanner::scan_with_guard(db, || {}, &scan_guard)
            .map_err(|e| format!("scan before deleting {engine}/{session_id}: {e}"))?;
        path = find_session_file_path(db, engine, session_id)?;
    }
    if let Some(target) = expected {
        let matches: bool = db.read().query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions WHERE engine=?1 AND session_id=?2 AND workspace_path=?3 AND file_path=?4)",
            rusqlite::params![engine,session_id,target.workspace_path,target.file_path], |r| r.get(0)
        ).map_err(|e|e.to_string())?;
        if !matches || path.as_deref() != Some(Path::new(&target.file_path)) {
            return Err("CCGUI_SESSION_DELETE_REFUSED".into());
        }
    }
    if let Some(path) = path {
        check_claude_path_identity(engine, session_id, &path)?;
        delete_session_with_backups(db, engine, session_id, &path)?;
    }
    // No indexed transcript after the scan is a valid empty/failed session.
    // Model and effort can already exist even when no transcript was created.
    let mut conn = db.0.lock();
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    // Recorded frame identities become unreachable with their session and
    // must be reclaimed in the same transaction as its indexed metadata.
    for table in [
        "accepted_internal_frames",
        "sessions",
        "session_models",
        "session_efforts",
        "session_providers",
        "session_workspaces",
        "session_archives",
    ] {
        tx.execute(
            &format!("DELETE FROM {table} WHERE engine=?1 AND session_id=?2"),
            rusqlite::params![engine, session_id],
        )
        .map_err(|e| e.to_string())?;
    }
    crate::engine::plan_review::delete_reviews_for_session(&tx, engine, session_id)?;
    tx.commit().map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn delete_session(
    state: tauri::State<'_, crate::AppState>,
    engine: String,
    session_id: String,
    expected: Option<DeleteTarget>,
) -> Result<(), String> {
    // A parked CLI or resident daemon keeps the transcript in memory: retire
    // or close the session before deleting so it cannot write the file back.
    // Running turns are left alone, as for every other engine.
    if engine == "codebuddy" {
        state.processes.retire_codebuddy(&session_id).await?;
    } else if engine == "omp" {
        state.omp_daemon.close_session(&session_id).await;
    }
    let db = Arc::clone(&state.db);
    let sink = Arc::clone(&state.sink);
    let processes = Arc::clone(&state.processes);
    tauri::async_runtime::spawn_blocking(move || {
        with_native_session_mutation(&processes, &engine, &session_id, || {
            delete_confirmed_session(&db, &engine, &session_id, expected)
        })
    })
    .await
    .map_err(|e| e.to_string())??;
    sink.emit_sessions_changed();
    Ok(())
}

pub(super) fn remote_session_delete_script(
    engine: &str,
    remote_path: &str,
) -> Result<String, String> {
    if !is_plausible_remote_session_path(engine, remote_path) {
        return Err(format!("远程会话路径不合法: {remote_path}"));
    }
    let quoted = crate::engine::wsl_transport::sh_quote(remote_path);
    // run_script_output checks the final status, without enabling set -e.
    // Only empty-directory cleanup may mask a failure, never transcript rm.
    // The editor's previous-version backup (`<source>.ccgui-backup`) goes with it.
    if engine == "codex" {
        // No path-only deletion. The caller must validate a remote snapshot.
        return Err("CCGUI_SESSION_DELETE_REFUSED".into());
    }
    let mut script =
        format!("rm -f -- {quoted} || exit $?\nrm -f -- {quoted}.ccgui-backup || exit $?");
    if engine == "dsh" {
        // 世代日志同目录共存(session.jsonl.zstd / session.vN.jsonl.zstd),
        // 只删当前代会留下旧代被插件源重新列出;目录删空才移除。
        script.push_str(&format!(
            "\ndir=$(dirname -- {quoted}) || exit $?\nrm -f -- \"$dir\"/session.jsonl.zstd \"$dir\"/session.v*.jsonl.zstd \"$dir\"/session.jsonl.zstd.ccgui-backup \"$dir\"/session.v*.jsonl.zstd.ccgui-backup || exit $?\nrmdir -- \"$dir\" 2>/dev/null || true"
        ));
    }
    Ok(script)
}

/// Reclaim session-scoped identities only after the remote disk operation
/// succeeds. Remote sessions need not have a local `sessions` row.
pub(super) async fn delete_remote_session_and_frames(
    db: Arc<crate::db::Db>,
    engine: String,
    session_id: String,
    delete_disk: impl Future<Output = Result<String, String>>,
) -> Result<(), String> {
    delete_disk.await.map_err(codex_delete::remote_error)?;
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.0.lock();
        conn.execute(
            "DELETE FROM accepted_internal_frames WHERE engine=?1 AND session_id=?2",
            rusqlite::params![engine, session_id],
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 远程(WSL 发行版内)会话删除:插件会话源上报的 remotePath 经与
/// load_remote_session_page 相同的形状白名单校验后,走同一套远程通道
/// rm。dsh 的同目录旧世代日志一并清掉,目录仅在删空时移除(有其它文件
/// 则保留)。成功后回收本地 accepted_internal_frames;远程会话没有本地
/// sessions 行,无需 emit_sessions_changed——前端删除后自行刷新。
#[tauri::command]
pub async fn delete_remote_session(
    state: tauri::State<'_, crate::AppState>,
    workspace_path: String,
    engine: String,
    session_id: String,
    remote_path: String,
) -> Result<(), String> {
    let transport =
        crate::engine::wsl_transport::transport_for_workspace(&state.db, &workspace_path)
            .ok_or_else(|| format!("工作区 {workspace_path} 未登记远程传输"))?;
    let script = if engine == "codex" {
        codex_delete::prepare(&transport, &remote_path, &session_id).await?
    } else {
        remote_session_delete_script(&engine, &remote_path)?
    };
    delete_remote_session_and_frames(
        Arc::clone(&state.db),
        engine,
        session_id,
        crate::engine::wsl_transport::run_script_output(&transport, &script),
    )
    .await
}
