//! Session catalog, archive and rename commands. The public re-exports also
//! preserve the Tauri command macros at their original registration paths.
mod codex_delete;
mod deletion;
mod frames;
mod pages;
mod remote;
mod workspaces;
pub use deletion::*;
pub use frames::*;
pub use pages::*;
pub use remote::*;
pub use workspaces::*;

use super::{parse_session_file, Message, ParsedSession, SessionMeta};
use parking_lot::Mutex;
use rusqlite::OptionalExtension;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionPage {
    pub messages: Vec<Message>,
    pub next_before: Option<i64>,
    /// Earlier delegation rows and turn boundaries, independent of paging.
    pub subagent_history: Vec<Message>,
    /// Newest usage before this page, sent only when the page itself carries
    /// none: the byte budget can cut a page down to one large row, and the
    /// context meter reads the newest usage it sees.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_usage: Option<serde_json::Value>,
}

/// Run a parameterless query on the WAL read connection, so a background
/// index write cannot stall session/workspace enumeration.
fn query_rows<T>(
    db: &crate::db::Db,
    sql: &str,
    map_row: impl Fn(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>, String> {
    let conn = db.read();
    let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
    let rows = stmt.query_map([], map_row).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for row in rows {
        match row {
            Ok(value) => out.push(value),
            Err(e) => eprintln!("[history] skipping undecodable row: {e}"),
        }
    }
    Ok(out)
}

/// Run a sessions-table mutation. The caller emits the change notification
/// after its blocking task completes, so the async command does not hold a
/// `State` borrow across the await.
fn mutate_sessions(
    db: &crate::db::Db,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<(), String> {
    let conn = db.0.lock();
    conn.execute(sql, params).map_err(|e| e.to_string())?;
    Ok(())
}

const SESSION_META_SELECT: &str = "
         SELECT s.engine, s.session_id, s.workspace_path, s.file_path, s.file_size, s.file_mtime_ms,
                s.title, s.preview, s.created_at, s.updated_at, s.message_count, s.pinned, s.custom_title,
                m.model, e.effort, p.provider_id, CAST(m.updated_at AS TEXT)
         FROM sessions s
         LEFT JOIN session_models m ON m.engine = s.engine AND m.session_id = s.session_id
         LEFT JOIN session_efforts e ON e.engine = s.engine AND e.session_id = s.session_id
         LEFT JOIN session_providers p ON p.engine = s.engine AND p.session_id = s.session_id";

fn session_meta_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<SessionMeta> {
    Ok(SessionMeta {
        engine: r.get(0)?,
        session_id: r.get(1)?,
        workspace_path: r.get(2)?,
        file_path: r.get(3)?,
        file_size: r.get(4)?,
        file_mtime_ms: r.get(5)?,
        title: r.get(6)?,
        preview: r.get(7)?,
        created_at: r.get(8)?,
        updated_at: r.get(9)?,
        message_count: r.get(10)?,
        pinned: r.get::<_, i64>(11)? != 0,
        custom_title: r.get(12)?,
        model: r.get(13)?,
        effort: r.get(14)?,
        provider: r.get(15)?,
        model_stamp: r.get(16)?,
        remote: None,
        remote_path: None,
    })
}

fn list_sessions_from(db: &crate::db::Db) -> Result<Vec<SessionMeta>, String> {
    query_rows(
        db,
        &format!(
            "{SESSION_META_SELECT}
             WHERE NOT EXISTS (
                 SELECT 1 FROM session_archives a
                 WHERE a.engine = s.engine AND a.session_id = s.session_id
             )
             ORDER BY COALESCE(s.updated_at, 0) DESC"
        ),
        session_meta_row,
    )
}

#[tauri::command]
pub async fn list_sessions(
    state: tauri::State<'_, crate::AppState>,
) -> Result<Vec<SessionMeta>, String> {
    let db = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || list_sessions_from(&db))
        .await
        .map_err(|e| e.to_string())?
}

/// 单个会话的元信息（与 `list_sessions` 同一套 JOIN 与行映射，只是按
/// `(engine, session_id)` 收口）。会话分叉需要它来拿源会话的 `file_path`
/// 与标题，而不必把整个目录列出来。
pub(crate) fn session_meta_by_id(
    db: &crate::db::Db,
    engine: &str,
    session_id: &str,
) -> Result<Option<SessionMeta>, String> {
    let conn = db.read();
    conn.query_row(
        &format!("{SESSION_META_SELECT} WHERE s.engine = ?1 AND s.session_id = ?2"),
        rusqlite::params![engine, session_id],
        session_meta_row,
    )
    .optional()
    .map_err(|e| format!("lookup session {engine}/{session_id}: {e}"))
}

fn list_archived_sessions_from(db: &crate::db::Db) -> Result<Vec<SessionMeta>, String> {
    let conn = db.read();
    let mut stmt = conn
        .prepare("SELECT snapshot_json FROM session_archives ORDER BY archived_at DESC")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for row in rows {
        match row {
            Ok(json) => match serde_json::from_str::<SessionMeta>(&json) {
                Ok(session) => out.push(session),
                Err(e) => eprintln!("[history] skipping corrupt archive snapshot: {e}"),
            },
            Err(e) => eprintln!("[history] skipping unreadable archive row: {e}"),
        }
    }
    Ok(out)
}

#[tauri::command]
pub async fn list_archived_sessions(
    state: tauri::State<'_, crate::AppState>,
) -> Result<Vec<SessionMeta>, String> {
    let db = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || list_archived_sessions_from(&db))
        .await
        .map_err(|e| e.to_string())?
}

fn archive_session_in(db: &crate::db::Db, session: &SessionMeta) -> Result<(), String> {
    if session.engine.trim().is_empty()
        || session.session_id.trim().is_empty()
        || session.workspace_path.trim().is_empty()
    {
        return Err("archive_session: engine, sessionId and workspacePath are required".into());
    }
    let snapshot = serde_json::to_string(session).map_err(|e| e.to_string())?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    let conn = db.0.lock();
    conn.execute(
        "INSERT INTO session_archives(engine, session_id, workspace_path, snapshot_json, archived_at)
         VALUES(?1,?2,?3,?4,?5)
         ON CONFLICT(engine, session_id) DO UPDATE SET
           workspace_path=excluded.workspace_path,
           snapshot_json=excluded.snapshot_json,
           archived_at=excluded.archived_at",
        rusqlite::params![
            session.engine,
            session.session_id,
            session.workspace_path,
            snapshot,
            now
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
pub async fn archive_session(
    state: tauri::State<'_, crate::AppState>,
    session: SessionMeta,
) -> Result<(), String> {
    let db = Arc::clone(&state.db);
    let sink = Arc::clone(&state.sink);
    tauri::async_runtime::spawn_blocking(move || archive_session_in(&db, &session))
        .await
        .map_err(|e| e.to_string())??;
    sink.emit_sessions_changed();
    Ok(())
}

fn restore_session_in(db: &crate::db::Db, engine: &str, session_id: &str) -> Result<(), String> {
    let conn = db.0.lock();
    conn.execute(
        "DELETE FROM session_archives WHERE engine=?1 AND session_id=?2",
        rusqlite::params![engine, session_id],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
pub async fn restore_session(
    state: tauri::State<'_, crate::AppState>,
    engine: String,
    session_id: String,
) -> Result<(), String> {
    let db = Arc::clone(&state.db);
    let sink = Arc::clone(&state.sink);
    tauri::async_runtime::spawn_blocking(move || restore_session_in(&db, &engine, &session_id))
        .await
        .map_err(|e| e.to_string())??;
    sink.emit_sessions_changed();
    Ok(())
}

/// Remember the model id a session ran, spelled as the picker spells it
/// ("provider/model"). The engine's transcript only carries the bare model
/// name, so this row is what keeps a session's provider and model across
/// clients and restarts — see [`SessionMeta::model`].
#[tauri::command]
pub async fn remember_session_model(
    state: tauri::State<'_, crate::AppState>,
    engine: String,
    session_id: String,
    model: String,
    provider_id: Option<String>,
) -> Result<(), String> {
    if let Some(id) = provider_id.as_deref() {
        validate_provider_binding(&engine, &session_id, id)?;
    }
    let now = crate::db::next_write_stamp();
    let db = Arc::clone(&state.db);
    let sink = Arc::clone(&state.sink);
    tauri::async_runtime::spawn_blocking(move || {
        db.remember_model_for_provider(&engine, &session_id, provider_id.as_deref(), &model, now)
    })
    .await
    .map_err(|e| e.to_string())??;
    sink.emit_sessions_changed();
    Ok(())
}

/// Remember the reasoning effort a session ran, beside its model and for the
/// same reason — see [`SessionMeta::effort`].
#[tauri::command]
pub async fn remember_session_effort(
    state: tauri::State<'_, crate::AppState>,
    engine: String,
    session_id: String,
    effort: String,
) -> Result<(), String> {
    if effort.trim().is_empty() {
        return Ok(());
    }
    let now = crate::db::next_write_stamp();
    let db = Arc::clone(&state.db);
    let sink = Arc::clone(&state.sink);
    tauri::async_runtime::spawn_blocking(move || {
        db.remember_session_effort(&engine, &session_id, &effort, now)
    })
    .await
    .map_err(|e| e.to_string())??;
    sink.emit_sessions_changed();
    Ok(())
}

fn validate_provider_binding(engine: &str, session_id: &str, provider_id: &str) -> Result<(), String> {
    // Same standard as run ids (send_message_inner): bounded length and a
    // channel-id charset (plugin-prefixed ids use alnum/-/_; dots tolerated
    // for hand-written configs). A hand-edited db must not smuggle odd keys
    // into downstream lookups.
    if engine.trim().is_empty() || engine.len() > 64 {
        return Err("invalid engine".into());
    }
    if session_id.trim().is_empty() || session_id.len() > 256 {
        return Err("invalid session id".into());
    }
    if provider_id.len() > 128
        || !provider_id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
    {
        return Err("invalid provider id".into());
    }
    Ok(())
}

/// Bind the first in-app channel a session ran. The database operation is
/// insert-only, so a delayed launch acknowledgement cannot replace an
/// established binding or its initial model.
#[tauri::command]
pub async fn bind_session_provider_if_absent(
    state: tauri::State<'_, crate::AppState>,
    engine: String,
    session_id: String,
    provider_id: String,
    model: Option<String>,
) -> Result<bool, String> {
    if provider_id.trim().is_empty() {
        return Ok(false);
    }
    validate_provider_binding(&engine, &session_id, &provider_id)?;
    let now = crate::db::next_write_stamp();
    let db = Arc::clone(&state.db);
    let sink = Arc::clone(&state.sink);
    let inserted = tauri::async_runtime::spawn_blocking(move || {
        db.bind_session_provider_if_absent(
            &engine,
            &session_id,
            &provider_id,
            model.as_deref(),
            now,
        )
    })
    .await
    .map_err(|e| e.to_string())??;
    sink.emit_sessions_changed();
    Ok(inserted)
}

/// Remember the in-app channel a session ran. Spawn injects env from this id
/// and never rewrites the CLI's own files — see [`SessionMeta::provider`].
/// An explicit channel switch also resets the saved model in the same write.
#[tauri::command]
pub async fn remember_session_provider(
    state: tauri::State<'_, crate::AppState>,
    engine: String,
    session_id: String,
    provider_id: String,
    reset_model: Option<bool>,
) -> Result<(), String> {
    if provider_id.trim().is_empty() {
        return Ok(());
    }
    validate_provider_binding(&engine, &session_id, &provider_id)?;
    let now = crate::db::next_write_stamp();
    let db = Arc::clone(&state.db);
    let sink = Arc::clone(&state.sink);
    tauri::async_runtime::spawn_blocking(move || {
        persist_launched_provider(&db, &engine, &session_id, &provider_id, now, reset_model.unwrap_or_default())
    })
    .await
    .map_err(|e| e.to_string())??;
    sink.emit_sessions_changed();
    Ok(())
}

// This records a historical launch fact, not a request to select a live channel.
// Never re-resolve it against config: the channel can disappear while launch runs.
fn persist_launched_provider(
    db: &crate::db::Db, engine: &str, session_id: &str, provider_id: &str,
    now: i64, reset_model: bool,
) -> Result<(), String> {
    db.remember_session_provider(engine, session_id, provider_id, now, reset_model)
}

#[test]
fn deleted_launch_provider_persists_without_any_live_config() {
    let root = std::env::temp_dir().join(format!("ccgui-launch-provider-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("app.db");
    {
        let db = crate::db::Db::open_at(&path).unwrap();
        persist_launched_provider(&db, "claude", "pending-native", "deleted-channel-a", 1, false).unwrap();
    }
    let db = crate::db::Db::open_at(&path).unwrap();
    let saved: String = db.0.lock().query_row(
        "SELECT provider_id FROM session_providers WHERE engine = 'claude' AND session_id = 'pending-native'",
        [], |row| row.get(0),
    ).unwrap();
    assert_eq!(saved, "deleted-channel-a");
    drop(db);
    std::fs::remove_dir_all(root).unwrap();
}

pub(crate) fn session_file_path(
    db: &crate::db::Db,
    engine: &str,
    session_id: &str,
) -> Result<PathBuf, String> {
    find_session_file_path(db, engine, session_id)?
        .ok_or_else(|| format!("session not found: {engine}/{session_id}"))
}

fn find_session_file_path(
    db: &crate::db::Db,
    engine: &str,
    session_id: &str,
) -> Result<Option<PathBuf>, String> {
    let conn = db.read();
    conn.query_row(
        "SELECT file_path FROM sessions WHERE engine=?1 AND session_id=?2",
        rusqlite::params![engine, session_id],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .map(|path| path.map(PathBuf::from))
    .map_err(|e| format!("lookup session {engine}/{session_id}: {e}"))
}

#[tauri::command]
pub async fn pin_session(
    state: tauri::State<'_, crate::AppState>,
    engine: String,
    session_id: String,
    pinned: bool,
) -> Result<(), String> {
    let db = Arc::clone(&state.db);
    let sink = Arc::clone(&state.sink);
    tauri::async_runtime::spawn_blocking(move || {
        mutate_sessions(
            &db,
            "UPDATE sessions SET pinned=?3 WHERE engine=?1 AND session_id=?2",
            rusqlite::params![engine, session_id, pinned as i64],
        )
    })
    .await
    .map_err(|e| e.to_string())??;
    sink.emit_sessions_changed();
    Ok(())
}

#[tauri::command]
pub async fn rename_session(
    state: tauri::State<'_, crate::AppState>,
    engine: String,
    session_id: String,
    title: String,
) -> Result<(), String> {
    let db = Arc::clone(&state.db);
    let sink = Arc::clone(&state.sink);
    let processes = Arc::clone(&state.processes);
    tauri::async_runtime::spawn_blocking(move || {
        with_native_session_mutation(&processes, &engine, &session_id, || {
            rename_session_in(&db, &engine, &session_id, &title)
        })
    })
    .await
    .map_err(|e| e.to_string())??;
    sink.emit_sessions_changed();
    Ok(())
}

// 原生文件变更与本应用的启动、运行、编辑互斥；不探测外部 CLI 进程。
fn with_native_session_mutation<T>(
    processes: &crate::engine::ProcessRegistry,
    engine: &str,
    session_id: &str,
    action: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let _edit = if engine == "claude" {
        Some(
            processes
                .begin_session_edit(session_id)
                .map_err(|error| format!("CCGUI_SESSION_NATIVE_BUSY: {error}"))?,
        )
    } else {
        None
    };
    action().map_err(|error| {
        if engine == "claude" && !error.starts_with("CCGUI_") {
            format!("CCGUI_SESSION_NATIVE_UPDATE_FAILED: {error}")
        } else {
            error
        }
    })
}

fn check_claude_path_identity(engine: &str, session_id: &str, path: &Path) -> Result<(), String> {
    if engine == "claude" && path.file_stem().and_then(|s| s.to_str()) != Some(session_id) {
        return Err("Claude session file does not match the requested session id".into());
    }
    Ok(())
}

fn rename_session_in(
    db: &crate::db::Db,
    engine: &str,
    session_id: &str,
    title: &str,
) -> Result<(), String> {
    if engine == "codex" && !title.trim().is_empty() {
        return rename_codex_in(db, session_id, title.trim(), |home, id, name| {
            tauri::async_runtime::block_on(crate::engine::rename_codex_thread(home, id, name))
        });
    }
    let _scan_guard = (engine == "claude").then(|| super::scanner::SCAN_LOCK.lock());
    if engine == "claude" {
        let path =
            find_session_file_path(db, engine, session_id)?.ok_or("CCGUI_SESSION_NOT_FOUND")?;
        check_claude_path_identity(engine, session_id, &path)?;
        super::claude_sessions::rename(&path, title.trim())?;
    }
    let value = if title.trim().is_empty() {
        None
    } else {
        Some(title.trim())
    };
    let changed =
        db.0.lock()
            .execute(
                "UPDATE sessions SET custom_title=?3, native_title=CASE WHEN engine='claude' THEN COALESCE(?3, '') ELSE native_title END WHERE engine=?1 AND session_id=?2",
                rusqlite::params![engine, session_id, value],
            )
            .map_err(|e| if engine == "claude" { format!("CCGUI_SESSION_TITLE_INDEX_FAILED: {e}") } else { e.to_string() })?;
    if changed == 0 {
        return Err(if engine == "claude" {
            "CCGUI_SESSION_TITLE_INDEX_FAILED: session vanished after native rename".into()
        } else {
            "CCGUI_SESSION_NOT_FOUND".into()
        });
    }
    Ok(())
}

/// Serialize user-initiated renames, but never hold the scan or DB lock while
/// waiting for an app-server. Codex rejects an empty name, so clearing a
/// legacy GUI override above only reveals the latest synchronized title.
fn rename_codex_in(
    db: &crate::db::Db,
    session_id: &str,
    title: &str,
    write_name: impl FnOnce(&Path, &str, &str) -> Result<(), String>,
) -> Result<(), String> {
    static RENAMING: Mutex<()> = Mutex::new(());
    let _rename = RENAMING.lock();
    let path = find_session_file_path(db, "codex", session_id)?.ok_or("CCGUI_SESSION_NOT_FOUND")?;
    let home = super::discovery::codex_homes()
        .into_iter()
        .find(|home| super::codex_titles::owns_rollout(home, &path))
        .ok_or("CCGUI_CODEX_RENAME_FAILED: unknown Codex home")?;
    write_name(&home, session_id, title).map_err(|e| format!("CCGUI_CODEX_RENAME_FAILED: {e}"))?;

    // A legacy custom_title would permanently mask subsequent CLI renames.
    // Only retire it after Codex has acknowledged the user's replacement.
    let _guard = super::scanner::SCAN_LOCK.lock();
    let changed =
        db.0.lock()
            .execute(
                "UPDATE sessions SET title=?1, native_title=?1, custom_title=NULL
         WHERE engine='codex' AND session_id=?2 AND file_path=?3",
                rusqlite::params![title, session_id, path.to_string_lossy()],
            )
            .map_err(|e| format!("CCGUI_CODEX_TITLE_INDEX_FAILED: {e}"))?;
    if changed == 0 {
        return Err("CCGUI_CODEX_TITLE_INDEX_FAILED: session moved during rename".into());
    }
    super::codex_titles::request_sync();
    Ok(())
}

#[tauri::command]
pub fn rescan_sessions(state: tauri::State<'_, crate::AppState>) {
    super::scanner::spawn_scan(Arc::clone(&state.db), Arc::clone(&state.sink));
}

#[cfg(test)]
mod tests;
