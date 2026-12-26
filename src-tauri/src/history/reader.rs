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
    #[serde(serialize_with = "serialize_history_rows")]
    pub messages: Vec<Message>,
    pub next_before: Option<i64>,
    /// Earlier delegation rows and turn boundaries, independent of paging.
    #[serde(serialize_with = "serialize_history_rows")]
    pub subagent_history: Vec<Message>,
    /// Newest usage before this page, sent only when the page itself carries
    /// none: the byte budget can cut a page down to one large row, and the
    /// context meter reads the newest usage it sees.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_usage: Option<serde_json::Value>,
}

/// A backfilled error belongs to the original call but competes with telemetry
/// at its receipt position. Keep both arrays on the same transcript clock.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HistoryRow<'a> {
    #[serde(flatten)]
    row: &'a Message,
    #[serde(skip_serializing_if = "Option::is_none")]
    receipt_order: Option<i64>,
}

fn history_row(row: &Message) -> HistoryRow<'_> {
    let receipt_order = match row.role.as_str() {
        "tool" | "__agent_status__" => Some(row.result.as_ref()
            .and_then(|result| result.get("receiptOrder")?.as_i64())
            .unwrap_or(row.seq)),
        _ => None,
    };
    HistoryRow { row, receipt_order }
}

fn serialize_history_rows<S: serde::Serializer>(rows: &[Message], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(rows.iter().map(history_row))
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

/// Parsed sessions keyed by (path, size, mtime_ms, accepted-frame signature):
/// paging re-slices a cached parse instead of re-reading the file. The
/// signature belongs in the key because recording a newly accepted frame
/// changes what the parse must hide while the file's stat key is unchanged.
/// Explicit reload bypasses this key and replaces only the selected path;
/// supplemental native files and SQLite WAL writes need not change its stat.
/// Bounded two ways: 32 entries and a ~128MB byte budget. Parsed images are
/// store references (see `history::images`), but long text and tool payloads
/// still make an entry heavy.
static PARSED_CACHE: LazyLock<Mutex<HashMap<(PathBuf, i64, i64, String), Arc<CachedSession>>>> =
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
/// bound. Count the serialized page, including the fold and JSON escaping.
/// One oversized visible row travels alone so its cursor can still advance.
const PAGE_BYTES_BUDGET: usize = 2 * 1024 * 1024;
const OUTPUT_PREVIEW_BYTES: usize = 1024;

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
    cache.retain(|(cached_path, ..), previous| {
        if cached_path == path {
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
    key: (PathBuf, i64, i64, String),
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
    cache.retain(|(cached_path, ..), previous| {
        if cached_path == path {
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
    // A report can arrive after the cut, even after the call's turn ended.
    // Index explicit bindings across the session, regardless of lifecycle state.
    // Never infer a call from a bare task id: it can name multiple generations.
    let task_calls: HashSet<&str> = messages
        .iter()
        .filter(|row| row.role == "__agent_status__")
        .filter_map(|row| row.result.as_ref()?.get("claudeTask")?.get("tool_use_id")?.as_str())
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .collect();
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
        let delegation = message.role == "tool"
            && (message.tool_call_id.as_deref().is_some_and(|id| task_calls.contains(id))
                || is_subagent_history_tool(message));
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
    if message.todos.is_some() || message.result.as_ref().is_some_and(|result| {
        result["isError"] == true || result["is_error"] == true || result["status"] == "failed"
    }) {
        return true;
    }
    if message.args.as_ref().is_some_and(|args| {
        args.get("tasks").is_some()
            || args.get("command").is_some_and(|v| v.as_str().is_some_and(|cmd| {
                let title = message.text.trim();
                !title.is_empty() && cmd.trim_start().starts_with(title)
            }))
            || args.get("ids").is_some()
            || args.get("todos").is_some()
            || args.get("op").is_some()
            || ["run_in_background", "background", "is_background", "isDaemon", "persistent"]
                .iter().any(|key| args[*key] == true)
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
    // TaskOutput / TaskStop are receipts in their own right. Shell calls can
    // also be persistent without a flag (e.g. pnpm dev). Let the graph apply
    // its command parser to those candidates, even without native telemetry.
    if matches!(head.replace('-', "_").as_str(),
        "taskstop" | "task_stop" | "kill_shell" | "stop_background"
        | "taskoutput" | "task_output" | "bash_output"
        | "background_task" | "bg_task" | "bash_background" | "start_background"
        | "shell" | "shell_command" | "run_shell_command" | "exec" | "exec_command"
        | "run_command" | "terminal" | "command" | "command_execution"
    ) || matches!(head.split_whitespace().next(),
        Some("powershell" | "pwsh" | "cmd" | "bash" | "sh" | "zsh" | "dash" | "ksh" | "fish")
    ) {
        return true;
    }
    let first = head.split(|c: char| c.is_whitespace() || c == '/' || c == '\\').next().unwrap_or_default().replace('-', "_");
    matches!(first.as_str(), "task" | "agent" | "spawn" | "spawn_agent" | "spawn_subagent"
        | "workflow" | "run_workflow" | "pipeline" | "dispatch" | "dispatch_agent" | "delegate" | "todo")
        || ["spawn agent", "agent swarm", "agent_swarm", "workflow", "subagent", "todo"].iter().any(|name| head.contains(name))
}

fn summary_result(result: &serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    let mut state = serde_json::Map::new();
    for key in [
        "details", "claudeTask", "receiptOrder", "isError", "is_error", "status",
        "exitCode", "exit_code", "partialResult", "killed", "signal", "exitSignal",
        "signal_code", "signalCode", "exit_signal", "success", "subtype",
        "task_id", "taskId", "backgroundTaskId", "outputTruncated",
    ] {
        if let Some(value) = result.get(key) {
            state.insert(key.into(), value.clone());
        }
    }
    for error in ["error", "failure"].iter().filter_map(|key| result.get(key)) {
        if error == true || error.as_object().is_some_and(|m| !m.is_empty())
            || error.as_array().is_some_and(|a| !a.is_empty())
            || error.as_str().is_some_and(|s| !s.trim().is_empty())
        {
            state.insert("isError".into(), Value::Bool(true));
        }
    }
    // Keep short string receipts as strings: legacy background tools encode
    // their task id and launch state in the text. Long logs need a fetch flag.
    if let Some(text) = result.as_str() {
        if text.len() <= OUTPUT_PREVIEW_BYTES {
            return result.clone();
        }
    }
    let mut remaining = OUTPUT_PREVIEW_BYTES;
    for key in ["aggregatedOutput", "stdout", "stderr", "output"] {
        let text = result.get(key).and_then(Value::as_str).or_else(|| {
            if key == "aggregatedOutput" { result.as_str() } else { None }
        });
        if let Some(text) = text {
            let mut end = remaining.min(text.len());
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            state.insert(key.into(), Value::String(text[..end].to_owned()));
            remaining -= end;
            if end < text.len() {
                state.insert("outputTruncated".into(), Value::Bool(true));
            }
        }
    }
    if state.is_empty() { Value::Bool(true) } else { Value::Object(state) }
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
            message.result.as_ref().map(summary_result)
        } else { None },
        todos: if delegation { message.todos.clone() } else { None },
        usage: None,
        model: None,
        effort: None,
        duration_ms: None,
        images: Vec::new(),
    }
}

/// Count JSON escapes, delimiters and field names without allocating a second
/// copy of a potentially multi-megabyte result.
fn json_bytes(value: &impl Serialize) -> usize {
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }
    let mut counter = Counter(0);
    serde_json::to_writer(&mut counter, value).expect("history contains JSON values only");
    counter.0
}

/// Reclaim preview bytes first. A row still carries its call, status and
/// sequence so the drawer can request the unabridged result.
fn trim_previews(rows: &mut [Message], mut bytes: usize, budget: usize) -> usize {
    for row in rows {
        if bytes <= budget { break; }
        let Some(result) = row.result.as_mut().and_then(serde_json::Value::as_object_mut) else {
            continue;
        };
        let before = json_bytes(result);
        let mut removed = false;
        for key in ["aggregatedOutput", "stdout", "stderr", "output"] {
            removed |= result.remove(key).is_some();
        }
        if !removed { continue; }
        result.insert("outputTruncated".into(), true.into());
        bytes = bytes - before + json_bytes(result);
    }
    bytes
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
    let end = before_seq.map_or(messages.len(), |before| {
        messages.partition_point(|m| m.seq < before)
    });
    let mut page = SessionPage {
        messages: Vec::new(),
        next_before: None,
        subagent_history: Vec::new(),
        latest_usage: None,
    };
    let envelope = json_bytes(&page);
    let mut start = end;
    let mut visible = 0;
    let mut sizes = Vec::new();
    let mut body = 0;
    for row in messages[..end].iter().rev() {
        let shown = row.role != "__agent_status__";
        if shown && visible == limit { break; }
        let size = json_bytes(&history_row(row)) + usize::from(start < end);
        let cursor = if start > 1 { json_bytes(&row.seq) } else { 4 };
        // The empty envelope includes the four bytes of a null cursor.
        if start < end && envelope - 4 + cursor + body + size > PAGE_BYTES_BUDGET {
            break;
        }
        start -= 1;
        body += size;
        sizes.push(size);
        visible += usize::from(shown);
    }

    loop {
        page.next_before = if start > 0 { messages.get(start).map(|m| m.seq) } else { None };
        page.latest_usage = if messages[start..end].iter().any(|m| m.usage.is_some()) {
            None
        } else {
            messages[..start].iter().rev().find_map(|m| m.usage.clone())
        };
        let mut base = body + json_bytes(&page);
        if base > PAGE_BYTES_BUDGET && page.latest_usage.is_some() {
            page.latest_usage = None;
            let without_usage = body + json_bytes(&page);
            // Preserve a normal usage sample alongside one oversized visible
            // row, as long as that row itself requires the exception.
            if without_usage > PAGE_BYTES_BUDGET && visible == 1 {
                page.latest_usage = messages[..start].iter().rev().find_map(|m| m.usage.clone());
            } else {
                base = without_usage;
            }
        }
        let budget = PAGE_BYTES_BUDGET.saturating_sub(base);
        let mut history = subagent_history_until(messages, &cached.fold, start);
        let bytes = history.iter().map(|row| json_bytes(&history_row(row))).sum::<usize>()
            + history.len().saturating_sub(1);
        let mut bytes = trim_previews(&mut history, bytes, budget);
        if bytes > budget && visible > 1 {
            // Make room for identities before having to discard any. Halve the
            // visible window to bound retries even for a very large fold.
            let keep = visible / 2;
            while visible > keep {
                visible -= usize::from(messages[start].role != "__agent_status__");
                body -= sizes.pop().unwrap();
                start += 1;
            }
            continue;
        }
        // Even metadata alone can exceed a frame. Retain its newest suffix;
        // the original rows remain reachable through the visible cursor.
        let mut skip = 0;
        while bytes > budget {
            bytes -= json_bytes(&history_row(&history[skip])) + usize::from(skip + 1 < history.len());
            skip += 1;
        }
        history.drain(..skip);
        page.subagent_history = history;
        page.messages = messages[start..end].to_vec();
        return page;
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
    let path = session_file_path(db, engine, session_id)?;
    let (accepted_frames, accepted_signature) = db.accepted_internal_frames(engine, session_id)?;
    let cached = cached_session(engine, &path, &accepted_frames, &accepted_signature, force_reload)?;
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
    let cached = cached_session(engine, cache_path, &accepted_frames, &accepted_signature, force_reload)?;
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
    // 拒绝 `..` 段与 NUL:防止借拼路径逃出会话树。
    if !path.starts_with('/') || path.contains('\0') || path.split('/').any(|seg| seg == "..") {
        return false;
    }
    if engine == "codex" && (path.ends_with(".jsonl.zst") || path.contains("/archived_sessions/")) {
        let name = path.rsplit('/').next().unwrap_or_default();
        return (path.contains("/sessions/") || path.contains("/archived_sessions/"))
            && crate::engine::codex_usage::rollout_stem(name).is_some();
    }
    if !(path.ends_with(".jsonl") || (engine == "dsh" && path.ends_with(".jsonl.zstd"))) {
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

/// 远端压缩文件传输与本地解码后转录本共用的字节上限。
const MAX_REMOTE_SESSION_BYTES: u64 = 64 * 1024 * 1024;

/// 只读传输原始文件字节;压缩转录本在本地解压,远端不依赖 zstd CLI。
/// `stat -L` 跟随符号链接核对真实文件大小;读取端再用 `head -c` 硬截到上限 + 1
/// 字节,即使文件在 stat 之后增长,远端也不会输出超过上限的载荷。
fn remote_session_fetch_script(remote_path: &str) -> String {
    let quoted = crate::engine::wsl_transport::sh_quote(remote_path);
    let read_cap = MAX_REMOTE_SESSION_BYTES + 1;
    format!(
        "set -o pipefail; sz=$(stat -L -c %s -- {quoted} 2>/dev/null) || {{ echo '远程会话文件不可读' >&2; exit 3; }}; \
         [ \"$sz\" -le {MAX_REMOTE_SESSION_BYTES} ] || {{ echo \"远程会话文件过大(${{sz}}B,上限 {MAX_REMOTE_SESSION_BYTES}B)\" >&2; exit 4; }}; \
         head -c {read_cap} -- {quoted} | base64 -w0"
    )
}

/// 远端脚本最多输出 `limit + 1` 个原始字节的 base64(标准字母表、无换行),每 3 字节
/// 编成 4 个字符。接收端按这个长度封顶,并留少量余量给传输层补的换行符。
fn remote_transfer_receive_cap(limit: u64) -> usize {
    let raw = limit.saturating_add(1);
    let encoded = raw.saturating_add(2) / 3 * 4;
    let with_slack = encoded.saturating_add(16);
    usize::try_from(with_slack).unwrap_or(usize::MAX)
}

/// 验证 Codex 身份。压缩记录必须读到最后一帧，截断或解压超限都不能发布。
/// 只保留与 discovery 相同范围的会话头，磁盘缓存仍是原始字节。
fn validate_remote_codex(
    bytes: &[u8],
    compressed: bool,
    session_id: &str,
    limit: u64,
) -> Result<(), String> {
    use std::io::{BufRead, BufReader, Read};
    let decode_error = |e| {
        if compressed {
            format!("远程转录本解压失败: {e}")
        } else {
            format!("远程转录本读取失败: {e}")
        }
    };
    let reader: Box<dyn Read + '_> = if compressed {
        Box::new(zstd::stream::read::Decoder::new(bytes).map_err(decode_error)?)
    } else {
        Box::new(bytes)
    };
    let mut decoded = BufReader::new(reader.take(limit + 1));
    let mut id = None;
    for line in decoded.by_ref().take(1024 * 1024).lines().take(8) {
        let line = line.map_err(decode_error)?;
        let text = line.trim_start_matches('\u{feff}').trim();
        let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
            continue;
        };
        if value["type"] == "session_meta" {
            id = value["payload"]["id"].as_str().map(|s| s.trim().to_owned());
            break;
        }
    }
    if compressed {
        std::io::copy(&mut decoded, &mut std::io::sink()).map_err(decode_error)?;
        if decoded.get_ref().limit() == 0 {
            return Err(format!("远程转录本解压后过大(超过 {limit}B)"));
        }
    }
    match id.as_deref() {
        None | Some("") => Err("远程转录本缺少 Codex session_meta 会话标识".into()),
        Some(id) if id == session_id.trim() => Ok(()),
        Some(id) => Err(format!("远程转录本会话身份不匹配: 请求 {session_id}, 实际 {id}")),
    }
}

/// 同一路径在途的请求共享最后一次成功落盘的票号。取消或失败会释放引用，
/// 最后一个请求结束后，不需要再为这个路径保留票号。
struct RemoteFetch {
    path: PathBuf,
    ticket: u64,
    newest: Arc<Mutex<u64>>,
}

impl RemoteFetch {
    fn begin(path: PathBuf) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::Weak;
        static NEXT: AtomicU64 = AtomicU64::new(1);
        static ACTIVE: LazyLock<Mutex<HashMap<PathBuf, Weak<Mutex<u64>>>>> =
            LazyLock::new(|| Mutex::new(HashMap::new()));

        let mut active = ACTIVE.lock();
        active.retain(|_, state| state.strong_count() > 0);
        let newest = active.get(&path).and_then(Weak::upgrade).unwrap_or_else(|| {
            let state = Arc::new(Mutex::new(0));
            active.insert(path.clone(), Arc::downgrade(&state));
            state
        });
        Self { path, ticket: NEXT.fetch_add(1, Ordering::Relaxed), newest }
    }

    fn store(&self, engine: &str, session_id: &str, bytes: &[u8]) -> Result<(), String> {
        if bytes.len() as u64 > MAX_REMOTE_SESSION_BYTES {
            return Err(format!("远程会话文件超过上限 {MAX_REMOTE_SESSION_BYTES}B"));
        }
        if engine == "codex" {
            let compressed = crate::engine::codex_usage::compressed_rollout(&self.path);
            validate_remote_codex(bytes, compressed, session_id, MAX_REMOTE_SESSION_BYTES)?;
        }

        // 只串行化同一缓存文件的比较和替换。内容相同也要推进票号。
        let mut newest = self.newest.lock();
        if self.ticket < *newest {
            return Ok(());
        }
        if !std::fs::read(&self.path).is_ok_and(|old| old == bytes) {
            let tmp = self.path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
            if let Err(error) = std::fs::write(&tmp, bytes)
                .and_then(|_| std::fs::rename(&tmp, &self.path))
            {
                let _ = std::fs::remove_file(&tmp);
                return Err(format!("写缓存失败: {error}"));
            }
            // 等长替换可能与旧文件落在同一毫秒，不能沿用旧解析。
            forget_parsed_session(&self.path);
        }
        *newest = self.ticket;
        Ok(())
    }
}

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
    let dir = crate::paths::app_home().join("remote-sessions");
    let digest = sha2::Sha256::digest(format!(
        "{workspace_path}|{engine}|{session_id}|{remote_path}"
    ));
    let name: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
    let compressed_codex = engine == "codex" && remote_path.ends_with(".jsonl.zst");
    let suffix = if compressed_codex { "jsonl.zst" } else { "jsonl" };
    // 远端 I/O 之前登记请求，避免先发后到的响应覆盖已经发布的新版。
    let fetch = RemoteFetch::begin(dir.join(format!("{name}.{suffix}")));
    let script = remote_session_fetch_script(&remote_path);
    let receive_cap = remote_transfer_receive_cap(MAX_REMOTE_SESSION_BYTES);
    let raw =
        crate::engine::wsl_transport::run_script_output_bounded(&transport, &script, receive_cap)
            .await?;
    let db = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(raw.trim())
            .map_err(|e| format!("远程转录本解码失败: {e}"))?;
        drop(raw);
        std::fs::create_dir_all(&dir).map_err(|e| format!("创建缓存目录失败: {e}"))?;
        fetch.store(&engine, &session_id, &bytes)?;
        drop(bytes);
        remote_session_page_blocking(
            &db,
            &engine,
            &session_id,
            &fetch.path,
            limit,
            before_seq,
            force_reload.unwrap_or(false),
        )
    })
    .await
    .map_err(|e| e.to_string())?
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
fn delete_session_with_backups(engine: &str, session_id: &str, path: &Path) -> Result<(), String> {
    let alternate = super::scanner::alternate_rollout(engine, path);
    // Codex may be packing or resuming a rollout independently of SCAN_LOCK.
    // Never report success while another form can bring the session back.
    let check_sibling = || -> Result<(), String> {
        if let Some(other) = &alternate {
            if !matches!(other.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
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
            let mut backups = vec![super::edit::backup_path(path, super::edit::BackupName::Beside)?];
            match path.symlink_metadata() {
                Ok(meta) if meta.is_file() && super::discovery::identify_head("codex", path)
                    .is_some_and(|(id, _)| id == session_id) => {
                    backups.extend(super::edit::session_backup_files(engine, plain));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                _ => return Err("CCGUI_SESSION_DELETE_REFUSED".into()),
            }
            backups
        }
        _ => super::edit::session_backup_files(engine, path),
    };
    check_sibling()?;
    match delete_session_disk(engine, path)? {
        DeleteOutcome::Deleted | DeleteOutcome::AlreadyAbsent => {
            check_sibling()?;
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
        delete_session_with_backups(engine, session_id, &path)?;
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
    if engine == "codex" {
        let plain = remote_path.strip_suffix(".zst");
        let sibling = match plain {
            Some(path) => crate::engine::wsl_transport::sh_quote(path),
            None => format!("{quoted}.zst"),
        };
        let guard = format!(
            "if [ -e {sibling} ] || [ -L {sibling} ]; then echo CCGUI_SESSION_DELETE_REFUSED >&2; exit 3; fi"
        );
        // Only the editor creates remote backups. Do not glob neighbouring
        // filenames or delete a replacement rollout on a stale request.
        let mut script = format!("{guard}\n");
        if plain.is_some() {
            script.push_str(&format!(
                "[ -f {quoted} ] && [ ! -L {quoted} ] || {{ echo CCGUI_SESSION_DELETE_REFUSED >&2; exit 3; }}\n"
            ));
        }
        script.push_str(&format!(
            "rm -f -- {quoted} || exit $?\n{guard}\nrm -f -- {quoted}.ccgui-backup"
        ));
        if plain.is_some() {
            script.push_str(&format!(" {sibling}.ccgui-backup"));
        }
        return Ok(script);
    }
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
    if engine == "codex" && !title.trim().is_empty() {
        return rename_codex_in(db, session_id, title.trim(), |home, id, name| {
            tauri::async_runtime::block_on(crate::engine::rename_codex_thread(home, id, name))
        });
    }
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
    write_name(&home, session_id, title)
        .map_err(|e| format!("CCGUI_CODEX_RENAME_FAILED: {e}"))?;

    // A legacy custom_title would permanently mask subsequent CLI renames.
    // Only retire it after Codex has acknowledged the user's replacement.
    let _guard = super::scanner::SCAN_LOCK.lock();
    let changed = db.0.lock().execute(
        "UPDATE sessions SET title=?1, native_title=?1, custom_title=NULL
         WHERE engine='codex' AND session_id=?2 AND file_path=?3",
        rusqlite::params![title, session_id, path.to_string_lossy()],
    ).map_err(|e| format!("CCGUI_CODEX_TITLE_INDEX_FAILED: {e}"))?;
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

pub(crate) fn list_workspaces_from(db: &crate::db::Db) -> Result<Vec<Workspace>, String> {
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
    let workspace = upsert_workspace(db, path, meta, kind, parent_id)?;
    super::scanner::spawn_scan(Arc::clone(db), Arc::clone(sink));
    Ok(workspace)
}

/// Persist the row before notifying the sidebar. Callers schedule history
/// discovery separately so a worktree can be registered without a live UI.
pub(crate) fn upsert_workspace(
    db: &crate::db::Db,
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
    fn codex_rename_only_retires_a_local_override_after_native_success() {
        let scratch = Scratch::new();
        let _guard = crate::history::scanner::tests::HomeGuard::set(&scratch.0);
        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        let home = scratch.0.join(".codex");
        let path = home.join("sessions/rollout-id.jsonl.zst");
        db.0.lock().execute(
            "INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms,title,custom_title)
             VALUES('codex','id','/ws',?1,8,10,'old','local')",
            [path.to_string_lossy()],
        ).unwrap();
        assert_eq!(rename_codex_in(&db, "missing", "abc", |_, _, _| unreachable!()).unwrap_err(),
            "CCGUI_SESSION_NOT_FOUND");
        let rejected = rename_codex_in(&db, "id", "new", |_, _, _| Err("unsupported".into()));
        assert!(rejected.unwrap_err().starts_with("CCGUI_CODEX_RENAME_FAILED:"));
        let current = || session_meta_by_id(&db, "codex", "id").unwrap().unwrap();
        assert_eq!(current().custom_title.as_deref(), Some("local"));
        assert_eq!(current().title, "old");
        rename_codex_in(&db, "id", "new😀", |root, id, name| {
            assert_eq!((root, id, name), (home.as_path(), "id", "new😀"));
            assert_eq!(current().title, "old");
            Ok(())
        }).unwrap();
        assert_eq!(current().custom_title, None);
        assert_eq!(current().title, "new😀");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("session_index.jsonl"), r#"{"id":"id","thread_name":"next"}"#).unwrap();
        assert!(super::super::codex_titles::sync(&db).unwrap());
        assert_eq!(current().title, "next");
        db.0.lock().execute("UPDATE sessions SET custom_title='legacy'", []).unwrap();
        rename_session_in(&db, "codex", "id", " ").unwrap();
        assert_eq!(current().custom_title, None);
        assert_eq!(current().title, "next");
        let moved = rename_codex_in(&db, "id", "later", |_, _, _| {
            db.0.lock().execute("UPDATE sessions SET file_path='other'", []).unwrap();
            Ok(())
        });
        assert!(moved.unwrap_err().starts_with("CCGUI_CODEX_TITLE_INDEX_FAILED:"));
        assert_eq!(current().title, "next");
        assert!(rename_codex_in(&db, "id", "different home", |_, _, _| unreachable!()).is_err());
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
        let key = (file.clone(), size, mtime_ms, String::new());
        let parsed = parse_session_file("omp", &file, &HashSet::new()).unwrap();
        let fold = subagent_fold(&parsed.messages);
        let stale = Arc::new(CachedSession { parsed, fold, footprint: 1 });
        let generation = PARSED_CACHE_GENERATION.load(std::sync::atomic::Ordering::SeqCst);
        forget_parsed_session(&file); // the save lands while that parse runs
        let served = publish_parse(key.clone(), &file, Arc::clone(&stale), false, generation);
        assert!(Arc::ptr_eq(&served, &stale));
        assert!(!PARSED_CACHE.lock().contains_key(&key));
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
        let unrelated = cached_session("omp", &other, &HashSet::new(), "", false).unwrap();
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
            "omp", &other, &HashSet::new(), "", false,
        ).unwrap()));
        let cache = PARSED_CACHE.lock();
        assert_eq!(cache.keys().filter(|key| key.0 == file).count(), 1);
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
        let unrelated = cached_session("opencode", &other, &HashSet::new(), "", false).unwrap();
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
            "opencode", &other, &HashSet::new(), "", false,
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
    fn codex_zst_rollout_scans_and_opens_after_in_place_compression() {
        use crate::history::scanner::{
            scan_with,
            tests::{write_zstd_jsonl, HomeGuard},
        };
        let scratch = Scratch::new();
        let _guard = HomeGuard::set(&scratch.0);
        let workspace = scratch.0.join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        db.0.lock()
            .execute(
                "INSERT INTO workspaces(id,path,name) VALUES('w',?1,'ws')",
                [workspace.to_string_lossy().as_ref()],
            )
            .unwrap();
        let dir = scratch.0.join(".codex/sessions/2026/12/22");
        let plain = dir.join("rollout-abc.jsonl");
        let compressed = dir.join("rollout-abc.jsonl.zst");
        let meta = json!({"type":"session_meta","payload":{"id":"abc","cwd":workspace}});
        let prompt = r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"查一下历史 🔎"}]}}"#;
        write_zstd_jsonl(&compressed, &[&format!("\u{feff}{meta}"), prompt]);
        std::fs::write(&plain, format!("{meta}\n{prompt}\n")).unwrap();
        let subagent = dir.join("rollout-sub.jsonl.zst");
        let child = json!({"type":"session_meta","payload":{
            "id":"sub","cwd":workspace,"source":{"subagent":true}
        }});
        write_zstd_jsonl(&subagent, &[&child.to_string(), prompt]);
        assert_eq!(scan_with(&db, || {}).unwrap().reparsed, 1);
        assert_eq!(session_file_path(&db, "codex", "abc").unwrap(), plain);
        std::fs::remove_file(plain).unwrap();
        assert_eq!(scan_with(&db, || {}).unwrap().reparsed, 1);
        assert!(super::super::discovery::is_codex_subagent_file(&subagent));
        let meta = session_meta_by_id(&db, "codex", "abc").unwrap().unwrap();
        assert_eq!(Path::new(&meta.file_path), compressed);
        assert_eq!(meta.title, "查一下历史 🔎");
        let page = load_session_page_blocking(&db, "codex", "abc", None, None, false).unwrap();
        assert_eq!(page.messages[0].text, meta.title);
        assert_eq!(scan_with(&db, || {}).unwrap().reparsed, 0);
    }

    #[test]
    fn codex_zst_remote_cache_round_trips_and_rejects_incomplete_or_oversized_frames() {
        use std::io::Read;
        let scratch = Scratch::new();
        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        let body = r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"remote"}]}}"#;
        let bytes = zstd_rollout(&[b"\xef\xbb\xbf".as_slice(), &codex_rollout("abc", body)].concat());
        let cache = scratch.0.join("digest.jsonl.zst");
        let save = |data: &[u8]| RemoteFetch::begin(cache.clone()).store("codex", "abc", data);
        save(&bytes).unwrap();
        let page = remote_session_page_blocking(&db, "codex", "abc", &cache, None, None, false).unwrap();
        assert_eq!(page.messages[0].text, "remote");
        let incomplete = &bytes[..bytes.len() - 1];
        assert!(save(incomplete).unwrap_err().contains("解压失败"));
        let large = std::io::Cursor::new(codex_rollout("abc", "")).chain(
            std::io::repeat(0).take(MAX_REMOTE_SESSION_BYTES + 1),
        );
        let large = zstd::encode_all(large, 0).unwrap();
        assert!(save(&large).unwrap_err().contains("解压后过大"));
        assert_eq!(std::fs::read(&cache).unwrap(), bytes);

        // Local reads must not turn a failed decoder into a partial success.
        std::fs::write(&cache, incomplete).unwrap();
        assert!(parse_session_file("codex", &cache, &HashSet::new()).is_err());
        assert!(super::super::scan_summary_file("codex", &cache, &HashSet::new()).is_err());
    }

    #[test]
    fn codex_zst_remote_paths_restrict_engine_directory_and_filename() {
        for root in ["sessions", "archived_sessions"] {
            let path = format!("/home/dev/.codex/{root}/rollout-abc.jsonl.zst");
            assert!(is_plausible_remote_session_path("codex", &path));
            assert!(!is_plausible_remote_session_path("dsh", &path));
            assert!(!is_plausible_remote_session_path("omp", &path));
        }
        for invalid in [
            "/tmp/rollout-abc.jsonl.zst",
            "/tmp/sessions/../rollout-abc.jsonl.zst",
            "/tmp/sessions/other.jsonl.zst",
            "/tmp/sessions/rollout-abc.jsonl.zstd",
        ] {
            assert!(!is_plausible_remote_session_path("codex", invalid));
        }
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

    const COMPRESSED_ROLLOUT: &str = "/home/dev/.codex/sessions/2026/12/16/rollout-abc.jsonl.zst";
    const PLAIN_ROLLOUT: &str = "/home/dev/.codex/sessions/2026/12/16/rollout-abc.jsonl";
    const SESSION_A: &str = "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b";

    fn zstd_rollout(bytes: &[u8]) -> Vec<u8> {
        zstd::stream::encode_all(bytes, 1).unwrap()
    }

    /// 带 session_meta 头的合法 Codex rollout;body 区分不同次拉取的内容。
    fn codex_rollout(session_id: &str, body: &str) -> Vec<u8> {
        format!(
            "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{session_id}\",\"cwd\":\"/ws\"}}}}\n{body}"
        )
        .into_bytes()
    }

    /// 缓存目录里除目标文件外的残留(临时文件等)。
    fn stray_cache_files(dir: &Path, cache_name: &str) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name != cache_name)
            .collect()
    }

    #[test]
    fn remote_compressed_rollout_keeps_existing_delete_guards() {
        assert!(is_plausible_remote_session_path("codex", COMPRESSED_ROLLOUT));
        assert!(!is_plausible_remote_session_path("claude", COMPRESSED_ROLLOUT));
        for path in [PLAIN_ROLLOUT, COMPRESSED_ROLLOUT] {
            let script = remote_session_delete_script("codex", path).unwrap();
            assert!(script.contains("CCGUI_SESSION_DELETE_REFUSED"));
        }
        let invalid = "/home/dev/.codex/sessions/other.jsonl.zst";
        assert!(remote_session_delete_script("codex", invalid).is_err());
    }

    #[test]
    fn remote_fetch_script_follows_links_and_hard_caps_the_read() {
        let script = remote_session_fetch_script(COMPRESSED_ROLLOUT);
        assert!(script.starts_with("set -o pipefail; "));
        // -L:符号链接按真实文件大小判断,而不是链接本身的长度。
        assert!(script.contains(&format!("stat -L -c %s -- '{COMPRESSED_ROLLOUT}'")));
        assert!(script.contains(&format!("-le {MAX_REMOTE_SESSION_BYTES}")));
        // 读取本身封顶在上限 + 1 字节:stat 之后文件再增长也不会无限输出。
        assert!(script.contains(&format!(
            "head -c {} -- '{COMPRESSED_ROLLOUT}' | base64 -w0",
            MAX_REMOTE_SESSION_BYTES + 1
        )));
        // 远端只做有界读取和编码,解压留在本地。
        assert!(!script.contains("zstd"));
        assert!(!script.contains("cat "));
    }

    #[test]
    fn remote_transfer_receive_cap_bounds_encoded_payload() {
        use base64::Engine as _;
        // base64(64 MiB + 1) = 89_478_488 字符,再加 16 字节换行余量。
        assert_eq!(remote_transfer_receive_cap(MAX_REMOTE_SESSION_BYTES), 89_478_488 + 16);

        let at_limit = vec![0u8; 65];
        let encoded_at_limit = base64::engine::general_purpose::STANDARD.encode(&at_limit);
        assert!(encoded_at_limit.len() <= remote_transfer_receive_cap(64));

        let beyond = vec![0u8; 100];
        let encoded_beyond = base64::engine::general_purpose::STANDARD.encode(&beyond);
        assert!(encoded_beyond.len() > remote_transfer_receive_cap(64));
    }

    #[test]
    fn remote_zstd_transcript_is_decoded_locally() {
        let scratch = Scratch::new();
        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        let body = concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":"中文 🚀"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":"回答"}}"#,
        );
        let header = codex_rollout(SESSION_A, "");
        let packed = [zstd_rollout(&header), zstd_rollout(body.as_bytes())].concat();
        let plain = [header.as_slice(), body.as_bytes()].concat();
        for (name, bytes) in [("chat.jsonl.zst", packed), ("chat.jsonl", plain)] {
            let fetch = RemoteFetch::begin(scratch.0.join(name));
            fetch.store("codex", SESSION_A, &bytes).unwrap();
            assert_eq!(std::fs::read(&fetch.path).unwrap(), bytes);
            let page = |before| remote_session_page_blocking(
                &db, "codex", SESSION_A, &fetch.path, Some(1), before, false,
            ).unwrap();
            let recent = page(None);
            assert_eq!(recent.messages[0].text, "回答");
            let earlier = page(Some(recent.next_before.unwrap()));
            assert_eq!(earlier.messages[0].text, "中文 🚀");
            assert!(earlier.next_before.is_none());
        }
    }

    #[test]
    fn remote_zstd_transcript_rejects_truncated_frame() {
        let mut bytes = zstd_rollout(&codex_rollout(SESSION_A, ""));
        bytes.extend(zstd_rollout(b"{\"type\":\"response_item\",\"payload\":\"hello\"}\n"));
        bytes.pop();
        let error = validate_remote_codex(&bytes, true, SESSION_A, MAX_REMOTE_SESSION_BYTES)
            .unwrap_err();
        assert!(error.contains("解压失败"), "{error}");
    }

    #[test]
    fn remote_zstd_transcript_enforces_decoded_output_limit() {
        assert_eq!(MAX_REMOTE_SESSION_BYTES, 64 * 1024 * 1024);
        let within = codex_rollout(SESSION_A, &"a".repeat(200));
        let limit = within.len() as u64;
        validate_remote_codex(&zstd_rollout(&within), true, SESSION_A, limit).unwrap();
        let over = codex_rollout(SESSION_A, &"a".repeat(201));
        let error = validate_remote_codex(&zstd_rollout(&over), true, SESSION_A, limit)
            .unwrap_err();
        assert!(error.contains("解压后过大"), "{error}");

        let scratch = Scratch::new();
        let fetch = RemoteFetch::begin(scratch.0.join("session.jsonl.zst"));
        let error = fetch.store("codex", SESSION_A, &vec![0; MAX_REMOTE_SESSION_BYTES as usize + 1])
            .unwrap_err();
        assert!(error.contains("远程会话文件超过上限"), "{error}");
        assert!(!fetch.path.exists());
    }

    #[test]
    fn failed_remote_transcript_decode_preserves_cached_transcript() {
        let scratch = Scratch::new();
        let fetch = RemoteFetch::begin(scratch.0.join("session.jsonl.zst"));
        let good = zstd_rollout(&codex_rollout(SESSION_A, "previous\n"));
        std::fs::write(&fetch.path, &good).unwrap();
        let replacement = zstd_rollout(&codex_rollout(SESSION_A, "replacement\n"));
        let truncated = &replacement[..replacement.len() / 2];
        let error = fetch.store("codex", SESSION_A, truncated).unwrap_err();
        assert!(error.contains("解压失败"), "{error}");
        assert_eq!(std::fs::read(&fetch.path).unwrap(), good);
        assert!(stray_cache_files(&scratch.0, "session.jsonl.zst").is_empty());

        fetch.store("codex", SESSION_A, &replacement).unwrap();
        assert_eq!(std::fs::read(&fetch.path).unwrap(), replacement);
        assert!(stray_cache_files(&scratch.0, "session.jsonl.zst").is_empty());
    }

    #[test]
    fn remote_codex_transcript_with_other_session_identity_is_rejected() {
        for compressed in [true, false] {
            let scratch = Scratch::new();
            let name = if compressed { "session.jsonl.zst" } else { "session.jsonl" };
            let path = scratch.0.join(name);
            let encode = |bytes: &[u8]| if compressed { zstd_rollout(bytes) } else { bytes.to_vec() };
            let save = |bytes: &[u8]| RemoteFetch::begin(path.clone()).store("codex", SESSION_A, bytes);
            let requested = encode(&codex_rollout(SESSION_A, "A\n"));
            save(&requested).unwrap();
            let other = encode(&codex_rollout("other", "B\n"));
            let error = save(&other).unwrap_err();
            assert!(error.contains("身份不匹配"), "{error}");
            assert_eq!(std::fs::read(&path).unwrap(), requested);

            let anonymous = encode(b"{\"type\":\"response_item\",\"payload\":\"B\"}\n");
            assert!(save(&anonymous).unwrap_err().contains("session_meta"));
            assert_eq!(std::fs::read(&path).unwrap(), requested);
            // A pre-upgrade cache hit must also prove its identity.
            std::fs::write(&path, &other).unwrap();
            assert!(save(&other).unwrap_err().contains("身份不匹配"));
            let grown = encode(&codex_rollout(SESSION_A, "A2\n"));
            save(&grown).unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), grown);
            assert!(stray_cache_files(&scratch.0, name).is_empty());
        }
    }

    #[test]
    fn remote_non_codex_transcript_skips_codex_identity_check() {
        let scratch = Scratch::new();
        let fetch = RemoteFetch::begin(scratch.0.join("session.jsonl"));
        let bytes = b"{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}\n";
        fetch.store("claude", "session-1", bytes).unwrap();
        assert_eq!(std::fs::read(&fetch.path).unwrap(), bytes);
    }

    #[test]
    fn concurrent_remote_transcript_saves_all_succeed_and_leave_only_the_cache() {
        let scratch = Scratch::new();
        let path = scratch.0.join("session.jsonl.zst");
        let mut handles = Vec::new();
        let start = Arc::new(std::sync::Barrier::new(4));
        for worker in 0..4 {
            let path = path.clone();
            let start = Arc::clone(&start);
            handles.push(std::thread::spawn(move || {
                let mut saved = Vec::new();
                for round in 0..5 {
                    let fetch = RemoteFetch::begin(path.clone());
                    let body = format!("worker {worker} round {round}\n");
                    let bytes = zstd_rollout(&codex_rollout(SESSION_A, &body));
                    start.wait();
                    let result = fetch.store("codex", SESSION_A, &bytes);
                    saved.push((fetch.ticket, bytes, result));
                }
                saved
            }));
        }
        let mut saved = Vec::new();
        for handle in handles {
            saved.extend(handle.join().unwrap());
        }
        assert_eq!(saved.len(), 20);
        for (ticket, _, result) in &saved {
            assert!(result.is_ok(), "ticket {ticket} 保存失败: {result:?}");
        }
        let newest = saved.iter().max_by_key(|(ticket, ..)| *ticket).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), newest.1);
        assert!(stray_cache_files(&scratch.0, "session.jsonl.zst").is_empty());
    }

    #[test]
    fn late_remote_transcript_response_does_not_overwrite_newer_cache() {
        let scratch = Scratch::new();
        let path = scratch.0.join("session.jsonl.zst");
        let other = RemoteFetch::begin(scratch.0.join("other.jsonl.zst"));
        let newer = zstd_rollout(&codex_rollout(SESSION_A, "newer\n"));
        let older = zstd_rollout(&codex_rollout(SESSION_A, "older\n"));
        // Repeat with unchanged bytes. The cache hit must advance the ticket too.
        for _ in 0..2 {
            let late = RemoteFetch::begin(path.clone());
            RemoteFetch::begin(path.clone()).store("codex", SESSION_A, &newer).unwrap();
            late.store("codex", SESSION_A, &older).unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), newer);
        }
        other.store("codex", SESSION_A, &older).unwrap();
        assert_eq!(std::fs::read(&other.path).unwrap(), older);
    }

    #[test]
    fn failed_or_cancelled_remote_fetch_does_not_block_an_earlier_success() {
        let scratch = Scratch::new();
        let path = scratch.0.join("session.jsonl.zst");
        let earlier = RemoteFetch::begin(path.clone());
        let failed = RemoteFetch::begin(path.clone());
        assert!(failed.store("codex", SESSION_A, b"broken").is_err());
        drop(RemoteFetch::begin(path.clone()));
        let valid = zstd_rollout(&codex_rollout(SESSION_A, "answer\n"));
        earlier.store("codex", SESSION_A, &valid).unwrap();
        assert_eq!(std::fs::read(path).unwrap(), valid);
    }

    #[test]
    fn remote_cache_replacement_invalidates_equal_size_same_mtime_page() {
        let scratch = Scratch::new();
        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        let path = scratch.0.join("session.jsonl");
        let save = |text: &str| {
            let body = serde_json::json!({
                "type":"response_item","payload":{"type":"message","role":"assistant","content":text}
            });
            RemoteFetch::begin(path.clone())
                .store("codex", SESSION_A, &codex_rollout(SESSION_A, &body.to_string())).unwrap();
        };
        let page = || remote_session_page_blocking(
            &db, "codex", SESSION_A, &path, None, None, false,
        ).unwrap();
        save("old");
        let original = super::super::stat_signature(&path).unwrap();
        let time = std::fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(assistant_text(&page()), "old");
        save("new");
        restore_modified(&path, time);
        assert_eq!(super::super::stat_signature(&path).unwrap(), original);
        assert_eq!(assistant_text(&page()), "new");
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

    fn history_cache(messages: Vec<Message>) -> CachedSession {
        CachedSession {
            fold: subagent_fold(&messages),
            parsed: ParsedSession { messages },
            footprint: 0,
        }
    }

    #[test]
    fn serialized_task_bindings_match_across_cuts_and_reused_ids() {
        let mut rows = Vec::new();
        for (i, state) in ["running", "paused", "completed", "stopped", "failed"].iter().enumerate() {
            let seq = i as i64 * 2 + 1;
            let mut call = plain(seq, "tool");
            call.text = "Worker".into();
            call.tool_call_id = Some(format!("call-{i}"));
            call.args = Some(json!({"command":"sleep 2"}));
            if i == 4 {
                call.result = Some(json!({"isError":true,"receiptOrder":seq + 2}));
            }
            let mut report = plain(seq + 1, "__agent_status__");
            report.result = Some(json!({"claudeTask":{
                "id":"reused","run_id":format!("run-{i}"),"tool_use_id":format!("call-{i}"),
                "status":state
            }}));
            rows.extend([call, report]);
        }
        let mut across = plain(11, "tool");
        across.text = "Worker".into();
        across.tool_call_id = Some("across".into());
        rows.push(across);
        rows.extend((12..130).map(|seq| plain(seq, "assistant")));
        let mut late = plain(130, "__agent_status__");
        late.result = Some(json!({"claudeTask":{
            "id":"reused","run_id":"later","tool_use_id":"across","status":"running"
        }}));
        let mut ambiguous = plain(131, "__agent_status__");
        ambiguous.result = Some(json!({"claudeTask":{"id":"reused","status":"failed"}}));
        rows.extend([late, ambiguous]);
        let cached = history_cache(rows);
        let task_rows = |limit| {
            let page = page_from_cached(&cached, Some(limit), None);
            let wire: serde_json::Value = serde_json::from_slice(&serde_json::to_vec(&page).unwrap()).unwrap();
            wire["subagentHistory"].as_array().unwrap().iter()
                .chain(wire["messages"].as_array().unwrap())
                .filter(|row| row["role"] == "tool" || row["role"] == "__agent_status__")
                .cloned().collect::<Vec<_>>()
        };
        let small = task_rows(100);
        assert_eq!(small, task_rows(500));
        assert_eq!(small.len(), 13);
        assert_eq!(small[8]["receiptOrder"], 11);
        assert_eq!(small[9]["receiptOrder"], 10);
        assert_eq!(small[10]["toolCallId"], "across");
        assert!(small[12]["result"]["claudeTask"].get("tool_use_id").is_none());
    }

    #[test]
    fn summarized_output_is_utf8_bounded_and_the_original_is_addressable() {
        let mut call = plain(1, "tool");
        call.text = "Bash".into();
        call.tool_call_id = Some("c".into());
        let output = format!("{}🦀trailing", "中".repeat(341));
        call.result = Some(json!({"aggregatedOutput":output,"exitCode":2}));
        let cached = history_cache(vec![call, plain(2, "assistant"), plain(3, "assistant")]);
        let page = page_from_cached(&cached, Some(1), None);
        let preview = page.subagent_history[0].result.as_ref().unwrap();
        assert_eq!(preview["aggregatedOutput"], "中".repeat(341));
        assert_eq!(preview["outputTruncated"], true);
        assert_eq!(preview["exitCode"], 2);
        let original = page_from_cached(&cached, Some(1), Some(2));
        assert_eq!(original.messages[0].result.as_ref().unwrap()["aggregatedOutput"], output);
        let exact = json!({"aggregatedOutput":"🦀".repeat(256)});
        assert_eq!(summary_result(&exact), exact);
    }

    #[test]
    fn page_with_256_old_failures_fits_the_budget_and_can_reload_complete_logs() {
        let mut rows = Vec::new();
        let output = "x".repeat(32 * 1024);
        for seq in 1..=256 {
            let mut row = plain(seq, "tool");
            row.text = "Bash".into();
            row.tool_call_id = Some(format!("call-{seq}"));
            row.result = Some(json!({"aggregatedOutput":output,"isError":true}));
            rows.push(row);
        }
        rows.extend((257..=356).map(|seq| plain(seq, "assistant")));
        let cached = history_cache(rows);
        let page = page_from_cached(&cached, Some(100), None);
        assert_eq!(page.messages.len(), 100);
        assert_eq!(page.subagent_history.len(), 256);
        assert!(serde_json::to_vec(&page).unwrap().len() <= PAGE_BYTES_BUDGET);
        for row in &page.subagent_history {
            let result = row.result.as_ref().unwrap();
            assert_eq!(result["isError"], true);
            assert_eq!(result["outputTruncated"], true);
            assert!(result["aggregatedOutput"].as_str().unwrap().len() <= OUTPUT_PREVIEW_BYTES);
        }
        let full = page_from_cached(&cached, Some(1), Some(129));
        assert_eq!(full.messages[0].tool_call_id.as_deref(), Some("call-128"));
        assert_eq!(full.messages[0].result.as_ref().unwrap()["aggregatedOutput"], output);
    }

    #[test]
    fn claude_task_with_a_distant_unqualified_status_survives_the_visible_cut() {
        for status in ["running", "paused", "stopped", "completed", "failed"] {
            let mut call = plain(1, "tool");
            call.text = "Bash".into();
            call.tool_call_id = Some("call".into());
            call.args = Some(json!({"command":"sleep 1","run_in_background":true}));
            let mut started = plain(2, "__agent_status__");
            started.result = Some(json!({"claudeTask":{
                "id":"t","tool_use_id":"call","event":"started","status":"running"
            }}));
            let mut rows = vec![call, started];
            rows.extend((3..=112).map(|seq| {
                let mut row = plain(seq, "tool");
                row.text = "Read".into();
                row
            }));
            let mut update = plain(113, "__agent_status__");
            update.result = Some(json!({"claudeTask":{"id":"t","status":status}}));
            rows.push(update);
            let cached = history_cache(rows);
            let project = |limit| {
                let page = serde_json::to_value(page_from_cached(&cached, Some(limit), None)).unwrap();
                page["subagentHistory"].as_array().unwrap().iter()
                    .chain(page["messages"].as_array().unwrap())
                    .filter(|row| row["text"] != "Read").cloned().collect::<Vec<_>>()
            };
            let small = project(100);
            assert_eq!(small, project(500));
            assert_eq!(small.len(), 3);
            assert_eq!(small[0]["toolCallId"], small[1]["result"]["claudeTask"]["tool_use_id"]);
            assert_eq!(small[2]["result"]["claudeTask"]["status"], status);
        }
    }

    #[test]
    fn aggregate_budget_counts_escaping_fold_cursor_and_usage_without_losing_calls() {
        let mut rows: Vec<_> = (1..=380).map(|seq| {
            let mut row = plain(seq, "tool");
            row.text = "Bash".into();
            row.tool_call_id = Some(format!("call-{seq}"));
            row.result = Some(json!({"aggregatedOutput":"\u{0001}".repeat(1200),"status":"completed"}));
            row
        }).collect();
        rows[0].usage = Some(json!({"input_tokens":42}));
        rows.extend((381..=481).map(|seq| plain(seq, "assistant")));
        let cached = history_cache(rows);
        let page = page_from_cached(&cached, Some(100), None);
        assert_eq!(page.messages.len(), 100);
        assert_eq!(page.subagent_history.iter().filter(|m| m.role == "tool").count(), 380);
        assert!(serde_json::to_vec(&page).unwrap().len() <= PAGE_BYTES_BUDGET);
        assert_eq!(page.latest_usage.unwrap()["input_tokens"], 42);
        let mut cursor = page.next_before;
        let mut seen = page.messages.len();
        while let Some(before) = cursor {
            let older = page_from_cached(&cached, Some(500), cursor);
            assert!(serde_json::to_vec(&older).unwrap().len() <= PAGE_BYTES_BUDGET);
            assert!(!older.messages.is_empty());
            assert!(older.next_before < Some(before));
            seen += older.messages.len();
            cursor = older.next_before;
        }
        assert_eq!(seen, 481);
    }

    #[test]
    fn paged_history_keeps_old_background_bash_call_and_failure_receipt() {
        let mut bash = plain(0, "tool");
        bash.text = "bash · sleep 30".into();
        bash.tool_call_id = Some("background-bash-1".into());
        bash.args = Some(json!({"command": "sleep 30"}));
        bash.result = Some(json!({"aggregatedOutput": "Command running in background"}));
        let mut messages = vec![bash];
        let mut started = plain(1, "__agent_status__");
        started.result = Some(json!({"claudeTask": {
            "id": "bg-1", "run_id": "run1", "tool_use_id": "background-bash-1", "status": "running"
        }}));
        messages.push(started);
        messages.extend((2..=111).map(|seq| {
            let mut read = plain(seq, "tool");
            read.text = format!("Read · file-{seq}.txt");
            read.tool_call_id = Some(format!("read-{seq}"));
            read
        }));
        let mut failure = plain(112, "__agent_status__");
        failure.result = Some(json!({"claudeTask": {
            "id": "bg-1", "run_id": "run1", "status": "failed", "summary": "Exit code 1"
        }}));
        messages.push(failure);

        let fold = subagent_fold(&messages);
        let cached = CachedSession { parsed: ParsedSession { messages }, fold, footprint: 0 };
        let page = page_from_cached(&cached, Some(100), None);
        let full = page_from_cached(&cached, Some(500), None);
        assert_eq!(page.messages.iter().filter(|m| m.role != "__agent_status__").count(), 100);
        assert_eq!(full.messages.iter().filter(|m| m.role != "__agent_status__").count(), 111);

        let summarized_call = page.subagent_history.iter().find(|m| m.tool_call_id.as_deref() == Some("background-bash-1") && m.args.is_some()).expect("old Bash call identity survives pagination");
        assert_eq!(summarized_call.args.as_ref().unwrap()["command"], "sleep 30");
        assert_ne!(summarized_call.result.as_ref().and_then(|r| r.get("isError")).and_then(serde_json::Value::as_bool), Some(true));
        assert_eq!(summarized_call.result.as_ref().unwrap()["aggregatedOutput"], "Command running in background");
        let startup = page.subagent_history.iter().find(|m| m.role == "__agent_status__" && m.result.as_ref().and_then(|r| r.get("claudeTask")).and_then(|task| task.get("status")).and_then(serde_json::Value::as_str) == Some("running")).expect("startup task identity survives pagination");
        assert_eq!(startup.result.as_ref().unwrap()["claudeTask"]["tool_use_id"], "background-bash-1");
        assert_eq!(startup.result.as_ref().unwrap()["claudeTask"]["run_id"], "run1");

        let failed_tasks = |messages: &[Message]| -> Vec<serde_json::Value> {
            messages.iter().filter_map(|message| {
                let task = message.result.as_ref()?.get("claudeTask")?;
                (task.get("status").and_then(serde_json::Value::as_str) == Some("failed")).then(|| task.clone())
            }).collect()
        };
        let page_failed = failed_tasks(&page.messages);
        let full_failed = failed_tasks(&full.messages);
        assert_eq!(page_failed.len(), 1, "background failure notification survives pagination");
        assert_eq!(page_failed, full_failed, "paged failed-task state/count matches the full page");
        assert_eq!(page_failed[0]["id"], "bg-1");
        assert_eq!(page_failed[0]["run_id"], "run1");
        assert_eq!(page_failed[0]["status"], "failed");
        assert!(page_failed[0].get("tool_use_id").is_none(), "failure notification omits tool_use_id");
        assert!(full.messages.iter().any(|m| m.tool_call_id.as_deref() == Some("background-bash-1") && m.args.is_some()));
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
            assert!(error.contains("remove "), "{error}");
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
    fn codex_zst_delete_refuses_transitions_then_cleans_original_backups() {
        use crate::history::scanner::tests::write_zstd_jsonl;
        let scratch = Scratch::new();
        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        let dir = scratch.0.join("sessions");
        let plain = dir.join("rollout-abc.jsonl");
        let packed = dir.join("rollout-abc.jsonl.zst");
        let backup = dir.join("rollout-abc.jsonl.ccgui-backup");
        let images = dir.join("rollout-abc.jsonl.ccgui-originals-test");
        let unrelated = dir.join("rollout-other.jsonl.ccgui-originals-test");
        let meta = r#"{"type":"session_meta","payload":{"id":"abc","cwd":"/ws"}}"#;
        write_zstd_jsonl(&packed, &[meta]);
        std::fs::write(&plain, meta).unwrap();
        for path in [&backup, &images, &unrelated] {
            std::fs::write(path, "private backup").unwrap();
        }
        register_history_source(&db, "codex", "abc", &plain);
        let refuse = || {
            assert_eq!(
                delete_session_blocking(&db, "codex", "abc").unwrap_err(),
                "CCGUI_SESSION_DELETE_REFUSED"
            );
            assert!(session_meta_by_id(&db, "codex", "abc").unwrap().is_some());
            assert!(backup.exists() && images.exists() && unrelated.exists());
        };
        refuse();
        assert!(plain.exists() && packed.exists());
        std::fs::remove_file(&plain).unwrap();
        refuse();
        assert!(packed.exists());
        db.0.lock().execute("UPDATE sessions SET file_path=?1", [packed.to_string_lossy()]).unwrap();
        std::fs::write(&plain, meta).unwrap();
        refuse();
        std::fs::remove_file(&plain).unwrap();
        write_zstd_jsonl(&packed, &[&meta.replace("abc", "other")]);
        refuse();
        write_zstd_jsonl(&packed, &[meta]);
        delete_session_blocking(&db, "codex", "abc").unwrap();
        assert!(!packed.exists() && !backup.exists() && !images.exists());
        assert!(unrelated.exists());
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

        delete_session_with_backups("codex", child_id, &child).unwrap();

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
    fn codex_zst_remote_delete_refuses_ambiguous_siblings() {
        let scratch = Scratch::new();
        let dir = scratch.0.join("remote user's data/sessions");
        std::fs::create_dir_all(&dir).unwrap();
        let plain = dir.join("rollout-abc.jsonl");
        let packed = dir.join("rollout-abc.jsonl.zst");
        let backup = dir.join("rollout-abc.jsonl.ccgui-backup");
        for path in [&plain, &packed, &backup] {
            std::fs::write(path, "private").unwrap();
        }
        for path in [&plain, &packed] {
            assert!(!run_remote_delete_script("codex", path).status.success());
            assert!(plain.exists() && packed.exists() && backup.exists());
        }
        std::fs::remove_file(&plain).unwrap();
        assert!(!run_remote_delete_script("codex", &plain).status.success());
        assert!(run_remote_delete_script("codex", &packed).status.success());
        assert!(!packed.exists() && !backup.exists());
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
