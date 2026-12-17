use super::{parse_session_file, Message, ParsedSession, SessionMeta};
use base64::Engine as _;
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

fn list_sessions_from(db: &crate::db::Db) -> Result<Vec<SessionMeta>, String> {
    query_rows(
        db,
        "SELECT s.engine, s.session_id, s.workspace_path, s.file_path, s.file_size, s.file_mtime_ms,
                s.title, s.preview, s.created_at, s.updated_at, s.message_count, s.pinned, s.custom_title,
                m.model, e.effort, p.provider_id
         FROM sessions s
         LEFT JOIN session_models m ON m.engine = s.engine AND m.session_id = s.session_id
         LEFT JOIN session_efforts e ON e.engine = s.engine AND e.session_id = s.session_id
         LEFT JOIN session_providers p ON p.engine = s.engine AND p.session_id = s.session_id
         WHERE NOT EXISTS (
             SELECT 1 FROM session_archives a
             WHERE a.engine = s.engine AND a.session_id = s.session_id
         )
         ORDER BY COALESCE(s.updated_at, 0) DESC",
        |r| {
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
                remote: None,
                remote_path: None,
            })
        },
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
        "SELECT s.engine, s.session_id, s.workspace_path, s.file_path, s.file_size, s.file_mtime_ms,
                s.title, s.preview, s.created_at, s.updated_at, s.message_count, s.pinned, s.custom_title,
                m.model, e.effort, p.provider_id
         FROM sessions s
         LEFT JOIN session_models m ON m.engine = s.engine AND m.session_id = s.session_id
         LEFT JOIN session_efforts e ON e.engine = s.engine AND e.session_id = s.session_id
         LEFT JOIN session_providers p ON p.engine = s.engine AND p.session_id = s.session_id
         WHERE s.engine = ?1 AND s.session_id = ?2",
        rusqlite::params![engine, session_id],
        |r| {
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
                remote: None,
                remote_path: None,
            })
        },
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
) -> Result<(), String> {
    if model.trim().is_empty() {
        return Ok(());
    }
    let now = crate::db::next_write_stamp();
    let db = Arc::clone(&state.db);
    let sink = Arc::clone(&state.sink);
    tauri::async_runtime::spawn_blocking(move || {
        db.remember_session_model(&engine, &session_id, &model, now)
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

/// Remember the in-app channel a session ran. Spawn injects env from this id
/// and never rewrites the CLI's own files — see [`SessionMeta::provider`].
#[tauri::command]
pub async fn remember_session_provider(
    state: tauri::State<'_, crate::AppState>,
    engine: String,
    session_id: String,
    provider_id: String,
) -> Result<(), String> {
    if provider_id.trim().is_empty() {
        return Ok(());
    }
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
    let now = crate::db::next_write_stamp();
    let db = Arc::clone(&state.db);
    let sink = Arc::clone(&state.sink);
    tauri::async_runtime::spawn_blocking(move || {
        db.remember_session_provider(&engine, &session_id, &provider_id, now)
    })
    .await
    .map_err(|e| e.to_string())??;
    sink.emit_sessions_changed();
    Ok(())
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

/// One cache entry: the parse plus the subagent fold over all its messages,
/// so paging cuts the fold at the page start instead of refolding the whole
/// prefix on every turn of the page. The fold derives from `parsed.messages`
/// alone, so it invalidates with the same stat key.
struct CachedSession {
    parsed: ParsedSession,
    fold: SubagentFold,
    /// Computed once on a miss, never by an ordinary paging cache hit.
    footprint: usize,
}

/// 缓存键：引擎 + 会话 id + 源路径 + stat + 已接受帧签名。
///
/// 引擎与会话 id 必须进键：换过格式后同一条**路径**可能属于另一条会话。评审实测
/// 先打开 B，再把同路径换回 A 并刻意保持文件大小与修改时间一致，普通打开显示 B 的
/// 回答、强制刷新才正确——只按路径 + stat 命中等于把别人的正文当成本会话的。
type ParsedCacheKey = (String, String, PathBuf, i64, i64, String);

/// Parsed sessions keyed by [`ParsedCacheKey`]: paging re-slices a cached parse
/// instead of re-reading the file. The signature belongs in the key because
/// recording a newly accepted frame changes what the parse must hide while the
/// file's stat key is unchanged. Explicit reload bypasses this key and replaces
/// only the selected path; supplemental native files and SQLite WAL writes need
/// not change its stat.
/// Bounded two ways: 32 entries and a ~128MB byte budget. Parsed images are
/// store references (see `history::images`), but long text and tool payloads
/// still make an entry heavy.
static PARSED_CACHE: LazyLock<Mutex<HashMap<ParsedCacheKey, Arc<CachedSession>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static PARSED_CACHE_BYTES: LazyLock<Mutex<usize>> = LazyLock::new(|| Mutex::new(0));
/// Bumped (under the cache lock) by every [`forget_parsed_session`]. A parse
/// that began before a save may have read the old source under a stat key the
/// save did not move, so it is served but never published once this changed.
static PARSED_CACHE_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// 测试专用：全进程共用缓存，别的测试的保存会作废正在发布的解析。依赖"解析已发布"
/// 的测试持写锁独占，`forget_parsed_session` 持读锁，二者不再交错。
#[cfg(test)]
static PARSED_CACHE_TEST_GATE: parking_lot::RwLock<()> = parking_lot::RwLock::new(());

const PARSED_CACHE_CAPACITY: usize = 32;
const PARSED_CACHE_BUDGET_BYTES: usize = 128 * 1024 * 1024;

/// One page travels as a single IPC reply / WebSocket frame. Images are no
/// longer inline (see `history::images`), but text and retained tool payloads
/// can still be large enough on their own, so a count-only slice is not a
/// bound. This is an estimate of the serialized payload, not a hard frame
/// limit: one oversized row is still returned by itself so paging cannot
/// stall, and the next request continues from `next_before`.
const PAGE_BYTES_BUDGET: usize = 2 * 1024 * 1024;

/// Rough in-memory footprint of one parsed session. Text and images used to
/// be the whole story, but tool-result-heavy sessions keep most of their
/// bytes in retained payloads: an hourly task's omp transcript measured
/// 28MB of `result.details` against 18MB of chat text, so a text-only sum
/// lets the 128MB budget admit multiples of itself.
fn value_footprint(value: &serde_json::Value) -> usize {
    match value {
        serde_json::Value::String(s) => s.len(),
        serde_json::Value::Array(items) => {
            items.iter().map(value_footprint).sum::<usize>() + items.len() * 32
        }
        serde_json::Value::Object(map) => map
            .iter()
            .map(|(k, v)| k.len() + value_footprint(v) + 32)
            .sum::<usize>(),
        _ => 8,
    }
}

fn todo_footprint(todos: &crate::engine::TodosPayload) -> usize {
    todos
        .items
        .iter()
        .map(|i| i.content.len() + i.status.len() + i.id.as_deref().map(str::len).unwrap_or(0) + 32)
        .sum()
}

fn message_footprint(m: &Message) -> usize {
    m.text.len()
        + m.images.iter().map(|i| i.len()).sum::<usize>()
        + m.ts.as_deref().map(str::len).unwrap_or(0)
        + m.path.as_deref().map(str::len).unwrap_or(0)
        + m.tool_call_id.as_deref().map(str::len).unwrap_or(0)
        + m.model.as_deref().map(str::len).unwrap_or(0)
        + m.effort.as_deref().map(str::len).unwrap_or(0)
        + m.args.as_ref().map(value_footprint).unwrap_or(0)
        + m.result.as_ref().map(value_footprint).unwrap_or(0)
        + m.usage.as_ref().map(value_footprint).unwrap_or(0)
        + m.todos.as_ref().map(todo_footprint).unwrap_or(0)
        + 128
}

fn parsed_footprint(parsed: &ParsedSession) -> usize {
    parsed.messages.iter().map(message_footprint).sum()
}

/// Drop every cached parse of one source after the app rewrote it. A native
/// save need not change the cache key's stat: an OpenCode tree edit can touch
/// only part files under unchanged session metadata, SQLite writes land in WAL.
pub(crate) fn forget_parsed_session(path: &Path) {
    #[cfg(test)]
    let _gate = PARSED_CACHE_TEST_GATE.read();
    let mut cache = PARSED_CACHE.lock();
    let mut bytes = PARSED_CACHE_BYTES.lock();
    cache.retain(|key, previous| {
        if key.2 == path {
            *bytes -= previous.footprint;
            false
        } else {
            true
        }
    });
    PARSED_CACHE_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

/// Parse for display: inline images leave as store references (see
/// `history::images`) before the rows are cached or paged. Search indexing and
/// fork call `parse_session_file` directly and never write to the store.
fn parse_for_page(
    engine: &str,
    path: &Path,
    accepted_frames: &HashSet<String>,
) -> Result<ParsedSession, String> {
    let mut parsed = parse_session_file(engine, path, accepted_frames)?;
    super::images::externalize_messages(&mut parsed.messages);
    Ok(parsed)
}

fn cached_session(
    engine: &str,
    session_id: &str,
    path: &Path,
    accepted_frames: &HashSet<String>,
    accepted_signature: &str,
    force_reload: bool,
) -> Result<Arc<CachedSession>, String> {
    let generation = PARSED_CACHE_GENERATION.load(std::sync::atomic::Ordering::SeqCst);
    let Some((size, mtime_ms)) = super::stat_signature(path) else {
        // Unstattable file: let the parse produce the real error.
        let parsed = parse_for_page(engine, path, accepted_frames)?;
        let fold = subagent_fold(&parsed.messages);
        return Ok(Arc::new(CachedSession { parsed, fold, footprint: 0 }));
    };
    let key = (
        engine.to_string(),
        session_id.to_string(),
        path.to_path_buf(),
        size,
        mtime_ms,
        accepted_signature.to_string(),
    );
    if !force_reload {
        if let Some(hit) = PARSED_CACHE.lock().get(&key) {
            return Ok(Arc::clone(hit));
        }
    }
    let parsed = parse_for_page(engine, path, accepted_frames)?;
    let fold = subagent_fold(&parsed.messages);
    // The fold's cloned delegation rows count toward the budget too.
    let footprint = parsed_footprint(&parsed)
        + fold
            .iter()
            .map(|(_, row)| message_footprint(row))
            .sum::<usize>();
    let cached = Arc::new(CachedSession { parsed, fold, footprint });
    Ok(publish_parse(key, path, cached, force_reload, generation))
}

/// Cache a finished parse unless a save evicted the cache while it ran.
fn publish_parse(
    key: ParsedCacheKey,
    path: &Path,
    cached: Arc<CachedSession>,
    force_reload: bool,
    generation: u64,
) -> Arc<CachedSession> {
    let footprint = cached.footprint;
    let mut cache = PARSED_CACHE.lock();
    if PARSED_CACHE_GENERATION.load(std::sync::atomic::Ordering::SeqCst) != generation {
        return cached;
    }
    // An ordinary miss may finish after a forced same-stat reload. Keep the
    // already-published parse rather than overwriting it with that older read.
    if !force_reload {
        if let Some(hit) = cache.get(&key) {
            return Arc::clone(hit);
        }
    }
    let mut bytes = PARSED_CACHE_BYTES.lock();
    // Replace all previous stat/frame versions of this source, but never the
    // other session addresses within a shared OpenCode SQLite database.
    cache.retain(|key, previous| {
        if key.2 == path {
            *bytes -= previous.footprint;
            false
        } else {
            true
        }
    });
    // Oversized parses can still supply the requested page without making the
    // bounded cache oversized or clearing unrelated sessions to admit them.
    if footprint > PARSED_CACHE_BUDGET_BYTES {
        return cached;
    }
    while cache.len() >= PARSED_CACHE_CAPACITY
        || *bytes + footprint > PARSED_CACHE_BUDGET_BYTES
    {
        let Some(victim) = cache.keys().next().cloned() else {
            break;
        };
        if let Some(previous) = cache.remove(&victim) {
            *bytes -= previous.footprint;
        }
    }
    *bytes += footprint;
    cache.insert(key, Arc::clone(&cached));
    cached
}

/// The fold over a whole session, each row tagged with the index of the
/// message whose processing emitted it: a delegation or boundary row tags its
/// own index, a user row tags the index of the delegation or boundary that
/// closes its turn, and the trailing unclosed user tags `usize::MAX`. Paging
/// cuts this at the page start — see `subagent_history_until`.
type SubagentFold = Vec<(usize, Message)>;

/// Keep the inputs the subagent fold consumes, not old chat bodies or tool output.
/// Turn boundaries remain so a reopened session never treats an old spawn as new.
fn subagent_fold(messages: &[Message]) -> SubagentFold {
    let mut rows = SubagentFold::new();
    let mut last_user = None;
    let mut needs_boundary = false;
    for (index, message) in messages.iter().enumerate() {
        if message.role == "__agent_status__" {
            rows.push((index, subagent_history_row(message, true)));
            continue;
        }
        if message.role == "user" {
            last_user = Some(message);
            continue;
        }
        let delegation = message.role == "tool" && is_subagent_history_tool(message);
        let boundary = needs_boundary && matches!(message.role.as_str(), "assistant" | "thinking");
        if !delegation && !boundary {
            continue;
        }
        if let Some(user) = last_user.take() {
            rows.push((index, subagent_history_row(user, false)));
        }
        rows.push((index, subagent_history_row(message, delegation)));
        needs_boundary = delegation;
    }
    if !rows.is_empty() {
        if let Some(user) = last_user {
            rows.push((usize::MAX, subagent_history_row(user, false)));
        }
    }
    rows
}

/// The fold of one prefix, kept for tests as the reference the cached
/// truncation is pinned against.
#[cfg(test)]
fn subagent_history(messages: &[Message]) -> Vec<Message> {
    subagent_fold(messages)
        .into_iter()
        .map(|(_, row)| row)
        .collect()
}

/// Cut a full-session fold at `start`, byte-identical to folding
/// `messages[..start]` directly. Rows triggered before the cut keep the order
/// the prefix fold emits them in; the pending user at the cut is appended
/// exactly when the prefix fold would — its turn was never closed inside the
/// prefix (even when the full fold spends it on a delegation past the cut, or
/// a newer user replaces it and it never appears there at all).
fn subagent_history_until(messages: &[Message], fold: &SubagentFold, start: usize) -> Vec<Message> {
    let mut rows: Vec<Message> = fold
        .iter()
        .take_while(|(trigger, _)| *trigger < start)
        .map(|(_, row)| row.clone())
        .collect();
    if rows.is_empty() {
        return rows;
    }
    let Some(user_index) = messages[..start].iter().rposition(|m| m.role == "user") else {
        return rows;
    };
    // Only a delegation or boundary spends the pending user. Async status
    // snapshots retain their own position without closing a conversational turn.
    let closed = fold
        .iter()
        .any(|(trigger, row)| {
            user_index < *trigger && *trigger < start && row.role != "__agent_status__"
        });
    if !closed {
        rows.push(subagent_history_row(&messages[user_index], false));
    }
    rows
}

fn is_subagent_history_tool(message: &Message) -> bool {
    if message.todos.is_some() {
        return true;
    }
    if message.args.as_ref().is_some_and(|args| {
        args.get("tasks").is_some()
            || args.get("ids").is_some()
            || args.get("todos").is_some()
            || args.get("op").is_some()
    }) {
        return true;
    }
    if message.result.as_ref().and_then(|result| result.get("details")).is_some_and(|details| {
        ["jobs", "peers", "progress", "phases"].iter().any(|key| details.get(key).is_some())
            || details.get("op").and_then(serde_json::Value::as_str) == Some("jobs")
    }) {
        return true;
    }
    let head = message.text.split('·').next().unwrap_or_default().trim().to_ascii_lowercase();
    let first = head.split(|c: char| c.is_whitespace() || c == '/' || c == '\\').next().unwrap_or_default().replace('-', "_");
    matches!(first.as_str(), "task" | "agent" | "spawn" | "spawn_agent" | "spawn_subagent"
        | "workflow" | "run_workflow" | "pipeline" | "dispatch" | "dispatch_agent" | "delegate" | "todo")
        || ["spawn agent", "agent swarm", "agent_swarm", "workflow", "subagent", "todo"].iter().any(|name| head.contains(name))
}

fn subagent_history_row(message: &Message, delegation: bool) -> Message {
    Message {
        seq: message.seq,
        role: message.role.clone(),
        text: if delegation {
            message.text.clone()
        } else {
            String::new()
        },
        ts: message.ts.clone(),
        path: None,
        compact_command_seq: None,
        tool_call_id: message.tool_call_id.clone(),
        args: if delegation {
            message.args.clone()
        } else {
            None
        },
        // Status snapshots and result presence matter; the full output still
        // lives in the paginated timeline and need not cross IPC twice.
        result: if delegation {
            message.result.as_ref().map(|result| match result.get("details") {
                Some(details) => serde_json::json!({ "details": details }),
                None => serde_json::Value::Bool(true),
            })
        } else { None },
        todos: if delegation { message.todos.clone() } else { None },
        usage: None,
        model: None,
        effort: None,
        duration_ms: None,
        images: Vec::new(),
    }
}

/// Slice a cached parse into a page (shared by local and remote loaders).
///
/// `limit` counts visible rows. Async status notifications are folded into
/// `__agent_status__` rows the timeline hides, and they often arrive in runs
/// far longer than a page; slicing the raw array would hand back a page of
/// nothing but hidden rows and leave the conversation looking empty.
fn page_from_cached(
    cached: &CachedSession,
    limit: Option<usize>,
    before_seq: Option<i64>,
) -> SessionPage {
    let limit = limit.unwrap_or(100).clamp(1, 500);
    let messages = &cached.parsed.messages;
    let visible = |message: &Message| message.role != "__agent_status__";
    let (mut start, end) = match before_seq {
        Some(before) => {
            let end = messages
                .iter()
                .position(|m| m.seq >= before)
                .unwrap_or(messages.len());
            let mut visible_left = limit;
            let mut start = end;
            while start > 0 {
                start -= 1;
                if visible(&messages[start]) {
                    if visible_left == 0 {
                        start += 1;
                        break;
                    }
                    visible_left -= 1;
                }
            }
            (start, end)
        }
        None => {
            let mut visible_left = limit;
            let mut start = messages.len();
            while start > 0 {
                start -= 1;
                if visible(&messages[start]) {
                    if visible_left == 0 {
                        start += 1;
                        break;
                    }
                    visible_left -= 1;
                }
            }
            (start, messages.len())
        }
    };
    let mut footprint: usize = messages[start..end].iter().map(message_footprint).sum();
    let mut visible_rows = messages[start..end]
        .iter()
        .filter(|message| visible(message))
        .count();
    while footprint > PAGE_BYTES_BUDGET && visible_rows > 1 {
        let dropped = &messages[start];
        footprint = footprint.saturating_sub(message_footprint(dropped));
        if visible(dropped) {
            visible_rows -= 1;
        }
        start += 1;
    }
    let next_before = if start > 0 {
        messages.get(start).map(|m| m.seq)
    } else {
        None
    };
    let page = &messages[start..end];
    let latest_usage = if page.iter().any(|message| message.usage.is_some()) {
        None
    } else {
        messages[..start].iter().rev().find_map(|message| message.usage.clone())
    };
    SessionPage {
        messages: page.to_vec(),
        next_before,
        subagent_history: subagent_history_until(messages, &cached.fold, start),
        latest_usage,
    }
}

/// Sync body of `load_session_page` (parsing multi-MB session files must not
/// run on the IPC main thread).
pub(super) fn load_session_page_blocking(
    db: &crate::db::Db,
    engine: &str,
    session_id: &str,
    limit: Option<usize>,
    before_seq: Option<i64>,
    force_reload: bool,
) -> Result<SessionPage, String> {
    let indexed = session_file_path(db, engine, session_id)?;
    let path = resolve_session_path(engine, session_id, &indexed)
        .map_err(|error| format!("{error}：{}", indexed.display()))?;
    let (accepted_frames, accepted_signature) = db.accepted_internal_frames(engine, session_id)?;
    let cached = cached_session(
        engine,
        session_id,
        &path,
        &accepted_frames,
        &accepted_signature,
        force_reload,
    )?;
    Ok(page_from_cached(&cached, limit, before_seq))
}

/// Sync body of `load_remote_session_page`, once the remote transcript is
/// cached on this machine. A remote page must consult the same accepted-frame
/// table as a local one: `record_accepted_internal_frame` scopes an identity by
/// `(engine, session_id)` alone and never consults the `sessions` table, and a
/// turn run in a remote workspace goes through the same send path, so its
/// accepted frames are recorded exactly like a local session's. Parsing with an
/// empty set would re-reveal every frame the capture validator hid.
fn remote_session_page_blocking(
    db: &crate::db::Db,
    engine: &str,
    session_id: &str,
    cache_path: &Path,
    limit: Option<usize>,
    before_seq: Option<i64>,
    force_reload: bool,
) -> Result<SessionPage, String> {
    let (accepted_frames, accepted_signature) = db.accepted_internal_frames(engine, session_id)?;
    let cached = cached_session(
        engine,
        session_id,
        cache_path,
        &accepted_frames,
        &accepted_signature,
        force_reload,
    )?;
    Ok(page_from_cached(&cached, limit, before_seq))
}

#[tauri::command]
pub async fn load_session_page(
    state: tauri::State<'_, crate::AppState>,
    engine: String,
    session_id: String,
    limit: Option<usize>,
    before_seq: Option<i64>,
    force_reload: Option<bool>,
) -> Result<SessionPage, String> {
    let db = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || {
        load_session_page_blocking(&db, &engine, &session_id, limit, before_seq, force_reload.unwrap_or(false))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Resolve an image reference carried by a history page. `full = false`
/// returns a bounded thumbnail for the timeline; the lightbox asks for the
/// original only after the user clicks. Work runs off the IPC thread because
/// generating a thumbnail decodes the image.
#[tauri::command]
pub async fn load_session_image(
    reference: String,
    full: Option<bool>,
) -> Result<String, String> {
    let full = full.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || super::images::load(&reference, full))
        .await
        .map_err(|e| e.to_string())?
}

/// 远程会话路径形状白名单。本地等价物 session_file_path 只认 db 登记的
/// 引擎 home 内文件;远程会话没有 db 行(remotePath 由插件会话源上报),
/// 用「绝对 .jsonl + 落在该引擎已知会话目录形态」收口,挡住借 IPC 读
/// 发行版内任意 .jsonl 文件。
pub(crate) fn is_plausible_remote_session_path(engine: &str, path: &str) -> bool {
    // dsh 转录本是 zstd 压缩的 session*.jsonl.zstd;其余引擎均为 .jsonl。
    let suffix_ok = path.ends_with(".jsonl") || (engine == "dsh" && path.ends_with(".jsonl.zstd"));
    if !suffix_ok || !path.starts_with('/') {
        return false;
    }
    // 拒绝 `..` 段与 NUL:防止借拼路径逃出会话树。
    if path.contains('\0') || path.split('/').any(|seg| seg == "..") {
        return false;
    }
    let markers: &[&str] = match engine {
        // ~/.claude/projects/<encoded>/<sid>.jsonl;qoder 同构(.qoder*/projects)
        "claude" | "qoder" => &["/projects/"],
        // codex ~/.codex/sessions/…;kimi/grok/dsh 同样以 sessions 目录为根
        "codex" | "kimi" | "grok" | "dsh" | "agy" => &["/sessions/", "/session/"],
        // pi 家族:~/.{pi,omp}/agent/sessions/…
        "pi" | "omp" => &["/agent/sessions/"],
        _ => &["/sessions/", "/session/", "/projects/"],
    };
    markers.iter().any(|m| path.contains(m))
}

/// 远程转录本拉取上限(base64 前)。
const MAX_REMOTE_SESSION_BYTES: u64 = 64 * 1024 * 1024;

/// 远程工作区会话的历史回放:插件会话源把远端 jsonl 绝对路径随 `remotePath`
/// 上报;这里经引擎 spawn 同一套远程通道 `base64` 拉回转录本,落到本机缓存
/// 文件后复用既有解析/分页/子代理折叠。缓存文件仅在内容有变化时重写(stat
/// 签名不变 → 翻页命中解析缓存;显式强制刷新不依赖缓存文件的 stat)。
#[tauri::command]
pub async fn load_remote_session_page(
    state: tauri::State<'_, crate::AppState>,
    workspace_path: String,
    engine: String,
    session_id: String,
    remote_path: String,
    limit: Option<usize>,
    before_seq: Option<i64>,
    force_reload: Option<bool>,
) -> Result<SessionPage, String> {
    use sha2::Digest as _;
    if !is_plausible_remote_session_path(&engine, &remote_path) {
        return Err(format!("远程会话路径不合法: {remote_path}"));
    }
    let transport =
        crate::engine::wsl_transport::transport_for_workspace(&state.db, &workspace_path)
            .ok_or_else(|| format!("工作区 {workspace_path} 未登记远程传输"))?;
    // 先远端 stat 卡住字节上限再 base64,超限/不可读直接非零退出,
    // 避免超大转录本经 1.33× 膨胀后全量进内存。
    let quoted = crate::engine::wsl_transport::sh_quote(&remote_path);
    let script = format!(
        "sz=$(stat -c %s -- {quoted} 2>/dev/null) || {{ echo '远程会话文件不可读' >&2; exit 3; }}; \
         [ \"$sz\" -le {MAX_REMOTE_SESSION_BYTES} ] || {{ echo \"远程会话文件过大(${{sz}}B,上限 {MAX_REMOTE_SESSION_BYTES}B)\" >&2; exit 4; }}; \
         base64 -w0 -- {quoted}"
    );
    // run_script_output 已剥传输层噪声;载荷是单行 base64。
    let raw = crate::engine::wsl_transport::run_script_output(&transport, &script).await?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(raw.trim())
        .map_err(|e| format!("远程转录本解码失败: {e}"))?;

    let dir = crate::paths::app_home().join("remote-sessions");
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建缓存目录失败: {e}"))?;
    let digest = sha2::Sha256::digest(format!(
        "{workspace_path}|{engine}|{session_id}|{remote_path}"
    ));
    let name: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
    let cache_path = dir.join(format!("{name}.jsonl"));
    let stale = std::fs::read(&cache_path)
        .map(|old| old != bytes)
        .unwrap_or(true);
    if stale {
        let tmp = dir.join(format!("{name}.jsonl.tmp"));
        std::fs::write(&tmp, &bytes).map_err(|e| format!("写缓存失败: {e}"))?;
        std::fs::rename(&tmp, &cache_path).map_err(|e| format!("缓存落位失败: {e}"))?;
    }

    let engine_for_parse = engine.clone();
    let db = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || {
        remote_session_page_blocking(
            &db,
            &engine_for_parse,
            &session_id,
            &cache_path,
            limit,
            before_seq,
            force_reload.unwrap_or(false),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

/// codex 的一条 rollout 在磁盘上最多两份：明文 `.jsonl` 与压缩 `.jsonl.zst`。
/// 明文在前（与 `discovery::codex_candidates` 的偏好一致）。名字不是 Codex 的
/// rollout 形状时只返回它自己。
pub(super) fn codex_rollout_copies(path: &Path) -> Vec<PathBuf> {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return vec![path.to_path_buf()];
    };
    let Some(stem) = name
        .strip_suffix(".jsonl.zst")
        .or_else(|| name.strip_suffix(".jsonl"))
    else {
        return vec![path.to_path_buf()];
    };
    if !stem.starts_with("rollout-") {
        return vec![path.to_path_buf()];
    }
    vec![
        path.with_file_name(format!("{stem}.jsonl")),
        path.with_file_name(format!("{stem}.jsonl.zst")),
    ]
}

/// 为什么按索引里的路径找不到可用的会话源文件。
pub(crate) enum SessionPathError {
    /// 两份副本都不在磁盘上（会话真的被删了，或卷没挂上）。
    Missing,
    /// 文件在，但归属是**另一条**会话（同名不同 ID）。
    Foreign,
    /// 文件在，但读不出它属于哪条会话（损坏、权限、目录占位）。
    Unreadable(String),
}

impl std::fmt::Display for SessionPathError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing => write!(f, "会话文件不存在"),
            Self::Foreign => write!(f, "该文件属于其他会话"),
            Self::Unreadable(reason) => write!(f, "无法确认文件归属（{reason}）"),
        }
    }
}

/// 索引里的 `file_path` 是**扫描那一刻**的文件名。Codex 会在明文与压缩之间切换
/// （压缩功能开关、从旧副本还原），换过格式后登记的路径就指向不存在的文件；同一条
/// rollout 名字下还可能是**别的**会话（同名不同 ID 的子代理或迁移残留）。
///
/// 所以读之前按「确实属于这条会话的副本」重新解析：逐个核对文件头的
/// `session_meta` id，只在匹配的副本里优先**格式、身份、正文三者都可用的明文**。一个
/// 都不匹配时明确报错——拿同名别人的文件顶替，比报错糟得多（评审实测：打开 A 读出
/// 了 B 的正文）。
///
/// “有正文”是单独一条：只写了一行完整 `session_meta` 的明文能认出 id / cwd，却一条
/// 消息也读不出来。优先它会用空页面顶掉真正有回答的压缩副本（评审实测）。
pub(crate) fn resolve_session_path(
    engine: &str,
    session_id: &str,
    path: &Path,
) -> Result<PathBuf, SessionPathError> {
    if engine != "codex" {
        return Ok(path.to_path_buf());
    }
    let mut foreign = false;
    let mut unreadable: Option<String> = None;
    // 0 字节副本：没有内容可归属，也不是别人的正文。只当其他副本都没有时的兑底
    // （刚建的会话、写坏了尾部的文件）——直接返回它会抢在压缩副本前面把会话变成
    // 空页面。
    let mut empty: Option<PathBuf> = None;
    // 不可用的同名明文（缺 cwd、压缩字节写在明文名下）不能挡住可用的压缩副本
    // （评审实测）；它只作为没有其他可用副本时的兑底。
    let mut usable_plain: Option<PathBuf> = None;
    let mut owned_packed: Option<PathBuf> = None;
    let mut owned_any: Option<PathBuf> = None;
    for copy in codex_rollout_copies(path) {
        let metadata = match std::fs::symlink_metadata(&copy) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                unreadable.get_or_insert_with(|| error.to_string());
                continue;
            }
        };
        // 文件头只读一次：归属、能不能当明文、有没有正文都从这一份结论里取
        // （评审实测：分开调三个函数等于把同一份文件读三遍）。
        let head = match super::discovery::codex_rollout_head(&copy) {
            Ok(head) => head,
            Err(error) => {
                unreadable.get_or_insert_with(|| format!("{}: {error}", copy.display()));
                continue;
            }
        };
        match head.owner.as_deref() {
            Some(owner) if owner == session_id => {
                // 按**名字**认压缩副本：压缩字节写在明文名下时它既读不出身份，也不
                // 该顶掉真正的 `.jsonl.zst`（评审实测：打开会退到那份坏副本）。
                let packed_name = copy
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.ends_with(".jsonl.zst"));
                if packed_name {
                    owned_packed.get_or_insert(copy);
                } else if head
                    .identity
                    .as_ref()
                    .is_some_and(|(id, _)| id == session_id)
                    && head.body == super::discovery::RolloutBody::Body
                {
                    usable_plain.get_or_insert(copy);
                } else {
                    owned_any.get_or_insert(copy);
                }
            }
            Some(_) => foreign = true,
            None if metadata.len() == 0 => {
                empty.get_or_insert(copy);
            }
            None => {
                unreadable.get_or_insert_with(|| format!("{} 里没有 session_meta", copy.display()));
            }
        }
    }
    if let Some(copy) = usable_plain {
        return Ok(copy);
    }
    if let Some(copy) = owned_packed {
        return Ok(copy);
    }
    if let Some(copy) = owned_any {
        return Ok(copy);
    }
    if let Some(reason) = unreadable {
        return Err(SessionPathError::Unreadable(reason));
    }
    if foreign {
        return Err(SessionPathError::Foreign);
    }
    if let Some(copy) = empty {
        return Ok(copy);
    }
    Err(SessionPathError::Missing)
}

/// 一个磁盘文件是不是**这条会话**的。
enum CopyOwnership {
    Absent,
    Other,
    Ours,
}

/// 归属判断：打不开、读不出身份时返回 `Err`（不能猜）；空文件算自己的——没有
/// 内容可归属，删掉不会丢别人的正文。
fn copy_ownership(path: &Path, session_id: &str) -> Result<CopyOwnership, String> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        // 只把 NotFound 当"不存在"：目录不可访问之类的错误必须上报，否则会一边报
        // 成功一边留下可读的正文、清掉数据库行（评审实测）。
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(CopyOwnership::Absent)
        }
        Err(error) => return Err(format!("stat {}: {error}", path.display())),
    };
    match super::discovery::codex_rollout_owner(path) {
        Ok(Some(owner)) if owner == session_id => Ok(CopyOwnership::Ours),
        Ok(Some(_)) => Ok(CopyOwnership::Other),
        Ok(None) if metadata.len() == 0 => Ok(CopyOwnership::Ours),
        Ok(None) => Err(format!(
            "无法确认 {} 的会话归属：文件里没有 session_meta",
            path.display()
        )),
        Err(error) => Err(format!("无法确认 {} 的会话归属：{error}", path.display())),
    }
}

/// 两种格式 × 各自的 `.ccgui-backup`。"还剩下什么"（扫描的残留判断）与"要删什么"
/// 共用这一份名字表：备份名跟着原件走，原件换过格式时另一种名字下也可能留着旧正文。
pub(super) fn codex_backup_files(path: &Path) -> Vec<PathBuf> {
    codex_rollout_copies(path)
        .iter()
        .flat_map(|copy| super::edit::session_backup_files("codex", copy))
        .collect()
}

/// Codex 一次删除要处理的**全部名字**：两种格式 × (原件, 各自的 `.ccgui-backup`)。
///
/// 名字只从 `path` 推导，**不看当下存在与否**：评审实测把 A 的压缩版换回明文后，
/// 预检时不存在的那一份被漏掉——删除报成功、明文留在盘上，重扫后会话又出现。
/// 实际删除次序由 `codex_delete_rank` 按“哪份是当前可读正文”决定。
fn codex_delete_targets(path: &Path) -> Vec<PathBuf> {
    let mut targets = codex_backup_files(path);
    targets.extend(codex_rollout_copies(path));
    targets
}

/// 本应用删除流程留下的“已认领待删除”文件：`.<原名>.deleting-<uuid>`。
///
/// 进程在认领（改名）之后、真正删除之前停下时会留下这种隐藏文件；内容仍可解压
/// 出全文。扫描的残留判断与重试删除都要认得出它，否则行被清掉后重试报成功、
/// 正文还藏在隐藏文件里（评审实测）。
pub(super) fn codex_pending_delete_files(path: &Path) -> Result<Vec<PathBuf>, String> {
    let Some(dir) = path.parent() else {
        return Ok(Vec::new());
    };
    // 按**主名**认，不按“登记路径推导出的那几个精确名字”认：认领改名之后原名已经
    // 不在名单里（图像附属文件尤其如此——它本来就不在常规备份列表里），精确名字匹配
    // 会让重试报成功、隐藏文件仍可读（评审实测）。
    let Some(stem) = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(codex_rollout_stem)
    else {
        return Ok(Vec::new());
    };
    // 列不了目录不等于“这里没有待删文件”：临时父目录只留 0311（禁止列目录、保留
    // 按已知路径访问）时 `read_dir` 报 PermissionDenied，忽略它就会一边报删除成功
    // 一边把可读正文留在隐藏文件里（评审实测）。只把 NotFound 当“确实不存在”。
    let entries = match super::discovery::codex_read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("read {}: {error}", dir.display())),
    };
    let mut out = Vec::new();
    for entry in entries {
        // 逐项读取失败也得报：漏掉的那一项可能恰好是要删的那份。
        let entry = entry.map_err(|error| format!("read {}: {error}", dir.display()))?;
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let Some(original) = super::discovery::pending_delete_original_name(name) else {
            continue;
        };
        if codex_rollout_stem(original) == Some(stem) {
            out.push(entry.path());
        }
    }
    out.sort();
    Ok(out)
}

/// 这份文件是本应用已经认领过的待删名（`.<原名>.deleting-<uuid>`，允许多层）。
fn codex_is_pending_delete_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| super::discovery::pending_delete_original_name(name).is_some())
}

/// `.原名.deleting-<uuid>` → 原名（不是本应用留下的形状时返回 None）。
fn codex_target_original_name(target: &Path) -> Option<String> {
    let name = target.file_name()?.to_str()?;
    Some(
        super::discovery::pending_delete_original_name(name)
            .unwrap_or(name)
            .to_string(),
    )
}

/// 本应用给这条 rollout 写的**图像原始字节**附属文件的名字后缀。
///
/// 它们不是转录本、没有 `session_meta`，拿内容去核归属只会得到“无法确认”；名字却是
/// `<rollout 文件名>.ccgui-originals-<uuid>`，所以归属跟着**名字上挂的那个 rollout**
/// 走。`.ccgui-backup` 不在此列：它装的是完整明文转录本，有 `session_meta` 可核，照旧
/// 按内容删（别人的备份必须保留）。
const CODEX_ORIGINAL_SIDECAR: &str = ".ccgui-originals-";

/// 待删名、图像附属后缀、`.ccgui-backup` 与两种格式后缀剥完之后的 rollout 主名
/// （`rollout-<ts>-<uuid>`，分叉的 `_<parent>` 后缀原样保留）。
fn codex_rollout_stem(name: &str) -> Option<&str> {
    let name = super::discovery::pending_delete_original_name(name).unwrap_or(name);
    let name = match name.split_once(CODEX_ORIGINAL_SIDECAR) {
        Some((head, _)) => head,
        None => name,
    };
    let name = name.strip_suffix(".ccgui-backup").unwrap_or(name);
    let stem = name
        .strip_suffix(".jsonl.zst")
        .or_else(|| name.strip_suffix(".jsonl"))?;
    stem.starts_with("rollout-").then_some(stem)
}

/// 图像原图备份名里记录的会话 ID（新格式 `….ccgui-originals-<uuid>.sid-<id>`）。
///
/// 备份是跟着**文件名**走的附属文件，没有 `session_meta` 可核；把稳定的会话 ID
/// 写进名字后，路径复用（B 压缩后 A 占用了 B 的旧明文名）就不再影响归属（评审实测）。
fn codex_sidecar_recorded_owner(name: &str) -> Option<&str> {
    // 认领/重试时名字会被剥成 `.<原名>.deleting-<uuid>`：先剥回原名再解析。
    let name = super::discovery::pending_delete_original_name(name).unwrap_or(name);
    let (_, rest) = name.split_once(CODEX_ORIGINAL_SIDECAR)?;
    let (_, owner) = rest.rsplit_once(".sid-")?;
    (!owner.is_empty() && !owner.contains('/') && !owner.contains('\\')).then_some(owner)
}

/// 图像附属文件的归属：先看名字里记的会话 ID，再按名字上挂的那个 rollout 核。
///
/// 评审实测：同主名的压缩 A 与明文 B 是**两条**会话（文件名里的 UUID 对应 B），把存在
/// 的附属文件一律当成 A 的，删除 A 会把 B 的图像原始字节一起删掉。另一种是路径复用：
/// B 压缩后 A 占了 B 的旧明文名，只看“这个名字现在属于谁”会把 B 的原创备份判给 A。
/// 两种都只能靠 **名字里记的 ID** 或**同一 stem 的全部副本一致** 来判：
/// 一份副本属于别人、或归属证据互相矛盾，就保留（宁可留一份，也不删错的）。
fn codex_sidecar_ownership(
    target: &Path,
    base_name: &str,
    session_id: &str,
    files: &[PathBuf],
) -> CopyOwnership {
    let target_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    if let Some(owner) = codex_sidecar_recorded_owner(target_name) {
        return if owner == session_id {
            CopyOwnership::Ours
        } else {
            CopyOwnership::Other
        };
    }
    let Some(stem) = codex_rollout_stem(base_name) else {
        return CopyOwnership::Other;
    };
    let mut family: Vec<PathBuf> = files
        .iter()
        .filter(|file| {
            file.file_name()
                .and_then(|name| name.to_str())
                .and_then(codex_rollout_stem)
                .is_some_and(|candidate| candidate == stem)
        })
        .cloned()
        .collect();
    // 枚举不到的文件（别名、刚刚落盘）再按精确名字补上：名字表本身也属于证据。
    if let Some(dir) = target.parent() {
        let beside = dir.join(base_name);
        if !family.contains(&beside) {
            family.push(beside);
        }
    }
    family.sort();
    family.dedup();
    match codex_rollout_owner_of(&family, session_id) {
        Some(CopyOwnership::Ours) => CopyOwnership::Ours,
        _ => {
            eprintln!(
                "[history] keeping codex image originals with an ambiguous owner: {}",
                target.display()
            );
            CopyOwnership::Other
        }
    }
}

/// 一组同名（或同 stem）文件里能读出归属的那几份：全都属于这条会话就是 `Ours`，全都
/// 属于别人就是 `Other`；一份都读不出、或两边都有，返回 `None`（调用方决定保留）。
fn codex_rollout_owner_of(candidates: &[PathBuf], session_id: &str) -> Option<CopyOwnership> {
    let mut ours = false;
    let mut other = false;
    for candidate in candidates {
        // 0 字节、没有 session_meta、打不开：这一份不提供归属证据。
        match std::fs::symlink_metadata(candidate) {
            Ok(_) => match super::discovery::codex_rollout_owner(candidate) {
                Ok(Some(owner)) if owner == session_id => ours = true,
                Ok(Some(_)) => other = true,
                Ok(None) | Err(_) => {}
            },
            Err(_) => {}
        }
    }
    match (ours, other) {
        (true, false) => Some(CopyOwnership::Ours),
        (false, true) => Some(CopyOwnership::Other),
        _ => None,
    }
}

/// 一份删除候选项的归属（唯一判断点，认领/复核/清单生成都复用这里）。
fn codex_target_ownership(
    target: &Path,
    session_id: &str,
    files: &[PathBuf],
) -> Result<CopyOwnership, String> {
    let Some(name) = codex_target_original_name(target) else {
        return copy_ownership(target, session_id);
    };
    let Some(base_name) = name.split_once(CODEX_ORIGINAL_SIDECAR).map(|(head, _)| head) else {
        return copy_ownership(target, session_id);
    };
    match std::fs::symlink_metadata(target) {
        Ok(_) => Ok(codex_sidecar_ownership(target, base_name, session_id, files)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(CopyOwnership::Absent),
        Err(error) => Err(format!("stat {}: {error}", target.display())),
    }
}

/// 删除次序（越小越先删）：备份与私有附属 → 读不出正文的副本 → 有正文但不是首选
/// 的那份 → 打开时会选中的那份。
///
/// 最后删的一档是**实际可读正文**：前面任何一步失败时它还没被删（或已被还原），
/// 会话仍能打开。“有正文”必须按副本判，不能按格式判：只写了一行 `session_meta` 的
/// 明文能确认归属，却一条消息也读不出来；把它排在压缩原件后面，压缩原件会先被删掉，
/// 失败回滚时已经没正文可救（评审实测）。
fn codex_delete_rank(target: &Path, session_id: &str) -> u8 {
    let Some(original) = codex_target_original_name(target) else {
        return 1;
    };
    if original.ends_with(".ccgui-backup") || original.contains(".ccgui-originals-") {
        return 0;
    }
    // 只有**确定**是空的才排第一档（评审实测：首条提问带大图时，明文头被预算截断、
    // 压缩副本只有文件头，两份都被当成“无正文”，按文件名先删了唯一正文）。
    let head = super::discovery::codex_rollout_head(target).ok();
    let body = head
        .as_ref()
        .map(|head| head.body)
        .unwrap_or(super::discovery::RolloutBody::Undecided);
    if body == super::discovery::RolloutBody::Empty {
        return 1;
    }
    if original.ends_with(".jsonl.zst") {
        return 2;
    }
    // 同 id 缺 cwd、压缩字节写在明文名下都不算可用明文：打开时会被压缩副本顶掉，
    // 把它们排在最后一档等于先删掉真正的正文。
    if head
        .as_ref()
        .and_then(|head| head.identity.as_ref())
        .is_some_and(|(id, _)| id == session_id)
    {
        return 3;
    }
    2
}

/// Codex 删除计划：一份**核过归属**的清单，覆盖活动与归档目录、两种原件、编辑备份、
/// 图像附属文件与中断残留。
struct CodexDeletePlan {
    /// 已核实属于这条会话的文件，按删除次序排好。
    targets: Vec<PathBuf>,
    /// 这一次枚举到的全部 rollout 文件：认领与复核复用同一份，不必各自再走目录。
    files: Vec<PathBuf>,
}

/// 登记路径推导出的候选名字（不看当下存在与否）+ 该目录里的待删名。
fn codex_delete_candidates(path: &Path) -> Result<Vec<PathBuf>, String> {
    let mut candidates = codex_delete_targets(path);
    candidates.extend(codex_pending_delete_files(path)?);
    Ok(candidates)
}

/// 同一主名的全部文件：另一种格式的原件、各自的编辑备份、图像附属文件、认领改名后
/// 中断的残留，不管它们在活动目录还是归档目录。
///
/// 只看登记路径那一带会漏掉三种残留（评审实测）：会话被移到 `archived_sessions` 而
/// 旧位置被别的会话占着、明文时代的 `.ccgui-backup` 留在旧目录、图像附属文件改名后
/// 原名已经不在“常规备份列表”里。
fn codex_same_stem_files(path: &Path, files: &[PathBuf]) -> Vec<PathBuf> {
    let Some(stem) = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(codex_rollout_stem)
    else {
        return Vec::new();
    };
    files
        .iter()
        .filter(|file| {
            file.file_name()
                .and_then(|name| name.to_str())
                .and_then(codex_rollout_stem)
                .is_some_and(|candidate| candidate == stem)
        })
        .cloned()
        .collect()
}

/// 允许目录内属于**同一条会话**的其它版本文件（主名可能不同）。
///
/// Codex 的版本/分支后缀（`_<ver>`）一换就是另一个主名：只按主名过滤只看到登记的
/// 这份，旧版本留在盘上，删除报成功、重扫又出现（评审实测）。这里按**会话 ID** 收：
/// 名字里带 id 的（跨活动/归档目录）；登记名字里本来就没 id 的老格式，只在本目录
/// 按内容核。归属最后仍由 `codex_target_ownership` 逐个核实，所以名字撞车只会多
/// 读一次文件头，不会多删一份。
///
/// `.ccgui-replay` 下的私有前缀不算：它们是别的分支（fork）正在引用的历史切片，
/// 侧栏扫描本就不把它们当独立会话，删会话也不能顺手带走。
fn codex_same_session_files(session_id: &str, path: &Path, files: &[PathBuf]) -> Vec<PathBuf> {
    if session_id.is_empty() {
        return Vec::new();
    }
    let replay = std::ffi::OsStr::new(crate::engine::codex_usage::REPLAY_DIR);
    let dir = path.parent();
    let registered_has_id = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(codex_rollout_stem)
        .is_some_and(|stem| stem.contains(session_id));
    files
        .iter()
        .filter(|file| {
            if file.components().any(|part| part.as_os_str() == replay) {
                return false;
            }
            let Some(name) = file.file_name().and_then(|name| name.to_str()) else {
                return false;
            };
            let Some(stem) = codex_rollout_stem(name) else {
                return false;
            };
            stem.contains(session_id)
                || (!registered_has_id && dir.is_some_and(|dir| file.parent() == Some(dir)))
        })
        .cloned()
        .collect()
}

/// 枚举 + 归属核对：所有可能报错的环节（列目录、逐项读取、归属不明）都在这里发生，
/// **在任何一份文件被删之前**。明确属于别人的保留；无法确认的保留并报错（数据库行
/// 要留住，重试才有线索）。
fn codex_delete_plan(path: &Path, session_id: &str) -> Result<CodexDeletePlan, String> {
    // 登记路径本身也必须在 Codex 会话目录里：数据库行可能已经过期、坏掉，或者被
    // 指到一个链接目录。改名前才发现它不在范围内就不能装作"删干净了"。
    if !super::discovery::codex_path_is_anchored(path) {
        return Err(format!(
            "remove {}: 无法确认这属于 Codex 会话目录，保留未删",
            path.display()
        ));
    }
    let files = super::discovery::codex_rollout_files()?;
    let mut candidates = codex_delete_candidates(path)?;
    candidates.extend(codex_same_stem_files(path, &files));
    // 同一会话的另一个版本（主名不同）：`rollout-<t1>-<id>.jsonl.zst` 与
    // `rollout-<t2>-<id>_<ver>.jsonl` 是同一段对话，只按主名过滤会漏掉旧版本，
    // 删除报成功、重扫旧压缩版又把会话加回来（评审实测）。
    candidates.extend(codex_same_session_files(session_id, path, &files));
    let mut seen = HashSet::new();
    let mut conflicts = Vec::new();
    let mut owned: Vec<(u8, PathBuf)> = Vec::new();
    for target in candidates {
        if !seen.insert(target.clone()) {
            continue;
        }
        // 链接目录里的副本（Codex home 之外的备份）不是本次删除的范围：既不删，
        // 也不算“没清完”。扫描也不进链接目录，所以它不会把会话带回来。
        if !super::discovery::codex_path_is_anchored(&target) {
            continue;
        }
        match codex_target_ownership(&target, session_id, &files) {
            Ok(CopyOwnership::Ours) => {
                let rank = codex_delete_rank(&target, session_id);
                owned.push((rank, target));
            }
            Ok(CopyOwnership::Absent | CopyOwnership::Other) => {}
            Err(error) => conflicts.push(error),
        }
    }
    if !conflicts.is_empty() {
        return Err(conflicts.join("；"));
    }
    owned.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    Ok(CodexDeletePlan {
        targets: owned.into_iter().map(|(_, target)| target).collect(),
        files,
    })
}

/// 一批已核实归属的文件：先全部改名认领并复核，再按次序删除。
///
/// 改名失败（被锁/只读）时把所有已认领的名字回退，一个文件都还没删；不可逆删除
/// 只发生在全部认领与核验之后。删除中途失败时，把当前与后面尚未删除的全部还原，
/// 保证实际可读正文（排在最后）不会先消失。
fn delete_codex_owned_targets(
    owned: &[PathBuf],
    session_id: &str,
    files: &[PathBuf],
) -> Result<(), String> {
    if owned.is_empty() {
        return Ok(());
    }
    let mut claimed: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(owned.len());
    for target in owned {
        match claim_codex_target(target, session_id, files) {
            Ok(temp) => claimed.push((target.clone(), temp)),
            Err(error) => return Err(rollback_codex_claims(&claimed, &error)),
        }
    }
    for index in 0..claimed.len() {
        let (target, temp) = &claimed[index];
        #[cfg(test)]
        let injected = injected_removal_failure(target);
        #[cfg(not(test))]
        let injected = false;
        let result = if injected {
            Err("删除失败（测试注入）".to_string())
        } else {
            match std::fs::remove_file(temp) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error.to_string()),
            }
        };
        if let Err(detail) = result {
            let messages: Vec<String> = claimed[index..]
                .iter()
                .map(|(rest_target, rest_temp)| {
                    restore_codex_target(rest_temp, rest_target, &detail)
                })
                .collect();
            return Err(messages.join("；"));
        }
    }
    Ok(())
}

fn rollback_codex_claims(claimed: &[(PathBuf, PathBuf)], error: &str) -> String {
    if claimed.is_empty() {
        return error.to_string();
    }
    let mut messages = vec![error.to_string()];
    for (target, temp) in claimed.iter().rev() {
        messages.push(restore_codex_target(temp, target, "前一项认领失败，回退"));
    }
    messages.join("；")
}

/// 删掉一个已核实属于这条会话的文件：先改名认领、再核对、最后删。
///
/// `remove_file(path)` 无法证明删掉的正是刚核实过的那一份：预检与删除之间文件可能
/// 被换掉（评审实测：不同 id 的压缩 B 替掉了 A 的原路径，删 A 把 B 删了）。改名是
/// 原子的，认领之后我们手上这一份不会再被替换；改名后归属不符就把名字还回去并
/// **停下报错**——既不删别人的正文，也不把"没删对"报成成功。
#[cfg(test)]
fn injected_removal_failure(target: &Path) -> bool {
    REMOVAL_FAILURES
        .lock()
        .as_mut()
        .is_some_and(|set| set.remove(target))
}

/// 测试专用：让下面对这些路径的 `remove_file` 失败一次。
///
/// "可读但删不掉"在真实系统上很难无损构造（Windows 上能拦住删除的句柄同时也能拦住
/// 改名），而这条路径（删失败 → 还原原名 → 报错、行保留 → 重试）必须有用例覆盖：
/// 评审实测的旧顺序就是在这里先丢掉最新正文的。
#[cfg(test)]
static REMOVAL_FAILURES: Mutex<Option<std::collections::HashSet<PathBuf>>> = Mutex::new(None);

#[cfg(test)]
fn fail_next_removal(path: &Path) {
    REMOVAL_FAILURES
        .lock()
        .get_or_insert_with(Default::default)
        .insert(path.to_path_buf());
}

fn delete_codex_target(
    target: &Path,
    session_id: &str,
    files: &[PathBuf],
) -> Result<(), String> {
    match codex_target_ownership(target, session_id, files)? {
        CopyOwnership::Absent => return Ok(()),
        CopyOwnership::Other => {
            eprintln!(
                "[history] keeping codex rollout of another session: {}",
                target.display()
            );
            return Ok(());
        }
        CopyOwnership::Ours => {}
    }
    let claimed = claim_codex_target(target, session_id, files)?;
    #[cfg(test)]
    if injected_removal_failure(target) {
        return Err(restore_codex_target(&claimed, target, "删除失败（测试注入）"));
    }
    match std::fs::remove_file(&claimed) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(restore_codex_target(&claimed, target, &error.to_string())),
    }
}

/// 把文件原子地拿到手再核对归属。成功返回临时的“已认领”名（在同一个目录里）。
///
/// 单独拆出来是因为这里的核对必须发生在**改名之后**：改名前那次核对只能回答“这条
/// 路径当时是谁的”，改了名才拿得到“我把谁拿在手上”。
///
/// 目标已经是待删名时直接复用（重试拿到的是上次认领后留下的文件）：再认领一次会
/// 改出 `..原名.deleting-<u1>.deleting-<u2>`（评审实测），既难认回去，报错里也容易
/// 指到一个谁也找不到的名字。
fn claim_codex_target(
    target: &Path,
    session_id: &str,
    files: &[PathBuf],
) -> Result<PathBuf, String> {
    if codex_is_pending_delete_name(target) {
        return match codex_target_ownership(target, session_id, files) {
            Ok(CopyOwnership::Ours) => Ok(target.to_path_buf()),
            Ok(_) => Err(format!(
                "remove {}: 待删文件已不属于这条会话，保留未删",
                target.display()
            )),
            Err(error) => Err(format!("remove {}: {error}", target.display())),
        };
    }
    let claimed = target.with_file_name(format!(
        ".{}.deleting-{}",
        target
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("rollout"),
        uuid::Uuid::new_v4()
    ));
    if let Err(error) = std::fs::rename(target, &claimed) {
        // 改不了名（句柄占用、只读目录）就当删除失败：行还留着，用户可以重试。
        return Err(format!("remove {}: {error}", target.display()));
    }
    match codex_target_ownership(&claimed, session_id, files) {
        Ok(CopyOwnership::Ours) => Ok(claimed),
        Ok(CopyOwnership::Other) => Err(restore_codex_target(
            &claimed,
            target,
            "文件已被另一条会话替换",
        )),
        // 认领后读不出来：无法证明是已核实的那一份，不能删。
        Ok(CopyOwnership::Absent) => Err(restore_codex_target(
            &claimed,
            target,
            "文件在删除过程中消失",
        )),
        Err(error) => Err(restore_codex_target(&claimed, target, &error)),
    }
}

/// 放弃认领：把临时名改回原名，并把原因说清楚（还原失败要一并报出来，不能报
/// "已保留"却把它留在一个谁也不知道的名字下）。
fn restore_codex_target(claimed: &Path, target: &Path, detail: &str) -> String {
    // 复用已认领的名字时没有改过名，也就没有“原名”可还原：文件就在原地（待删名
    // 里），下一次重试会再看到它。不能拿 `hard_link` 去“还原”，那只会报冲突。
    if claimed == target {
        return format!(
            "remove {}: {detail}（待处理文件仍在 {}）",
            target.display(),
            target.display()
        );
    }
    // `std::fs::rename` 会覆盖目标：认领后空出的原名可能已被另一条会话写入，
    // 覆盖式还原会把那份刚写好的正文顶掉（评审实测）。`hard_link` 是原子的
    // “目标已存在就失败”创建，再删掉临时名，完成不覆盖的还原。
    match std::fs::hard_link(claimed, target) {
        Ok(()) => match std::fs::remove_file(claimed) {
            Ok(()) => format!("remove {}: {detail}（已保留原文件）", target.display()),
            Err(error) => format!(
                "remove {}: {detail}（原文件已还原；临时名 {} 清理失败: {error}）",
                target.display(),
                claimed.display()
            ),
        },
        Err(error) => {
            let occupied = error.kind() == std::io::ErrorKind::AlreadyExists
                || std::fs::symlink_metadata(target).is_ok();
            if occupied {
                format!(
                    "remove {}: {detail}；原路径已被另一条会话占用，未覆盖；两份文件都保留：{} 与 {}",
                    target.display(),
                    target.display(),
                    claimed.display()
                )
            } else {
                format!(
                    "remove {}: {detail}；还原失败: {error}；待处理文件仍在 {}",
                    target.display(),
                    claimed.display()
                )
            }
        }
    }
}

/// Codex：同一条 rollout 的**所有**副本都要删（明文 + 压缩），连同各自的
/// `.ccgui-backup` 以及本应用遗留的 `.…deleting-UUID` 待处理文件。只删登记的
/// 那一份时，另一份会在下一次扫描里把会话“复活”，而另一种名字的备份还能把旧
/// 正文读出来（评审实测）。
///
/// 归属在**删除前**全部核对（`session_meta` 的 id）：明确属于别人的保留，无法确认
/// 的停止并报错，且报错发生在动任何文件之前。
fn delete_codex_session_disk(path: &Path, session_id: &str) -> Result<(), String> {
    // 清单（枚举 + 归属核对）在两轮删除之前各建一次：任何“查不清”都在动文件之前报错。
    for _ in 0..2 {
        let plan = codex_delete_plan(path, session_id)?;
        if plan.targets.is_empty() {
            break;
        }
        delete_codex_owned_targets(&plan.targets, session_id, &plan.files)?;
    }
    // 清理之后再核实：重新枚举一遍，还属于这条会话就是没清完，不能报成功。
    let left = codex_delete_plan(path, session_id)?;
    match left.targets.first() {
        Some(target) => Err(format!(
            "remove {}: still present after deletion",
            target.display()
        )),
        None => Ok(()),
    }
}

/// 同一条会话在**其它目录**里的待删文件：本应用认领后中断留下的
/// `.…deleting-<uuid>`。
///
/// Codex 会在 `sessions` 与 `archived_sessions` 之间移动文件，而删除只处理登记的
/// 那个目录：旧目录里的待删文件会被漏掉，报成功却仍能解出全文（评审实测）。
/// 归属按文件头的 `session_meta` 核；**0 字节待删文件不算任何人的**——它没内容可
/// 归属，把它当成“自己的”会顺手删掉别的会话的空残留（评审实测）。读不出归属的
/// 保留并警告：不能为了报成功去动一个看不清楚的文件。
fn delete_codex_pending_elsewhere(session_id: &str) -> Result<(), String> {
    for base in super::discovery::codex_pending_rollout_paths()? {
        let pending = codex_pending_delete_files(&base)?;
        let mut ours = false;
        for file in &pending {
            match super::discovery::codex_rollout_owner(file) {
                Ok(Some(owner)) if owner == session_id => ours = true,
                Ok(_) => {}
                Err(error) => eprintln!(
                    "[history] keeping pending delete file with unknown owner {}: {error}",
                    file.display()
                ),
            }
        }
        if !ours {
            continue;
        }
        delete_codex_session_disk(&base, session_id)?;
        for file in codex_pending_delete_files(&base)? {
            if matches!(super::discovery::codex_rollout_owner(&file), Ok(Some(owner)) if owner == session_id)
            {
                return Err(format!(
                    "remove {}: still present after deletion",
                    file.display()
                ));
            }
        }
    }
    Ok(())
}

/// Remove the session's on-disk file/dir. kimi/grok/dsh transcripts live
/// under a per-session dir — validated against the engine's anchor roots
/// before removal so a corrupt/stale db row can never point remove_dir_all
/// at an arbitrary tree. Returns Ok when the disk state is gone (or wisely
/// skipped), Err when the removal failed — callers keep the db row on Err
/// so a session cannot "delete then resurrect" on the next scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeleteOutcome {
    Deleted,
    AlreadyAbsent,
    Refused,
}

fn delete_session_disk(engine: &str, path: &Path) -> Result<DeleteOutcome, String> {
    match engine {
        "claude" | "codex" | "pi" | "omp" | "agy" | "qoder" | "qoder-cn" => {
            if engine == "claude" {
                return match std::fs::symlink_metadata(path) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        Ok(DeleteOutcome::AlreadyAbsent)
                    }
                    Err(e) => Err(format!("stat {}: {e}", path.display())),
                    Ok(_) => {
                        super::claude_sessions::delete(path)?;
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
        "opencode" => delete_opencode_session_disk(path),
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
fn delete_codebuddy_session_disk(path: &Path) -> Result<DeleteOutcome, String> {
    let mut paths = vec![path.to_path_buf()];
    let stem = || {
        path.file_stem()
            .and_then(|stem| stem.to_str())
            .map(str::to_string)
    };
    let session_id = match super::discovery::codebuddy_session_id(path) {
        Ok(Some(session_id)) => Some(session_id),
        Ok(None) => stem(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => stem(),
        Err(_) => None,
    };
    if let Some(session_id) = session_id {
        for sibling in super::discovery::codebuddy_session_paths(&session_id) {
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
        &super::discovery::dir_session_anchor_roots(engine),
    )
}

/// 根列表可注入:单测不依赖 HOME/DSH_HOME 等进程级环境变量。
fn delete_dir_session_disk_anchored(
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
        "minimax" => {
            path.is_file() && session_dir.join("manifest.json").is_file()
        }
        // dsh 主转录本的世代文件名即结构标记(db 路径本就来自同名规则的扫描)。
        _ => {
            path.is_file()
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| super::discovery::dsh_log_generation(name).is_some())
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
fn delete_opencode_session_disk(path: &Path) -> Result<DeleteOutcome, String> {
    // OpenCode ≥1.18: one SQLite file holds every session; the virtual address
    // carries the session id. Delete the row (FK cascades clear message/part).
    if let Some((db, session_id)) = super::split_opencode_db_path(path) {
        return delete_opencode_db_session(&db, &session_id);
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

/// Remove one SQLite-backed OpenCode session: delete its `session` row and let
/// the schema's `ON DELETE CASCADE` foreign keys take the message, part, todo
/// and share rows with it. The filename + id-shape guard mirrors the storage
/// arm so a corrupt history row can never point a delete at an arbitrary db.
fn delete_opencode_db_session(db: &Path, session_id: &str) -> Result<DeleteOutcome, String> {
    let structure_ok = session_id.starts_with("ses_")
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
    let conn = rusqlite::Connection::open(db).map_err(|e| format!("open {}: {e}", db.display()))?;
    // Cascades are off by default per connection; without this the child rows
    // would orphan rather than follow the session.
    conn.execute_batch("PRAGMA foreign_keys=ON;")
        .map_err(|e| e.to_string())?;
    let deleted = conn
        .execute(
            "DELETE FROM session WHERE id=?1",
            rusqlite::params![session_id],
        )
        .map_err(|e| e.to_string())?;
    Ok(if deleted > 0 {
        DeleteOutcome::Deleted
    } else {
        DeleteOutcome::AlreadyAbsent
    })
}

#[cfg(test)]
/// A deleted transcript must not survive as its editor backup. Only once the
/// source is really gone: the layout guards above may refuse a delete.
fn delete_session_backups(engine: &str, path: &Path) -> Result<(), String> {
    let gone = super::split_opencode_db_path(path).is_some()
        || matches!(std::fs::symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
    if !gone {
        return Ok(());
    }
    remove_session_backup_files(&super::edit::session_backup_files(engine, path))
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
fn delete_session_with_backups(engine: &str, path: &Path) -> Result<(), String> {
    let backups = super::edit::session_backup_files(engine, path);
    match delete_session_disk(engine, path)? {
        DeleteOutcome::Deleted | DeleteOutcome::AlreadyAbsent => {
            remove_session_backup_files(&backups)
        }
        DeleteOutcome::Refused => Err("CCGUI_SESSION_DELETE_REFUSED".into()),
    }
}

/// Sync body of `delete_session` (disk + db work off the main thread).
pub(super) fn delete_session_blocking(
    db: &crate::db::Db,
    engine: &str,
    session_id: &str,
) -> Result<(), String> {
    // A failed first turn can announce an id before its transcript is indexed.
    // Hold the scan lock through deletion so an older scan cannot reinsert it.
    if !crate::config::ENGINES.contains(&engine) {
        return Err(format!("delete_session: unknown engine {engine}"));
    }
    let scan_guard = super::scanner::SCAN_LOCK.lock();
    let mut path = find_session_file_path(db, engine, session_id)?;
    if path.is_none() {
        super::scanner::scan_with_guard(db, || {}, &scan_guard)
            .map_err(|e| format!("scan before deleting {engine}/{session_id}: {e}"))?;
        path = find_session_file_path(db, engine, session_id)?;
    }
    if let Some(path) = path {
        check_claude_path_identity(engine, session_id, &path)?;
        if engine == "codex" {
            // 扫描之后文件可能被挪到了别的目录（`sessions` ↔ `archived_sessions`），
            // 或者旧位置被**别的**会话占着：删除清单按主名把活动与归档目录一起覆盖，
            // 不靠“登记位置还有没有文件”来预判（评审实测：旧位置被 B 占着就漏掉了
            // 移到归档目录的 A）。
            delete_codex_session_disk(&path, session_id)?;
        } else {
            delete_session_with_backups(engine, &path)?;
        }
    }
    if engine == "codex" {
        // 登记目录之外的待删文件：旧版本重扫可能已经把行清掉（只能靠全局找回），
        // 同一条会话也可能被挪到别的目录、把已认领的副本留在旧位置。两者都只能
        // 全局找，不能报成功把可读正文留在隐藏文件里（评审实测）。
        delete_codex_pending_elsewhere(session_id)?;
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
        with_native_session_mutation(&processes, &engine, &session_id, || delete_session_blocking(&db, &engine, &session_id))
    })
    .await
    .map_err(|e| e.to_string())??;
    sink.emit_sessions_changed();
    Ok(())
}

fn remote_session_delete_script(engine: &str, remote_path: &str) -> Result<String, String> {
    if !is_plausible_remote_session_path(engine, remote_path) {
        return Err(format!("远程会话路径不合法: {remote_path}"));
    }
    let quoted = crate::engine::wsl_transport::sh_quote(remote_path);
    // run_script_output checks the final status, without enabling set -e.
    // Only empty-directory cleanup may mask a failure, never transcript rm.
    // The editor's previous-version backup (`<source>.ccgui-backup`) goes with it.
    let mut script = format!("rm -f -- {quoted} || exit $?\nrm -f -- {quoted}.ccgui-backup || exit $?");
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
async fn delete_remote_session_and_frames(
    db: Arc<crate::db::Db>,
    engine: String,
    session_id: String,
    delete_disk: impl Future<Output = Result<String, String>>,
) -> Result<(), String> {
    delete_disk.await?;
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
    let script = remote_session_delete_script(&engine, &remote_path)?;
    let transport = crate::engine::wsl_transport::transport_for_workspace(&state.db, &workspace_path)
        .ok_or_else(|| format!("工作区 {workspace_path} 未登记远程传输"))?;
    delete_remote_session_and_frames(
        Arc::clone(&state.db),
        engine,
        session_id,
        crate::engine::wsl_transport::run_script_output(&transport, &script),
    )
    .await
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
        with_native_session_mutation(&processes, &engine, &session_id, || rename_session_in(&db, &engine, &session_id, &title))
    })
    .await
    .map_err(|e| e.to_string())??;
    sink.emit_sessions_changed();
    Ok(())
}

// 原生文件变更与本应用的启动、运行、编辑互斥；不探测外部 CLI 进程。
fn with_native_session_mutation<T>(processes: &crate::engine::ProcessRegistry, engine: &str, session_id: &str, action: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let _edit = if engine == "claude" {
        Some(processes.begin_session_edit(session_id).map_err(|error| format!("CCGUI_SESSION_NATIVE_BUSY: {error}"))?)
    } else { None };
    action().map_err(|error| {
        if engine == "claude" && !error.starts_with("CCGUI_") {
            format!("CCGUI_SESSION_NATIVE_UPDATE_FAILED: {error}")
        } else { error }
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
    let _scan_guard = (engine == "claude").then(|| super::scanner::SCAN_LOCK.lock());
    if engine == "claude" {
        let path = find_session_file_path(db, engine, session_id)?
            .ok_or("CCGUI_SESSION_NOT_FOUND")?;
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
        return Err(if engine == "claude" { "CCGUI_SESSION_TITLE_INDEX_FAILED: session vanished after native rename".into() } else { "CCGUI_SESSION_NOT_FOUND".into() });
    }
    Ok(())
}

#[tauri::command]
pub fn rescan_sessions(state: tauri::State<'_, crate::AppState>) {
    super::scanner::spawn_scan(Arc::clone(&state.db), Arc::clone(&state.sink));
}

/// Frames recorded for one session. A long-lived session can accept a snapshot
/// every turn; this bounds what one session contributes to the table. The
/// earliest identities are the ones kept — evicting one would unhide a frame
/// the user has already stopped seeing.
/// `pub(crate)` because the fork copy (`engine::fork::copy_accepted_frames`)
/// writes the same table and must not exceed what a live session may record.
pub(crate) const MAX_RECORDED_FRAMES_PER_SESSION: i64 = 5_000;

/// Ceiling across every session. The per-session cap alone bounds nothing
/// globally, because the scope is chosen by the caller; every scan reads and
/// hashes this whole table, so unbounded growth is a permanent tax.
pub(crate) const MAX_RECORDED_FRAMES_TOTAL: i64 = 100_000;

/// Longest native session id an identity is scoped to. Native ids are short
/// (uuid-like), so this only rejects abuse.
const MAX_RECORDED_SESSION_ID_LEN: usize = 128;

/// Normalize and bound the scope one recorded identity is stored under: the
/// engine must be one this app runs, and the session id must be short enough
/// to be a native id. Without both, a caller could turn the table into
/// arbitrary unbounded storage that slows every later scan.
fn recordable_frame_scope(engine: &str, session_id: &str) -> Result<(String, String), String> {
    let engine = engine.trim();
    let session_id = session_id.trim();
    if !crate::config::ENGINES.contains(&engine) {
        return Err(format!("unknown engine: {engine}"));
    }
    if session_id.is_empty() || session_id.len() > MAX_RECORDED_SESSION_ID_LEN {
        return Err("session id is empty or longer than a native id".to_string());
    }
    Ok((engine.to_string(), session_id.to_string()))
}

/// Record the identity of one internal frame a live capture validator accepted.
/// The frame itself stays in the native transcript; only its hash is stored, so
/// the history parser can hide exactly the frames the user was never meant to
/// see while unrecorded look-alikes, malformed frames, and model prose stay
/// visible.
///
/// The host re-derives the identity from the frame bytes rather than trusting
/// the caller, and bounds the scope it will store. It cannot verify *which*
/// capture accepted the frame — validators run in the renderer — so this is a
/// trusted-caller command: the plugin bridge's allowlist covers only its
/// http/exec commands and rejects this one.
#[tauri::command]
pub async fn record_accepted_internal_frame(
    state: tauri::State<'_, crate::AppState>,
    engine: String,
    session_id: String,
    frame: String,
    workspace_path: String,
) -> Result<(), String> {
    record_accepted_internal_frames(
        state,
        engine,
        session_id,
        vec![frame],
        workspace_path,
    )
    .await
}

/// Record several validator-accepted frames while holding one database lock
/// and invalidating the session index once. The renderer already validated
/// each complete frame; this function only re-derives their hashes and stores
/// the identities as one atomic batch.
#[tauri::command]
pub async fn record_accepted_internal_frames(
    state: tauri::State<'_, crate::AppState>,
    engine: String,
    session_id: String,
    frames: Vec<String>,
    workspace_path: String,
) -> Result<(), String> {
    const MAX_BATCH: usize = 128;
    let (engine, session_id) = recordable_frame_scope(&engine, &session_id)?;
    if frames.is_empty() {
        return Ok(());
    }
    if frames.len() > MAX_BATCH {
        return Err(format!("accepted-frame batch exceeds {MAX_BATCH} frames"));
    }
    // The workspace the frame was accepted in. A remote session never gets a
    // `sessions` row, so a purge that joins through it cannot reach these
    // identities: this is the only key `remove_workspace` can reclaim them by.
    let workspace_path = workspace_path.trim().to_string();
    let frame_hashes = frames
        .iter()
        .map(|frame| {
            super::recordable_internal_frame_hash(frame).ok_or_else(|| {
                "frame is not one complete internal frame with a JSON payload".to_string()
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let db = Arc::clone(&state.db);
    let sink = Arc::clone(&state.sink);
    let stale_summary = tauri::async_runtime::spawn_blocking(move || -> Result<bool, String> {
        let mut conn = db.0.lock();
        let tx = conn
            .transaction()
            .map_err(|error| error.to_string())?;
        let (for_session, total): (i64, i64) = tx
            .query_row(
                "SELECT
                    (SELECT COUNT(*) FROM accepted_internal_frames
                      WHERE engine=?1 AND session_id=?2),
                    (SELECT COUNT(*) FROM accepted_internal_frames)",
                rusqlite::params![engine, session_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(|error| error.to_string())?;
        let mut inserted = 0i64;
        for frame_hash in frame_hashes {
            // At capacity the identity cannot be stored, so report it instead
            // of answering success, which would look identical to a stored
            // identity. The transaction keeps a partial batch from leaking.
            if for_session + inserted >= MAX_RECORDED_FRAMES_PER_SESSION
                || total + inserted >= MAX_RECORDED_FRAMES_TOTAL
            {
                return Err(format!(
                    "accepted-frame table is at capacity for {engine}/{session_id}"
                ));
            }
            let did_insert = tx
                .execute(
                "INSERT OR IGNORE INTO accepted_internal_frames(engine, session_id, frame_hash, workspace_path)
                 VALUES(?1, ?2, ?3, ?4)",
                rusqlite::params![engine, session_id, frame_hash, workspace_path],
                )
                .map_err(|error| error.to_string())?
                != 0;
            if did_insert {
                inserted += 1;
            }
        }
        if inserted == 0 {
            return Ok(false);
        }
        // The FTS stamp tracks only file stat + INDEX_VERSION, so frame text
        // ingested between the transcript write and this record would stay
        // searchable forever. Drop the stamp under the same lock: PENDING_FROM
        // treats a missing row as pending, and the scan below chains into
        // spawn_index, which re-indexes with this identity hidden.
        tx.execute(
            "DELETE FROM fts_state WHERE engine=?1 AND session_id=?2",
            rusqlite::params![engine, session_id],
        )
        .map_err(|error| error.to_string())?;
        // Only an indexed session has a stored summary that now hides fewer
        // frames than it should. One the scanner has never reached derives its
        // summary from the identity set current at that time, so rescanning for
        // it here would be pure amplification.
        let indexed: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE engine=?1 AND session_id=?2",
                rusqlite::params![engine, session_id],
                |row| row.get(0),
            )
            .map_err(|error| error.to_string())?;
        tx.commit().map_err(|error| error.to_string())?;
        Ok(indexed > 0)
    })
    .await
    .map_err(|error| error.to_string())??;
    if stale_summary {
        // This session's stored summary still hides only the previously
        // recorded frames; rebuild it from the enlarged identity set.
        super::scanner::spawn_scan(Arc::clone(&state.db), Arc::clone(&sink));
    }
    Ok(())
}

// ==================== Workspaces ====================

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Workspace {
    pub id: String,
    pub path: String,
    pub name: String,
    pub last_opened_at: Option<i64>,
    pub sort_order: Option<i64>,
    pub pinned: bool,
    /// Sidebar group (工作区分组) this workspace belongs to; None = ungrouped.
    pub group_id: Option<String>,
    /// "worktree" = git worktree child hanging under its parent workspace
    /// row in the sidebar; None = ordinary workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Parent workspace id; only set when kind="worktree".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// Opaque metadata written via host-capability callers (plugin
    /// `workspaces.add`); absent for ordinary directories. The backend never
    /// interprets it — consumers (spawn transport, plugin panels) own the shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<serde_json::Value>,
}

fn list_workspaces_from(db: &crate::db::Db) -> Result<Vec<Workspace>, String> {
    query_rows(
        db,
        "SELECT id, path, name, last_opened_at, sort_order, group_id, kind, parent_id, meta, pinned FROM workspaces
         ORDER BY sort_order IS NULL, sort_order, COALESCE(last_opened_at, 0) DESC",
        |r| {
            let meta_json: Option<String> = r.get(8)?;
            Ok(Workspace {
                id: r.get(0)?,
                path: r.get(1)?,
                name: r.get(2)?,
                last_opened_at: r.get(3)?,
                sort_order: r.get(4)?,
                pinned: r.get::<_, i64>(9)? != 0,
                group_id: r.get(5)?,
                kind: r.get(6)?,
                parent_id: r.get(7)?,
                meta: meta_json.and_then(|s| serde_json::from_str(&s).ok()),
            })
        },
    )
}

#[tauri::command]
pub async fn list_workspaces(
    state: tauri::State<'_, crate::AppState>,
) -> Result<Vec<Workspace>, String> {
    let db = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || list_workspaces_from(&db))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn add_workspace(
    state: tauri::State<'_, crate::AppState>,
    path: String,
    meta: Option<serde_json::Value>,
    kind: Option<String>,
    parent_id: Option<String>,
) -> Result<Workspace, String> {
    // `wsl` meta steers engine traffic over ssh to a plugin-named host (出站
    // + 远程执行导向) — it must come through plugin_caps::plugin_add_workspace
    // where the manifest grant is checked server-side. This general command
    // serves trusted host UI only (a plugin bypassing the JS gate via direct
    // IPC would otherwise set it here).
    if let Some(m) = &meta {
        if m.as_object().is_some_and(|o| o.contains_key("wsl")) {
            return Err(
                "wsl meta requires plugin_add_workspace (host:workspace:remote grant)".to_string(),
            );
        }
    }
    // kind/parent_id shape checks: "worktree" requires an existing parent
    // row; an ordinary workspace must not carry a parent.
    match kind.as_deref() {
        None => {
            if parent_id.is_some() {
                return Err("parent_id requires kind=\"worktree\"".to_string());
            }
        }
        Some("worktree") => {
            let pid = parent_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "kind=\"worktree\" requires parent_id".to_string())?;
            let exists = {
                let conn = state.db.read();
                conn.query_row(
                    "SELECT 1 FROM workspaces WHERE id=?1",
                    rusqlite::params![pid],
                    |_| Ok(()),
                )
                .is_ok()
            };
            if !exists {
                return Err(format!("unknown parent workspace: {pid}"));
            }
        }
        Some(other) => return Err(format!("unknown workspace kind: {other}")),
    }
    let db = Arc::clone(&state.db);
    let sink = Arc::clone(&state.sink);
    tauri::async_runtime::spawn_blocking(move || {
        add_workspace_inner(&db, &sink, &path, meta, kind, parent_id)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Shared body of `add_workspace` / `plugin_caps::plugin_add_workspace`:
/// shape checks + upsert. Grant checks live in the callers.
pub(crate) fn add_workspace_inner(
    db: &Arc<crate::db::Db>,
    sink: &Arc<crate::event_sink::EventSink>,
    path: &str,
    meta: Option<serde_json::Value>,
    kind: Option<String>,
    parent_id: Option<String>,
) -> Result<Workspace, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("empty path".to_string());
    }
    // Host-capability callers (plugin workspaces.add) may register paths that
    // do not exist on this machine (remote host / WSL distro) — meta presence
    // is the opt-in that skips the local is_dir check.
    if meta.is_none() {
        let dir = std::path::PathBuf::from(trimmed);
        if !dir.is_dir() {
            return Err(format!("not a directory: {trimmed}"));
        }
    }
    if let Some(m) = &meta {
        if m.as_object().is_none_or(|o| o.is_empty()) {
            return Err("meta must be a non-empty object when provided".to_string());
        }
    }
    let name = std::path::Path::new(trimmed)
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_string)
        // "/" 这类纯分隔符路径:file_name 为 None 且 trim 后为空 → 原串兜底,
        // 空名字进 db 只会换来一个无法辨认的侧栏条目。
        .unwrap_or_else(|| match trimmed.trim_end_matches(['/', '\\']) {
            "" => trimmed.to_string(),
            rest => rest.to_string(),
        });
    let id = uuid::Uuid::new_v4().to_string();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let meta_json = meta.as_ref().map(|m| m.to_string());
    {
        let conn = db.0.lock();
        conn.execute(
            "INSERT INTO workspaces(id, path, name, last_opened_at, kind, parent_id, meta)
             VALUES(?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(path) DO UPDATE SET last_opened_at=excluded.last_opened_at,
                kind=COALESCE(excluded.kind, workspaces.kind),
                parent_id=COALESCE(excluded.parent_id, workspaces.parent_id),
                meta=COALESCE(excluded.meta, workspaces.meta)",
            rusqlite::params![id, trimmed, name, now, kind, parent_id, meta_json],
        )
        .map_err(|e| e.to_string())?;
    }
    super::scanner::spawn_scan(Arc::clone(db), Arc::clone(sink));
    Ok(Workspace {
        id,
        path: trimmed.to_string(),
        name,
        last_opened_at: Some(now),
        sort_order: None,
        pinned: false,
        group_id: None,
        kind,
        parent_id,
        meta,
    })
}
/// Assign a workspace to a sidebar group (None = ungrouped). The group must
/// exist in app settings so a deleted group never lingers on a row.
#[tauri::command]
pub async fn set_workspace_group(
    state: tauri::State<'_, crate::AppState>,
    id: String,
    group_id: Option<String>,
) -> Result<(), String> {
    if let Some(gid) = group_id.as_deref() {
        let exists = crate::settings::read_settings()?
            .workspace_groups
            .iter()
            .any(|g| g.id == gid);
        if !exists {
            return Err(format!("unknown group: {gid}"));
        }
    }
    let db = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.0.lock();
        conn.execute(
            "UPDATE workspaces SET group_id=?2 WHERE id=?1",
            rusqlite::params![id, group_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

fn reorder_workspaces_blocking(db: &crate::db::Db, ids: &[String]) -> Result<(), String> {
    let mut conn = db.0.lock();
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    for (index, id) in ids.iter().enumerate() {
        tx.execute(
            "UPDATE workspaces SET sort_order=?2 WHERE id=?1",
            rusqlite::params![id, index as i64],
        )
        .map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn reorder_workspaces(
    state: tauri::State<'_, crate::AppState>,
    ids: Vec<String>,
) -> Result<(), String> {
    let db = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || reorder_workspaces_blocking(&db, &ids))
        .await
        .map_err(|e| e.to_string())?
}

/// Worktree children follow their parent row, so only top-level workspaces
/// (parent_id IS NULL) can be pinned.
fn set_workspace_pinned_blocking(db: &crate::db::Db, id: &str, pinned: bool) -> Result<(), String> {
    let conn = db.0.lock();
    let changed = conn
        .execute(
            "UPDATE workspaces SET pinned=?2 WHERE id=?1 AND parent_id IS NULL",
            rusqlite::params![id, pinned],
        )
        .map_err(|e| e.to_string())?;
    if changed == 0 {
        return Err("workspace not found or is a worktree child".into());
    }
    Ok(())
}

/// Async + spawn_blocking like the other workspace writes: a sync command
/// runs on the main thread and would freeze the window while a background
/// index pass holds the writer lock.
#[tauri::command]
pub async fn set_workspace_pinned(
    state: tauri::State<'_, crate::AppState>,
    id: String,
    pinned: bool,
) -> Result<(), String> {
    let db = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || set_workspace_pinned_blocking(&db, &id, pinned))
        .await
        .map_err(|e| e.to_string())?
}

/// Sync body of `remove_workspace`. Split out so the identity reclamation
/// below is reachable from a test without a Tauri `State`.
fn remove_workspace_blocking(db: &crate::db::Db, id: &str) -> Result<(), String> {
    let mut conn = db.0.lock();
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    let path: Option<String> = tx
        .query_row(
            "SELECT path FROM workspaces WHERE id=?1",
            rusqlite::params![id],
            |r| r.get(0),
        )
        .ok();
    let deleted = tx.execute("DELETE FROM workspaces WHERE id=?1", rusqlite::params![id])
        .map_err(|e| e.to_string())?;
    if let Some(path) = path {
        // Same cleanup as delete_session: these identities are scoped to
        // sessions that no longer exist. Remote sessions have no `sessions`
        // row, so the workspace the frame was accepted in is matched directly
        // — without it their identities would never be reclaimed.
        // On Windows, AGY discovery can reassign a native session while its
        // accepted frames still carry the workspace used when recording them.
        tx.execute(
            "DELETE FROM accepted_internal_frames
              WHERE (workspace_path=?1 AND NOT (
                        ?2 AND engine='agy' AND EXISTS (
                            SELECT 1 FROM sessions AS s JOIN workspaces AS w ON w.path=s.workspace_path
                            WHERE s.engine=accepted_internal_frames.engine
                              AND s.session_id=accepted_internal_frames.session_id
                              AND s.workspace_path<>?1
                        )
                    ))
                 OR (engine, session_id) IN
                    (SELECT engine, session_id FROM sessions WHERE workspace_path=?1)",
            rusqlite::params![path, cfg!(windows)],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM sessions WHERE workspace_path=?1",
            rusqlite::params![path],
        )
        .map_err(|e| e.to_string())?;
        // 审批记录不声明 FK(sessions 行可能晚于计划到达),由清理路径级联。
        crate::engine::plan_review::delete_reviews_for_workspace(&tx, &path)?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    drop(conn);
    // A rolled-back removal must leave both memory and disk intact.
    if deleted > 0 {
        crate::slash_commands::snapshot::forget(db, id);
    }
    Ok(())
}

#[tauri::command]
pub async fn remove_workspace(
    state: tauri::State<'_, crate::AppState>,
    id: String,
) -> Result<(), String> {
    let db = Arc::clone(&state.db);
    let sink = Arc::clone(&state.sink);
    tauri::async_runtime::spawn_blocking(move || remove_workspace_blocking(&db, &id))
        .await
        .map_err(|e| e.to_string())??;
    sink.emit_sessions_changed();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(windows)]
    fn removing_old_windows_agy_workspace_preserves_reassigned_frames() {
        let home = super::super::scanner::tests::scratch_dir("agy-frame-workspace");
        let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
        db.0.lock().execute_batch(
            r"INSERT INTO workspaces(id,path,name) VALUES
                ('root','D:\','root'), ('project','D:\Projects\demo','project');
              INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms) VALUES
                ('agy','moved','D:\Projects\demo','',0,0), ('agy','old','D:\','',0,0),
                ('omp','other','D:\Projects\demo','',0,0);
              INSERT INTO accepted_internal_frames(engine,session_id,workspace_path,frame_hash) VALUES
                ('agy','moved','D:\','moved'), ('agy','old','D:\','old'),
                ('agy','unindexed','D:\','unindexed'), ('omp','other','D:\','other');",
        ).unwrap();

        remove_workspace_blocking(&db, "root").unwrap();
        let (frames, _) = db.accepted_internal_frame_index().unwrap();
        assert_eq!(frames["agy"].len(), 1);
        assert!(frames["agy"]["moved"].hashes.contains("moved"));
        assert!(!frames.contains_key("omp"));

        remove_workspace_blocking(&db, "project").unwrap();
        assert!(db.accepted_internal_frame_index().unwrap().0.is_empty());
        drop(db);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn rename_session_requires_existing_row_and_persists_title() {
        let home = scratch_dir("rename");
        {
            let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
            assert_eq!(
                rename_session_in(&db, "qoder", "missing", "title"),
                Err("CCGUI_SESSION_NOT_FOUND".to_string())
            );
            db.0.lock().execute(
                    "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms)
                     VALUES('qoder', 'sid', '/ws', '/ws/sid.jsonl', 1, 1)", [],
                ).unwrap();
            assert!(rename_session_in(&db, "claude", "sid", "wrong engine").is_err());
            rename_session_in(&db, "qoder", "sid", "  新标题  ").unwrap();
            rename_session_in(&db, "qoder", "sid", "新标题").unwrap();
            assert_eq!(
                list_sessions_from(&db).unwrap()[0].custom_title.as_deref(),
                Some("新标题")
            );
        }
        {
            let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
            assert_eq!(
                list_sessions_from(&db).unwrap()[0].custom_title.as_deref(),
                Some("新标题")
            );
            rename_session_in(&db, "qoder", "sid", "   ").unwrap();
            assert_eq!(list_sessions_from(&db).unwrap()[0].custom_title, None);
        }
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn claude_rename_scan_and_delete_roundtrip() {
        let _lock = crate::history::scanner::tests::HOME_LOCK.lock();
        let home = scratch_dir("claude-roundtrip");
        let previous = std::env::var_os("CLAUDE_CONFIG_DIR");
        std::env::set_var("CLAUDE_CONFIG_DIR", &home);
        let workspace = home.join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let project = home
            .join("projects")
            .join(super::super::claude_encode_project_path(
                &workspace.to_string_lossy(),
            ));
        std::fs::create_dir_all(&project).unwrap();
        let path = project.join("sid.jsonl");
        std::fs::write(
            &path,
            "{\"type\":\"user\",\"message\":{\"content\":\"first\"}}\n",
        )
        .unwrap();
        let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
        db.0.lock()
            .execute(
                "INSERT INTO workspaces(id,path,name) VALUES('w',?1,'ws')",
                [workspace.to_string_lossy().as_ref()],
            )
            .unwrap();
        super::super::scanner::scan_with(&db, || {}).unwrap();
        let title_path = project.join("sid/custom-title.json");
        std::fs::create_dir_all(title_path.parent().unwrap()).unwrap();
        std::fs::write(&title_path, r#"{"customTitle":"sidecar old"}"#).unwrap();
        super::super::scanner::scan_with(&db, || {}).unwrap();
        assert_eq!(
            list_sessions_from(&db).unwrap()[0].custom_title.as_deref(),
            Some("sidecar old")
        );
        std::fs::write(&title_path, r#"{"customTitle":"sidecar changed longer"}"#).unwrap();
        super::super::scanner::scan_with(&db, || {}).unwrap();
        assert_eq!(
            list_sessions_from(&db).unwrap()[0].custom_title.as_deref(),
            Some("sidecar changed longer")
        );
        rename_session_in(&db, "claude", "sid", "GUI标题😀").unwrap();
        assert_eq!(
            super::super::claude_sessions::read_title(&path)
                .unwrap()
                .as_deref(),
            Some("GUI标题😀")
        );
        // CLI 追加新标题后，扫描必须覆盖先前的 GUI 自定义标题。
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(
            file,
            "{{\"type\":\"custom-title\",\"customTitle\":\"CLI新标题\",\"sessionId\":\"sid\"}}"
        )
        .unwrap();
        drop(file);
        super::super::scanner::scan_with(&db, || {}).unwrap();
        assert_eq!(
            list_sessions_from(&db).unwrap()[0].custom_title.as_deref(),
            Some("CLI新标题")
        );
        assert_eq!(
            super::super::scanner::scan_with(&db, || {})
                .unwrap()
                .reparsed,
            0
        );
        rename_session_in(&db, "claude", "sid", " ").unwrap();
        super::super::scanner::scan_with(&db, || {}).unwrap();
        let sessions = list_sessions_from(&db).unwrap();
        assert_eq!(sessions[0].custom_title, None);
        assert_eq!(sessions[0].title, "first");
        assert_eq!(sessions[0].message_count, 1);
        delete_session_blocking(&db, "claude", "sid").unwrap();
        assert!(!path.exists());
        assert!(!project.join("sid").exists());
        super::super::scanner::scan_with(&db, || {}).unwrap();
        assert!(list_sessions_from(&db).unwrap().is_empty());
        match previous {
            Some(value) => std::env::set_var("CLAUDE_CONFIG_DIR", value),
            None => std::env::remove_var("CLAUDE_CONFIG_DIR"),
        }
        drop(db);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn claude_delete_removes_sidecar_directory_and_keeps_row_on_failure() {
        let _lock = crate::history::scanner::tests::HOME_LOCK.lock();
        let home = scratch_dir("claude-delete");
        let previous = std::env::var_os("CLAUDE_CONFIG_DIR");
        std::env::set_var("CLAUDE_CONFIG_DIR", &home);
        let project = home.join("projects/project");
        std::fs::create_dir_all(&project).unwrap();
        let path = project.join("sid.jsonl");
        std::fs::write(&path, "transcript").unwrap();
        let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
        db.0.lock().execute("INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms) VALUES('claude','sid','/ws',?1,1,1)", [path.to_string_lossy().as_ref()]).unwrap();
        std::fs::write(project.join("sid"), "invalid directory").unwrap();
        assert!(delete_session_blocking(&db, "claude", "sid").is_err());
        assert!(path.exists());
        assert_eq!(list_sessions_from(&db).unwrap().len(), 1);
        std::fs::remove_file(project.join("sid")).unwrap();
        super::super::claude_sessions::rename(&path, "title").unwrap();
        delete_session_blocking(&db, "claude", "sid").unwrap();
        assert!(!project.join("sid").exists());
        assert!(!path.exists());
        assert!(list_sessions_from(&db).unwrap().is_empty());
        match previous {
            Some(value) => std::env::set_var("CLAUDE_CONFIG_DIR", value),
            None => std::env::remove_var("CLAUDE_CONFIG_DIR"),
        }
        drop(db);
        std::fs::remove_dir_all(home).unwrap();
    }

    fn claude_index_fixture(
        tag: &str,
    ) -> (
        Scratch,
        crate::history::scanner::tests::HomeGuard,
        crate::db::Db,
        PathBuf,
    ) {
        let scratch = Scratch::new();
        let guard = crate::history::scanner::tests::HomeGuard::set(&scratch.0);
        let workspace = scratch.0.join(tag);
        std::fs::create_dir_all(&workspace).unwrap();
        let path = scratch
            .0
            .join(".claude/projects")
            .join(super::super::claude_encode_project_path(
                &workspace.to_string_lossy(),
            ))
            .join("sid.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "{\"type\":\"user\",\"message\":{\"content\":\"first\"}}\n",
        )
        .unwrap();
        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        db.0.lock()
            .execute(
                "INSERT INTO workspaces(id,path,name) VALUES('w',?1,'ws')",
                [workspace.to_string_lossy().as_ref()],
            )
            .unwrap();
        (scratch, guard, db, path)
    }

    #[cfg(unix)]
    #[test]
    fn claude_unreadable_unindexed_transcript_keeps_scan_cache() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;

        let (_scratch, _guard, db, path) = claude_index_fixture("unreadable-unindexed");
        let bad = path.with_file_name("bad.jsonl");
        std::fs::write(
            &bad,
            "{\"type\":\"user\",\"message\":{\"content\":\"bad\"}}\n",
        )
        .unwrap();
        let permissions = std::fs::metadata(&bad).unwrap().permissions();
        std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o000)).unwrap();
        assert!(std::fs::File::open(&bad).is_err(), "夹具必须确实不可读");

        let reparsed: Vec<_> = (0..3)
            .map(|_| {
                super::super::scanner::scan_with(&db, || {})
                    .unwrap()
                    .reparsed
            })
            .collect();
        let version: Option<String> =
            db.0.lock()
                .query_row(
                    "SELECT value FROM meta WHERE key='title_version'",
                    [],
                    |row| row.get(0),
                )
                .optional()
                .unwrap();
        let signature: Option<String> =
            db.0.lock()
                .query_row(
                    "SELECT value FROM meta WHERE key='stat_signature'",
                    [],
                    |row| row.get(0),
                )
                .optional()
                .unwrap();
        std::fs::set_permissions(&bad, permissions).unwrap();

        assert_eq!(
            reparsed,
            vec![1, 0, 0],
            "未入库文件失败不能让健康会话反复重解析"
        );
        assert_eq!(version.as_deref(), Some(super::super::scanner::TITLE_VERSION));
        assert!(signature.is_some_and(|value| !value.is_empty()));
        assert_eq!(list_sessions_from(&db).unwrap().len(), 1);
        // 文件可读且内容变化后仍能入库，不把跳过状态永久固化。
        std::fs::OpenOptions::new()
            .append(true)
            .open(&bad)
            .unwrap()
            .write_all(b"\n")
            .unwrap();
        assert_eq!(
            super::super::scanner::scan_with(&db, || {})
                .unwrap()
                .reparsed,
            1
        );
        assert_eq!(list_sessions_from(&db).unwrap().len(), 2);
        assert_eq!(
            super::super::scanner::scan_with(&db, || {})
                .unwrap()
                .reparsed,
            0
        );
    }

    #[cfg(unix)]
    #[test]
    fn claude_unreadable_stale_transcript_retries_migration() {
        use std::os::unix::fs::PermissionsExt;

        let (_scratch, _guard, db, path) = claude_index_fixture("unreadable-stale");
        super::super::scanner::scan_with(&db, || {}).unwrap();
        db.0.lock()
            .execute("UPDATE sessions SET custom_title='保留名称'", [])
            .unwrap();
        db.0.lock()
            .execute("UPDATE meta SET value='11' WHERE key='title_version'", [])
            .unwrap();
        let permissions = std::fs::metadata(&path).unwrap().permissions();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        assert!(std::fs::File::open(&path).is_err(), "夹具必须确实不可读");

        let first = super::super::scanner::scan_with(&db, || {}).unwrap();
        let second = super::super::scanner::scan_with(&db, || {}).unwrap();
        let pending: String =
            db.0.lock()
                .query_row(
                    "SELECT value FROM meta WHERE key='title_version'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
        std::fs::set_permissions(&path, permissions).unwrap();

        assert_eq!((first.reparsed, second.reparsed), (0, 0));
        assert_eq!(pending, "11", "已入库的过期会话读取失败时仍需阻止迁移完成");
        assert_eq!(
            list_sessions_from(&db).unwrap()[0].custom_title.as_deref(),
            Some("保留名称")
        );
        assert_eq!(
            super::super::scanner::scan_with(&db, || {})
                .unwrap()
                .reparsed,
            1
        );
        let completed: String =
            db.0.lock()
                .query_row(
                    "SELECT value FROM meta WHERE key='title_version'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
        assert_eq!(completed, super::super::scanner::TITLE_VERSION);
        assert_eq!(
            list_sessions_from(&db).unwrap()[0].custom_title.as_deref(),
            Some("保留名称")
        );
        assert_eq!(
            super::super::scanner::scan_with(&db, || {})
                .unwrap()
                .reparsed,
            0
        );
    }

    #[test]
    fn claude_old_database_migration_preserves_local_name_until_native_name_changes() {
        let (scratch, _guard, db, path) = claude_index_fixture("migration");
        super::super::scanner::scan_with(&db, || {}).unwrap();
        db.0.lock()
            .execute("UPDATE sessions SET custom_title='legacy GUI title'", [])
            .unwrap();
        // 模拟旧数据库，保留已有会话与本地名称；重开必须幂等补列。
        db.0.lock().execute_batch("ALTER TABLE sessions DROP COLUMN native_title; ALTER TABLE sessions DROP COLUMN native_title_signature;").unwrap();
        drop(db);
        super::super::claude_sessions::append_title(&path, "old native title").unwrap();
        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        super::super::scanner::scan_with(&db, || {}).unwrap();
        assert_eq!(
            list_sessions_from(&db).unwrap()[0].custom_title.as_deref(),
            Some("legacy GUI title")
        );
        super::super::claude_sessions::append_title(&path, "new CLI title").unwrap();
        super::super::scanner::scan_with(&db, || {}).unwrap();
        assert_eq!(
            list_sessions_from(&db).unwrap()[0].custom_title.as_deref(),
            Some("new CLI title")
        );
        let signature: String =
            db.0.lock()
                .query_row("SELECT accepted_frames_signature FROM sessions", [], |r| {
                    r.get(0)
                })
                .unwrap();
        assert_eq!(signature, "", "原生标题不得污染消息帧身份签名");
    }

    #[test]
    fn claude_first_cli_rename_after_observing_no_native_title_replaces_legacy_gui_name() {
        let (scratch, _guard, db, path) = claude_index_fixture("first-cli-rename");
        super::super::scanner::scan_with(&db, || {}).unwrap();
        db.0.lock().execute("UPDATE sessions SET custom_title='legacy GUI title'", []).unwrap();
        db.0.lock().execute_batch("ALTER TABLE sessions DROP COLUMN native_title; ALTER TABLE sessions DROP COLUMN native_title_signature;").unwrap();
        drop(db);
        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        // 首次迁移观测到没有原生标题，也应记录为已观测状态。
        super::super::scanner::scan_with(&db, || {}).unwrap();
        assert_eq!(list_sessions_from(&db).unwrap()[0].custom_title.as_deref(), Some("legacy GUI title"));
        super::super::claude_sessions::append_title(&path, "first CLI title").unwrap();
        super::super::scanner::scan_with(&db, || {}).unwrap();
        assert_eq!(list_sessions_from(&db).unwrap()[0].custom_title.as_deref(), Some("first CLI title"));
    }

    #[test]
    fn claude_sidecar_removal_clears_imported_title_without_changing_messages() {
        let (_scratch, _guard, db, path) = claude_index_fixture("sidecar-removal");
        let title_path = path.with_extension("").join("custom-title.json");
        std::fs::create_dir_all(title_path.parent().unwrap()).unwrap();
        std::fs::write(&title_path, r#"{"customTitle":"CLI title"}"#).unwrap();
        super::super::scanner::scan_with(&db, || {}).unwrap();
        assert_eq!(
            list_sessions_from(&db).unwrap()[0].custom_title.as_deref(),
            Some("CLI title")
        );
        assert_eq!(super::super::search::index_pending(&db).unwrap(), 1);
        let hits = super::super::search::search(&db, "first", None, None)
            .unwrap()
            .hits;
        assert_eq!(hits[0].custom_title.as_deref(), Some("CLI title"));
        std::fs::remove_file(&title_path).unwrap();
        super::super::scanner::scan_with(&db, || {}).unwrap();
        let sessions = list_sessions_from(&db).unwrap();
        assert_eq!(sessions[0].custom_title, None);
        assert_eq!(sessions[0].message_count, 1);
        assert_eq!(sessions[0].title, "first");
        assert_eq!(
            super::super::scanner::scan_with(&db, || {})
                .unwrap()
                .reparsed,
            0
        );
        assert_eq!(
            super::super::search::index_pending(&db).unwrap(),
            0,
            "标题副本变化不重建正文搜索索引"
        );
        let hits = super::super::search::search(&db, "first", None, None)
            .unwrap()
            .hits;
        assert_eq!(hits[0].custom_title, None);
        delete_session_blocking(&db, "claude", "sid").unwrap();
        assert!(super::super::search::search(&db, "first", None, None)
            .unwrap()
            .hits
            .is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn claude_failed_title_read_retries_even_when_repaired_stat_is_identical() {
        let (_scratch, _guard, db, path) = claude_index_fixture("retry");
        super::super::scanner::scan_with(&db, || {}).unwrap();
        let title_path = path.with_extension("").join("custom-title.json");
        std::fs::create_dir_all(&title_path).unwrap();
        let metadata = std::fs::metadata(&title_path).unwrap();
        let signature = super::super::claude_sessions::title_signature(&path);
        assert_eq!(
            super::super::scanner::scan_with(&db, || {})
                .unwrap()
                .reparsed,
            1
        );
        assert_eq!(
            list_sessions_from(&db).unwrap()[0].message_count,
            1,
            "可选标题损坏不能阻断正文索引"
        );
        std::fs::remove_dir(&title_path).unwrap();
        let mut title = r#"{"customTitle":"retry"}"#.to_string();
        assert!(metadata.len() >= title.len() as u64);
        title.push_str(&" ".repeat(metadata.len() as usize - title.len()));
        std::fs::write(&title_path, title).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&title_path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(metadata.modified().unwrap()))
            .unwrap();
        assert_eq!(
            super::super::claude_sessions::title_signature(&path),
            signature
        );
        assert_eq!(
            super::super::scanner::scan_with(&db, || {})
                .unwrap()
                .reparsed,
            1
        );
        assert_eq!(
            list_sessions_from(&db).unwrap()[0].custom_title.as_deref(),
            Some("retry")
        );
    }

    #[test]
    fn claude_corrupt_optional_title_preserves_name_and_updates_messages_without_global_reparse() {
        let (_scratch, _guard, db, path) = claude_index_fixture("optional-metadata");
        let title_path = path.with_extension("").join("custom-title.json");
        std::fs::create_dir_all(title_path.parent().unwrap()).unwrap();
        std::fs::write(&title_path, r#"{"customTitle":"old title"}"#).unwrap();
        super::super::scanner::scan_with(&db, || {}).unwrap();
        std::fs::write(&title_path, "invalid JSON").unwrap();
        use std::io::Write;
        writeln!(
            std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap(),
            "{{\"type\":\"assistant\",\"message\":{{\"content\":\"new reply\"}}}}"
        )
        .unwrap();
        // 同时模拟升级：可选标题失败不应让其他会话每轮全量重扫。
        db.0.lock()
            .execute("DELETE FROM meta WHERE key='title_version'", [])
            .unwrap();
        let other = path.with_file_name("other.jsonl");
        std::fs::write(
            &other,
            "{\"type\":\"user\",\"message\":{\"content\":\"other\"}}\n",
        )
        .unwrap();
        assert_eq!(
            super::super::scanner::scan_with(&db, || {})
                .unwrap()
                .reparsed,
            2
        );
        let sessions = list_sessions_from(&db).unwrap();
        let current = sessions.iter().find(|s| s.session_id == "sid").unwrap();
        assert_eq!(current.custom_title.as_deref(), Some("old title"));
        assert_eq!(current.message_count, 2);
        assert_eq!(
            super::super::scanner::scan_with(&db, || {})
                .unwrap()
                .reparsed,
            1
        );
        std::fs::write(&title_path, r#"{"customTitle":"repaired title"}"#).unwrap();
        super::super::scanner::scan_with(&db, || {}).unwrap();
        let sessions = list_sessions_from(&db).unwrap();
        assert_eq!(
            sessions
                .iter()
                .find(|s| s.session_id == "sid")
                .unwrap()
                .custom_title
                .as_deref(),
            Some("repaired title")
        );
        assert_eq!(
            super::super::scanner::scan_with(&db, || {})
                .unwrap()
                .reparsed,
            0
        );
    }

    #[test]
    fn claude_wrong_file_identity_is_rejected_and_database_failure_is_explicit() {
        let (_scratch, _guard, db, path) = claude_index_fixture("identity");
        super::super::scanner::scan_with(&db, || {}).unwrap();
        db.0.lock()
            .execute("UPDATE sessions SET session_id='wrong'", [])
            .unwrap();
        assert!(rename_session_in(&db, "claude", "wrong", "new").is_err());
        assert!(delete_session_blocking(&db, "claude", "wrong").is_err());
        assert!(path.exists());
        db.0.lock()
            .execute("UPDATE sessions SET session_id='sid'", [])
            .unwrap();
        rename_session_in(&db, "claude", "sid", "old").unwrap();
        db.0.lock().execute_batch("CREATE TRIGGER fail_title_update BEFORE UPDATE ON sessions BEGIN SELECT RAISE(ABORT, 'injected database failure'); END;").unwrap();
        let error = rename_session_in(&db, "claude", "sid", "committed native title").unwrap_err();
        assert!(error.starts_with("CCGUI_SESSION_TITLE_INDEX_FAILED:"));
        assert_eq!(
            super::super::claude_sessions::read_title(&path)
                .unwrap()
                .as_deref(),
            Some("committed native title")
        );
        db.0.lock()
            .execute_batch("DROP TRIGGER fail_title_update;")
            .unwrap();
        super::super::scanner::scan_with(&db, || {}).unwrap();
        assert_eq!(
            list_sessions_from(&db).unwrap()[0].custom_title.as_deref(),
            Some("committed native title")
        );
    }

    #[test]
    fn claude_native_mutation_excludes_running_launching_and_other_saves() {
        let processes = crate::engine::ProcessRegistry::default();
        let entry = crate::engine::ChildEntry {
            child: None,
            pid: 0,
            run_id: "run".into(),
            killed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            reader_abort: Arc::new(std::sync::OnceLock::new()),
            stdin: None,
            questions: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            plans: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        };
        processes.insert("sid".into(), entry);
        let called = std::cell::Cell::new(false);
        let result = with_native_session_mutation(&processes, "claude", "sid", || {
            called.set(true);
            Ok(())
        });
        assert!(result
            .unwrap_err()
            .starts_with("CCGUI_SESSION_NATIVE_BUSY:"));
        assert!(!called.get());
        assert!(with_native_session_mutation(&processes, "pi", "sid", || Ok(())).is_ok());
        processes.remove_run_if_pid("run", 0);
        let edit = processes.begin_session_edit("sid").unwrap();
        assert!(with_native_session_mutation(&processes, "claude", "sid", || Ok(())).is_err());
        drop(edit);
        with_native_session_mutation(&processes, "claude", "sid", || {
            assert!(processes.ensure_session_not_editing(Some("sid")).is_err());
            Ok(())
        })
        .unwrap();
        assert!(processes.ensure_session_not_editing(Some("sid")).is_ok());
    }

    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ccgui-reader-{tag}-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    struct CodebuddyConfigGuard {
        _lock: parking_lot::MutexGuard<'static, ()>,
        previous: Option<std::ffi::OsString>,
    }

    impl CodebuddyConfigGuard {
        fn set(config_dir: &Path) -> Self {
            let lock = crate::history::scanner::tests::HOME_LOCK.lock();
            let previous = std::env::var_os("CODEBUDDY_CONFIG_DIR");
            std::env::set_var("CODEBUDDY_CONFIG_DIR", config_dir);
            Self {
                _lock: lock,
                previous,
            }
        }
    }

    impl Drop for CodebuddyConfigGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var("CODEBUDDY_CONFIG_DIR", value),
                None => std::env::remove_var("CODEBUDDY_CONFIG_DIR"),
            }
        }
    }

    fn write_codebuddy_copy(
        config_dir: &Path,
        project: &str,
        file_name: &str,
        session_id: &str,
    ) -> PathBuf {
        let project_dir = config_dir.join("projects").join(project);
        std::fs::create_dir_all(&project_dir).unwrap();
        let path = project_dir.join(file_name);
        let line = serde_json::json!({
            "type": "message",
            "role": "user",
            "content": [],
            "sessionId": session_id,
            "cwd": "/ws",
        });
        std::fs::write(&path, format!("{line}\n")).unwrap();
        path
    }

    /// The sidebar list must not queue behind an in-flight index transaction:
    /// the WAL reader has its own snapshot and mutex.
    #[test]
    fn session_list_reads_through_writer_lock() {
        let home = scratch_dir("list-reader");
        let db = Arc::new(crate::db::Db::open_at(&home.join("app.db")).unwrap());
        db.0.lock()
            .execute(
                "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title)
                 VALUES('omp', 'sid-1', '/ws', '/tmp/sid-1.jsonl', 1, 1, 'readable while indexing')",
                [],
            )
            .unwrap();

        let writer = db.0.lock();
        let (tx, rx) = std::sync::mpsc::channel();
        let worker_db = Arc::clone(&db);
        let worker = std::thread::spawn(move || {
            tx.send(list_sessions_from(&worker_db)).unwrap();
        });
        // A read that took the writer mutex would time out here. Drop the
        // writer before asserting so the old implementation still terminates.
        let result = rx.recv_timeout(std::time::Duration::from_secs(2));
        drop(writer);
        worker.join().unwrap();

        let sessions = result.expect("list_sessions blocked on the writer").unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].session_id, "sid-1");
    }

    /// One omp rollout whose assistant turn carries two look-alike frames.
    fn write_session(path: &Path, workspace: &Path, text: &str) {
        let lines = [
            serde_json::json!({"type": "title", "v": 1, "title": "t"}),
            serde_json::json!({
                "type": "session",
                "version": 3,
                "id": "sid-1",
                "timestamp": "2026-09-05T07:13:57.946Z",
                "cwd": workspace.to_string_lossy(),
            }),
            serde_json::json!({
                "type": "message",
                "timestamp": "2026-09-05T07:14:06.682Z",
                "message": {"role": "user", "content": [{"type": "text", "text": "hello"}]},
            }),
            serde_json::json!({
                "type": "message",
                "timestamp": "2026-09-05T07:14:07.682Z",
                "message": {"role": "assistant", "content": [{"type": "text", "text": text}]},
            }),
        ];
        let body = lines
            .iter()
            .map(|line| serde_json::to_string(line).unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(path, format!("{body}\n")).unwrap();
    }

    fn register_history_source(db: &crate::db::Db, engine: &str, id: &str, path: &Path) {
        db.0.lock().execute(
            "INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms)
             VALUES(?1,?2,'/ws',?3,1,1)",
            rusqlite::params![engine, id, path.to_string_lossy()],
        ).unwrap();
    }

    fn assistant_text(page: &SessionPage) -> &str {
        &page.messages.iter().find(|row| row.role == "assistant").unwrap().text
    }

    fn restore_modified(path: &Path, modified: std::time::SystemTime) {
        std::fs::OpenOptions::new().write(true).open(path).unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(modified)).unwrap();
    }

    /// A load that read the source before a save and finishes after the save
    /// evicted the cache is served, but never published under a stat key the
    /// save did not move (the next ordinary load would return pre-save text).
    #[test]
    fn parse_overlapping_a_save_is_served_but_not_cached() {
        let scratch = Scratch::new();
        let file = scratch.0.join("raced.jsonl");
        write_session(&file, &scratch.0, "before the save");
        let (size, mtime_ms) = super::super::stat_signature(&file).unwrap();
        let key = ("omp".to_string(), "raced".to_string(), file.clone(), size, mtime_ms, String::new());
        let parsed = parse_session_file("omp", &file, &HashSet::new()).unwrap();
        let fold = subagent_fold(&parsed.messages);
        let stale = Arc::new(CachedSession { parsed, fold, footprint: 1 });
        let generation = PARSED_CACHE_GENERATION.load(std::sync::atomic::Ordering::SeqCst);
        forget_parsed_session(&file); // the save lands while that parse runs
        let served = publish_parse(key.clone(), &file, Arc::clone(&stale), false, generation);
        assert!(Arc::ptr_eq(&served, &stale));
        assert!(!PARSED_CACHE.lock().contains_key(&key));
    }

    /// 同一条路径换回另一条会话的转录本，且刻意保持文件大小与修改时间一致：普通
    /// 打开必须读到**请求的那条会话**，不能命中上一条会话的解析缓存（评审实测：
    /// 只按路径 + stat 做键时显示的是 B 的回答，强制刷新才正确）。
    #[test]
    fn a_same_stat_copy_from_another_session_does_not_hit_the_cache() {
        let _gate = PARSED_CACHE_TEST_GATE.write();
        let scratch = Scratch::new();
        let dir = scratch.0.join(".codex/sessions/2026/12/12");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rollout-2026-12-12T00-00-10-aa.jsonl");
        // 两份转录本逐字等长（包括头部的 id），换回时文件大小不变。
        write_codex_rollout(&path, "bbb", "question", "B-answer");
        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "codex", "aaa", &path);
        register_history_source(&db, "codex", "bbb", &path);
        let first = load_session_page_blocking(&db, "codex", "bbb", None, None, false).unwrap();
        assert_eq!(assistant_text(&first), "B-answer");

        let original_stat = super::super::stat_signature(&path);
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        write_codex_rollout(&path, "aaa", "question", "A-answer");
        restore_modified(&path, modified);
        assert_eq!(super::super::stat_signature(&path), original_stat);

        let second = load_session_page_blocking(&db, "codex", "aaa", None, None, false).unwrap();
        assert_eq!(
            assistant_text(&second),
            "A-answer",
            "the cache key must include the session identity"
        );
    }

    #[test]
    fn force_reload_same_stat_preserves_frames_and_unrelated_cache() {
        let _gate = PARSED_CACHE_TEST_GATE.write();
        let scratch = Scratch::new();
        let file = scratch.0.join("edited.jsonl");
        let other = scratch.0.join("other.jsonl");
        let recorded = "<CCGUI_INTERNAL_abcdefgh>{\"pluginId\":\"bridge\"}</CCGUI_INTERNAL_abcdefgh>";
        let unrecorded = "<CCGUI_INTERNAL_zzzzzzzz>{\"pluginId\":\"other\"}</CCGUI_INTERNAL_zzzzzzzz>";
        write_session(&file, &scratch.0, &format!("before {recorded} tail {unrecorded}"));
        write_session(&other, &scratch.0, "unrelated");
        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "omp", "edited", &file);
        db.record_accepted_internal_frame_hash(
            "omp", "edited", &super::super::internal_frame_hash(recorded), "/ws",
        ).unwrap();
        let unrelated = cached_session("omp", "unrelated", &other, &HashSet::new(), "", false).unwrap();
        let first = load_session_page_blocking(&db, "omp", "edited", Some(1), None, false).unwrap();
        assert_eq!(assistant_text(&first), format!("before  tail {unrecorded}"));
        let original_stat = super::super::stat_signature(&file);
        let modified = std::fs::metadata(&file).unwrap().modified().unwrap();
        write_session(&file, &scratch.0, &format!("after! {recorded} tail {unrecorded}"));
        restore_modified(&file, modified);
        assert_eq!(super::super::stat_signature(&file), original_stat);
        let stale = load_session_page_blocking(&db, "omp", "edited", Some(1), None, false).unwrap();
        assert_eq!(assistant_text(&stale), assistant_text(&first));

        let refreshed = load_session_page_blocking(&db, "omp", "edited", Some(1), None, true).unwrap();
        assert_eq!(assistant_text(&refreshed), format!("after!  tail {unrecorded}"));
        assert_eq!(refreshed.next_before, first.next_before);
        assert_eq!(refreshed.messages.len(), 1);
        let older = load_session_page_blocking(
            &db, "omp", "edited", Some(1), refreshed.next_before, false,
        ).unwrap();
        assert_eq!(older.messages[0].text, "hello");
        assert!(older.next_before.is_none());
        assert_eq!(assistant_text(&load_session_page_blocking(
            &db, "omp", "edited", Some(1), None, false,
        ).unwrap()), format!("after!  tail {unrecorded}"));
        assert!(Arc::ptr_eq(&unrelated, &cached_session(
            "omp", "unrelated", &other, &HashSet::new(), "", false,
        ).unwrap()));
        let cache = PARSED_CACHE.lock();
        assert_eq!(cache.keys().filter(|key| key.2 == file).count(), 1);
        assert_eq!(*PARSED_CACHE_BYTES.lock(), cache.values().map(|value| value.footprint).sum::<usize>());
    }

    #[test]
    fn force_reload_remote_same_stat_keeps_recorded_frames_hidden() {
        let _gate = PARSED_CACHE_TEST_GATE.write();
        let scratch = Scratch::new();
        let cache = scratch.0.join("remote.jsonl");
        let recorded = "<CCGUI_INTERNAL_abcdefgh>{\"pluginId\":\"bridge\"}</CCGUI_INTERNAL_abcdefgh>";
        write_session(&cache, &scratch.0, &format!("before {recorded}"));
        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        db.record_accepted_internal_frame_hash(
            "omp", "remote", &super::super::internal_frame_hash(recorded), "/ws",
        ).unwrap();
        let first = remote_session_page_blocking(&db, "omp", "remote", &cache, None, None, false).unwrap();
        assert_eq!(assistant_text(&first), "before");
        let original_stat = super::super::stat_signature(&cache);
        let modified = std::fs::metadata(&cache).unwrap().modified().unwrap();
        write_session(&cache, &scratch.0, &format!("after! {recorded}"));
        restore_modified(&cache, modified);
        assert_eq!(super::super::stat_signature(&cache), original_stat);
        assert_eq!(assistant_text(&remote_session_page_blocking(
            &db, "omp", "remote", &cache, None, None, false,
        ).unwrap()), "before");
        assert_eq!(assistant_text(&remote_session_page_blocking(
            &db, "omp", "remote", &cache, None, None, true,
        ).unwrap()), "after!");
    }


    #[test]
    fn force_reload_opencode_part_change_replaces_metadata_stat_cache() {
        let _gate = PARSED_CACHE_TEST_GATE.write();
        let scratch = Scratch::new();
        let storage = scratch.0.join("storage");
        let file = storage.join("session/project/ses_edit.json");
        let message = storage.join("message/ses_edit/msg_a.json");
        let part = storage.join("part/msg_a/prt_a.json");
        for path in [&file, &message, &part] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        }
        std::fs::write(&file, json!({"id":"ses_edit"}).to_string()).unwrap();
        std::fs::write(&message, json!({"id":"msg_a","role":"assistant","time":{"created":1}}).to_string()).unwrap();
        std::fs::write(&part, json!({"type":"text","text":"before"}).to_string()).unwrap();
        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "opencode", "ses_edit", &file);
        let original_stat = super::super::stat_signature(&file);
        assert_eq!(assistant_text(&load_session_page_blocking(
            &db, "opencode", "ses_edit", None, None, false,
        ).unwrap()), "before");
        std::fs::write(&part, json!({"type":"text","text":"after!"}).to_string()).unwrap();
        assert_eq!(super::super::stat_signature(&file), original_stat);
        assert_eq!(assistant_text(&load_session_page_blocking(
            &db, "opencode", "ses_edit", None, None, false,
        ).unwrap()), "before");
        assert_eq!(assistant_text(&load_session_page_blocking(
            &db, "opencode", "ses_edit", None, None, true,
        ).unwrap()), "after!");
    }

    #[test]
    fn force_reload_opencode_wal_preserves_other_session_cache() {
        let _gate = PARSED_CACHE_TEST_GATE.write();
        let scratch = Scratch::new();
        let file = scratch.0.join("opencode.db");
        let conn = rusqlite::Connection::open(&file).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
             CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
                 time_created INTEGER NOT NULL, data TEXT NOT NULL);
             CREATE TABLE part(id TEXT PRIMARY KEY, message_id TEXT NOT NULL,
                 time_created INTEGER NOT NULL, data TEXT NOT NULL);
             INSERT INTO message VALUES('msg_a','ses_edit',1,'{\"role\":\"assistant\"}');
             INSERT INTO message VALUES('msg_b','ses_keep',2,'{\"role\":\"assistant\"}');
             INSERT INTO part VALUES('prt_a','msg_a',1,'{\"type\":\"text\",\"text\":\"before\"}');
             INSERT INTO part VALUES('prt_b','msg_b',2,'{\"type\":\"text\",\"text\":\"unrelated\"}');
             PRAGMA wal_checkpoint(TRUNCATE);",
        ).unwrap();
        let edited = super::super::opencode_db_session_path(&file, "ses_edit");
        let other = super::super::opencode_db_session_path(&file, "ses_keep");
        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "opencode", "ses_edit", &edited);
        let unrelated = cached_session("opencode", "unrelated", &other, &HashSet::new(), "", false).unwrap();
        assert_eq!(assistant_text(&load_session_page_blocking(
            &db, "opencode", "ses_edit", None, None, false,
        ).unwrap()), "before");
        let original_stat = super::super::stat_signature(&edited);
        conn.execute("UPDATE part SET data=?1 WHERE id='prt_a'", [json!({"type":"text","text":"after!"}).to_string()]).unwrap();
        assert_eq!(super::super::stat_signature(&edited), original_stat);
        assert_eq!(assistant_text(&load_session_page_blocking(
            &db, "opencode", "ses_edit", None, None, false,
        ).unwrap()), "before");
        assert_eq!(assistant_text(&load_session_page_blocking(
            &db, "opencode", "ses_edit", None, None, true,
        ).unwrap()), "after!");
        assert!(Arc::ptr_eq(&unrelated, &cached_session(
            "opencode", "unrelated", &other, &HashSet::new(), "", false,
        ).unwrap()));
        drop(conn);
    }

    #[test]
    fn force_reload_agy_prompt_change_replaces_conversation_stat_cache() {
        let scratch = Scratch::new();
        // 先 HOME 锁再缓存闸门，与持 HOME 锁调用保存的测试同序，避免互锁。
        let _home_lock = crate::paths::HOME_ENV_LOCK.lock();
        let _gate = PARSED_CACHE_TEST_GATE.write();
        struct RestoreAgyHome(Option<std::ffi::OsString>);
        impl Drop for RestoreAgyHome {
            fn drop(&mut self) {
                match &self.0 {
                    Some(value) => std::env::set_var("ANTIGRAVITY_HOME", value),
                    None => std::env::remove_var("ANTIGRAVITY_HOME"),
                }
            }
        }
        let _restore = RestoreAgyHome(std::env::var_os("ANTIGRAVITY_HOME"));
        std::env::set_var("ANTIGRAVITY_HOME", &scratch.0);
        let file = scratch.0.join("conv_edit.db");
        let conn = rusqlite::Connection::open(&file).unwrap();
        conn.execute_batch("CREATE TABLE steps(idx INTEGER,step_type INTEGER,step_payload BLOB);
            INSERT INTO steps VALUES(0,14,X'');").unwrap();
        drop(conn);
        let prompt = scratch.0.join("history.jsonl");
        let write_prompt = |text: &str| std::fs::write(&prompt, json!({
            "conversationId":"conv_edit", "timestamp":1,
            "display":format!("{text}\n\n[CCGUI internal system-tail]\nprivate protocol"),
        }).to_string()).unwrap();
        write_prompt("before");
        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "agy", "conv_edit", &file);
        let original_stat = super::super::stat_signature(&file);
        let first = load_session_page_blocking(&db, "agy", "conv_edit", None, None, false).unwrap();
        assert_eq!(first.messages[0].text, "before");
        write_prompt("after!");
        assert_eq!(super::super::stat_signature(&file), original_stat);
        assert_eq!(load_session_page_blocking(&db, "agy", "conv_edit", None, None, false).unwrap().messages[0].text, "before");
        let refreshed = load_session_page_blocking(&db, "agy", "conv_edit", None, None, true).unwrap();
        assert_eq!(refreshed.messages[0].text, "after!");
        assert_eq!(refreshed.messages[0].role, "user");
    }

    /// The page a restored conversation renders hides exactly the frames a live
    /// capture validator accepted, and recording a new identity re-derives the
    /// page instead of serving the parse cached under the older identity set.
    #[test]
    fn session_page_hides_only_recorded_internal_frames() {
        let home = scratch_dir("page-frames");
        let workspace = home.join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let file = home.join("s.jsonl");
        let recorded = "<CCGUI_INTERNAL_abcdefgh>{\"pluginId\":\"bridge\"}</CCGUI_INTERNAL_abcdefgh>";
        let unrecorded = "<CCGUI_INTERNAL_zzzzzzzz>{\"pluginId\":\"other\"}</CCGUI_INTERNAL_zzzzzzzz>";
        write_session(&file, &workspace, &format!("answer {recorded} tail {unrecorded}"));

        let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
        {
            let conn = db.0.lock();
            conn.execute(
                "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms)
                 VALUES('omp', 'sid-1', ?1, ?2, 1, 1)",
                rusqlite::params![
                    workspace.to_string_lossy(),
                    file.to_string_lossy(),
                ],
            )
            .unwrap();
        }

        // Nothing recorded yet: both frames are ordinary model output.
        let page = load_session_page_blocking(&db, "omp", "sid-1", None, None, false).unwrap();
        let assistant = |page: &SessionPage| {
            page.messages
                .iter()
                .find(|m| m.role == "assistant")
                .expect("assistant row")
                .text
                .clone()
        };
        assert_eq!(
            assistant(&page),
            format!("answer {recorded} tail {unrecorded}")
        );

        // Recording one identity hides that frame only. The first page was
        // cached under the empty identity set, so a cache keyed on file stat
        // alone would still serve the stale text here.
        db.record_accepted_internal_frame_hash(
            "omp",
            "sid-1",
            &super::super::internal_frame_hash(recorded),
            &workspace.to_string_lossy(),
        )
        .unwrap();
        let page = load_session_page_blocking(&db, "omp", "sid-1", None, None, false).unwrap();
        assert_eq!(assistant(&page), format!("answer  tail {unrecorded}"));

        drop(db);
        std::fs::remove_dir_all(&home).ok();
    }

    /// A remote workspace's turn records accepted frame identities exactly like
    /// a local one — `record_accepted_internal_frame` scopes them by
    /// `(engine, session_id)` and never consults the `sessions` table — so the
    /// remote page must consult the same table. Parsing a remote transcript with
    /// an empty set re-reveals the whole handoff payload the capture validator
    /// hid from the live transcript. Note there is deliberately no `sessions`
    /// row here: a remote session has none, which is what made the empty-set
    /// resolution look defensible.
    #[test]
    fn remote_session_page_hides_recorded_internal_frames() {
        let home = scratch_dir("remote-frames");
        let workspace = home.join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let cache = home.join("remote-cache.jsonl");
        let recorded = "<CCGUI_INTERNAL_abcdefgh>{\"pluginId\":\"bridge\"}</CCGUI_INTERNAL_abcdefgh>";
        let unrecorded = "<CCGUI_INTERNAL_zzzzzzzz>{\"pluginId\":\"other\"}</CCGUI_INTERNAL_zzzzzzzz>";
        write_session(&cache, &workspace, &format!("answer {recorded} tail {unrecorded}"));

        let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
        let assistant = |page: &SessionPage| {
            page.messages
                .iter()
                .find(|m| m.role == "assistant")
                .expect("assistant row")
                .text
                .clone()
        };

        db.record_accepted_internal_frame_hash(
            "omp",
            "sid-1",
            &super::super::internal_frame_hash(recorded),
            &workspace.to_string_lossy(),
        )
        .unwrap();

        let page = remote_session_page_blocking(&db, "omp", "sid-1", &cache, None, None, false).unwrap();
        assert_eq!(assistant(&page), format!("answer  tail {unrecorded}"));

        drop(db);
        std::fs::remove_dir_all(&home).ok();
    }

    /// The scope one identity is stored under is bounded: only engines this app
    /// runs, and only ids short enough to be native session ids. Without both,
    /// the table becomes arbitrary storage that taxes every later scan.
    #[test]
    fn recorded_frame_scope_rejects_unknown_engines_and_oversized_ids() {
        assert_eq!(
            recordable_frame_scope(" omp ", " sid-1 ").unwrap(),
            ("omp".to_string(), "sid-1".to_string())
        );
        assert!(recordable_frame_scope("not-an-engine", "sid-1").is_err());
        assert!(recordable_frame_scope("omp", "").is_err());
        assert!(
            recordable_frame_scope("omp", &"x".repeat(MAX_RECORDED_SESSION_ID_LEN + 1)).is_err()
        );
    }

    /// Deleting a conversation drops the identities scoped to it. They can never
    /// match another session's frames again, and every scan re-reads and hashes
    /// the whole table, so orphans are a permanent tax.
    #[test]
    fn deleting_a_session_drops_its_recorded_frame_identities() {
        let home = scratch_dir("delete-frames");
        let workspace = home.join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let file = home.join("s.jsonl");
        write_session(&file, &workspace, "answer");
        let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
        {
            let conn = db.0.lock();
            conn.execute(
                "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms)
                 VALUES('omp', 'sid-1', ?1, ?2, 1, 1)",
                rusqlite::params![workspace.to_string_lossy(), file.to_string_lossy()],
            )
            .unwrap();
        }
        db.record_accepted_internal_frame_hash("omp", "sid-1", &"a".repeat(64), &workspace.to_string_lossy())
            .unwrap();
        db.record_accepted_internal_frame_hash("omp", "kept", &"b".repeat(64), &workspace.to_string_lossy())
            .unwrap();
        for session_id in ["sid-1", "kept"] {
            db.remember_session_provider("omp", session_id, "provider", 1).unwrap();
            let session = SessionMeta {
                engine: "omp".into(),
                session_id: session_id.into(),
                workspace_path: workspace.to_string_lossy().into_owned(),
                ..archived_fixture()
            };
            archive_session_in(&db, &session).unwrap();
        }

        delete_session_blocking(&db, "omp", "sid-1").unwrap();

        assert!(db.accepted_internal_frames("omp", "sid-1").unwrap().0.is_empty());
        assert_eq!(db.accepted_internal_frames("omp", "kept").unwrap().0.len(), 1);
        let archived = list_archived_sessions_from(&db).unwrap();
        assert_eq!(archived.len(), 1);
        assert_eq!(archived[0].session_id, "kept");
        let providers: Vec<String> = db.0.lock()
            .prepare("SELECT session_id FROM session_providers WHERE engine='omp'")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(providers, ["kept"]);

        drop(db);
        std::fs::remove_dir_all(&home).ok();
    }

    #[tokio::test]
    async fn remote_delete_failure_preserves_all_frame_identities() {
        let scratch = Scratch::new();
        let db = Arc::new(crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap());
        for (engine, session_id, hash) in [
            ("dsh", "remote-1", "a"),
            ("dsh", "kept", "b"),
            ("omp", "remote-1", "c"),
        ] {
            db.record_accepted_internal_frame_hash(engine, session_id, &hash.repeat(64), "/remote/ws")
                .unwrap();
        }
        let before = (
            db.accepted_internal_frames("dsh", "remote-1").unwrap(),
            db.accepted_internal_frames("dsh", "kept").unwrap(),
            db.accepted_internal_frames("omp", "remote-1").unwrap(),
        );

        let result = delete_remote_session_and_frames(
            Arc::clone(&db),
            "dsh".to_string(),
            "remote-1".to_string(),
            async { Err("remote transcript removal failed".to_string()) },
        )
        .await;

        assert_eq!(result, Err("remote transcript removal failed".to_string()));
        assert_eq!(
            (
                db.accepted_internal_frames("dsh", "remote-1").unwrap(),
                db.accepted_internal_frames("dsh", "kept").unwrap(),
                db.accepted_internal_frames("omp", "remote-1").unwrap(),
            ),
            before
        );
    }

    #[tokio::test]
    async fn remote_delete_success_reclaims_only_its_session_frame_identities() {
        let scratch = Scratch::new();
        let db = Arc::new(crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap());
        // Remote identities have no local sessions row to join against.
        for (engine, session_id, hash) in [
            ("dsh", "remote-1", "a"),
            ("dsh", "remote-1", "b"),
            ("dsh", "kept", "c"),
            ("omp", "remote-1", "d"),
        ] {
            db.record_accepted_internal_frame_hash(engine, session_id, &hash.repeat(64), "/remote/ws")
                .unwrap();
        }
        let before = db.accepted_internal_frames("dsh", "remote-1").unwrap();
        let same_engine = db.accepted_internal_frames("dsh", "kept").unwrap();
        let same_session_id = db.accepted_internal_frames("omp", "remote-1").unwrap();

        delete_remote_session_and_frames(
            Arc::clone(&db),
            "dsh".to_string(),
            "remote-1".to_string(),
            async {
                // Nothing can be reclaimed before the remote operation succeeds.
                assert_eq!(db.accepted_internal_frames("dsh", "remote-1").unwrap(), before);
                Ok(String::new())
            },
        )
        .await
        .unwrap();

        assert!(db.accepted_internal_frames("dsh", "remote-1").unwrap().0.is_empty());
        assert_eq!(db.accepted_internal_frames("dsh", "kept").unwrap(), same_engine);
        assert_eq!(db.accepted_internal_frames("omp", "remote-1").unwrap(), same_session_id);
    }

    /// Removing a workspace reclaims every identity accepted in it. A remote
    /// session never gets a `sessions` row, so the stored workspace is the only
    /// key that can reach its rows: without it they accumulate until the global
    /// cap makes every later record fail and hidden frames reappear app-wide.
    #[test]
    fn removing_a_workspace_reclaims_remote_session_frame_identities() {
        let home = scratch_dir("workspace-frames");
        let workspace = home.join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
        let ws_path = workspace.to_string_lossy().to_string();
        {
            let conn = db.0.lock();
            conn.execute(
                "INSERT INTO workspaces(id, path, name) VALUES('w1', ?1, 'ws')",
                rusqlite::params![ws_path],
            )
            .unwrap();
        }
        // Deliberately no `sessions` row: this is the remote shape, the one the
        // old `sessions`-only purge could never reach.
        db.record_accepted_internal_frame_hash("codex", "remote-1", &"a".repeat(64), &ws_path)
            .unwrap();
        db.record_accepted_internal_frame_hash("codex", "elsewhere", &"b".repeat(64), "C:/other")
            .unwrap();

        remove_workspace_blocking(&db, "w1").unwrap();

        assert!(db
            .accepted_internal_frames("codex", "remote-1")
            .unwrap()
            .0
            .is_empty());
        assert_eq!(
            db.accepted_internal_frames("codex", "elsewhere")
                .unwrap()
                .0
                .len(),
            1
        );

        drop(db);
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn workspace_removal_retires_slash_commands_only_after_commit() {
        let home = scratch_dir("slash-removal");
        let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
        let path = home.to_str().unwrap();
        db.0.lock()
            .execute("INSERT INTO workspaces(id,path,name) VALUES('w',?1,'test')", [path])
            .unwrap();
        let catalog = crate::slash_commands::snapshot::open(&db, path, &home).unwrap();
        catalog.record(vec!["loop".into()]);
        catalog.persist();
        let files = || std::fs::read_dir(home.join("slash-commands")).unwrap().count();
        assert_eq!(files(), 1);
        db.0.lock().execute_batch(
            "CREATE TEMP TRIGGER reject_removal BEFORE DELETE ON workspaces
             BEGIN SELECT RAISE(ABORT, 'rollback'); END;",
        ).unwrap();
        assert!(remove_workspace_blocking(&db, "w").is_err());
        assert_eq!(catalog.names(), ["loop"]);
        assert_eq!(files(), 1);

        db.0.lock().execute_batch("DROP TRIGGER reject_removal").unwrap();
        remove_workspace_blocking(&db, "w").unwrap();
        assert!(catalog.names().is_empty());
        assert_eq!(files(), 0);
        db.0.lock()
            .execute("INSERT INTO workspaces(id,path,name) VALUES('new',?1,'test')", [path])
            .unwrap();
        catalog.record(vec!["late".into()]);
        catalog.persist();
        assert_eq!(files(), 0);
        let new = crate::slash_commands::snapshot::open(&db, path, &home).unwrap();
        assert!(new.names().is_empty());
        crate::slash_commands::snapshot::forget(&db, "new");
        drop(db);
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn workspace_pin_only_applies_to_top_level_rows() {
        let home = scratch_dir("workspace-pin");
        let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
        {
            let conn = db.0.lock();
            conn.execute_batch(
                "INSERT INTO workspaces(id, path, name) VALUES('p', '/ws/p', 'p');
                 INSERT INTO workspaces(id, path, name, kind, parent_id)
                   VALUES('c', '/ws/p-wt', 'c', 'worktree', 'p');",
            )
            .unwrap();
        }
        set_workspace_pinned_blocking(&db, "p", true).unwrap();
        // Writing the same value again still matches the row.
        set_workspace_pinned_blocking(&db, "p", true).unwrap();
        assert!(set_workspace_pinned_blocking(&db, "c", true).is_err());
        assert!(set_workspace_pinned_blocking(&db, "missing", true).is_err());
        let rows = list_workspaces_from(&db).unwrap();
        assert!(rows.iter().find(|w| w.id == "p").unwrap().pinned);
        assert!(!rows.iter().find(|w| w.id == "c").unwrap().pinned);

        set_workspace_pinned_blocking(&db, "p", false).unwrap();
        let rows = list_workspaces_from(&db).unwrap();
        assert!(!rows.iter().find(|w| w.id == "p").unwrap().pinned);
        drop(db);
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn workspace_removal_and_reorder_commit_atomically() {
        let home = scratch_dir("workspace-atomic");
        let ws1 = home.join("ws1");
        let ws2 = home.join("ws2");
        std::fs::create_dir_all(&ws1).unwrap();
        std::fs::create_dir_all(&ws2).unwrap();
        let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
        let ws1_path = ws1.to_string_lossy().to_string();
        let ws2_path = ws2.to_string_lossy().to_string();
        {
            let conn = db.0.lock();
            conn.execute(
                "INSERT INTO workspaces(id, path, name, sort_order) VALUES('w1', ?1, 'ws1', 0)",
                rusqlite::params![ws1_path],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO workspaces(id, path, name, sort_order) VALUES('w2', ?1, 'ws2', 1)",
                rusqlite::params![ws2_path],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title)
                 VALUES('omp', 's1', ?1, 's1.jsonl', 1, 1, 'session in ws1')",
                rusqlite::params![ws1_path],
            )
            .unwrap();
            conn.execute(
                "CREATE TEMP TRIGGER abort_session_delete
                 BEFORE DELETE ON sessions
                 BEGIN
                     SELECT RAISE(ABORT, 'stop mid workspace removal');
                 END;",
                [],
            )
            .unwrap();
        }
        db.record_accepted_internal_frame_hash("omp", "s1", &"a".repeat(64), &ws1_path)
            .unwrap();

        assert!(remove_workspace_blocking(&db, "w1").is_err());
        // Reader snapshot must never see the workspace gone while its sessions
        // and accepted frame identities remain.
        assert_eq!(list_workspaces_from(&db).unwrap().len(), 2);
        assert_eq!(list_sessions_from(&db).unwrap().len(), 1);
        assert_eq!(
            db.accepted_internal_frames("omp", "s1").unwrap().0.len(),
            1
        );

        {
            let conn = db.0.lock();
            conn.execute("DROP TRIGGER abort_session_delete", []).unwrap();
            conn.execute(
                "CREATE TEMP TRIGGER abort_second_workspace_reorder
                 BEFORE UPDATE OF sort_order ON workspaces
                 WHEN NEW.id = 'w1' AND NEW.sort_order = 1
                 BEGIN
                     SELECT RAISE(ABORT, 'stop mid workspace reorder');
                 END;",
                [],
            )
            .unwrap();
        }

        assert!(reorder_workspaces_blocking(&db, &["w2".to_string(), "w1".to_string()]).is_err());
        let order: Vec<(String, Option<i64>)> = list_workspaces_from(&db)
            .unwrap()
            .into_iter()
            .map(|w| (w.id, w.sort_order))
            .collect();
        assert_eq!(order, vec![("w1".to_string(), Some(0)), ("w2".to_string(), Some(1))]);

        {
            let conn = db.0.lock();
            conn.execute("DROP TRIGGER abort_second_workspace_reorder", [])
                .unwrap();
        }
        reorder_workspaces_blocking(&db, &["w2".to_string(), "w1".to_string()]).unwrap();
        let reordered: Vec<String> = list_workspaces_from(&db)
            .unwrap()
            .into_iter()
            .map(|w| w.id)
            .collect();
        assert_eq!(reordered, vec!["w2".to_string(), "w1".to_string()]);

        remove_workspace_blocking(&db, "w1").unwrap();
        assert_eq!(list_workspaces_from(&db).unwrap().len(), 1);
        assert!(list_sessions_from(&db).unwrap().is_empty());

        drop(db);
        std::fs::remove_dir_all(&home).ok();
    }

    use serde_json::json;

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("ccgui-history-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn archived_fixture() -> SessionMeta {
        SessionMeta {
            engine: "codex".into(),
            session_id: "archived-1".into(),
            workspace_path: "/ws/demo".into(),
            file_path: "/tmp/archived-1.jsonl".into(),
            file_size: 12,
            file_mtime_ms: 34,
            title: "Archived title".into(),
            preview: "preview".into(),
            created_at: Some(1),
            updated_at: Some(2),
            message_count: 3,
            pinned: false,
            custom_title: None,
            model: Some("provider/model".into()),
            effort: Some("high".into()),
            provider: Some("provider".into()),
            remote: None,
            remote_path: None,
        }
    }

    fn visible_session_count(db: &crate::db::Db) -> i64 {
        db.0.lock()
            .query_row(
                "SELECT COUNT(*) FROM sessions s WHERE NOT EXISTS (
                   SELECT 1 FROM session_archives a
                   WHERE a.engine=s.engine AND a.session_id=s.session_id
                 )",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    #[test]
    fn archive_hides_across_scans_and_restore_reveals() {
        let scratch = Scratch::new();
        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        let session = archived_fixture();
        db.0.lock().execute(
            "INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms,title,preview,created_at,updated_at,message_count)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            rusqlite::params![
                session.engine,
                session.session_id,
                session.workspace_path,
                session.file_path,
                session.file_size,
                session.file_mtime_ms,
                session.title,
                session.preview,
                session.created_at,
                session.updated_at,
                session.message_count,
            ],
        ).unwrap();

        assert_eq!(visible_session_count(&db), 1);
        archive_session_in(&db, &session).unwrap();
        assert_eq!(visible_session_count(&db), 0);
        assert_eq!(
            list_archived_sessions_from(&db).unwrap()[0].session_id,
            "archived-1"
        );

        // A scanner update never touches the independent archive marker.
        db.0.lock().execute(
            "UPDATE sessions SET updated_at=99 WHERE engine='codex' AND session_id='archived-1'",
            [],
        ).unwrap();
        assert_eq!(visible_session_count(&db), 0);

        restore_session_in(&db, "codex", "archived-1").unwrap();
        assert_eq!(visible_session_count(&db), 1);
        assert!(list_archived_sessions_from(&db).unwrap().is_empty());
    }

    #[test]
    fn archive_snapshot_preserves_remote_delete_route() {
        let scratch = Scratch::new();
        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        let mut session = archived_fixture();
        session.engine = "dsh".into();
        session.file_path.clear();
        session.remote = Some(true);
        session.remote_path =
            Some("/home/dev/.dsh/sessions/-ws-demo/archived-1/session.jsonl.zstd".into());

        archive_session_in(&db, &session).unwrap();
        let archived = list_archived_sessions_from(&db).unwrap();
        assert_eq!(archived[0].remote, Some(true));
        assert_eq!(archived[0].remote_path, session.remote_path);
    }

    #[test]
    fn remote_session_path_shape_is_per_engine() {
        // 合法形态:绝对 .jsonl 且落在该引擎已知会话目录下
        assert!(is_plausible_remote_session_path(
            "claude",
            "/home/dev/.claude/projects/-home-dev-proj/s-1.jsonl"
        ));
        assert!(is_plausible_remote_session_path(
            "codex",
            "/home/dev/.codex/sessions/2026/09/15/rollout-abc.jsonl"
        ));
        assert!(is_plausible_remote_session_path(
            "omp",
            "/home/dev/.omp/agent/sessions/s-1.jsonl"
        ));
        // 形状不符:相对路径、非 jsonl、`..` 段、目录形态不匹配
        assert!(!is_plausible_remote_session_path(
            "claude",
            "home/dev/x.jsonl"
        ));
        assert!(!is_plausible_remote_session_path(
            "claude",
            "/home/dev/.claude/projects/p/s.txt"
        ));
        assert!(!is_plausible_remote_session_path(
            "claude",
            "/home/dev/.claude/projects/../settings.jsonl"
        ));
        // 任意 .jsonl(不在会话目录形态下)一律拒绝 —— 防借 IPC 读发行版文件
        assert!(!is_plausible_remote_session_path(
            "claude",
            "/etc/cron.d/job.jsonl"
        ));
        assert!(!is_plausible_remote_session_path(
            "codex",
            "/home/dev/.claude/projects/p/s.jsonl"
        ));
    }

    #[test]
    fn session_page_restores_subagents_older_than_the_visible_page() {
        let scratch = Scratch::new();
        let path = scratch.0.join("session.jsonl");
        let db_path = scratch.0.join("app.db");
        let brief = "# Target\nReview the relay.\n# Acceptance\nRecover without toggling.";
        let mut lines = vec![
            json!({"type":"message","message":{"role":"user","content":"Review"}}),
            json!({"type":"message","message":{"role":"assistant","content":[{
                "type":"toolCall","id":"dispatch","name":"task",
                "arguments":{"tasks":[{"name":"SavedReviewer","agent":"reviewer","task":brief}]}
            }]}}),
            json!({"type":"message","message":{"role":"toolResult","toolCallId":"dispatch",
                "content":[{"type":"text","text":"Spawned"}],
                "details":{"progress":[{"id":"SavedReviewer","status":"pending"}]}
            }}),
            json!({"type":"message","message":{"role":"assistant","content":[{
                "type":"toolCall","id":"roster","name":"hub","arguments":{"op":"jobs"}
            }]}}),
            json!({"type":"message","message":{"role":"toolResult","toolCallId":"roster",
                "content":[{"type":"text","text":"Review complete"}],
                "details":{"op":"jobs","jobs":[{"id":"SavedReviewer","status":"completed"}]}
            }}),
        ];
        for i in 0..120 {
            lines.push(json!({"type":"message","message":{"role":"assistant","content":format!("later {i}")}}));
        }
        std::fs::write(
            &path,
            lines
                .iter()
                .map(serde_json::Value::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();
        {
            let db = crate::db::Db::open_at(&db_path).unwrap();
            db.0.lock().execute(
                "INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms,title) VALUES('omp','saved','/ws',?1,1,1,'Review')",
                rusqlite::params![path.to_string_lossy().as_ref()],
            ).unwrap();
        }
        // Reopen the DB as a fresh process would, with no frontend roster cache.
        let db = crate::db::Db::open_at(&db_path).unwrap();
        let page = load_session_page_blocking(&db, "omp", "saved", Some(100), None, false).unwrap();
        assert_eq!(page.messages.len(), 100);
        assert!(page
            .messages
            .iter()
            .all(|message| message.text.starts_with("later")));
        let wire = serde_json::to_value(&page).unwrap();
        let forced = load_session_page_blocking(&db, "omp", "saved", Some(100), None, true).unwrap();
        assert_eq!(serde_json::to_value(&forced).unwrap(), wire);
        let history = wire["subagentHistory"]
            .as_array()
            .expect("session history is independent of pagination");
        let task = history.iter().find(|row| row["text"] == "task").unwrap();
        assert_eq!(task["args"]["tasks"][0]["name"], "SavedReviewer");
        assert_eq!(task["args"]["tasks"][0]["task"], brief);
        let roster = history.iter().find(|row| row["text"] == "hub").unwrap();
        assert_eq!(
            roster["result"]["details"]["jobs"][0]["status"],
            "completed"
        );
        let older =
            load_session_page_blocking(&db, "omp", "saved", Some(100), page.next_before, false).unwrap();
        assert!(older.messages.iter().any(|row| row.text == "task"));
    }

    fn plain(seq: i64, role: &str) -> Message {
        Message {
            seq,
            role: role.into(),
            text: String::new(),
            ts: None,
            path: None,
            compact_command_seq: None,
            tool_call_id: None,
            args: None,
            result: None,
            todos: None,
            usage: None,
            model: None,
            effort: None,
            duration_ms: None,
            images: Vec::new(),
        }
    }

    fn delegation(seq: i64) -> Message {
        let mut message = plain(seq, "tool");
        message.text = "task · worker".into();
        message.args = Some(json!({"tasks": []}));
        message
    }

    #[test]
    fn async_status_fold_preserves_timestamps_without_closing_pending_turns() {
        let status = |seq| {
            let mut message = plain(seq, "__agent_status__");
            message.ts = Some(format!("2026-10-28T10:00:{seq:02}Z"));
            message.result = Some(json!({"details": {"jobs": [
                {"id": "Reviewer", "status": "completed"}
            ]}}));
            message
        };
        let mut task = delegation(1);
        task.ts = Some("2026-10-28T10:00:01Z".into());
        let messages = vec![
            plain(0, "user"),
            task,
            status(2),
            plain(3, "assistant"), // status must not consume the delegation's boundary
            plain(4, "user"),
            status(5),            // does not spend pending user 4
            plain(6, "assistant"), // no new delegation: not another boundary
            plain(7, "user"),      // replaces user 4 in the full fold
            status(8),
        ];
        let fold = subagent_fold(&messages);
        let seqs: Vec<_> = fold.iter().map(|(_, row)| row.seq).collect();
        assert_eq!(seqs, [0, 1, 2, 3, 5, 8, 7]);
        let task = &fold.iter().find(|(_, row)| row.seq == 1).unwrap().1;
        assert_eq!(task.ts.as_deref(), Some("2026-10-28T10:00:01Z"));
        let status = &fold.iter().find(|(_, row)| row.seq == 5).unwrap().1;
        assert_eq!(status.role, "__agent_status__");
        assert_eq!(status.ts.as_deref(), Some("2026-10-28T10:00:05Z"));
        assert_eq!(status.result.as_ref().unwrap()["details"]["jobs"][0]["status"], "completed");
        for start in 0..=messages.len() {
            let cut = serde_json::to_value(subagent_history_until(&messages, &fold, start)).unwrap();
            let fresh = serde_json::to_value(subagent_history(&messages[..start])).unwrap();
            assert_eq!(cut, fresh, "start={start}");
        }
    }

    #[test]
    fn session_page_keeps_older_async_status_and_timestamp_in_subagent_history() {
        let mut status = plain(3, "__agent_status__");
        status.ts = Some("2026-10-28T10:00:03Z".into());
        status.result = Some(json!({"details": {"jobs": [
            {"id": "Reviewer", "jobId": "Reviewer", "type": "task", "status": "failed"}
        ]}}));
        let mut messages = vec![plain(0, "user"), delegation(1), plain(2, "assistant"), status];
        messages.extend((4..124).map(|seq| plain(seq, "assistant")));
        let fold = subagent_fold(&messages);
        let cached = CachedSession { parsed: ParsedSession { messages }, fold, footprint: 0 };
        let page = page_from_cached(&cached, Some(100), None);
        assert_eq!(page.messages.len(), 100);
        assert!(page.messages.iter().all(|message| message.role == "assistant"));
        let wire = serde_json::to_value(&page).unwrap();
        let status = wire["subagentHistory"].as_array().unwrap().iter()
            .find(|row| row["role"] == "__agent_status__").unwrap();
        assert_eq!(status["ts"], "2026-10-28T10:00:03Z");
        assert_eq!(status["result"]["details"]["jobs"][0]["status"], "failed");
        assert_eq!(status["text"], "");
        let older = page_from_cached(&cached, Some(100), page.next_before);
        assert!(older.subagent_history.is_empty());
        assert!(older.messages.iter().any(|row| row.role == "__agent_status__"));
    }

    #[test]
    fn session_page_trips_the_byte_budget_instead_of_the_frame_limit() {
        let mut messages = Vec::new();
        for seq in 0..10 {
            let mut row = plain(seq, "assistant");
            // Each retained result is ~1MB: a count-only slice of ten rows
            // would hand a single IPC/WebSocket frame roughly 10MB.
            row.result = Some(json!({ "log": "x".repeat(1_000_000) }));
            messages.push(row);
        }
        let fold = subagent_fold(&messages);
        let cached = CachedSession {
            parsed: ParsedSession {
                messages: messages.clone(),
            },
            fold,
            footprint: 0,
        };
        let page = page_from_cached(&cached, Some(100), None);
        assert!(page.messages.len() >= 1 && page.messages.len() < 10);
        let bytes: usize = page.messages.iter().map(message_footprint).sum();
        assert!(bytes <= PAGE_BYTES_BUDGET + 1_000_100, "page stayed near the budget: {bytes}");
        // The cut is a real cursor: the next page continues before it.
        assert_eq!(page.next_before, page.messages.first().map(|row| row.seq));
        let older = page_from_cached(&cached, Some(100), page.next_before);
        assert!(!older.messages.is_empty());
        assert!(older.messages.last().map(|row| row.seq) < page.next_before);

        // One oversized row must still come back alone, or paging stalls
        // forever on the same cursor.
        let mut huge = plain(0, "assistant");
        huge.result = Some(json!({ "log": "y".repeat(5_000_000) }));
        let cached = CachedSession {
            parsed: ParsedSession { messages: vec![huge] },
            fold: Vec::new(),
            footprint: 0,
        };
        let page = page_from_cached(&cached, Some(100), None);
        assert_eq!(page.messages.len(), 1);
        assert_eq!(page.next_before, None);
    }

    #[test]
    fn budget_trimmed_page_still_reports_the_newest_usage() {
        let mut with_usage = plain(0, "assistant");
        with_usage.usage = Some(json!({ "input_tokens": 42 }));
        let mut huge = plain(1, "tool");
        huge.result = Some(json!({ "log": "z".repeat(3_000_000) }));
        let messages = vec![with_usage, huge];
        let cached = CachedSession {
            fold: subagent_fold(&messages),
            parsed: ParsedSession { messages },
            footprint: 0,
        };
        let page = page_from_cached(&cached, Some(100), None);
        assert_eq!(page.messages.len(), 1, "the budget keeps only the huge row");
        assert_eq!(page.latest_usage, Some(json!({ "input_tokens": 42 })));
        let wire = serde_json::to_value(&page).unwrap();
        assert_eq!(wire["latestUsage"]["input_tokens"], 42);

        // A page that carries its own usage does not repeat it.
        let page = page_from_cached(&cached, Some(100), page.next_before);
        assert!(page.messages[0].usage.is_some());
        assert_eq!(page.latest_usage, None);
        assert!(serde_json::to_value(&page).unwrap().get("latestUsage").is_none());
    }

    /// Regression for oversized history pages: a turn's screenshots must
    /// leave the page as short references, whether they arrived as a user
    /// attachment or inside a tool result. Shipping the base64 here is what
    /// made a reconnect (IPC / WebSocket) carry the whole transcript.
    #[test]
    fn parsed_page_payload_has_no_inline_image_bytes() {
        let dir = scratch_dir("image-payload");
        let file = dir.join("sess-1.jsonl");
        // A 1000x600 PNG: base64 is ~1MB, so a leak is unmistakable.
        let mut png = Vec::new();
        let image = image::RgbImage::from_fn(1000, 600, |x, y| {
            image::Rgb([(x % 255) as u8, (y % 255) as u8, 42])
        });
        image::DynamicImage::ImageRgb8(image)
            .write_to(std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let encoded = base64::engine::general_purpose::STANDARD.encode(&png);
        let attachment = format!("data:image/png;base64,{encoded}");
        let image_block = json!({
            "type": "image",
            "source": { "type": "base64", "media_type": "image/png", "data": encoded }
        });
        let lines = [
            json!({
                "type": "user",
                "timestamp": "2026-11-20T10:00:00.000Z",
                "message": {"role": "user", "content": [
                    {"type": "text", "text": "看这张图"}, image_block.clone()
                ]}
            }),
            json!({
                "type": "assistant",
                "timestamp": "2026-11-20T10:00:01.000Z",
                "message": {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "tool-1", "name": "screenshot", "input": {}},
                    image_block.clone()
                ]}
            }),
            json!({
                "type": "user",
                "timestamp": "2026-11-20T10:00:02.000Z",
                "message": {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "tool-1", "content": [
                        {"type": "text", "text": "screenshot ready"}, image_block
                    ]}
                ]}
            }),
        ];
        let body: String = lines.iter().map(|line| format!("{line}\n")).collect();
        std::fs::write(&file, body).unwrap();

        let parsed = parse_for_page("claude", &file, &HashSet::new()).unwrap();
        let wire = serde_json::to_string(&parsed.messages).unwrap();
        assert!(!wire.contains(&encoded), "raw base64 leaked into the page");
        assert!(!wire.contains("data:image"), "data URL leaked into the page");
        assert!(wire.len() < 32 * 1024, "page payload stayed bounded: {}", wire.len());

        let user = parsed.messages.iter().find(|m| m.text == "看这张图").unwrap();
        assert!(crate::history::images::is_ref(&user.images[0]));
        assert_eq!(
            crate::history::images::load(&user.images[0], true).unwrap(),
            attachment
        );
        let tool = parsed.messages.iter().find(|m| m.role == "tool").unwrap();
        let result = tool.result.as_ref().unwrap().to_string();
        assert!(result.contains("ccgui-image:"), "{result}");
        assert!(!result.contains(&encoded));
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn load_session_image_command_resolves_a_stored_reference() {
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            8,
            8,
            image::Rgba([1, 2, 3, 255]),
        ))
        .write_to(std::io::Cursor::new(&mut bytes), image::ImageFormat::Png)
        .unwrap();
        let data_url = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&bytes)
        );
        let reference = super::super::images::externalize(&data_url).unwrap();

        let generated = super::load_session_image(reference.clone(), Some(false))
            .await
            .unwrap();
        assert!(generated.starts_with("data:image/png;base64,"));
        let full = super::load_session_image(reference, Some(true)).await.unwrap();
        assert_eq!(full, data_url);
    }

    #[test]
    fn consecutive_image_edit_turns_stay_referenced_and_bounded() {
        fn collect_refs(value: &serde_json::Value, out: &mut Vec<String>) {
            match value {
                serde_json::Value::String(text)
                    if crate::history::images::is_ref(text) =>
                {
                    out.push(text.clone());
                }
                serde_json::Value::Array(items) => {
                    for item in items {
                        collect_refs(item, out);
                    }
                }
                serde_json::Value::Object(map) => {
                    for item in map.values() {
                        collect_refs(item, out);
                    }
                }
                _ => {}
            }
        }

        const TURNS: usize = 6;
        let dir = scratch_dir("consecutive-images");
        let file = dir.join("session.jsonl");
        let mut lines = Vec::new();
        let mut encoded = Vec::new();

        for turn in 0..TURNS {
            let mut images = Vec::new();
            for variant in 0..3 {
                let seed = (turn * 3 + variant) as u32;
                let image = image::RgbImage::from_fn(800, 600, |x, y| {
                    image::Rgb([
                        ((x + seed * 13) % 256) as u8,
                        ((y + seed * 31) % 256) as u8,
                        ((x * y + seed * 7) % 256) as u8,
                    ])
                });
                let mut png = Vec::new();
                image::DynamicImage::ImageRgb8(image)
                    .write_to(std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                    .unwrap();
                let payload = base64::engine::general_purpose::STANDARD.encode(&png);
                images.push(payload.clone());
                encoded.push(payload);
            }

            let ts = format!("2026-11-24T10:{turn:02}:00.000Z");
            let tool_id = format!("edit-{turn}");
            lines.push(serde_json::json!({
                "type": "user",
                "timestamp": ts,
                "message": {"role": "user", "content": [
                    {"type": "text", "text": format!("继续修改第 {turn} 轮")},
                    {"type": "image", "source": {
                        "type": "base64", "media_type": "image/png", "data": images[0]
                    }}
                ]}
            }));
            lines.push(serde_json::json!({
                "type": "assistant",
                "timestamp": ts,
                "message": {"role": "assistant", "content": [
                    {"type": "text", "text": format!("应用第 {turn} 轮修改")},
                    {"type": "tool_use", "id": tool_id, "name": "edit_image", "input": {}},
                    {"type": "image", "source": {
                        "type": "base64", "media_type": "image/png", "data": images[1]
                    }}
                ]}
            }));
            lines.push(serde_json::json!({
                "type": "user",
                "timestamp": ts,
                "message": {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": tool_id, "content": [
                        {"type": "text", "text": format!("第 {turn} 轮图片已更新")},
                        {"type": "image", "source": {
                            "type": "base64", "media_type": "image/png", "data": images[2]
                        }}
                    ]}
                ]}
            }));
        }

        std::fs::write(
            &file,
            lines
                .iter()
                .map(serde_json::Value::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();

        let parsed = parse_for_page("claude", &file, &HashSet::new()).unwrap();
        let fold = subagent_fold(&parsed.messages);
        let cached = CachedSession {
            parsed,
            fold,
            footprint: 0,
        };
        let page = page_from_cached(&cached, Some(100), None);
        assert_eq!(page.next_before, None);
        let wire = serde_json::to_string(&page).unwrap();
        assert!(!wire.contains("data:image"), "inline image leaked: {}", wire.len());
        for payload in &encoded {
            assert!(!wire.contains(payload), "raw base64 leaked into page");
        }
        assert!(wire.len() < 128 * 1024, "page payload grew to {}", wire.len());

        let value = serde_json::to_value(&page.messages).unwrap();
        let mut refs = Vec::new();
        collect_refs(&value, &mut refs);
        assert_eq!(refs.len(), TURNS * 3);
        assert_eq!(
            refs.iter().collect::<HashSet<_>>().len(),
            TURNS * 3,
            "each edit should keep its own content address"
        );
        for reference in refs {
            let full = crate::history::images::load(&reference, true).unwrap();
            assert!(full.starts_with("data:image/png;base64,"));
        }

        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    #[ignore = "manual payload measurement"]
    fn measure_real_session_payload() {
        let path = std::path::PathBuf::from(std::env::var("PAYLOAD_PATH").unwrap());
        let engine = std::env::var("PAYLOAD_ENGINE").unwrap_or_else(|_| "codex".into());
        let started = std::time::Instant::now();
        let parsed = parse_for_page(&engine, &path, &HashSet::new()).unwrap();
        let parse_ms = started.elapsed().as_millis();
        let wire = serde_json::to_string(&parsed.messages).unwrap();
        let images: usize = parsed.messages.iter().map(|m| m.images.len()).sum();
        println!(
            "engine={engine} parse_ms={parse_ms} messages={} images={images} refs={} data_urls={} wire_bytes={}",
            parsed.messages.len(),
            wire.matches("ccgui-image:").count(),
            wire.matches("data:image").count(),
            wire.len(),
        );
    }

    #[test]
    fn session_page_counts_visible_rows_not_hidden_async_status() {
        // A long run of async notifications after the last visible reply must
        // not fill (or displace) the newest page: the conversation would look
        // empty until the user paged back.
        let mut messages = vec![plain(0, "user")];
        messages.extend((1..=150).map(|seq| plain(seq, "assistant")));
        messages.extend((151..=270).map(|seq| {
            let mut status = plain(seq, "__agent_status__");
            status.ts = Some(format!("2026-10-28T10:{:02}:{:02}Z", seq / 60, seq % 60));
            status.result = Some(json!({"details": {"jobs": [
                {"id": "Worker", "status": "completed"}
            ]}}));
            status
        }));
        let fold = subagent_fold(&messages);
        let cached = CachedSession { parsed: ParsedSession { messages }, fold, footprint: 0 };

        let page = page_from_cached(&cached, Some(100), None);
        let visible: Vec<_> = page.messages.iter()
            .filter(|message| message.role != "__agent_status__").collect();
        assert_eq!(visible.len(), 100);
        assert_eq!(visible.first().unwrap().seq, 51);
        assert!(page.messages.iter().any(|message| message.role == "__agent_status__"));

        let older = page_from_cached(&cached, Some(100), page.next_before);
        let visible: Vec<_> = older.messages.iter()
            .filter(|message| message.role != "__agent_status__").collect();
        assert_eq!(visible.len(), 51);
        assert_eq!(visible.first().unwrap().seq, 0);
        assert!(older.next_before.is_none());
    }

    /// Cutting the cached full fold at a page start must reproduce a fresh
    /// fold of that prefix byte for byte — including the pending-user row
    /// that the full fold spends past the cut, and one a newer user replaces
    /// so it never appears in the full fold at all.
    #[test]
    fn truncated_fold_matches_a_fresh_prefix_fold() {
        let messages = vec![
            plain(0, "user"),      // closed by the delegation at 1
            delegation(1),         // emits user 0 + itself
            plain(2, "assistant"), // turn boundary
            plain(3, "user"),      // replaced by user 4: absent from the full fold
            plain(4, "user"),      // closed by the delegation at 5
            delegation(5),
            plain(6, "user"),      // spent past the cut by the boundary at 7
            plain(7, "thinking"),  // turn boundary, emits user 6
            plain(8, "user"),      // trailing unclosed user
            plain(9, "assistant"), // no boundary: follows a boundary, not a delegation
        ];
        let fold = subagent_fold(&messages);
        for start in 0..=messages.len() {
            let cut =
                serde_json::to_value(subagent_history_until(&messages, &fold, start)).unwrap();
            let fresh = serde_json::to_value(subagent_history(&messages[..start])).unwrap();
            assert_eq!(cut, fresh, "start={start}");
        }
    }

    #[test]
    fn delete_session_preserves_database_errors() {
        let scratch = Scratch::new();
        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        db.0.lock().execute("DROP TABLE sessions", []).unwrap();

        let error = delete_session_blocking(&db, "codex", "missing").unwrap_err();
        assert!(error.contains("lookup session codex/missing"), "{error}");
        assert!(error.contains("no such table"), "{error}");
        assert!(!error.contains("session not found"));
    }

    /// One codex rollout: session_meta + user + assistant.
    fn write_codex_rollout(path: &Path, session_id: &str, first: &str, reply: &str) {
        let lines = [
            serde_json::json!({"type":"session_meta","payload":{"id":session_id,"cwd":"/ws"}})
                .to_string(),
            serde_json::json!({"type":"response_item","payload":{"type":"message",
                "role":"user","content":[{"type":"input_text","text":first}]}})
            .to_string(),
            serde_json::json!({"type":"response_item","payload":{"type":"message",
                "role":"assistant","content":[{"type":"output_text","text":reply}]}})
            .to_string(),
        ];
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, format!("{}\n", lines.join("\n"))).unwrap();
    }

    /// 扫描只收录**登记过**的工作区里的文件；这些用例的 rollout 头写的是 `/ws`。
    fn register_ws(db: &crate::db::Db) {
        db.0.lock()
            .execute(
                "INSERT INTO workspaces(id,path,name) VALUES('w','/ws','ws')",
                [],
            )
            .unwrap();
    }

    /// 明文副本只写了一行完整 `session_meta` 加一条任务开始事件，没有任何问答。
    fn write_codex_rollout_with_a_status_event(path: &Path, session_id: &str) {
        let lines = [
            serde_json::json!({"type":"session_meta","payload":{"id":session_id,"cwd":"/ws"}})
                .to_string(),
            serde_json::json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}})
                .to_string(),
        ];
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, format!("{}\n", lines.join("\n"))).unwrap();
    }

    /// 压缩版里只有文件头与一条状态事件（没有可展示正文）。
    fn write_compressed_codex_rollout_with_a_status_event(path: &Path, session_id: &str) {
        let plain = path.with_file_name(format!(
            "{}.plain.tmp",
            path.file_name().unwrap().to_string_lossy()
        ));
        write_codex_rollout_with_a_status_event(&plain, session_id);
        let bytes = std::fs::read(&plain).unwrap();
        std::fs::remove_file(&plain).unwrap();
        std::fs::write(path, zstd::stream::encode_all(bytes.as_slice(), 0).unwrap()).unwrap();
    }

    fn write_compressed_codex_rollout(path: &Path, session_id: &str, first: &str, reply: &str) {
        let plain = path.with_file_name(format!(
            "{}.plain.tmp",
            path.file_name().unwrap().to_string_lossy()
        ));
        write_codex_rollout(&plain, session_id, first, reply);
        let bytes = std::fs::read(&plain).unwrap();
        std::fs::remove_file(&plain).unwrap();
        std::fs::write(path, zstd::stream::encode_all(bytes.as_slice(), 0).unwrap()).unwrap();
    }

    /// 一段"较长"的压缩转录本（多块单帧）：末尾截 2 字节只会毁掉最后一块，文件头
    /// 的 `session_meta` 仍能解出来——评审复现的"文件头仍可识别"就是这个形状。
    fn write_long_compressed_codex_rollout(
        path: &Path,
        session_id: &str,
        first: &str,
        reply: &str,
    ) {
        let filler = "x".repeat(900);
        let mut lines = vec![
            serde_json::json!({"type":"session_meta","payload":{"id":session_id,"cwd":"/ws"}})
                .to_string(),
            serde_json::json!({"type":"response_item","payload":{"type":"message",
                "role":"user","content":[{"type":"input_text","text":first}]}})
            .to_string(),
            serde_json::json!({"type":"response_item","payload":{"type":"message",
                "role":"assistant","content":[{"type":"output_text","text":reply}]}})
            .to_string(),
        ];
        while lines.len() < 400 {
            lines.push(
                serde_json::json!({"type":"event_msg","payload":{
                    "type":"token_count","note":filler}})
                .to_string(),
            );
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let body = lines.join("\n") + "\n";
        std::fs::write(path, zstd::stream::encode_all(body.as_bytes(), 0).unwrap()).unwrap();
    }

    /// Codex 会在明文与压缩之间切换存储格式，而索引里的 `file_path` 是扫描那一刻
    /// 的名字。换过格式后打开必须跟着实际文件走，否则报“文件不存在”（报者实测：
    /// 压缩版先入库、还原成明文并删掉压缩副本后打不开）。
    #[test]
    fn opening_a_codex_session_follows_the_rollout_format_on_disk() {
        let scratch = Scratch::new();
        let dir = scratch.0.join(".codex/sessions/2026/12/12");
        std::fs::create_dir_all(&dir).unwrap();
        let compressed = dir.join("rollout-2026-12-12T00-00-00-sid.jsonl.zst");
        write_compressed_codex_rollout(&compressed, "sid", "压缩时的提问", "压缩时的回答");

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "codex", "sid", &compressed);

        // 还原成明文，并把压缩副本移走（索引还指着压缩路径）。
        let plain = dir.join("rollout-2026-12-12T00-00-00-sid.jsonl");
        write_codex_rollout(&plain, "sid", "压缩时的提问", "压缩时的回答");
        std::fs::remove_file(&compressed).unwrap();

        let page = load_session_page_blocking(&db, "codex", "sid", None, None, false)
            .expect("opening must follow the rollout to its current format");
        assert!(
            page.messages.iter().any(|m| m.text == "压缩时的提问"),
            "messages: {:?}",
            page.messages.iter().map(|m| m.text.as_str()).collect::<Vec<_>>()
        );
    }

    /// 压缩会话导入后又被还原成明文：两份副本可能短暂共存。删除必须把两份都处理
    /// 掉，否则剩下的一份会在下一次扫描里把会话“复活”（扫描会重新登记它）。
    #[test]
    fn deleting_a_codex_session_removes_every_rollout_copy() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let dir = scratch.0.join(".codex/sessions/2026/12/12");
        std::fs::create_dir_all(&dir).unwrap();
        let compressed = dir.join("rollout-2026-12-12T00-00-00-sid.jsonl.zst");
        let plain = dir.join("rollout-2026-12-12T00-00-00-sid.jsonl");
        write_compressed_codex_rollout(&compressed, "sid", "提问", "回答");
        write_codex_rollout(&plain, "sid", "提问", "回答");

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "codex", "sid", &compressed);
        delete_session_blocking(&db, "codex", "sid").unwrap();

        assert!(!compressed.exists(), "the indexed copy must be gone");
        assert!(!plain.exists(), "the other copy must not resurrect the session");
        let rows: i64 = db
            .0
            .lock()
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE engine='codex' AND session_id='sid'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 0);
    }

    /// 同一条 rollout 名字下也可能是**别的**会话：删前核对头部 `session_meta`
    /// 的 id，不符就不动那个文件，不能借删除误删别人的会话。
    #[test]
    fn deleting_a_codex_session_leaves_another_sessions_copy_alone() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let dir = scratch.0.join(".codex/sessions/2026/12/12");
        std::fs::create_dir_all(&dir).unwrap();
        let compressed = dir.join("rollout-2026-12-12T00-00-00-sid.jsonl.zst");
        let foreign = dir.join("rollout-2026-12-12T00-00-00-sid.jsonl");
        write_compressed_codex_rollout(&compressed, "sid", "提问", "回答");
        write_codex_rollout(&foreign, "someone-else", "别人的提问", "别人的回答");

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "codex", "sid", &compressed);
        delete_session_blocking(&db, "codex", "sid").unwrap();

        assert!(!compressed.exists());
        assert!(foreign.exists(), "another session's rollout must be kept");
    }

    /// 明文副本是 0 字节（刚建好、或写入半途而废），压缩副本里才是正文：打开要给
    /// 正文。明文“在前”只是格式偏好，不是“空文件优先”——否则会话就变成空页面。
    #[test]
    fn opening_a_codex_session_does_not_prefer_an_empty_copy() {
        let scratch = Scratch::new();
        let dir = scratch.0.join(".codex/sessions/2026/12/12");
        std::fs::create_dir_all(&dir).unwrap();
        let plain = dir.join("rollout-2026-12-12T00-00-09-mm.jsonl");
        let compressed = dir.join("rollout-2026-12-12T00-00-09-mm.jsonl.zst");
        std::fs::write(&plain, "").unwrap();
        write_compressed_codex_rollout(&compressed, "mm", "压缩里的提问", "压缩里的回答");

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "codex", "mm", &plain);
        let page = load_session_page_blocking(&db, "codex", "mm", None, None, false)
            .expect("an empty plaintext copy must not hide the real transcript");
        assert!(
            page.messages.iter().any(|m| m.text == "压缩里的回答"),
            "messages: {:?}",
            page.messages.iter().map(|m| m.text.as_str()).collect::<Vec<_>>()
        );
    }

    /// 把文件末尾截掉 `n` 字节：压缩帧的校验/结束标记没了，文件头仍可读。
    fn truncate_tail(path: &Path, n: usize) {
        let bytes = std::fs::read(path).unwrap();
        std::fs::write(path, &bytes[..bytes.len() - n]).unwrap();
    }

    /// A 是压缩主会话（登记的），B 是同一条 rollout 名字的明文**子代理**文件：
    /// 头部 id 不同、还带 `source.subagent`。侧栏过滤会把子代理判成"没有身份"，
    /// 拿它当归属判断就会把 B 当成 A 的一起删掉（报者实测：删 A 成功，B 也没了）。
    #[test]
    fn deleting_a_codex_session_keeps_a_same_stem_subagent_rollout() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let dir = scratch.0.join(".codex/sessions/2026/12/12");
        std::fs::create_dir_all(&dir).unwrap();
        let compressed = dir.join("rollout-2026-12-12T00-00-00-x.jsonl.zst");
        let child = dir.join("rollout-2026-12-12T00-00-00-x.jsonl");
        write_compressed_codex_rollout(&compressed, "parent", "提问", "回答");
        let head = serde_json::json!({"type":"session_meta","payload":{
            "id":"child","cwd":"/ws",
            "source":{"subagent":{"thread_spawn":{"parent_thread_id":"parent","depth":1}}}}});
        std::fs::write(&child, format!("{head}\n")).unwrap();

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "codex", "parent", &compressed);
        delete_session_blocking(&db, "codex", "parent").unwrap();

        assert!(!compressed.exists(), "the parent copy must be deleted");
        assert!(
            child.exists(),
            "a subagent rollout is another session and must be kept"
        );
    }

    /// 同一条 rollout 名字下放着**另一个会话 id** 的压缩副本，且帧尾被截断：
    /// 解压读到一半就报错。归属看的是文件头的 `session_meta`，读到底是另一回事，
    /// 不能因"读不了全文"把别人的文件删掉（报者实测：截 2 字节后同样被删）。
    #[test]
    fn deleting_a_codex_session_keeps_a_same_stem_copy_with_another_id() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let dir = scratch.0.join(".codex/sessions/2026/12/12");
        std::fs::create_dir_all(&dir).unwrap();
        let plain = dir.join("rollout-2026-12-12T00-00-01-y.jsonl");
        let other = dir.join("rollout-2026-12-12T00-00-01-y.jsonl.zst");
        write_codex_rollout(&plain, "parent", "提问", "回答");
        write_long_compressed_codex_rollout(&other, "sibling", "别人的提问", "别人的回答");
        truncate_tail(&other, 2);

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "codex", "parent", &plain);
        delete_session_blocking(&db, "codex", "parent").unwrap();

        assert!(!plain.exists(), "the indexed copy must be deleted");
        assert!(other.exists(), "another session's copy must be kept");
    }

    /// 评审时序（第 1 组）：核对归属之后、实际删除之前，A 的原路径被**另一条会话**
    /// 的压缩副本顶替。用生产里同一个切点固定时序——`copy_ownership` 是改名前那次
    /// 核对，`claim_codex_target` 是认领，两次调用之间插入替换，不靠 sleep。
    #[test]
    fn deleting_a_codex_session_stops_when_the_copy_is_replaced_after_preflight() {
        let scratch = Scratch::new();
        let dir = scratch.0.join(".codex/sessions/2026/12/12");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rollout-2026-12-12T00-00-03-r.jsonl.zst");
        write_compressed_codex_rollout(&path, "sid", "A 的提问", "A 的回答");
        // 预检：这一份确实是这条会话的。
        assert!(matches!(
            copy_ownership(&path, "sid"),
            Ok(CopyOwnership::Ours)
        ));

        // 评审时序：用不同 id 的压缩 B 替换 A 的原路径。
        std::fs::remove_file(&path).unwrap();
        write_compressed_codex_rollout(&path, "intruder", "B 的提问", "B 的回答");

        // 实际删除这一步必须发现替换并停下，而不是把 B 删了再报成功。
        let error = claim_codex_target(&path, "sid", &[]).unwrap_err();
        assert!(error.contains("rollout-2026-12-12T00-00-03-r"), "{error}");
        assert!(path.exists(), "the replacement must keep its name");
        assert_eq!(
            super::super::discovery::codex_rollout_owner(&path)
                .unwrap()
                .as_deref(),
            Some("intruder")
        );
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().contains(".deleting-"))
            .map(|entry| entry.file_name())
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    /// 评审时序（第 1 组之二）：预检时只剩压缩副本，删除前 A 又被还原成明文。
    /// 名字表只能从路径推导，当时不存在的名字也得在表上，否则删除报成功、明文
    /// 留在盘上，重扫后 A 又出现。
    #[test]
    fn deleting_a_codex_session_removes_a_plaintext_copy_restored_after_preflight() {
        let scratch = Scratch::new();
        let dir = scratch.0.join(".codex/sessions/2026/12/12");
        std::fs::create_dir_all(&dir).unwrap();
        let compressed = dir.join("rollout-2026-12-12T00-00-06-s.jsonl.zst");
        let plain = dir.join("rollout-2026-12-12T00-00-06-s.jsonl");
        write_compressed_codex_rollout(&compressed, "sid", "提问", "回答");
        let targets = codex_delete_targets(&compressed);
        assert!(
            targets.contains(&plain),
            "预检时不存在的那一份也要在名单上: {targets:?}"
        );

        // 评审时序：A 还原为明文并移除压缩版。
        std::fs::remove_file(&compressed).unwrap();
        write_codex_rollout(&plain, "sid", "提问", "回答");

        for target in &targets {
            delete_codex_target(target, "sid", &[]).unwrap();
        }
        assert!(!plain.exists(), "the restored plaintext copy must be gone too");
        assert!(!compressed.exists());
    }

    /// 同 id 的新明文 + 旧压缩版并存，删除旧压缩版时失败。删除必须报错，而**最新
    /// 正文不能先丢**（评审实测：旧顺序先删明文，报错后重扫打开回答从 NEW-answer
    /// 退回 OLD-answer），且重试要能把剩下的清干净。
    #[test]
    fn a_failed_codex_delete_keeps_the_newest_copy() {
        let scratch = Scratch::new();
        // 重扫会看 codex home：指到临时目录，别去读开发机上真实的 ~/.codex。
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let dir = scratch.0.join(".codex/sessions/2026/12/12");
        std::fs::create_dir_all(&dir).unwrap();
        let plain = dir.join("rollout-2026-12-12T00-00-07-n.jsonl");
        let compressed = dir.join("rollout-2026-12-12T00-00-07-n.jsonl.zst");
        write_codex_rollout(&plain, "sid", "问题", "NEW-answer");
        write_compressed_codex_rollout(&compressed, "sid", "问题", "OLD-answer");
        fail_next_removal(&compressed);

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "codex", "sid", &compressed);
        let error = delete_session_blocking(&db, "codex", "sid").unwrap_err();
        assert!(error.contains("rollout-2026-12-12T00-00-07-n"), "{error}");
        assert!(plain.exists(), "the newest copy must survive a failed delete");
        assert!(compressed.exists(), "the failed copy keeps its name");

        // 重扫后再打开：拿到的仍是新回答。
        crate::history::scanner::scan_with(&db, || {}).unwrap();
        let page = load_session_page_blocking(&db, "codex", "sid", None, None, false).unwrap();
        assert!(
            page.messages.iter().any(|m| m.text == "NEW-answer"),
            "messages: {:?}",
            page.messages.iter().map(|m| m.text.as_str()).collect::<Vec<_>>()
        );

        // 重试（注入已用掉）把剩下的清干净，行也一起清掉。
        delete_session_blocking(&db, "codex", "sid").unwrap();
        assert!(!plain.exists() && !compressed.exists());
        let rows: i64 = db
            .0
            .lock()
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE engine='codex' AND session_id='sid'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 0);
    }

    /// 压缩原件配旧的明文备份 `.jsonl.ccgui-backup`，删备份时失败：先删备份、后删
    /// 原件的顺序让失败落在备份上，原件与最新正文都还在。之后把原件拿走模拟旧顺序
    /// 留下的半成品状态（原件已删、只剩残留备份）：重扫**不能**清掉行——行是"还有
    /// 残留要清"的唯一线索（评审实测：行被清掉后解锁重试报成功，旧正文仍在备份
    /// 里）。重试要能把残留一并带走。
    #[test]
    fn a_failed_backup_removal_keeps_the_residual_visible_to_a_retry() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let dir = scratch.0.join(".codex/sessions/2026/12/12");
        std::fs::create_dir_all(&dir).unwrap();
        let compressed = dir.join("rollout-2026-12-12T00-00-08-b.jsonl.zst");
        let backup = dir.join("rollout-2026-12-12T00-00-08-b.jsonl.ccgui-backup");
        write_compressed_codex_rollout(&compressed, "sid", "提问", "回答");
        write_codex_rollout(&backup, "sid", "旧提问", "OLD-body");
        fail_next_removal(&backup);

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "codex", "sid", &compressed);
        let error = delete_session_blocking(&db, "codex", "sid").unwrap_err();
        assert!(error.contains("ccgui-backup"), "{error}");
        assert!(backup.exists(), "the failed copy keeps its name");
        assert!(compressed.exists(), "the copies go after the backups");

        // 旧顺序下的半成品状态：原件已经删掉，只剩残留备份。
        std::fs::remove_file(&compressed).unwrap();
        crate::history::scanner::scan_with(&db, || {}).unwrap();
        let rows: i64 = db
            .0
            .lock()
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE engine='codex' AND session_id='sid'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 1, "the row is what keeps the residual deletable");

        // 重试（注入已用掉）把残留一起清掉。
        delete_session_blocking(&db, "codex", "sid").unwrap();
        assert!(!backup.exists(), "a retry must clean the residual backup");
    }

    /// 评审复现（第 4 轮 · 方向二）：压缩原件是唯一可读正文，同名明文只写了半行
    /// `session_meta`（无法确认归属）。删除报错后压缩原件必须还在，否则重扫后再强制
    /// 打开就只剩那份读不出的明文。
    #[test]
    fn a_codex_delete_failure_keeps_the_only_readable_copy_when_plaintext_is_incomplete() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let dir = scratch.0.join(".codex/sessions/2026/12/12");
        std::fs::create_dir_all(&dir).unwrap();
        let compressed = dir.join("rollout-2026-12-12T00-01-00-p.jsonl.zst");
        let plain = dir.join("rollout-2026-12-12T00-01-00-p.jsonl");
        write_compressed_codex_rollout(&compressed, "sid", "压缩提问", "压缩回答");
        std::fs::write(
            &plain,
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"sid\",\"cwd\":\"/ws\"",
        )
        .unwrap();

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "codex", "sid", &compressed);
        let error = delete_session_blocking(&db, "codex", "sid").unwrap_err();
        assert!(error.contains("rollout-2026-12-12T00-01-00-p"), "{error}");
        assert!(
            compressed.exists(),
            "the only readable copy must survive a failed delete"
        );

        crate::history::scanner::scan_with(&db, || {}).unwrap();
        let page = load_session_page_blocking(&db, "codex", "sid", None, None, true)
            .expect("the readable compressed copy must still open after a failed delete");
        let texts: Vec<&str> = page.messages.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(page.messages.len(), 2, "messages: {texts:?}");
        assert!(texts.contains(&"压缩回答"), "messages: {texts:?}");
    }

    /// 评审复现（第 4 轮 · 方向二）：压缩原件是唯一可读正文，同名 0 字节明文删不掉
    /// （模拟被锁定）。删除必须报错，而压缩原件不能被先删掉；恢复后仍能读出两条消息。
    #[test]
    fn a_codex_delete_failure_keeps_the_compressed_copy_when_plaintext_cannot_be_removed() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let dir = scratch.0.join(".codex/sessions/2026/12/12");
        std::fs::create_dir_all(&dir).unwrap();
        let compressed = dir.join("rollout-2026-12-12T00-01-01-q.jsonl.zst");
        let plain = dir.join("rollout-2026-12-12T00-01-01-q.jsonl");
        write_compressed_codex_rollout(&compressed, "sid", "压缩提问", "压缩回答");
        std::fs::write(&plain, "").unwrap();
        fail_next_removal(&plain);

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "codex", "sid", &compressed);
        let error = delete_session_blocking(&db, "codex", "sid").unwrap_err();
        assert!(error.contains("rollout-2026-12-12T00-01-01-q"), "{error}");
        assert!(
            compressed.exists(),
            "the only readable copy must survive a failed delete"
        );
        assert!(plain.exists(), "the failed plaintext copy keeps its name");

        crate::history::scanner::scan_with(&db, || {}).unwrap();
        let page = load_session_page_blocking(&db, "codex", "sid", None, None, true)
            .expect("the readable compressed copy must still open after a failed delete");
        let texts: Vec<&str> = page.messages.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(page.messages.len(), 2, "messages: {texts:?}");
        assert!(texts.contains(&"压缩回答"), "messages: {texts:?}");
    }

    /// 评审复现（第 4 轮 · 恢复原名）：认领把 A 改成临时名后，空出的原路径被另一条
    /// 会话 B 写入。恢复 A 不能用覆盖式 rename 把 B 顶掉；两份都要保留，错误里要
    /// 写明 A 还在哪里。
    #[test]
    fn restoring_a_claimed_codex_rollout_never_overwrites_another_session() {
        let scratch = Scratch::new();
        let dir = scratch.0.join(".codex/sessions/2026/12/12");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rollout-2026-12-12T00-01-02-r.jsonl.zst");
        write_compressed_codex_rollout(&path, "a", "A 提问", "A-answer");
        let claimed = claim_codex_target(&path, "a", &[]).unwrap();
        assert!(!path.exists());
        write_compressed_codex_rollout(&path, "b", "B 提问", "B-answer");

        let message = restore_codex_target(&claimed, &path, "删除失败（测试注入）");
        assert_eq!(
            super::super::discovery::codex_rollout_owner(&path)
                .unwrap()
                .as_deref(),
            Some("b"),
            "B must not be overwritten: {message}"
        );
        assert_eq!(
            super::super::discovery::codex_rollout_owner(&claimed)
                .unwrap()
                .as_deref(),
            Some("a"),
            "A must stay recoverable: {message}"
        );
        let claimed_name = claimed.file_name().unwrap().to_string_lossy().to_string();
        assert!(
            message.contains(&claimed_name),
            "the error must record the recoverable location: {message}"
        );
    }

    /// 评审复现（第 4 轮 · 临时改名后中断）：压缩 A 被认领改名后进程停下，重开库并
    /// 重扫。数据库行是清理残留的唯一线索，不能清掉；重试删除要认领并带走这个隐藏
    /// 的待删除文件，不能报成功却还能从隐藏文件解压出全文。
    #[test]
    fn scan_keeps_a_codex_row_whose_only_remnant_is_a_pending_delete() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let dir = scratch.0.join(".codex/sessions/2026/12/12");
        std::fs::create_dir_all(&dir).unwrap();
        let compressed = dir.join("rollout-2026-12-12T00-01-03-t.jsonl.zst");
        write_compressed_codex_rollout(&compressed, "sid", "提问", "回答");
        let db_path = scratch.0.join("app.db");
        {
            let db = crate::db::Db::open_at(&db_path).unwrap();
            register_history_source(&db, "codex", "sid", &compressed);
        }
        let pending = claim_codex_target(&compressed, "sid", &[]).unwrap();
        assert!(!compressed.exists() && pending.exists());

        let db = crate::db::Db::open_at(&db_path).unwrap();
        crate::history::scanner::scan_with(&db, || {}).unwrap();
        let rows: i64 = db
            .0
            .lock()
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE engine='codex' AND session_id='sid'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 1, "the row is the recovery clue for the pending file");

        delete_session_blocking(&db, "codex", "sid").unwrap();
        assert!(
            !pending.exists(),
            "retrying the delete must remove the pending file"
        );
        let rows: i64 = db
            .0
            .lock()
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE engine='codex' AND session_id='sid'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 0);
    }

    /// 临时改名后的残留删不掉（模拟被锁定）时，重试必须报错并保留数据库行；
    /// 解锁后重试才报成功，且隐藏文件确实消失。
    #[test]
    fn retrying_a_codex_delete_fails_while_a_pending_copy_cannot_be_removed() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let dir = scratch.0.join(".codex/sessions/2026/12/12");
        std::fs::create_dir_all(&dir).unwrap();
        let compressed = dir.join("rollout-2026-12-12T00-01-04-u.jsonl.zst");
        write_compressed_codex_rollout(&compressed, "sid", "提问", "回答");
        let db_path = scratch.0.join("app.db");
        {
            let db = crate::db::Db::open_at(&db_path).unwrap();
            register_history_source(&db, "codex", "sid", &compressed);
        }
        let pending = claim_codex_target(&compressed, "sid", &[]).unwrap();

        let db = crate::db::Db::open_at(&db_path).unwrap();
        crate::history::scanner::scan_with(&db, || {}).unwrap();
        fail_next_removal(&pending);
        let error = delete_session_blocking(&db, "codex", "sid").unwrap_err();
        assert!(error.contains("rollout-2026-12-12T00-01-04-u"), "{error}");
        assert!(pending.exists(), "the failed pending copy keeps its name");
        let rows: i64 = db
            .0
            .lock()
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE engine='codex' AND session_id='sid'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 1);

        delete_session_blocking(&db, "codex", "sid").unwrap();
        assert!(!pending.exists());
        let rows: i64 = db
            .0
            .lock()
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE engine='codex' AND session_id='sid'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 0);
    }

    fn codex_row_count(db: &crate::db::Db, session_id: &str) -> i64 {
        db.0.lock()
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE engine='codex' AND session_id=?1",
                [session_id],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// 错误文本里是否点了这个目录。
    ///
    /// `read_dir` 拼出来的路径用原生分隔符，测试里 `join(".codex/sessions/...")` 会留下
    /// 混合分隔符；两边先归一化再比，免得断言跟着平台跑。
    fn mentions_dir(error: &str, dir: &Path) -> bool {
        error
            .replace('\\', "/")
            .contains(&dir.display().to_string().replace('\\', "/"))
    }

    /// 目录里还剩多少个本应用待删名（`.…deleting-<uuid>`）的文件。
    fn deleting_leftovers(dir: &Path) -> Vec<String> {
        let mut out: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().to_string();
                super::super::discovery::pending_delete_original_name(&name).map(|_| ())?;
                Some(name)
            })
            .collect();
        out.sort();
        out
    }

    /// 评审复现（第 5 轮 · 问题 1）：压缩原件是唯一可读正文，同名明文只写了一行
    /// **完整**的 `session_meta`（id / cwd 都对，后面没有消息）。这种明文能确认归属，
    /// 却没有正文；按格式排序时它排在最后、压缩原件先被删，失败回滚时已经没有正文
    /// 可救（评审实测：delete rejected=true 而 compressed_exists=false）。
    #[test]
    fn a_failed_codex_delete_keeps_the_body_when_the_plaintext_is_header_only() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let dir = scratch.0.join(".codex/sessions/2026/12/13");
        std::fs::create_dir_all(&dir).unwrap();
        let compressed = dir.join("rollout-2026-12-13T00-00-00-h.jsonl.zst");
        let plain = dir.join("rollout-2026-12-13T00-00-00-h.jsonl");
        write_compressed_codex_rollout(&compressed, "sid", "压缩提问", "压缩回答");
        std::fs::write(
            &plain,
            format!(
                "{}\n",
                serde_json::json!({"type":"session_meta","payload":{"id":"sid","cwd":"/ws"}})
            ),
        )
        .unwrap();
        assert_eq!(
            super::super::discovery::codex_rollout_head(&plain)
                .unwrap()
                .body,
            super::super::discovery::RolloutBody::Empty,
            "a header-only plaintext has no readable body"
        );
        assert_eq!(
            super::super::discovery::codex_rollout_head(&compressed)
                .unwrap()
                .body,
            super::super::discovery::RolloutBody::Body
        );

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "codex", "sid", &compressed);
        fail_next_removal(&plain);
        let error = delete_session_blocking(&db, "codex", "sid").unwrap_err();
        assert!(error.contains("rollout-2026-12-13T00-00-00-h"), "{error}");
        assert!(
            compressed.exists(),
            "the only readable body must survive a failed delete"
        );
        assert!(plain.exists(), "the failed plaintext copy keeps its name");
        assert_eq!(codex_row_count(&db, "sid"), 1, "a failed delete keeps the row");

        // 打开与重扫建索引：仍然是压缩副本的两条，不能被 0 条的空结果覆盖。
        crate::history::scanner::scan_with(&db, || {}).unwrap();
        let page = load_session_page_blocking(&db, "codex", "sid", None, None, false).unwrap();
        let texts: Vec<&str> = page.messages.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(page.messages.len(), 2, "messages: {texts:?}");
        assert!(texts.contains(&"压缩回答"), "messages: {texts:?}");

        // 重试（注入已用掉）把两份都清掉。
        delete_session_blocking(&db, "codex", "sid").unwrap();
        assert!(!plain.exists() && !compressed.exists());
        assert_eq!(codex_row_count(&db, "sid"), 0);
    }

    /// 评审复现（第 5 轮 · 问题 2）：重试删除**又**停在改名之后，会留下双层临时名
    /// `..原名.deleting-<u1>.deleting-<u2>`。旧解析只剥一层，本目录与全局查找都返回
    /// 0 份，重试报成功却还能从隐藏文件解出全文（评审实测）。有索引行时靠本目录
    /// 找回。
    #[test]
    fn retrying_a_codex_delete_handles_a_double_layered_pending_name() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let dir = scratch.0.join(".codex/sessions/2026/12/13");
        std::fs::create_dir_all(&dir).unwrap();
        let compressed = dir.join("rollout-2026-12-13T00-01-00-d.jsonl.zst");
        write_compressed_codex_rollout(&compressed, "sid", "提问", "回答");
        let db_path = scratch.0.join("app.db");
        {
            let db = crate::db::Db::open_at(&db_path).unwrap();
            register_history_source(&db, "codex", "sid", &compressed);
        }
        // 第一次中断：单层待删名。旧版本的第二次认领又加了一层。
        let pending = claim_codex_target(&compressed, "sid", &[]).unwrap();
        let doubled = pending.with_file_name(format!(
            ".{}.deleting-{}",
            pending.file_name().unwrap().to_string_lossy(),
            uuid::Uuid::new_v4()
        ));
        std::fs::rename(&pending, &doubled).unwrap();
        assert_eq!(
            codex_pending_delete_files(&compressed).unwrap(),
            vec![doubled.clone()],
            "本目录查找必须认得双层临时名"
        );
        assert_eq!(
            super::super::discovery::codex_pending_rollout_paths().unwrap(),
            vec![compressed.clone()],
            "全局查找必须认得双层临时名"
        );

        let db = crate::db::Db::open_at(&db_path).unwrap();
        crate::history::scanner::scan_with(&db, || {}).unwrap();
        assert_eq!(codex_row_count(&db, "sid"), 1, "the row is the recovery clue");

        delete_session_blocking(&db, "codex", "sid").unwrap();
        assert!(
            deleting_leftovers(&dir).is_empty(),
            "the double-layered pending file must be gone: {:?}",
            deleting_leftovers(&dir)
        );
        assert_eq!(codex_row_count(&db, "sid"), 0);
    }

    /// 同一条双层待删文件，**没有索引行**时（旧版本重扫已经把行清掉）：只能靠全局
    /// 查找找回，重试删除不能报成功把正文留在隐藏文件里。
    #[test]
    fn a_codex_delete_without_an_index_row_finds_a_double_layered_pending_name() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let dir = scratch.0.join(".codex/sessions/2026/12/13");
        std::fs::create_dir_all(&dir).unwrap();
        let compressed = dir.join("rollout-2026-12-13T00-01-01-e.jsonl.zst");
        write_compressed_codex_rollout(&compressed, "sid", "提问", "回答");
        let pending = claim_codex_target(&compressed, "sid", &[]).unwrap();
        let doubled = pending.with_file_name(format!(
            ".{}.deleting-{}",
            pending.file_name().unwrap().to_string_lossy(),
            uuid::Uuid::new_v4()
        ));
        std::fs::rename(&pending, &doubled).unwrap();

        // 库里没有任何行（只剩磁盘上的待删文件）。
        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        delete_session_blocking(&db, "codex", "sid").unwrap();
        assert!(
            deleting_leftovers(&dir).is_empty(),
            "the double-layered pending file must be gone: {:?}",
            deleting_leftovers(&dir)
        );
    }

    /// 评审复现（第 5 轮 · 问题 3）：临时父目录禁止列目录（Unix 上 `0311`：能按已知
    /// 路径访问、不列目录）时 `read_dir` 返回 PermissionDenied。删除必须报错并保留
    /// 数据库行——旧实现报 `Ok(())` 再清行，恢复权限后待删文件还在、全文可读。
    #[test]
    fn retrying_a_codex_delete_fails_when_the_pending_directory_cannot_be_listed() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let dir = scratch.0.join(".codex/sessions/2026/12/13");
        std::fs::create_dir_all(&dir).unwrap();
        let compressed = dir.join("rollout-2026-12-13T00-02-00-v.jsonl.zst");
        write_compressed_codex_rollout(&compressed, "sid", "提问", "回答");
        let db_path = scratch.0.join("app.db");
        {
            let db = crate::db::Db::open_at(&db_path).unwrap();
            register_history_source(&db, "codex", "sid", &compressed);
        }
        let pending = claim_codex_target(&compressed, "sid", &[]).unwrap();
        let db = crate::db::Db::open_at(&db_path).unwrap();
        crate::history::scanner::scan_with(&db, || {}).unwrap();
        assert_eq!(codex_row_count(&db, "sid"), 1);

        super::super::discovery::fail_read_dir(&dir);
        let error = delete_session_blocking(&db, "codex", "sid").unwrap_err();
        assert!(mentions_dir(&error, &dir), "{error}");
        assert!(pending.exists(), "the pending file must be kept");
        assert_eq!(
            codex_row_count(&db, "sid"),
            1,
            "an unverifiable delete must keep the row"
        );

        super::super::discovery::resume_read_dir(&dir);
        delete_session_blocking(&db, "codex", "sid").unwrap();
        assert!(!pending.exists());
        assert_eq!(codex_row_count(&db, "sid"), 0);
    }

    /// 同上，但用真实的文件系统权限（Unix 的 `0311` 目录）复现评审的实测环境。
    #[cfg(unix)]
    #[test]
    fn retrying_a_codex_delete_fails_while_the_pending_directory_is_not_listable() {
        use std::os::unix::fs::PermissionsExt as _;
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let dir = scratch.0.join(".codex/sessions/2026/12/13");
        std::fs::create_dir_all(&dir).unwrap();
        let compressed = dir.join("rollout-2026-12-13T00-02-01-w.jsonl.zst");
        write_compressed_codex_rollout(&compressed, "sid", "提问", "回答");
        let db_path = scratch.0.join("app.db");
        {
            let db = crate::db::Db::open_at(&db_path).unwrap();
            register_history_source(&db, "codex", "sid", &compressed);
        }
        let pending = claim_codex_target(&compressed, "sid", &[]).unwrap();
        let db = crate::db::Db::open_at(&db_path).unwrap();
        crate::history::scanner::scan_with(&db, || {}).unwrap();

        let saved = std::fs::metadata(&dir).unwrap().permissions();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o311)).unwrap();
        if std::fs::read_dir(&dir).is_ok() {
            // root 之类不受权限约束的环境：这条前提造不出来，跳过。
            std::fs::set_permissions(&dir, saved).unwrap();
            return;
        }

        let error = delete_session_blocking(&db, "codex", "sid").unwrap_err();
        assert!(mentions_dir(&error, &dir), "{error}");
        assert_eq!(codex_row_count(&db, "sid"), 1);

        std::fs::set_permissions(&dir, saved).unwrap();
        delete_session_blocking(&db, "codex", "sid").unwrap();
        assert!(!pending.exists());
        assert_eq!(codex_row_count(&db, "sid"), 0);
    }

    /// 评审复现（第 5 轮 · 问题 4a）：扫描后把压缩 A 从 `sessions` 移到
    /// `archived_sessions`，不重扫就删除。只处理登记的目录会报成功，下一次扫描 A
    /// 又出现（评审实测）。原路径失效时要按会话 id 重新定位。
    #[test]
    fn deleting_a_codex_session_finds_it_after_the_move_to_archived_sessions() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let live = scratch.0.join(".codex/sessions/2026/12/13");
        let archived = scratch.0.join(".codex/archived_sessions/2026/12/13");
        std::fs::create_dir_all(&live).unwrap();
        let original = live.join("rollout-2026-12-13T00-03-00-m.jsonl.zst");
        write_compressed_codex_rollout(&original, "sid", "提问", "回答");
        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "codex", "sid", &original);

        std::fs::create_dir_all(&archived).unwrap();
        let moved = archived.join(original.file_name().unwrap());
        std::fs::rename(&original, &moved).unwrap();

        delete_session_blocking(&db, "codex", "sid").unwrap();
        assert!(!moved.exists(), "the moved copy must be deleted too");

        crate::history::scanner::scan_with(&db, || {}).unwrap();
        assert_eq!(codex_row_count(&db, "sid"), 0, "the session must not come back");
    }

    /// 评审复现（第 5 轮 · 问题 4b）：旧目录留着 A 的单层待删文件，归档目录放回同
    /// ID 的正常副本并重扫。删除只清归档目录那份时，旧目录的隐藏文件仍能解出全文
    /// （评审实测）。登记目录之外的待删文件按归属一并清掉，别人的要保留。
    #[test]
    fn deleting_a_codex_session_also_removes_a_pending_copy_left_in_the_old_directory() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let live = scratch.0.join(".codex/sessions/2026/12/13");
        let archived = scratch.0.join(".codex/archived_sessions/2026/12/13");
        std::fs::create_dir_all(&live).unwrap();
        std::fs::create_dir_all(&archived).unwrap();
        let stale = live.join("rollout-2026-12-13T00-04-00-n.jsonl.zst");
        write_compressed_codex_rollout(&stale, "sid", "提问", "回答");
        // “认领后中断”：旧目录只剩待删名。
        let pending = claim_codex_target(&stale, "sid", &[]).unwrap();
        // 别人的待删文件：名字不同、归属不同，必须保留。
        let other = live.join("rollout-2026-12-13T00-04-01-o.jsonl.zst");
        write_compressed_codex_rollout(&other, "other", "别人的提问", "别人的回答");
        let other_pending = claim_codex_target(&other, "other", &[]).unwrap();
        // 归档目录里放回同 ID 的正常副本，登记的是它。
        let current = archived.join(stale.file_name().unwrap());
        write_compressed_codex_rollout(&current, "sid", "提问", "回答");

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "codex", "sid", &current);
        delete_session_blocking(&db, "codex", "sid").unwrap();

        assert!(!current.exists(), "the registered copy must be deleted");
        assert!(
            !pending.exists(),
            "the pending copy left in the old directory must be gone too"
        );
        assert!(
            other_pending.exists(),
            "another session's pending copy must be kept"
        );
    }

    /// 细节项：本应用给 rollout 写的私有附属文件（图像改写前的原始字节
    /// `.ccgui-originals-<id>`）没有 `session_meta`，归属判断读它只会得到“无法
    /// 确认”。它们与 `.ccgui-backup` 一样按名字删，否则存过图像后备的会话就再也
    /// 删不掉。
    #[test]
    fn deleting_a_codex_session_removes_its_image_original_sidecar() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let dir = scratch.0.join(".codex/sessions/2026/12/13");
        std::fs::create_dir_all(&dir).unwrap();
        let compressed = dir.join("rollout-2026-12-13T00-06-00-c.jsonl.zst");
        write_compressed_codex_rollout(&compressed, "sid", "提问", "回答");
        let sidecar = dir.join(format!(
            "rollout-2026-12-13T00-06-00-c.jsonl.zst.ccgui-originals-{}",
            "a1b2c3"
        ));
        std::fs::write(&sidecar, b"\x89PNG original bytes").unwrap();

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "codex", "sid", &compressed);
        delete_session_blocking(&db, "codex", "sid").unwrap();

        assert!(!compressed.exists());
        assert!(!sidecar.exists(), "the image original sidecar must go too");
        assert_eq!(codex_row_count(&db, "sid"), 0);
    }

    /// 细节项（评审实测）：A 有一个 0 字节的待删文件时，删除 B 不能把它当成“B 的”
    /// 顺手带走——0 字节没有内容可归属，不能当作匹配任意会话的依据。
    #[test]
    fn deleting_a_codex_session_keeps_an_empty_pending_file_of_another_session() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let dir = scratch.0.join(".codex/sessions/2026/12/13");
        std::fs::create_dir_all(&dir).unwrap();
        let empty = dir.join(format!(
            ".rollout-2026-12-13T00-05-00-a.jsonl.zst.deleting-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&empty, "").unwrap();
        let own = dir.join("rollout-2026-12-13T00-05-01-b.jsonl.zst");
        write_compressed_codex_rollout(&own, "b", "B 提问", "B 回答");

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "codex", "b", &own);
        delete_session_blocking(&db, "codex", "b").unwrap();

        assert!(!own.exists(), "B's own copy must be deleted");
        assert!(
            empty.exists(),
            "another session's empty pending file must be kept"
        );
    }

    /// 副本打不开（这里是同名目录占位：既打不开也删不掉）时，归属无法确认。
    /// 必须报错并**保留数据库行**，不能删了一部分再报成功（报者实测：
    /// `symlink_metadata` 返回 PermissionDenied 时仍返回 Ok 并清掉了行）。
    #[test]
    fn deleting_a_codex_session_fails_when_a_copy_cannot_be_inspected() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let dir = scratch.0.join(".codex/sessions/2026/12/12");
        std::fs::create_dir_all(&dir).unwrap();
        let plain = dir.join("rollout-2026-12-12T00-00-02-z.jsonl");
        let blocked = dir.join("rollout-2026-12-12T00-00-02-z.jsonl.zst");
        write_codex_rollout(&plain, "sid", "提问", "回答");
        std::fs::create_dir_all(&blocked).unwrap();

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "codex", "sid", &plain);
        let error = delete_session_blocking(&db, "codex", "sid").unwrap_err();
        assert!(error.contains("rollout-2026-12-12T00-00-02-z"), "{error}");

        assert!(plain.exists(), "nothing may be deleted before ownership is known");
        assert!(blocked.is_dir());
        let rows: i64 = db
            .0
            .lock()
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE engine='codex' AND session_id='sid'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 1, "the row must survive a failed delete");
    }

    /// 评审复现（第 6 轮 · 问题 1）：同主名的压缩 A 与明文 B 是**两条**会话
    /// （`session_meta.payload.id` 不同，文件名里的 UUID 对应 B）。删除 A 不能连带
    /// 删掉 B 的图像原始字节附属文件 `.ccgui-originals-*`——它们没有 `session_meta`。
    ///
    /// 第 7 轮把归属判据收紧了：旧格式备份只有随机后缀，名字上挂的那个原件与同
    /// stem 的副本一旦分属两条会话，这个 stem 就被复用过，再凭“现在是谁的”去删只
    /// 会删错人（评审实测：B 压缩后 A 占了 B 的旧明文名，删 A 把 B 的原图删空）。
    /// 所以旧备份只在整组副本都指向同一条会话时才删；新格式把会话 ID 写进了名字
    /// （`.sid-<id>`），不受路径复用影响。
    #[test]
    fn deleting_a_codex_session_keeps_an_ambiguous_legacy_image_originals_sidecar() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let dir = scratch.0.join(".codex/sessions/2026/12/13");
        std::fs::create_dir_all(&dir).unwrap();
        let stem = "rollout-2026-12-13T00-07-00-c";
        let compressed = dir.join(format!("{stem}.jsonl.zst"));
        let plain = dir.join(format!("{stem}.jsonl"));
        write_compressed_codex_rollout(&compressed, "sid", "A 提问", "A 回答");
        write_codex_rollout(&plain, "other", "B 提问", "B 回答");
        let own_sidecar = dir.join(format!("{stem}.jsonl.zst.ccgui-originals-own"));
        let recorded_sidecar = dir.join(format!(
            "{stem}.jsonl.zst.ccgui-originals-{}.sid-sid",
            uuid::Uuid::new_v4().simple()
        ));
        let foreign_sidecar = dir.join(format!("{stem}.jsonl.ccgui-originals-other"));
        std::fs::write(&own_sidecar, b"\x89PNG A original").unwrap();
        std::fs::write(&recorded_sidecar, b"\x89PNG A original").unwrap();
        std::fs::write(&foreign_sidecar, b"\x89PNG B original").unwrap();

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "codex", "sid", &compressed);
        delete_session_blocking(&db, "codex", "sid").unwrap();

        assert!(!compressed.exists(), "A's rollout must go");
        assert!(
            !recorded_sidecar.exists(),
            "a sidecar recording this session must go with it"
        );
        assert!(
            own_sidecar.exists(),
            "a legacy sidecar sharing its stem with another session is ambiguous: keep it"
        );
        assert!(plain.exists(), "B's rollout must be kept");
        assert!(
            foreign_sidecar.exists(),
            "B's image originals must be kept: they hang on B's filename"
        );
        assert_eq!(codex_row_count(&db, "sid"), 0);
    }

    /// 创建一个目录链接（Unix 符号链接 / Windows 符号链接或 junction）。
    ///
    /// Windows 上建符号链接要开发者模式，但普通用户也能建 junction（`mklink /J`），
    /// 两者都是重解析点——删除都不得跟进去。建不了就跳过这条用例（不当成通过）。
    fn link_directory(target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_dir(target, link).is_ok()
                || std::process::Command::new("cmd")
                    .arg("/C")
                    .arg("mklink")
                    .arg("/J")
                    .arg(link)
                    .arg(target)
                    .output()
                    .map(|output| output.status.success() && link.exists())
                    .unwrap_or(false)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (target, link);
            false
        }
    }

    /// 评审复现（第 7 轮 · 问题 1）：删一条普通明文会话，不能沿目录链接把外部备份删掉。
    ///
    /// 外部备份目录挂在 `archived_sessions` 下的一条链接上。扫描/删除若跟着链接走，
    /// 同名同 ID 的副本就会被当成“这条会话的另一份”一起删（评审实测：原件和外部
    /// 副本都消失）。链接目录（包括 Windows junction）一律不展开、不删。
    #[test]
    fn deleting_a_codex_session_keeps_an_external_copy_behind_a_directory_link() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let dir = scratch.0.join(".codex/sessions/2026/12/13");
        let archived = scratch.0.join(".codex/archived_sessions");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&archived).unwrap();
        let name = "rollout-2026-12-13T00-09-00-l.jsonl";
        let registered = dir.join(name);
        write_codex_rollout(&registered, "sid", "提问", "回答");
        // Codex home 之外的备份目录，通过 archived_sessions 下的一条链接可见。
        let backup_dir = scratch.0.join("external-backup");
        std::fs::create_dir_all(&backup_dir).unwrap();
        let backup = backup_dir.join(name);
        write_codex_rollout(&backup, "sid", "提问", "回答");
        if !link_directory(&backup_dir, &archived.join("backup-link")) {
            eprintln!("skipping: this machine cannot create a directory link");
            return;
        }

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "codex", "sid", &registered);
        delete_session_blocking(&db, "codex", "sid").unwrap();

        assert!(!registered.exists(), "the registered copy must be deleted");
        assert!(
            backup.exists(),
            "an external backup behind a directory link must survive the delete"
        );
        assert_eq!(
            super::super::discovery::codex_rollout_owner(&backup)
                .unwrap()
                .as_deref(),
            Some("sid")
        );
    }

    /// 首条提问带图时，整行会超出文件头预算。
    fn write_codex_rollout_with_a_large_first_image(path: &Path, session_id: &str, reply: &str) {
        use base64::Engine as _;
        // 4,590,000 字符的图片载荷：整行远超文件头 4MiB 预算（评审用 4,595,135 字节）。
        let payload = base64::engine::general_purpose::STANDARD.encode(vec![0u8; 3_442_500]);
        let lines = [
            serde_json::json!({"type":"session_meta","payload":{"id":session_id,"cwd":"/ws"}})
                .to_string(),
            serde_json::json!({"type":"response_item","payload":{"type":"message",
                "role":"user","content":[
                    {"type":"input_text","text":"这张图看下"},
                    {"type":"input_image","image_url":format!("data:image/png;base64,{payload}")}]}})
            .to_string(),
            serde_json::json!({"type":"response_item","payload":{"type":"message",
                "role":"assistant","content":[{"type":"output_text","text":reply}]}})
            .to_string(),
        ];
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, format!("{}\n", lines.join("\n"))).unwrap();
    }

    /// 评审复现（第 7 轮 · 问题 2）：首条提问带大图时，文件头预算把唯一正文截断，
    /// 只有文件头的压缩副本却顶上来。
    ///
    /// “读到 EOF 且没有正文”与“预算用完了还判不出来”必须分开；后者要继续流式读到
    /// 第一条可展示消息或 EOF。判到正文后，打开/扫描/搜索（都走同一条归属与正文判定）
    /// 仍要读得到；让移除空副本失败时，唯一正文也不能先被删。
    #[test]
    fn a_large_first_image_does_not_let_an_empty_compressed_copy_hide_the_body() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let dir = scratch.0.join(".codex/sessions/2026/12/13");
        std::fs::create_dir_all(&dir).unwrap();
        let plain = dir.join("rollout-2026-12-13T00-10-00-g.jsonl");
        let packed = dir.join("rollout-2026-12-13T00-10-00-g.jsonl.zst");
        write_codex_rollout_with_a_large_first_image(&plain, "sid", "大图后续回答");

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "codex", "sid", &plain);
        let page = load_session_page_blocking(&db, "codex", "sid", None, None, true).unwrap();
        assert_eq!(
            page.messages.len(),
            2,
            "a lone big-image plaintext must open"
        );

        // 同名同 ID 的压缩副本只有文件头与一条状态事件：没有正文。
        write_compressed_codex_rollout_with_a_status_event(&packed, "sid");
        let page = load_session_page_blocking(&db, "codex", "sid", None, None, true).unwrap();
        assert_eq!(
            page.messages.len(),
            2,
            "an empty compressed copy must not hide the plaintext body"
        );
        assert!(page.messages.iter().any(|m| m.text == "大图后续回答"));

        // 扫描与搜索：判定一致，正文要进索引。
        register_ws(&db);
        crate::history::scanner::scan_with(&db, || {}).unwrap();
        super::super::search::index_pending(&db).unwrap();
        let hits = super::super::search::search(&db, "大图后续回答", None, None)
            .unwrap()
            .hits;
        assert_eq!(hits.len(), 1, "hits: {}", hits.len());

        // 移除空压缩副本失败：删除报错，唯一正文仍可打开。
        fail_next_removal(&packed);
        let error = delete_session_blocking(&db, "codex", "sid").unwrap_err();
        assert!(error.contains("rollout-2026-12-13T00-10-00-g"), "{error}");
        assert!(
            plain.exists(),
            "a failed delete must not take the only body with it"
        );
        assert_eq!(
            codex_row_count(&db, "sid"),
            1,
            "the row must survive a failed delete"
        );
        let page = load_session_page_blocking(&db, "codex", "sid", None, None, true)
            .expect("the only body must still open after a failed delete");
        assert_eq!(page.messages.len(), 2);
    }

    /// 评审复现（第 7 轮 · 问题 3）：B 压缩后，A 占用了 B 原来的明文文件名。
    ///
    /// 图像原图备份是跟着**文件名**的附属文件，没有 `session_meta`。只凭“这个名字现在
    /// 属于谁”判归属，删除 A 会把 B 的 3 张原图一起删掉（评审实测）。
    #[test]
    fn deleting_a_session_keeps_image_originals_of_the_name_it_reuses() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let dir = scratch.0.join(".codex/sessions/2026/12/13");
        std::fs::create_dir_all(&dir).unwrap();
        let stem = "rollout-2026-12-13T00-11-00-b";
        let old_plain_name = dir.join(format!("{stem}.jsonl"));
        write_codex_rollout(&old_plain_name, "b", "B 提问", "B 回答");
        // 旧格式（只有随机后缀）与新格式（名字里记会话 ID）各一份。
        let legacy_sidecar = dir.join(format!(
            "{stem}.jsonl.ccgui-originals-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let recorded_sidecar = dir.join(format!(
            "{stem}.jsonl.ccgui-originals-{}.sid-b",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::write(&legacy_sidecar, b"\x89PNG B original 1").unwrap();
        std::fs::write(&recorded_sidecar, b"\x89PNG B original 2").unwrap();

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_ws(&db);
        crate::history::scanner::scan_with(&db, || {}).unwrap();

        // B 被压成同主名的压缩版，明文移除；A 占用了 B 原来的明文路径。
        let packed = dir.join(format!("{stem}.jsonl.zst"));
        write_compressed_codex_rollout(&packed, "b", "B 提问", "B 回答");
        std::fs::remove_file(&old_plain_name).unwrap();
        write_codex_rollout(&old_plain_name, "a", "A 提问", "A 回答");
        crate::history::scanner::scan_with(&db, || {}).unwrap();
        assert_eq!(codex_row_count(&db, "a"), 1);
        assert_eq!(codex_row_count(&db, "b"), 1);

        delete_session_blocking(&db, "codex", "a").unwrap();
        assert!(!old_plain_name.exists(), "A's copy must be gone");
        assert!(packed.exists(), "B's compressed copy must be kept");
        assert!(
            legacy_sidecar.exists(),
            "a legacy sidecar of the reused name must be kept"
        );
        assert!(
            recorded_sidecar.exists(),
            "a sidecar recording B must be kept when deleting A"
        );

        // 删除 B 本身时，记着 B 的备份跟着走。
        delete_session_blocking(&db, "codex", "b").unwrap();
        assert!(!packed.exists());
        assert!(
            !recorded_sidecar.exists(),
            "B's recorded originals must be deleted with B"
        );
    }

    /// 评审复现（第 7 轮 · 问题 4）：同一会话有不同版本文件时，删除只删了明文。
    ///
    /// `rollout-<t1>-<id>.jsonl.zst` 与 `rollout-<t2>-<id>_<ver>.jsonl` 是同一段对话，
    /// 主名不同。只按主名收集候选会漏掉旧版本，删除报成功、重扫旧压缩版又把会话
    /// 加回来（评审实测：重扫后仍能读出 2 条消息）。
    #[test]
    fn deleting_a_codex_session_removes_its_other_version_file() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let dir = scratch.0.join(".codex/sessions/2026/12/13");
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("rollout-2026-12-13T00-12-00-sid.jsonl.zst");
        write_compressed_codex_rollout(&old, "sid", "提问", "回答");

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_ws(&db);
        crate::history::scanner::scan_with(&db, || {}).unwrap();
        let new = dir.join("rollout-2026-12-13T00-13-00-sid_7.jsonl");
        write_codex_rollout(&new, "sid", "提问", "回答");
        crate::history::scanner::scan_with(&db, || {}).unwrap();
        assert_eq!(codex_row_count(&db, "sid"), 1);

        delete_session_blocking(&db, "codex", "sid").unwrap();
        assert!(!new.exists(), "the registered copy must be gone");
        assert!(
            !old.exists(),
            "the other version of the same session must be gone too"
        );

        crate::history::scanner::scan_with(&db, || {}).unwrap();
        assert_eq!(
            codex_row_count(&db, "sid"),
            0,
            "a deleted session must not come back after a rescan"
        );
    }

    /// 评审复现（第 6 轮 · 问题 2）：明文只写了一行完整 `session_meta` 加一条任务
    /// 开始事件（`event_msg/task_started`），没有任何问答。把这种原始行当正文会让它
    /// 盖住压缩正文：打开 0 条、重扫后仍 0 条。判据必须走正式消息解析。
    #[test]
    fn opening_a_codex_session_ignores_a_plaintext_that_has_no_messages() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let dir = scratch.0.join(".codex/sessions/2026/12/13");
        std::fs::create_dir_all(&dir).unwrap();
        let compressed = dir.join("rollout-2026-12-13T00-08-00-s.jsonl.zst");
        let plain = dir.join("rollout-2026-12-13T00-08-00-s.jsonl");
        write_compressed_codex_rollout(&compressed, "sid", "压缩里的提问", "压缩里的回答");
        write_codex_rollout_with_a_status_event(&plain, "sid");

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "codex", "sid", &compressed);
        let page = load_session_page_blocking(&db, "codex", "sid", None, None, false).unwrap();
        assert_eq!(
            page.messages.len(),
            2,
            "messages: {:?}",
            page.messages.iter().map(|m| m.text.as_str()).collect::<Vec<_>>()
        );

        register_ws(&db);
        crate::history::scanner::scan_with(&db, || {}).unwrap();
        let count: i64 = db
            .0
            .lock()
            .query_row(
                "SELECT message_count FROM sessions WHERE engine='codex' AND session_id='sid'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 2, "the scan must index the copy that has messages");
        let page = load_session_page_blocking(&db, "codex", "sid", None, None, false).unwrap();
        assert_eq!(page.messages.len(), 2);
    }

    /// 评审复现（第 6 轮 · 问题 2 的后半）：让移除**没有消息的明文**失败时，唯一
    /// 可读的压缩正文必须还在；重试才把两份都清掉。
    #[test]
    fn a_failed_codex_delete_keeps_the_body_when_the_plaintext_has_only_a_status_event() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let dir = scratch.0.join(".codex/sessions/2026/12/13");
        std::fs::create_dir_all(&dir).unwrap();
        let compressed = dir.join("rollout-2026-12-13T00-08-01-t.jsonl.zst");
        let plain = dir.join("rollout-2026-12-13T00-08-01-t.jsonl");
        write_compressed_codex_rollout(&compressed, "sid", "压缩提问", "压缩回答");
        write_codex_rollout_with_a_status_event(&plain, "sid");

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "codex", "sid", &compressed);
        fail_next_removal(&plain);
        let error = delete_session_blocking(&db, "codex", "sid").unwrap_err();
        assert!(error.contains("rollout-2026-12-13T00-08-01-t"), "{error}");
        assert!(
            compressed.exists(),
            "the only readable body must survive a failed delete"
        );
        assert!(plain.exists());
        assert_eq!(codex_row_count(&db, "sid"), 1);

        register_ws(&db);
        crate::history::scanner::scan_with(&db, || {}).unwrap();
        let page = load_session_page_blocking(&db, "codex", "sid", None, None, false).unwrap();
        assert_eq!(page.messages.len(), 2);

        delete_session_blocking(&db, "codex", "sid").unwrap();
        assert!(!plain.exists() && !compressed.exists());
        assert_eq!(codex_row_count(&db, "sid"), 0);
    }

    /// 评审复现（第 6 轮 · 问题 3）：归档目录下另有一个**无关**子目录不可列出时，
    /// 删除要先报错，不能已经删掉原件。所有目录枚举、归属核对与可回退的改名都必须
    /// 排在不可逆删除之前。
    #[test]
    fn a_listing_error_in_an_archive_subdir_is_reported_before_removing_anything() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let archived = scratch.0.join(".codex/archived_sessions/2026/12/13");
        std::fs::create_dir_all(&archived).unwrap();
        let compressed = archived.join("rollout-2026-12-13T00-09-00-l.jsonl.zst");
        write_compressed_codex_rollout(&compressed, "sid", "提问", "回答");
        // 与这条会话无关的空子目录：只要列不出来，就说明“查不清还有没有残留”。
        let unrelated = scratch.0.join(".codex/archived_sessions/locked");
        std::fs::create_dir_all(&unrelated).unwrap();
        super::super::discovery::fail_read_dir(&unrelated);

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "codex", "sid", &compressed);
        let error = delete_session_blocking(&db, "codex", "sid").unwrap_err();
        assert!(error.contains("locked"), "{error}");
        assert!(
            compressed.exists(),
            "the only copy must survive a listing error"
        );
        assert_eq!(codex_row_count(&db, "sid"), 1);

        super::super::discovery::resume_read_dir(&unrelated);
        delete_session_blocking(&db, "codex", "sid").unwrap();
        assert!(!compressed.exists());
        assert_eq!(codex_row_count(&db, "sid"), 0);
    }

    /// 同上，用真实目录权限（评审在 macOS 上用的 `0311`）。root 环境列得出来就跳过。
    #[cfg(unix)]
    #[test]
    fn a_real_unlistable_archive_subdir_is_reported_before_removing_anything() {
        use std::os::unix::fs::PermissionsExt as _;
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let archived = scratch.0.join(".codex/archived_sessions/2026/12/13");
        std::fs::create_dir_all(&archived).unwrap();
        let compressed = archived.join("rollout-2026-12-13T00-09-01-m.jsonl.zst");
        write_compressed_codex_rollout(&compressed, "sid", "提问", "回答");
        let unrelated = scratch.0.join(".codex/archived_sessions/locked");
        std::fs::create_dir_all(&unrelated).unwrap();
        std::fs::set_permissions(&unrelated, std::fs::Permissions::from_mode(0o311)).unwrap();
        if std::fs::read_dir(&unrelated).is_ok() {
            // root 无视目录权限：这条用例在这里没有意义。
            std::fs::set_permissions(&unrelated, std::fs::Permissions::from_mode(0o755)).unwrap();
            return;
        }

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "codex", "sid", &compressed);
        let error = delete_session_blocking(&db, "codex", "sid").unwrap_err();
        assert!(error.contains("locked"), "{error}");
        assert!(
            compressed.exists(),
            "the only copy must survive a listing error"
        );

        std::fs::set_permissions(&unrelated, std::fs::Permissions::from_mode(0o755)).unwrap();
        delete_session_blocking(&db, "codex", "sid").unwrap();
        assert!(!compressed.exists());
    }

    /// 评审复现（第 6 轮 · 问题 4 第一行）：把压缩 A 移到 `archived_sessions`，原目录
    /// 换成同主名但**不同 id** 的明文 B，不重扫就删除。只看“登记位置还有没有文件”
    /// 会把 B 当成 A 还在，于是漏掉真正移动到归档目录的那一份。
    #[test]
    fn deleting_a_codex_session_finds_it_after_a_move_when_the_old_path_is_occupied() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let sessions = scratch.0.join(".codex/sessions/2026/12/13");
        let archived = scratch.0.join(".codex/archived_sessions/2026/12/13");
        std::fs::create_dir_all(&sessions).unwrap();
        std::fs::create_dir_all(&archived).unwrap();
        let name = "rollout-2026-12-13T00-10-00-r.jsonl.zst";
        let old = sessions.join(name);
        write_compressed_codex_rollout(&old, "sid", "A 提问", "A 回答");
        let moved = archived.join(name);
        std::fs::rename(&old, &moved).unwrap();
        let foreign = sessions.join("rollout-2026-12-13T00-10-00-r.jsonl");
        write_codex_rollout(&foreign, "other", "B 提问", "B 回答");

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        // 索引还指着移动前的路径，且没有重扫。
        register_history_source(&db, "codex", "sid", &old);
        delete_session_blocking(&db, "codex", "sid").unwrap();

        assert!(!moved.exists(), "the copy moved to archived_sessions must go");
        assert!(foreign.exists(), "another session's copy must be kept");
        assert_eq!(codex_row_count(&db, "sid"), 0);
    }

    /// 评审复现（第 6 轮 · 问题 4 第二行）：明文时代的编辑备份留在旧目录，原件
    /// 改成压缩版并移到归档目录、重扫后索引指向归档位置。删除后旧目录的
    /// `.ccgui-backup` 仍能读出修改前的回答——名单必须覆盖活动与归档两个目录。
    #[test]
    fn deleting_a_codex_session_removes_a_backup_left_in_the_old_directory() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let sessions = scratch.0.join(".codex/sessions/2026/12/13");
        let archived = scratch.0.join(".codex/archived_sessions/2026/12/13");
        std::fs::create_dir_all(&sessions).unwrap();
        std::fs::create_dir_all(&archived).unwrap();
        let stem = "rollout-2026-12-13T00-11-00-b";
        let plain = sessions.join(format!("{stem}.jsonl"));
        write_codex_rollout(&plain, "sid", "修改前的提问", "修改前的回答");
        let backup = sessions.join(format!("{stem}.jsonl.ccgui-backup"));
        std::fs::copy(&plain, &backup).unwrap();
        // 修改后的原件换成压缩版并移到归档目录。
        write_compressed_codex_rollout(
            &archived.join(format!("{stem}.jsonl.zst")),
            "sid",
            "修改后的提问",
            "修改后的回答",
        );
        std::fs::remove_file(&plain).unwrap();

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_ws(&db);
        crate::history::scanner::scan_with(&db, || {}).unwrap();
        let indexed: String = db
            .0
            .lock()
            .query_row(
                "SELECT file_path FROM sessions WHERE engine='codex' AND session_id='sid'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(indexed.contains("archived_sessions"), "{indexed}");

        delete_session_blocking(&db, "codex", "sid").unwrap();
        assert!(!archived.join(format!("{stem}.jsonl.zst")).exists());
        assert!(
            !backup.exists(),
            "the backup left in the old directory must be cleaned up too"
        );
        assert_eq!(codex_row_count(&db, "sid"), 0);
    }

    /// 评审复现（第 6 轮 · 问题 4 第三行）：图像原始字节附属文件被认领改名后中断，
    /// 待删的隐藏文件不在“常规备份列表”里（原名已经不在了），重试删除必须认回去。
    #[test]
    fn retrying_a_codex_delete_removes_a_claimed_image_sidecar() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let dir = scratch.0.join(".codex/sessions/2026/12/13");
        std::fs::create_dir_all(&dir).unwrap();
        let compressed = dir.join("rollout-2026-12-13T00-12-00-i.jsonl.zst");
        write_compressed_codex_rollout(&compressed, "sid", "提问", "回答");
        let sidecar = dir.join("rollout-2026-12-13T00-12-00-i.jsonl.zst.ccgui-originals-abc");
        std::fs::write(&sidecar, b"\x89PNG original").unwrap();
        let pending = claim_codex_target(&sidecar, "sid", &[]).unwrap();
        assert!(!sidecar.exists() && pending.exists());

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "codex", "sid", &compressed);
        delete_session_blocking(&db, "codex", "sid").unwrap();

        assert!(!compressed.exists());
        assert!(
            !pending.exists(),
            "the claimed image sidecar must not survive the delete"
        );
        assert_eq!(codex_row_count(&db, "sid"), 0);
    }

    /// 打开 A 不能读到同名的 B：压缩 A 先入库，随后同目录出现同名不同 ID 的明文
    /// B（扫描只会收 B）。解析路径必须先核对**请求的会话 id**，再在匹配的副本里
    /// 优先明文；拿第一个存在的同名文件就会读出 B 的正文（报者实测）。
    #[test]
    fn opening_a_codex_session_never_reads_a_copy_of_another_session() {
        let scratch = Scratch::new();
        let dir = scratch.0.join(".codex/sessions/2026/12/12");
        std::fs::create_dir_all(&dir).unwrap();
        let compressed = dir.join("rollout-2026-12-12T00-00-03-a.jsonl.zst");
        let foreign = dir.join("rollout-2026-12-12T00-00-03-a.jsonl");
        write_compressed_codex_rollout(&compressed, "a", "A 的提问", "A-answer");
        write_codex_rollout(&foreign, "b", "B 的提问", "B-answer");

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "codex", "a", &compressed);
        let page = load_session_page_blocking(&db, "codex", "a", None, None, false).unwrap();
        let texts: Vec<&str> = page.messages.iter().map(|m| m.text.as_str()).collect();
        assert!(texts.contains(&"A-answer"), "read B's copy instead: {texts:?}");
        assert!(!texts.contains(&"B-answer"), "read B's copy instead: {texts:?}");
    }

    /// 磁盘上没有**属于这条会话**的副本时，打开要明确报错，而不是把同名的别人的
    /// 文件当成它读出来。
    #[test]
    fn opening_a_codex_session_errors_when_no_copy_belongs_to_it() {
        let scratch = Scratch::new();
        let dir = scratch.0.join(".codex/sessions/2026/12/12");
        std::fs::create_dir_all(&dir).unwrap();
        let foreign = dir.join("rollout-2026-12-12T00-00-04-c.jsonl");
        write_codex_rollout(&foreign, "someone-else", "别人的提问", "B-answer");

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "codex", "c", &dir.join("rollout-2026-12-12T00-00-04-c.jsonl.zst"));
        let error = match load_session_page_blocking(&db, "codex", "c", None, None, false) {
            Ok(_) => panic!("opening must not fall back to another session's copy"),
            Err(error) => error,
        };
        assert!(error.contains("2026-12-12T00-00-04-c"), "{error}");
    }

    /// 编辑器保存会在源文件旁边留一份 `<name>.ccgui-backup`。明文转压缩后删会话，
    /// 只清登记路径的备份会留下**另一种名字**的备份，旧正文仍能被读出来。
    /// 归属核对方针与副本一致：确认是自己的才清，别人的备份保留。
    #[test]
    fn deleting_a_codex_session_removes_the_other_format_backup() {
        let scratch = Scratch::new();
        let _home = super::super::scanner::tests::HomeGuard::set(&scratch.0);
        let dir = scratch.0.join(".codex/sessions/2026/12/12");
        std::fs::create_dir_all(&dir).unwrap();
        let compressed = dir.join("rollout-2026-12-12T00-00-05-d.jsonl.zst");
        let plain = dir.join("rollout-2026-12-12T00-00-05-d.jsonl");
        write_compressed_codex_rollout(&compressed, "sid", "提问", "回答");
        // 明文时代留下的备份（同一会话），与压缩副本的备份（另一个会话）。
        let plain_backup = plain.with_file_name("rollout-2026-12-12T00-00-05-d.jsonl.ccgui-backup");
        let foreign_backup =
            compressed.with_file_name("rollout-2026-12-12T00-00-05-d.jsonl.zst.ccgui-backup");
        write_codex_rollout(&plain_backup, "sid", "旧正文", "旧回答");
        write_codex_rollout(&foreign_backup, "other", "别人的正文", "别人的回答");

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        register_history_source(&db, "codex", "sid", &compressed);
        delete_session_blocking(&db, "codex", "sid").unwrap();

        assert!(!compressed.exists());
        assert!(!plain_backup.exists(), "the plain-era backup must be gone");
        assert!(
            foreign_backup.exists(),
            "another session's backup must be kept"
        );
    }

    #[test]
    fn delete_session_keeps_records_when_disk_removal_fails() {
        let scratch = Scratch::new();
        let _home = crate::history::scanner::tests::HomeGuard::set(&scratch.0);
        // remove_file on a directory fails on both Unix and Windows.
        let path = scratch.0.join(".claude/projects/project/failed.jsonl");
        std::fs::create_dir_all(&path).unwrap();
        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        for engine in ["claude", "codex"] {
            db.0.lock().execute(
                "INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms) VALUES(?1,'failed','/ws',?2,0,0)",
                rusqlite::params![engine, path.to_string_lossy().as_ref()],
            ).unwrap();
            db.remember_session_model(engine, "failed", "model", 1).unwrap();
            db.remember_session_effort(engine, "failed", "high", 1).unwrap();
            db.remember_session_provider(engine, "failed", "provider", 1).unwrap();
            let session = SessionMeta {
                engine: engine.into(),
                session_id: "failed".into(),
                workspace_path: "/ws".into(),
                ..archived_fixture()
            };
            archive_session_in(&db, &session).unwrap();
            db.record_accepted_internal_frame_hash(engine, "failed", &"a".repeat(64), "/ws")
                .unwrap();

            let error = delete_session_blocking(&db, engine, "failed").unwrap_err();
            if engine == "codex" {
                // codex 先核对归属：打不开的文件无法确认归属，比"删除失败"更准确。
                assert!(error.contains("无法确认"), "{error}");
            } else {
                assert!(error.contains("remove "), "{error}");
            }
            assert!(path.is_dir());
            for table in ["accepted_internal_frames", "sessions", "session_models", "session_efforts", "session_providers", "session_archives"] {
                let count: i64 = db.0.lock().query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE engine=?1 AND session_id='failed'"),
                    [engine],
                    |r| r.get(0),
                ).unwrap();
                assert_eq!(count, 1, "{engine}: {table}");
            }
        }
    }

    #[test]
    fn delete_codebuddy_missing_recorded_copy_removes_all_duplicates() {
        let scratch = Scratch::new();
        let config_dir = scratch.0.join("codebuddy-config");
        let _guard = CodebuddyConfigGuard::set(&config_dir);
        let recorded = write_codebuddy_copy(&config_dir, "newest", "dup.jsonl", "dup");
        let older = write_codebuddy_copy(&config_dir, "older", "older.jsonl", "dup");
        let damaged = config_dir
            .join("projects")
            .join("damaged")
            .join("dup.jsonl");
        std::fs::create_dir_all(damaged.parent().unwrap()).unwrap();
        std::fs::write(&damaged, "not json\n").unwrap();
        let unrelated = write_codebuddy_copy(&config_dir, "other", "other.jsonl", "other");
        std::fs::remove_file(&recorded).unwrap();

        delete_codebuddy_session_disk(&recorded).unwrap();

        assert!(!recorded.exists());
        assert!(!older.exists());
        assert!(!damaged.exists());
        assert!(unrelated.exists());
        // A repeated delete still sees the desired disk state: everything is gone.
        delete_codebuddy_session_disk(&recorded).unwrap();
    }

    #[test]
    fn delete_codebuddy_damaged_recorded_copy_uses_stem() {
        let scratch = Scratch::new();
        let config_dir = scratch.0.join("codebuddy-config");
        let _guard = CodebuddyConfigGuard::set(&config_dir);
        let recorded = config_dir
            .join("projects")
            .join("recorded")
            .join("dup.jsonl");
        std::fs::create_dir_all(recorded.parent().unwrap()).unwrap();
        std::fs::write(&recorded, "not json\n").unwrap();
        let sibling = write_codebuddy_copy(&config_dir, "sibling", "copy.jsonl", "dup");

        delete_codebuddy_session_disk(&recorded).unwrap();

        assert!(!recorded.exists());
        assert!(!sibling.exists());
    }

    #[test]
    fn delete_codebuddy_skips_unreadable_same_stem_with_different_id() {
        let scratch = Scratch::new();
        let config_dir = scratch.0.join("codebuddy-config");
        let _guard = CodebuddyConfigGuard::set(&config_dir);
        let recorded = write_codebuddy_copy(&config_dir, "recorded", "a.jsonl", "a");
        let confirmed = write_codebuddy_copy(&config_dir, "confirmed", "copy.jsonl", "a");
        let unreadable = write_codebuddy_copy(&config_dir, "uncertain", "a.jsonl", "B");
        std::fs::remove_file(&recorded).unwrap();
        crate::history::discovery::inject_codebuddy_head_io_error(&unreadable);

        delete_codebuddy_session_disk(&recorded).unwrap();

        assert!(!confirmed.exists());
        assert!(unreadable.is_file());
        // The one-shot failure is gone; the untouched file really belongs to B.
        assert_eq!(
            crate::history::discovery::codebuddy_session_id(&unreadable).unwrap(),
            Some("B".to_string())
        );
    }

    #[test]
    fn delete_codebuddy_returns_real_io_errors() {
        let scratch = Scratch::new();
        let config_dir = scratch.0.join("codebuddy-config");
        let _guard = CodebuddyConfigGuard::set(&config_dir);
        // remove_file on a directory fails on both Unix and Windows.
        let recorded = scratch.0.join("not-a-transcript.jsonl");
        std::fs::create_dir(&recorded).unwrap();

        let error = delete_codebuddy_session_disk(&recorded).unwrap_err();

        assert!(error.contains("remove "), "{error}");
        assert!(recorded.is_dir());
    }

    /// qoder sessions are a single jsonl — the plain remove_file arm.
    #[test]
    fn delete_qoder_removes_single_file() {
        let scratch = Scratch::new();
        let path = scratch.0.join("sess-1.jsonl");
        std::fs::write(&path, "{}\n").unwrap();
        delete_session_disk("qoder", &path).unwrap();
        assert!(!path.exists());
    }

    /// opencode spreads a session over session/message/part; deleting the
    /// metadata file must take the message dir and its part dirs, and leave
    /// other sessions' trees alone.
    #[test]
    fn delete_opencode_removes_storage_tree() {
        let scratch = Scratch::new();
        let storage = scratch.0.join("data").join("storage");
        let meta = storage.join("session").join("proj1").join("ses_x.json");
        std::fs::create_dir_all(meta.parent().unwrap()).unwrap();
        std::fs::write(&meta, "{}").unwrap();
        let msg_dir = storage.join("message").join("ses_x");
        std::fs::create_dir_all(&msg_dir).unwrap();
        std::fs::write(msg_dir.join("msg_1.json"), "{}").unwrap();
        let part_dir = storage.join("part").join("msg_1");
        std::fs::create_dir_all(&part_dir).unwrap();
        std::fs::write(part_dir.join("prt_1.json"), "{}").unwrap();
        let other_part_dir = storage.join("part").join("msg_other");
        std::fs::create_dir_all(&other_part_dir).unwrap();
        std::fs::write(other_part_dir.join("prt_9.json"), "{}").unwrap();

        delete_session_disk("opencode", &meta).unwrap();
        assert!(!meta.exists());
        assert!(!msg_dir.exists());
        assert!(!part_dir.exists());
        assert!(other_part_dir.exists());
    }

    /// A path outside the storage/session layout is refused (db corruption
    /// must never aim remove_dir_all at an arbitrary tree).
    #[test]
    fn delete_opencode_refuses_unexpected_layout() {
        let scratch = Scratch::new();
        let stray = scratch.0.join("random").join("ses_x.json");
        std::fs::create_dir_all(stray.parent().unwrap()).unwrap();
        std::fs::write(&stray, "{}").unwrap();
        delete_session_disk("opencode", &stray).unwrap();
        assert!(stray.exists());
    }

    /// OpenCode ≥1.18: one SQLite db holds every session. The virtual address
    /// deletes just this session's row, and the schema's cascades take its
    /// message/part rows — other sessions survive.
    #[test]
    fn delete_opencode_db_removes_session_and_children() {
        let scratch = Scratch::new();
        let db = scratch.0.join("opencode.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE session(id TEXT PRIMARY KEY);
             CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT NOT NULL
                REFERENCES session(id) ON DELETE CASCADE);
             CREATE TABLE part(id TEXT PRIMARY KEY, message_id TEXT NOT NULL
                REFERENCES message(id) ON DELETE CASCADE);",
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO session VALUES('ses_doomed');
             INSERT INTO session VALUES('ses_keep');
             INSERT INTO message VALUES('msg_a','ses_doomed');
             INSERT INTO message VALUES('msg_b','ses_keep');
             INSERT INTO part VALUES('prt_a','msg_a');
             INSERT INTO part VALUES('prt_b','msg_b');",
        )
        .unwrap();
        drop(conn);

        let address = super::super::opencode_db_session_path(&db, "ses_doomed");
        delete_session_disk("opencode", &address).unwrap();

        let conn = rusqlite::Connection::open(&db).unwrap();
        let count = |table: &str| -> i64 {
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(count("session"), 1);
        assert_eq!(count("message"), 1);
        assert_eq!(count("part"), 1);
        let remaining: String = conn
            .query_row("SELECT id FROM session", [], |r| r.get(0))
            .unwrap();
        assert_eq!(remaining, "ses_keep");
    }
    /// dsh sessions live in a per-session dir (`<home>/sessions/<cwd>/<dir>/
    /// session*.jsonl.zstd`) with subagent logs alongside — deleting takes
    /// the whole dir. Regression: dsh used to fall into the kimi/grok
    /// fallback arm, whose `.grok` anchor always rejected the delete, so the
    /// transcript survived and the next scan resurrected the session.
    #[test]
    fn delete_dsh_removes_session_dir() {
        let scratch = Scratch::new();
        let root = scratch.0.join("dsh").join("sessions");
        let dir = root.join("-home-dev-ws").join("sess-1");
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("session.v1.jsonl.zstd");
        std::fs::write(&log, b"zstd-bytes").unwrap();
        std::fs::write(dir.join("subagent.log"), b"x").unwrap();

        delete_dir_session_disk_anchored("dsh", &log, &[root]).unwrap();
        assert!(!dir.exists());
    }

    /// A dsh dir outside every anchor root is refused (stale db rows must
    /// never aim remove_dir_all at an arbitrary tree).
    #[test]
    fn delete_dsh_refuses_outside_anchor() {
        let scratch = Scratch::new();
        let root = scratch.0.join("dsh").join("sessions");
        let dir = root.join("-home-dev-ws").join("sess-1");
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("session.jsonl.zstd");
        std::fs::write(&log, b"zstd-bytes").unwrap();

        let elsewhere = scratch.0.join("other-home");
        delete_dir_session_disk_anchored("dsh", &log, &[elsewhere]).unwrap();
        assert!(log.exists());
    }

    /// A non-generation file name is not a dsh transcript — refuse.
    #[test]
    fn delete_dsh_refuses_non_generation_name() {
        let scratch = Scratch::new();
        let root = scratch.0.join("dsh").join("sessions");
        let dir = root.join("-home-dev-ws").join("sess-1");
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("session.jsonl");
        std::fs::write(&log, b"{}").unwrap();

        delete_dir_session_disk_anchored("dsh", &log, &[root]).unwrap();
        assert!(log.exists());
    }

    /// kimi discovery spans the current home plus legacy/provider homes; the
    /// delete anchor must accept every root discovery scans, or sessions
    /// from a legacy home delete-then-resurrect.
    #[test]
    fn delete_kimi_anchors_every_discovery_root() {
        let scratch = Scratch::new();
        let primary = scratch.0.join(".kimi-code");
        let legacy = scratch.0.join(".kimi");
        let dir = legacy.join("sess-9");
        let wire = dir.join("agents").join("main").join("wire.jsonl");
        std::fs::create_dir_all(wire.parent().unwrap()).unwrap();
        std::fs::write(&wire, b"{}").unwrap();

        // 只锚定主 home(旧行为):legacy home 的会话被拒删。
        delete_dir_session_disk_anchored("kimi", &wire, &[primary.clone()]).unwrap();
        assert!(wire.exists());
        // 锚定根与发现同源:删除成功。
        delete_dir_session_disk_anchored("kimi", &wire, &[primary, legacy]).unwrap();
        assert!(!dir.exists());
    }

    /// Deleting a session must not leave its full transcript behind in the
    /// editor's previous-version backup; a refused delete keeps it.
    #[test]
    fn deleting_a_session_removes_its_editor_backups() {
        let scratch = Scratch::new();
        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        let transcript = scratch.0.join("2026-10-29_sid-one.jsonl");
        let backup = scratch.0.join("2026-10-29_sid-one.jsonl.ccgui-backup");
        std::fs::write(&transcript, "{}\n").unwrap();
        std::fs::write(&backup, "previous transcript").unwrap();
        register_history_source(&db, "omp", "sid-one", &transcript);
        delete_session_blocking(&db, "omp", "sid-one").unwrap();
        assert!(!transcript.exists());
        assert!(!backup.exists());

        // OpenCode tree: hidden metadata and aggregate backups beside the session.
        let project = scratch.0.join("storage/session/proj");
        std::fs::create_dir_all(&project).unwrap();
        let meta = project.join("ses_gone.json");
        std::fs::write(&meta, json!({"id":"ses_gone"}).to_string()).unwrap();
        let hidden = [project.join(".ses_gone.json.ccgui-backup"), project.join(".ses_gone.ccgui-session.json.ccgui-backup")];
        for path in &hidden {
            std::fs::write(path, "previous").unwrap();
        }
        let unrelated = project.join(".ses_other.ccgui-session.json.ccgui-backup");
        std::fs::write(&unrelated, "other session").unwrap();
        delete_session_disk("opencode", &meta).unwrap();
        delete_session_backups("opencode", &meta).unwrap();
        assert!(hidden.iter().all(|path| !path.exists()));
        assert!(unrelated.exists());

        // OpenCode SQLite: the JSON aggregate beside opencode.db.
        let address = super::super::opencode_db_session_path(&scratch.0.join("opencode.db"), "ses_db");
        let aggregate = scratch.0.join("opencode.db.ses_db.json.ccgui-backup");
        std::fs::write(&aggregate, "previous").unwrap();
        delete_session_backups("opencode", &address).unwrap();
        assert!(!aggregate.exists());

        // A delete the layout guard refused leaves the source, so the backup stays.
        let kept = scratch.0.join("kept.jsonl");
        let kept_backup = scratch.0.join("kept.jsonl.ccgui-backup");
        std::fs::write(&kept, "{}\n").unwrap();
        std::fs::write(&kept_backup, "previous").unwrap();
        delete_session_backups("omp", &kept).unwrap();
        assert!(kept_backup.exists());

        // Codex's native archive moves only the rollout. Image-original
        // sidecars stay in the original sessions tree and must still be found
        // by the rollout's stable filename when CCGUI deletes the archived row.
        let codex_home = scratch.0.join("codex-home");
        let active_dir = codex_home.join("sessions/2026/11/24");
        std::fs::create_dir_all(&active_dir).unwrap();
        let rollout = active_dir.join(
            "rollout-2026-11-24T13-21-15-01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b.jsonl",
        );
        let sidecar = active_dir.join(format!(
            "{}.ccgui-originals-test",
            rollout.file_name().unwrap().to_string_lossy()
        ));
        std::fs::write(&rollout, "{}\n").unwrap();
        std::fs::write(&sidecar, "original image").unwrap();
        let archived_dir = codex_home.join("archived_sessions");
        std::fs::create_dir_all(&archived_dir).unwrap();
        let archived = archived_dir.join(rollout.file_name().unwrap());
        std::fs::rename(&rollout, &archived).unwrap();
        delete_session_disk("codex", &archived).unwrap();
        delete_session_backups("codex", &archived).unwrap();
        assert!(!sidecar.exists());
    }

    #[test]
    fn deleting_a_reverted_codex_session_removes_only_its_own_backups() {
        let scratch = Scratch::new();
        let home = scratch.0.join("codex-home");
        let day = home.join("sessions/2026/11/24");
        std::fs::create_dir_all(&day).unwrap();
        let parent_id = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
        let child_id = "01a20d5d-1111-7000-8000-000000000011";
        let parent = day.join(format!("rollout-2026-11-24T13-21-15-{parent_id}.jsonl"));
        let parent_meta = json!({"type":"session_meta","payload":{"id":parent_id}}).to_string() + "\n";
        std::fs::write(&parent, &parent_meta).unwrap();
        let child = day.join(format!(
            "rollout-2026-11-24T13-22-00-{child_id}_01a20d5d-9999-7000-8000-000000000012.jsonl"
        ));
        let child_meta = json!({
            "type":"session_meta",
            "payload":{
                "id":child_id,
                "history_base":{
                    "thread_id":parent_id,
                    "end_ordinal_exclusive":1,
                    "end_byte_offset":parent_meta.len(),
                }
            }
        })
        .to_string()
            + "\n";
        std::fs::write(&child, child_meta).unwrap();
        let parent_backup = day.join(format!(
            "{}.ccgui-originals-parent",
            parent.file_name().unwrap().to_string_lossy()
        ));
        let child_backup = day.join(format!(
            "{}.ccgui-originals-child",
            child.file_name().unwrap().to_string_lossy()
        ));
        std::fs::write(&parent_backup, "parent original").unwrap();
        std::fs::write(&child_backup, "child original").unwrap();

        delete_session_with_backups("codex", &child).unwrap();

        assert!(!child.exists());
        assert!(!child_backup.exists());
        assert!(parent.exists());
        assert!(parent_backup.exists(), "another thread's backup was removed");
    }

    /// Unknown engines fail loudly instead of silently skipping the disk
    /// delete (the silent path is how deleted sessions resurrect).
    #[test]
    fn delete_unknown_engine_errors() {
        let scratch = Scratch::new();
        let path = scratch.0.join("sess.jsonl");
        std::fs::write(&path, "{}").unwrap();
        assert!(delete_session_disk("future-engine", &path).is_err());
        assert!(path.exists());
    }

    // Unix runs the actual production script. Windows CI still exercises the
    // async deletion/identity gate above without depending on an installed sh.
    #[cfg(unix)]
    fn run_remote_delete_script(engine: &str, path: &Path) -> std::process::Output {
        let script = remote_session_delete_script(engine, path.to_str().unwrap()).unwrap();
        std::process::Command::new("/bin/sh")
            .args(["-c", &script])
            .output()
            .unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn remote_dsh_delete_propagates_primary_transcript_failure() {
        let scratch = Scratch::new();
        let dir = scratch.0.join("sessions").join("session-1");
        let transcript = dir.join("session.v2.jsonl.zstd");
        // rm -f cannot remove a directory, even when tests run as root.
        std::fs::create_dir_all(&transcript).unwrap();
        let old = dir.join("session.v1.jsonl.zstd");
        std::fs::write(&old, "old transcript").unwrap();

        let output = run_remote_delete_script("dsh", &transcript);

        assert!(!output.status.success());
        assert!(transcript.is_dir());
        assert_eq!(std::fs::read_to_string(old).unwrap(), "old transcript");
    }

    #[cfg(unix)]
    #[test]
    fn remote_dsh_delete_propagates_old_generation_failure() {
        let scratch = Scratch::new();
        let dir = scratch.0.join("sessions").join("session-1");
        let old = dir.join("session.v1.jsonl.zstd");
        std::fs::create_dir_all(&old).unwrap();
        let transcript = dir.join("session.v2.jsonl.zstd");
        std::fs::write(&transcript, "current transcript").unwrap();

        let output = run_remote_delete_script("dsh", &transcript);

        assert!(!output.status.success());
        assert!(!transcript.exists());
        assert!(old.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn remote_dsh_delete_removes_generations_but_preserves_unrelated_files() {
        let scratch = Scratch::new();
        let dir = scratch.0.join("sessions").join("session 'one");
        std::fs::create_dir_all(&dir).unwrap();
        let generations = ["session.jsonl.zstd", "session.v1.jsonl.zstd", "session.v2.jsonl.zstd"];
        for name in generations {
            std::fs::write(dir.join(name), "transcript").unwrap();
        }
        let unrelated = dir.join("notes.txt");
        std::fs::write(&unrelated, "keep").unwrap();
        let sibling = scratch.0.join("sessions").join("session-two");
        std::fs::create_dir_all(&sibling).unwrap();
        let sibling_transcript = sibling.join("session.jsonl.zstd");
        std::fs::write(&sibling_transcript, "other session").unwrap();

        for name in ["session.v2.jsonl.zstd.ccgui-backup", "session.v1.jsonl.zstd.ccgui-backup"] {
            std::fs::write(dir.join(name), "previous transcript").unwrap();
        }

        let output = run_remote_delete_script("dsh", &dir.join("session.v2.jsonl.zstd"));

        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        for name in generations {
            assert!(!dir.join(name).exists(), "generation remains: {name}");
            assert!(!dir.join(format!("{name}.ccgui-backup")).exists(), "backup remains: {name}");
        }
        // Nonempty-directory cleanup is best effort, not a transcript failure.
        assert_eq!(std::fs::read_to_string(unrelated).unwrap(), "keep");
        assert_eq!(std::fs::read_to_string(sibling_transcript).unwrap(), "other session");
    }

    /// dsh 远程转录本是 zstd 压缩:同 /sessions/ 形态下放行 .jsonl.zstd。
    #[test]
    fn remote_dsh_zstd_path_shape() {
        assert!(is_plausible_remote_session_path(
            "dsh",
            "/home/dev/.dsh/sessions/-home-dev-ws/sess-1/session.v2.jsonl.zstd"
        ));
        // 其它引擎不认 zstd 后缀;dsh 的 zstd 也得落在会话目录形态内。
        assert!(!is_plausible_remote_session_path(
            "claude",
            "/home/dev/.claude/projects/p/session.jsonl.zstd"
        ));
        assert!(!is_plausible_remote_session_path(
            "dsh",
            "/home/dev/notes/session.jsonl.zstd"
        ));
    }
    /// Tool-result-heavy sessions are the steady state (an hourly task's omp
    /// transcript measured 28MB of `result.details` against 18MB of chat
    /// text): the cache budget must see those payloads, or the 128MB cap
    /// admits multiples of itself. Regression: `parsed_footprint` only
    /// summed text + images + ts, so args AND result are each sized here.
    #[test]
    fn parsed_footprint_counts_retained_tool_payloads() {
        let big_args = "A".repeat(20_000);
        let big_result = "R".repeat(20_000);
        let row = |args: Option<serde_json::Value>, result: Option<serde_json::Value>| Message {
            seq: 1,
            role: "tool".into(),
            text: "ok".into(),
            ts: None,
            path: None,
            compact_command_seq: None,
            tool_call_id: None,
            args,
            result,
            todos: None,
            usage: Some(json!({ "input_tokens": 10 })),
            model: None,
            effort: None,
            duration_ms: None,
            images: Vec::new(),
        };
        let full = ParsedSession {
            messages: vec![row(
                Some(json!({ "command": big_args })),
                Some(json!({ "details": { "log": big_result } })),
            )],
        };
        // 40k of args+result dwarfs the 2-char text; a threshold above either
        // payload alone fails if args OR result accounting is dropped.
        assert!(
            parsed_footprint(&full) >= 38_000,
            "args and result payloads must both count toward the cache budget",
        );
        // The same row shape without the payloads is orders of magnitude
        // smaller: the footprint tracks retained bytes, not the row count.
        let bare = ParsedSession {
            messages: vec![row(None, None)],
        };
        let mut identified = row(None, None);
        identified.tool_call_id = Some("c".repeat(256));
        assert_eq!(message_footprint(&identified), parsed_footprint(&bare) + 256);
        assert!(
            parsed_footprint(&full) > parsed_footprint(&bare) + 39_000,
            "the payloads, not the row, drive the footprint",
        );
    }

    #[test]
    fn opencode_delete_blocking_refusal_keeps_source_and_both_backups() {
        let scratch = Scratch::new();
        let app_db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        let stray = scratch.0.join("random").join("ses_blocked.json");
        std::fs::create_dir_all(stray.parent().unwrap()).unwrap();
        std::fs::write(&stray, "{\"id\":\"ses_blocked\"}").unwrap();
        let backups = [
            stray.with_file_name(".ses_blocked.json.ccgui-backup"),
            stray.with_file_name(".ses_blocked.ccgui-session.json.ccgui-backup"),
        ];
        for backup in &backups {
            std::fs::write(backup, "previous transcript").unwrap();
        }
        register_history_source(&app_db, "opencode", "ses_blocked", &stray);

        assert_eq!(delete_session_blocking(&app_db, "opencode", "ses_blocked").unwrap_err(),
            "CCGUI_SESSION_DELETE_REFUSED");
        assert!(find_session_file_path(&app_db, "opencode", "ses_blocked").unwrap().is_some());

        assert!(stray.exists(), "refused delete removed the source");
        for backup in &backups {
            assert!(backup.exists(), "refused delete removed {}", backup.display());
        }
    }

    #[test]
    fn opencode_delete_blocking_removes_tree_and_sqlite_backups_only_after_delete() {
        let scratch = Scratch::new();
        let app_db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        let storage = scratch.0.join("data/storage");
        let meta = storage.join("session/proj/ses_ok.json");
        std::fs::create_dir_all(meta.parent().unwrap()).unwrap();
        std::fs::write(&meta, "{\"id\":\"ses_ok\"}").unwrap();
        let tree_backups = [
            meta.with_file_name(".ses_ok.json.ccgui-backup"),
            meta.with_file_name(".ses_ok.ccgui-session.json.ccgui-backup"),
        ];
        for backup in &tree_backups {
            std::fs::write(backup, "previous").unwrap();
        }
        register_history_source(&app_db, "opencode", "ses_ok", &meta);

        delete_session_blocking(&app_db, "opencode", "ses_ok").unwrap();

        assert!(!meta.exists());
        assert!(tree_backups.iter().all(|backup| !backup.exists()));

        let db_path = scratch.0.join("opencode.db");
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE session(id TEXT PRIMARY KEY);
             INSERT INTO session VALUES('ses_db');
             INSERT INTO session VALUES('bad');",
        )
        .unwrap();
        drop(conn);
        let address = super::super::opencode_db_session_path(&db_path, "ses_db");
        let aggregate = db_path.with_file_name("opencode.db.ses_db.json.ccgui-backup");
        std::fs::write(&aggregate, "previous").unwrap();
        register_history_source(&app_db, "opencode", "ses_db", &address);

        delete_session_blocking(&app_db, "opencode", "ses_db").unwrap();

        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let remaining: i64 = conn
            .query_row("SELECT COUNT(*) FROM session WHERE id='ses_db'", [], |row| row.get(0))
            .unwrap();
        assert_eq!(remaining, 0);
        assert!(!aggregate.exists());

        let refused = super::super::opencode_db_session_path(&db_path, "bad");
        let refused_backup = db_path.with_file_name("opencode.db.bad.json.ccgui-backup");
        std::fs::write(&refused_backup, "previous").unwrap();
        register_history_source(&app_db, "opencode", "bad", &refused);

        assert_eq!(delete_session_blocking(&app_db, "opencode", "bad").unwrap_err(),
            "CCGUI_SESSION_DELETE_REFUSED");
        assert!(find_session_file_path(&app_db, "opencode", "bad").unwrap().is_some());

        assert!(db_path.exists());
        assert!(refused_backup.exists(), "SQLite refusal removed its backup");
    }
}
