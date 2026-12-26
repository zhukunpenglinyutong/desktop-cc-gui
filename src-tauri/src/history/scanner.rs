use super::discovery::{
    codebuddy_transcripts, codex_candidates, discover_agy, discover_claude, discover_codebuddy_in,
    discover_grok, discover_kimi, discover_minimax, discover_opencode, discover_qoder,
    dsh_candidates, identify_head, is_codex_subagent_file, is_dsh_subagent_file,
    qoder_transcript_conflicts_with_workspace,
    opencode_db_updated_times, opencode_db_visible_sessions, opencode_tree_file_superseded,
    opencode_tree_root, path_is_under, pi_family_candidates,
};
use super::{same_or_child, scan_summary_file, split_opencode_db_path, stat_signature, ScanSummary};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

// Scanning and deletion must agree on disk + index state. In particular, a
// scan that parsed a file before deletion must not upsert it afterwards.
pub(super) static SCAN_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// Bump when indexed title or preview derivation changes so unchanged files
/// are rebuilt from the current normalized history rows rather than trusted as
/// current. v9: envelope/title-noise migration (<local-command-*>,
/// slash-prefixed titles). v10: internal frames are hidden only when a live
/// capture validator recorded their identity, so summaries derived by the
/// older "any JSON-valid frame" guess are stale.
/// v12：原生标题状态独立存储；迁移时保留已有 GUI 自定义名。
/// v13：纯图片消息也能使会话可见，升级自 v12 时只需复核原先计数为零的记录。
/// v14：Codex 导入轮次中的工具和通知不再参与标题、预览和正文搜索。
/// v15：清除嵌套指令、BOM 和截断环境信息，重建受影响的 Codex 标题和搜索正文。
/// 使用独立标识，避免与已经在本地将版本号加到 15 的修补版冲突。
pub(super) const TITLE_VERSION: &str = "15-codex-1673";

/// Compaction rows affect the sidebar count, timestamp and last real reply
/// even when the title and source file have not changed. Migrate only engines
/// with changed extraction, independently of the older title migrations.
/// v2 changes only Codex's turn matching. Earlier upgrades still need the
/// original Pi/OMP/Claude migration, including installs without a stamp.
const COMPACTION_VERSION: &str = "2";

// ==================== Scan ====================

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanReport {
    pub scanned: usize,
    pub reparsed: usize,
    pub reused: usize,
}

/// One candidate session file on disk, identified lazily.
struct Candidate {
    engine: &'static str,
    path: PathBuf,
    /// Session id known from the filename/index without reading the file.
    known_id: Option<String>,
    /// Workspace attribution without reading the file (filename-keyed engines).
    known_workspace: Option<String>,
}

/// The scan only ever needs the
/// db and the event sink, so callers pass those two directly.
fn scan_with_sink(
    db: &crate::db::Db,
    sink: &Arc<crate::event_sink::EventSink>,
) -> Result<ScanReport, String> {
    let guard = SCAN_LOCK.lock();
    let changed_sink = Arc::clone(sink);
    let progress_sink = Arc::clone(sink);
    scan_inner(
        db,
        move || changed_sink.emit_sessions_changed(),
        move |p| progress_sink.emit_scan_progress(p),
        &guard,
    )
}

/// The scan itself, decoupled from the event sink for testing.
pub fn scan_with(db: &crate::db::Db, on_changed: impl Fn()) -> Result<ScanReport, String> {
    let guard = SCAN_LOCK.lock();
    scan_with_guard(db, on_changed, &guard)
}

/// Deletion keeps this guard until both the file and database rows are gone.
pub(super) fn scan_with_guard(
    db: &crate::db::Db,
    on_changed: impl Fn(),
    guard: &parking_lot::MutexGuard<'_, ()>,
) -> Result<ScanReport, String> {
    scan_inner(db, on_changed, |_| {}, guard)
}

// ---------- phase helpers (each stage is lock-free except where noted) ----------

/// Enumerate every candidate session file (filename/index engines use no content).
fn gather_candidates(workspaces: &[String], _db: &crate::db::Db) -> Result<Vec<Candidate>, String> {
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut seen_paths: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    // CodeBuddy project dirs are CLI-private, so attribution needs each
    // transcript's recorded cwd. Its bounded cache reads only new/changed heads,
    // once per file rather than once per workspace.
    let codebuddy = codebuddy_transcripts();
    #[cfg(windows)]
    {
        let roots: Vec<_> = workspaces.iter().map(PathBuf::from).collect();
        let mut files = discover_agy(&roots, _db)?;
        files.sort_unstable_by(|a, b| a.session_id.cmp(&b.session_id));
        for file in files {
            if seen_paths.insert(file.file_path.clone()) {
                candidates.push(Candidate {
                    engine: file.engine,
                    path: file.file_path,
                    known_id: Some(file.session_id),
                    known_workspace: Some(file.workspace_path),
                });
            }
        }
    }
    for workspace_path in workspaces {
        let workspace = PathBuf::from(workspace_path);
        // Filename/index-keyed engines identify cheaply per workspace.
        #[cfg(not(windows))]
        let agy = discover_agy(std::slice::from_ref(&workspace));
        #[cfg(windows)]
        let agy = std::iter::empty();
        for file in discover_claude(&workspace)
            .into_iter()
            .chain(discover_kimi(&workspace))
            .chain(discover_grok(&workspace))
            .chain(agy)
            .chain(discover_minimax(&workspace))
            .chain(discover_qoder(
                &workspace,
                crate::engine::qoder::QoderDistribution::Global,
            ))
            .chain(discover_qoder(
                &workspace,
                crate::engine::qoder::QoderDistribution::Cn,
            ))
            .chain(discover_opencode(&workspace))
            .chain(discover_codebuddy_in(&codebuddy, &workspace))
        {
            if seen_paths.insert(file.file_path.clone()) {
                candidates.push(Candidate {
                    engine: file.engine,
                    path: file.file_path,
                    known_id: Some(file.session_id),
                    known_workspace: Some(file.workspace_path),
                });
            }
        }
    }
    // Head-keyed engines: enumerate once, attribute by content on change.
    for (engine, paths) in [
        ("codex", codex_candidates()),
        ("pi", pi_family_candidates(".pi")),
        ("omp", pi_family_candidates(".omp")),
        ("dsh", dsh_candidates()),
    ] {
        for path in paths {
            if seen_paths.insert(path.clone()) {
                candidates.push(Candidate {
                    engine,
                    path,
                    known_id: None,
                    known_workspace: None,
                });
            }
        }
    }
    Ok(candidates)
}

fn discovered_under(candidate: &Path, root: &Path) -> bool {
    if same_or_child(candidate, root) {
        return true;
    }
    // The CLI and workspace picker can use different drive casing or the
    // Win32 verbatim prefix for the same directory.
    #[cfg(windows)]
    if let (Ok(candidate), Ok(root)) = (candidate.canonicalize(), root.canonicalize()) {
        return same_or_child(&candidate, &root);
    }
    false
}

/// Index a just-announced session on first use. CLI session ids can arrive
/// before the periodic scan or even before the transcript is on disk.
pub(crate) fn index_discovered_session(
    db: &crate::db::Db,
    engine: &str,
    session_id: &str,
    workspace: Option<&str>,
    validate: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<Option<PathBuf>, String> {
    if session_id.is_empty() || !crate::config::ENGINES.contains(&engine) {
        return Ok(None);
    }
    let registered = db.workspace_paths()?;
    let roots = match workspace.filter(|path| !path.is_empty()) {
        Some(path) if Path::new(path).is_absolute()
            && registered.iter().any(|root| discovered_under(Path::new(path), Path::new(root))) =>
        {
            vec![path.to_string()]
        }
        Some(_) => return Ok(None),
        None => registered,
    };
    if roots.is_empty() {
        return Ok(None);
    }

    let _scan = SCAN_LOCK.lock();
    if let Some(existing) = super::reader::session_meta_by_id(db, engine, session_id)? {
        let path = PathBuf::from(existing.file_path);
        if stat_signature(&path).is_some() {
            validate(&path)?;
            return Ok(Some(path));
        }
    }
    let candidates = gather_candidates(&roots, db)?;
    let mut pi_aliases = std::collections::BTreeMap::new();
    if candidates.iter().any(|candidate| candidate.engine == "pi") {
        pi_aliases = crate::workspace_extensions::pi_aliases(db)?;
        pi_aliases.retain(|root, _| !roots.contains(root));
    }
    let candidate = candidates.into_iter()
        .filter(|candidate| candidate.engine == engine)
        .find_map(|mut candidate| {
            let (id, cwd) = match (candidate.known_id.take(), candidate.known_workspace.take()) {
                (Some(id), Some(cwd)) => (id, cwd),
                _ => identify_head(engine, &candidate.path)?,
            };
            let cwd = if engine == "pi" {
                pi_aliases.get(&cwd).cloned().unwrap_or(cwd)
            } else {
                cwd
            };
            if id != session_id || !roots.iter().any(|root| discovered_under(Path::new(&cwd), Path::new(root))) {
                return None;
            }
            candidate.known_id = Some(id);
            candidate.known_workspace = Some(cwd);
            Some(candidate)
        });
    let Some(candidate) = candidate else { return Ok(None); };
    validate(&candidate.path)?;
    let Some(signature) = stat_signature(&candidate.path) else { return Ok(None); };
    let (hashes, frame_signature) = db.accepted_internal_frames(engine, session_id)?;
    let frames = crate::db::AcceptedFrameSet { hashes, signature: frame_signature };
    let accepted = HashMap::from([(engine.to_string(), HashMap::from([(session_id.to_string(), frames)]))]);
    let row = prepare_candidate(&candidate, signature, &HashMap::new(), &HashSet::new(), &roots, &pi_aliases, &accepted)?;
    if let Some(row) = row {
        upsert_rows(db, &[row], &HashSet::new(), None, false, false)?;
        return Ok(Some(candidate.path));
    }
    Ok(None)
}

/// Stat every candidate and fold (path, size, mtime) into one signature. The
/// recorded accepted-frame table signature folds in too: recording a new frame
/// identity changes derived history without touching any session file, and a
/// matching global signature would otherwise skip the scan entirely.
fn stat_all(
    workspaces: &[String],
    candidates: &[Candidate],
    accepted_signature: &str,
) -> (Vec<Option<(i64, i64)>>, String) {
    let mut signature_hasher = Sha256::new();
    signature_hasher.update(format!("v{}|", crate::db::CACHE_VERSION).as_bytes());
    signature_hasher.update(accepted_signature.as_bytes());
    signature_hasher.update(b"codex_home=");
    signature_hasher.update(crate::engine::codex_home().to_string_lossy().as_bytes());
    signature_hasher.update(b"|");
    for w in workspaces {
        signature_hasher.update(w.as_bytes());
        signature_hasher.update(b"|");
    }
    let mut stats: Vec<Option<(i64, i64)>> = Vec::with_capacity(candidates.len());
    for cand in candidates {
        let sig = stat_signature(&cand.path);
        if let Some((size, mtime_ms)) = sig {
            signature_hasher.update(cand.path.to_string_lossy().as_bytes());
            signature_hasher.update(size.to_le_bytes());
            signature_hasher.update(mtime_ms.to_le_bytes());
        }
        #[cfg(windows)]
        if cand.engine == "agy" {
            // A changed owner must invalidate the scan even when the DB has
            // the same path, size and mtime (including after upgrading).
            if let Some(workspace) = &cand.known_workspace {
                signature_hasher.update(b"|agy_workspace=");
                signature_hasher.update(workspace.as_bytes());
                signature_hasher.update(b"|");
            }
        }
        if cand.engine == "claude" {
            signature_hasher.update(super::claude_sessions::title_signature(&cand.path).as_bytes());
        }
        stats.push(sig);
    }
    (stats, format!("{:x}", signature_hasher.finalize()))
}

/// Tier-1 gate (brief lock): a matching global signature means nothing
/// changed unless indexed summaries were produced by an older derivation.
struct Tier1 {
    signature: String,
    title_version: Option<String>,
    compaction_version: Option<String>,
    codex_reindex: HashSet<String>,
}

/// Find stale titles directly, and use the old trigram index for affected
/// messages hidden behind a clean title. Retain the v14 import migration
/// when upgrading from an older release.
fn possible_codex_reindex(conn: &rusqlite::Connection, before_v14: bool) -> rusqlite::Result<HashSet<String>> {
    let mut stmt = conn.prepare(
        r#"SELECT s.session_id FROM sessions s
           LEFT JOIN fts_state f ON f.engine=s.engine AND f.session_id=s.session_id
           WHERE s.engine='codex' AND (
               s.session_id IN (
                   SELECT m.session_id FROM messages_fts
                   CROSS JOIN session_messages m ON m.id=messages_fts.rowid
                   WHERE messages_fts MATCH ?1 AND m.engine='codex'
               )
               OR s.title='' OR s.title LIKE '<%' OR s.title LIKE '# AGENTS.md instructions%'
               OR instr(s.title, char(65279)) > 0 OR instr(s.title, '</INSTRUCTIONS>') > 0
               OR s.title LIKE '[Image #%' OR s.file_path LIKE '%.jsonl.zst'
               OR (?2 AND instr(s.preview, '[external_agent_tool_') = 1)
               OR (s.message_count > 1 AND (f.version IS NULL OR f.version LIKE 'failed:%'))
           )"#,
    )?;
    let mut terms = r##""INSTRUCTIONS>" OR "<environment_context>" OR "# AGENTS.md instructions""##.to_string();
    if before_v14 {
        terms.push_str(r#" OR "[external_agent_tool_" OR "<task-notification>""#);
    }
    let rows = stmt.query_map(rusqlite::params![terms, before_v14], |row| row.get(0))?;
    rows.collect()
}

fn tier1_gate(db: &crate::db::Db, signature: String) -> Result<Option<Tier1>, String> {
    let conn = db.0.lock();
    let previous: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key='stat_signature'",
            [],
            |r| r.get(0),
        )
        .ok();
    let row_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))
        .unwrap_or(0);
    let (title_version, compaction_version): (Option<String>, Option<String>) = conn
        .query_row(
            "SELECT (SELECT value FROM meta WHERE key='title_version'),
                    (SELECT value FROM meta WHERE key='compaction_version')",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|e| e.to_string())?;
    if previous.as_deref() == Some(signature.as_str())
        && row_count > 0
        && title_version.as_deref() == Some(TITLE_VERSION)
        && compaction_version.as_deref() == Some(COMPACTION_VERSION)
    {
        return Ok(None);
    }
    let codex_reindex = if title_version.as_deref() == Some(TITLE_VERSION) || row_count == 0 {
        HashSet::new()
    } else {
        possible_codex_reindex(&conn, !matches!(title_version.as_deref(), Some("14" | "15"))).map_err(|e| e.to_string())?
    };
    Ok(Some(Tier1 {
        signature,
        title_version,
        compaction_version,
        codex_reindex,
    }))
}

/// One indexed session file as the db currently records it.
/// `accepted_signature` identifies the recorded internal-frame set that
/// produced its stored title/preview, so a newly recorded identity re-derives
/// exactly the sessions it can affect.
struct IndexedFile {
    size: i64,
    mtime_ms: i64,
    engine: String,
    session_id: String,
    workspace_path: String,
    accepted_signature: String,
    native_title_signature: String,
}

/// Mark only paths affected by a summary migration. Parsing remains lock-free.
fn prefetch_stat_keys(
    db: &crate::db::Db,
    tier1: &Tier1,
) -> Result<(std::collections::HashMap<String, IndexedFile>, HashSet<String>), String> {
    let conn = db.0.lock();
    let mut stmt = conn
        .prepare(
            "SELECT file_path, file_size, file_mtime_ms, engine, session_id,
                    workspace_path, accepted_frames_signature, native_title_signature, message_count
             FROM sessions",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                IndexedFile {
                    size: r.get(1)?,
                    mtime_ms: r.get(2)?,
                    engine: r.get(3)?,
                    session_id: r.get(4)?,
                    workspace_path: r.get(5)?,
                    accepted_signature: r.get(6)?,
                    native_title_signature: r.get(7)?,
                },
                r.get::<_, i64>(8)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    let mut stats = std::collections::HashMap::new();
    let mut stale = HashSet::new();
    for row in rows {
        match row {
            Ok((path, indexed, count)) => {
                // Earlier title migrations require rebuilding every summary.
                let needs_refresh = match (tier1.title_version.as_deref(), TITLE_VERSION) {
                    (Some(previous @ ("12" | "13" | "14" | "15")), "15-codex-1673") => {
                        (previous == "12" && count == 0)
                            || (indexed.engine == "codex" && tier1.codex_reindex.contains(&indexed.session_id))
                    }
                    (previous, current) => previous != Some(current),
                };
                let stale_compaction = match tier1.compaction_version.as_deref() {
                    Some(COMPACTION_VERSION) => false,
                    Some("1") => indexed.engine == "codex",
                    _ => matches!(indexed.engine.as_str(), "pi" | "omp" | "codex")
                        || (indexed.engine == "claude" && !indexed.accepted_signature.is_empty()),
                };
                // An upgrade sets -1 until this individual rollout has been read.
                // Do not publish the global fast-path signature if that read fails.
                let pending_tools = indexed.engine == "codex" && indexed.mtime_ms == -1;
                if needs_refresh || stale_compaction || pending_tools {
                    stale.insert(path.clone());
                }
                stats.insert(path, indexed);
            }
            Err(e) => eprintln!("[scanner] skipping undecodable session stat row: {e}"),
        }
    }
    Ok((stats, stale))
}

/// One changed file fully processed outside the db lock: identity peek (for
/// head-keyed engines) + the lightweight summary parse.
struct PreparedUpsert {
    engine: &'static str,
    session_id: String,
    workspace_path: String,
    path_str: String,
    size: i64,
    mtime_ms: i64,
    /// Signature of the recorded frame identities this summary was derived
    /// from; stored so the next scan can tell a stale summary from a fresh one.
    accepted_signature: String,
    native_title_signature: String,
    summary: ScanSummary,
}

fn native_title_signature(cand: &Candidate) -> String {
    if cand.engine == "claude" { super::claude_sessions::title_signature(&cand.path) } else { String::new() }
}

fn prepare_candidate(
    cand: &Candidate,
    sig: (i64, i64),
    stat_keys: &std::collections::HashMap<String, IndexedFile>,
    stale_paths: &HashSet<String>,
    workspaces: &[String],
    pi_aliases: &std::collections::BTreeMap<String, String>,
    accepted: &crate::db::AcceptedFrameIndex,
) -> Result<Option<PreparedUpsert>, String> {
    let (size, mtime_ms) = sig;
    let path_str = cand.path.to_string_lossy().to_string();
    // Unchanged on disk, derived from the same recorded frame identities, and
    // not pending re-title: reuse. The stored row names the session, so this
    // check costs no head peek.
    if let Some(indexed) = stat_keys.get(&path_str) {
        let current = accepted
            .get(indexed.engine.as_str())
            .and_then(|sessions| sessions.get(indexed.session_id.as_str()))
            .map_or("", |set| set.signature.as_str());
        if (indexed.size, indexed.mtime_ms) == sig
            && !(cand.engine == "pi" && pi_aliases.contains_key(&indexed.workspace_path))
            && indexed.accepted_signature == current
            && cand
                .known_workspace
                .as_ref()
                .is_none_or(|workspace| workspace == &indexed.workspace_path)
            && indexed.native_title_signature == native_title_signature(cand)
            && !stale_paths.contains(&path_str)
        {
            return Ok(None);
        }
    }
    // Identify the session (peek only for head-keyed engines).
    let (session_id, workspace_path) = match (&cand.known_id, &cand.known_workspace) {
        (Some(id), Some(ws)) => (id.clone(), ws.clone()),
        _ => {
            let Some((id, cwd)) = identify_head(cand.engine, &cand.path) else {
                return Ok(None);
            };
            let cwd = if cand.engine == "pi" {
                pi_aliases.get(&cwd).cloned().unwrap_or(cwd)
            } else {
                cwd
            };
            // Attribute only files belonging to a registered workspace.
            if !workspaces
                .iter()
                .any(|w| same_or_child(Path::new(&cwd), Path::new(w)))
            {
                return Ok(None);
            }
            (id, cwd)
        }
    };
    let empty = crate::db::AcceptedFrameSet::default();
    let accepted_set = accepted
        .get(cand.engine)
        .and_then(|sessions| sessions.get(session_id.as_str()))
        .unwrap_or(&empty);
    let summary = scan_summary_file(cand.engine, &cand.path, &accepted_set.hashes)?;
    Ok(Some(PreparedUpsert {
        engine: cand.engine,
        session_id,
        workspace_path,
        path_str,
        size,
        mtime_ms,
        accepted_signature: accepted_set.signature.clone(),
        native_title_signature: native_title_signature(cand),
        summary,
    }))
}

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
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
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
    for (db_path, session_ids) in grouped {
        // Unreadable db (missing/locked): leave every indexed row alone.
        let Some(visible) = opencode_db_visible_sessions(&db_path, &session_ids) else {
            continue;
        };
        dead.extend(
            session_ids
                .into_iter()
                .filter(|id| !visible.contains(id)),
        );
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
pub(super) fn alternate_rollout(engine: &str, path: &Path) -> Option<PathBuf> {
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
fn prune_missing_file_sessions(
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
            || super::split_opencode_db_path(&path).is_some()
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

fn prune_stale_sessions(db: &crate::db::Db) -> Result<bool, String> {
    let outside = prune_codex_sessions_outside_home(db)?;
    let subagent = prune_hidden_subagent_sessions(db)?;
    let opencode = prune_opencode_hidden_sessions(db)?;
    Ok(outside || subagent || opencode)
}

/// Phase B (one lock, one transaction): upsert every prepared row, then
/// record the global scan markers only when every stale title was rebuilt.
fn upsert_rows(
    db: &crate::db::Db,
    rows: &[PreparedUpsert],
    codex_reindex: &HashSet<String>,
    signature: Option<&str>,
    advance_title_version: bool,
    refresh_compactions: bool,
) -> Result<(), String> {
    let mut conn = db.0.lock();
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    for row in rows {
        // Engines whose jsonl has no per-line timestamps would otherwise land
        // at updated_at=0 and fall off the sidebar's recent list. File mtime
        // is the fallback for every engine, not a grok-only special case.
        let created_at = row.summary.first_ts.or(Some(row.mtime_ms));
        let updated_at = row.summary.last_ts.or(Some(row.mtime_ms));
        tx.execute(
            "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title, preview, created_at, updated_at, message_count, accepted_frames_signature, custom_title, native_title, native_title_signature)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,NULLIF(?13, ''),?13,CASE WHEN ?15 THEN '' ELSE ?14 END)
             ON CONFLICT(engine, session_id) DO UPDATE SET
                workspace_path=excluded.workspace_path,
                file_path=excluded.file_path,
                file_size=excluded.file_size,
                file_mtime_ms=excluded.file_mtime_ms,
                title=CASE WHEN excluded.engine='codex' AND sessions.file_path=excluded.file_path
                           THEN COALESCE(sessions.native_title, excluded.title)
                           ELSE excluded.title END,
                preview=excluded.preview,
                created_at=COALESCE(sessions.created_at, excluded.created_at),
                updated_at=excluded.updated_at,
                message_count=excluded.message_count,
                custom_title=CASE
                    WHEN ?15 OR excluded.engine <> 'claude' OR sessions.native_title IS ?13 THEN sessions.custom_title
                    WHEN sessions.native_title_signature = '' AND sessions.custom_title IS NOT NULL THEN sessions.custom_title
                    ELSE NULLIF(?13, '') END,
                native_title=CASE WHEN ?15 OR (excluded.engine='codex' AND sessions.file_path=excluded.file_path)
                                  THEN sessions.native_title ELSE excluded.native_title END,
                native_title_signature=CASE WHEN ?15 THEN sessions.native_title_signature ELSE excluded.native_title_signature END,
                accepted_frames_signature=excluded.accepted_frames_signature",
            rusqlite::params![
                row.engine,
                row.session_id,
                row.workspace_path,
                row.path_str,
                row.size,
                row.mtime_ms,
                row.summary.title,
                row.summary.preview,
                created_at,
                updated_at,
                row.summary.message_count,
                row.accepted_signature,
                row.summary.native_title,
                row.native_title_signature,
                row.summary.native_title_error.is_some(),
            ],
        )
        .map_err(|e| e.to_string())?;
        if row.engine == "codex" && codex_reindex.contains(&row.session_id) {
            // The source stat didn't change. Let the regular indexer replace
            // old message roles and remove superseded seqs after this commit.
            tx.execute(
                "DELETE FROM fts_state WHERE engine='codex' AND session_id=?1",
                [&row.session_id],
            )
            .map_err(|e| e.to_string())?;
        }
    }
    if let Some(signature) = signature {
        tx.execute(
            "INSERT INTO meta(key, value) VALUES('stat_signature', ?1)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            rusqlite::params![signature],
        )
        .map_err(|e| e.to_string())?;
    }
    if advance_title_version {
        tx.execute(
            "INSERT INTO meta(key, value) VALUES('title_version', ?1)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [TITLE_VERSION],
        )
        .map_err(|e| e.to_string())?;
        if refresh_compactions {
            tx.execute(
                "INSERT INTO meta(key, value) VALUES('compaction_version', ?1)
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                [COMPACTION_VERSION],
            )
            .map_err(|e| e.to_string())?;
        }
    }
    tx.commit().map_err(|e| e.to_string())
}

/// `on_progress` fires throttled during the parse loop and once with
/// `finished: true` when a scan that emitted any progress completes.
fn scan_inner(
    db: &crate::db::Db,
    on_changed: impl Fn(),
    on_progress: impl Fn(crate::event_sink::ScanProgress),
    _guard: &parking_lot::MutexGuard<'_, ()>,
) -> Result<ScanReport, String> {
    let workspaces = db.workspace_paths()?;
    let candidates = gather_candidates(&workspaces, db)?;
    let (accepted, mut accepted_signature) = db.accepted_internal_frame_index()?;
    let mut pi_aliases = std::collections::BTreeMap::new();
    if candidates.iter().any(|c| c.engine == "pi") {
        pi_aliases = crate::workspace_extensions::pi_aliases(db)?;
        pi_aliases.retain(|root, _| !workspaces.contains(root));
        if !pi_aliases.is_empty() {
            // A newly trusted link can make an unchanged transcript visible.
            accepted_signature.push_str(&serde_json::to_string(&pi_aliases).map_err(|e| e.to_string())?);
        }
    }
    let (stats, signature) = stat_all(&workspaces, &candidates, &accepted_signature);
    let Some(tier1) = tier1_gate(db, signature)? else {
        // An unchanged signature only says no candidate moved. A row whose
        // file vanished before this build ever indexed it (older versions
        // never reclaimed one) is invisible to the signature, so the file GC
        // runs here too; rows still in the candidate set cost no I/O.
        let missing = prune_missing_file_sessions(db, &candidates)?;
        let pruned = prune_stale_sessions(db)?;
        if super::codex_titles::sync(db)? || pruned || missing {
            on_changed();
        }
        return Ok(ScanReport {
            scanned: candidates.len(),
            reparsed: 0,
            reused: candidates.len(),
        });
    };
    let (stat_keys, stale_paths) = prefetch_stat_keys(db, &tier1)?;

    // Phase A (lock-free): parse changed files, collect rows to upsert.
    let total = candidates.len();
    let step = (total / 50).max(1);
    if total > 0 {
        on_progress(crate::event_sink::ScanProgress {
            done: 0,
            total,
            finished: false,
        });
    }
    let mut rows = Vec::new();
    let mut reused = 0usize;
    let mut retitle_complete = true;
    let mut native_titles_complete = true;
    for (index, (cand, sig)) in candidates.iter().zip(stats.iter()).enumerate() {
        let processed = index + 1;
        if processed % step == 0 {
            on_progress(crate::event_sink::ScanProgress {
                done: processed,
                total,
                finished: false,
            });
        }
        let path_str = cand.path.to_string_lossy().to_string();
        let stale = stale_paths.contains(&path_str)
            || (!stat_keys.contains_key(&path_str)
                && alternate_rollout(cand.engine, &cand.path)
                    .is_some_and(|other| stat_keys.contains_key(other.to_string_lossy().as_ref())));
        let Some(sig) = sig else {
            if stale {
                retitle_complete = false;
            }
            continue;
        };
        match prepare_candidate(cand, *sig, &stat_keys, &stale_paths, &workspaces, &pi_aliases, &accepted) {
            Ok(Some(row)) => {
                if let Some(error) = &row.summary.native_title_error {
                    native_titles_complete = false;
                    eprintln!("[scanner] {} title metadata failed; message summary retained: {error}", cand.engine);
                }
                rows.push(row);
            }
            Err(error) => {
                if stale {
                    retitle_complete = false;
                }
                eprintln!("[scanner] {} summary failed: {error}", cand.engine);
            }
            Ok(None) => {
                if stale {
                    retitle_complete = false;
                }
                if stat_keys
                    .get(&path_str)
                    .is_some_and(|indexed| (indexed.size, indexed.mtime_ms) == *sig)
                {
                    reused += 1;
                }
            }
        }
    }

    // Phase B: the db lock is held only for the upsert transaction.
    let reparsed = rows.len();
    upsert_rows(
        db,
        &rows,
        &tier1.codex_reindex,
        (retitle_complete && native_titles_complete).then_some(tier1.signature.as_str()),
        retitle_complete,
        tier1.compaction_version.as_deref() != Some(COMPACTION_VERSION),
    )?;
    prune_missing_file_sessions(db, &candidates)?;
    prune_stale_sessions(db)?;
    super::codex_titles::sync(db)?;
    on_changed();
    if total > 0 {
        on_progress(crate::event_sink::ScanProgress {
            done: total,
            total,
            finished: true,
        });
    }
    Ok(ScanReport {
        scanned: total,
        reparsed,
        reused,
    })
}

/// Spawn a background scan off the Tauri runtime. Concurrent invocations
/// collapse: a scan already in flight makes the new call a no-op.
pub fn spawn_scan(db: Arc<crate::db::Db>, sink: Arc<crate::event_sink::EventSink>) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static SCAN_RUNNING: AtomicBool = AtomicBool::new(false);
    if SCAN_RUNNING
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    tauri::async_runtime::spawn_blocking(move || {
        // RAII so a panicking scan still frees the slot for the next one.
        struct ResetOnDrop;
        impl Drop for ResetOnDrop {
            fn drop(&mut self) {
                SCAN_RUNNING.store(false, Ordering::SeqCst);
            }
        }
        let _guard = ResetOnDrop;
        if let Err(error) = scan_with_sink(&db, &sink) {
            eprintln!("[scanner] scan failed: {error}");
        }
        // Full-text index follows every scan — including tier-1
        // short-circuits: right after an upgrade the scan may see no file
        // change while the (empty) index still has every session pending.
        // The pass re-parses only sessions whose stat moved, so on a steady
        // machine this is one cheap COUNT query.
        super::search::spawn_index(db);
    });
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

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

    #[test]
    #[cfg(windows)]
    fn windows_agy_keeps_previous_project_when_latest_conversation_changes() {
        let home = scratch_dir("agy-cache-advance");
        let _guard = HomeGuard::set(&home);
        let agy = crate::engine::agy::agy_home();
        let cache = agy.join("cache/last_conversations.json");
        std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
        std::fs::create_dir_all(agy.join("conversations")).unwrap();
        let index = rusqlite::Connection::open(agy.join("conversation_summaries.db")).unwrap();
        index
            .execute_batch(
                "CREATE TABLE conversation_summaries(conversation_id TEXT, workspace_uris TEXT);",
            )
            .unwrap();
        let db_path = home.join("app.db");
        let db = crate::db::Db::open_at(&db_path).unwrap();
        let project = r"D:\Projects\demo";
        let extra = r"E:\Docs";
        register_workspace(&db, "project", Path::new(project));
        register_workspace(&db, "docs", Path::new(extra));
        let add = |id: &str| {
            index
                .execute(
                    "INSERT INTO conversation_summaries VALUES (?1, ?2)",
                    [
                        id,
                        r#"["file:///E:/Docs/manual","file:///D:/Projects/demo"]"#,
                    ],
                )
                .unwrap();
            let file = agy.join("conversations").join(format!("{id}.db"));
            rusqlite::Connection::open(file)
                .unwrap()
                .execute_batch(
                    "CREATE TABLE steps(idx INTEGER, step_type INTEGER, step_payload BLOB);
                 INSERT INTO steps VALUES (0, 14, X'0A0A120870726F6A65637421');",
                )
                .unwrap();
            std::fs::write(&cache, serde_json::json!({(project):id}).to_string()).unwrap();
        };
        let owners = |db: &crate::db::Db| {
            let conn = db.read();
            let mut stmt = conn.prepare(
                "SELECT workspace_path FROM sessions WHERE engine='agy' AND message_count=1 ORDER BY session_id",
            ).unwrap();
            let rows = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap();
            rows.collect::<rusqlite::Result<Vec<_>>>().unwrap()
        };
        add("a");
        scan_with(&db, || {}).unwrap();
        assert_eq!(owners(&db), [project]);
        drop(db);
        add("b");
        let db = crate::db::Db::open_at(&db_path).unwrap();
        scan_with(&db, || {}).unwrap();
        assert_eq!(owners(&db), [project, project]);

        // Reproduce an older install with a real, but incorrect, cached owner.
        std::fs::write(
            &cache,
            serde_json::json!({(extra):"a", (project):"b"}).to_string(),
        )
        .unwrap();
        scan_with(&db, || {}).unwrap();
        assert_eq!(owners(&db), [extra, project]);
        std::fs::write(&cache, serde_json::json!({(project):"b"}).to_string()).unwrap();
        db.add_granted_root(r"E:\Docs\manual").unwrap();
        db.add_granted_root(r"D:\").unwrap();
        scan_with(&db, || {}).unwrap();
        assert_eq!(owners(&db), [project, project]);
        assert_eq!(scan_with(&db, || {}).unwrap().reparsed, 0);

        // The first GUI launch wins over conflicting summaries and later cache entries.
        db.remember_agy_workspace("a", project).unwrap();
        db.remember_agy_workspace("a", extra).unwrap();
        drop(db);
        std::fs::write(&cache, serde_json::json!({(extra):"a"}).to_string()).unwrap();
        let db = crate::db::Db::open_at(&db_path).unwrap();
        scan_with(&db, || {}).unwrap();
        assert_eq!(owners(&db), [project, project]);
        super::super::reader::delete_session_blocking(&db, "agy", "a").unwrap();
        assert_eq!(owners(&db), [project]);
        let count: i64 = db
            .read()
            .query_row("SELECT COUNT(*) FROM session_workspaces", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);
        drop(index);
        drop(db);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    #[cfg(windows)]
    fn windows_agy_owner_changes_scan_signature_without_file_changes() {
        let home = scratch_dir("windows-agy-signature");
        let path = home.join("session.db");
        std::fs::write(&path, b"fixture").unwrap();
        let workspaces = vec![r"D:\".to_string(), r"D:\Projects\demo".to_string()];
        let mut candidate = Candidate {
            engine: "agy",
            path,
            known_id: Some("session".to_string()),
            known_workspace: Some(workspaces[0].clone()),
        };

        let (old_stats, old_signature) = stat_all(&workspaces, std::slice::from_ref(&candidate), "");
        candidate.known_workspace = Some(workspaces[1].clone());
        let (new_stats, new_signature) = stat_all(&workspaces, &[candidate], "");

        assert_eq!(old_stats, new_stats);
        assert_ne!(old_signature, new_signature);
        std::fs::remove_dir_all(home).unwrap();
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

    /// A custom codex home must not prune sessions indexed from a v0.9
    /// managed provider home — they live outside every codex home by design.
    #[test]
    fn prune_codex_outside_home_keeps_provider_home_sessions() -> Result<(), String> {
        let home = scratch_dir("prune-codex-legacy");
        let _guard = HomeGuard::set(&home);
        let legacy_dir = home
            .join(".ccgui")
            .join("codex-provider-homes")
            .join("p1")
            .join("sessions");
        let other_dir = home.join("elsewhere");
        std::fs::create_dir_all(&legacy_dir).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&other_dir).map_err(|e| e.to_string())?;
        let legacy_file = legacy_dir.join("rollout-old.jsonl");
        let other_file = other_dir.join("rollout-stray.jsonl");
        std::fs::write(&legacy_file, "").map_err(|e| e.to_string())?;
        std::fs::write(&other_file, "").map_err(|e| e.to_string())?;

        let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
        {
            let conn = db.0.lock();
            for (id, path) in [("keep", &legacy_file), ("drop", &other_file)] {
                conn.execute(
                    "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title) VALUES('codex', ?1, '/ws', ?2, 0, 0, 't')",
                    rusqlite::params![id, path.to_string_lossy().to_string()],
                )
                .map_err(|e| e.to_string())?;
            }
        }
        let removed = prune_codex_sessions_outside_home(&db)?;
        assert!(removed);
        let remaining: Vec<String> = {
            let conn = db.0.lock();
            let mut stmt = conn
                .prepare("SELECT session_id FROM sessions ORDER BY session_id")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |r| r.get(0))
                .map_err(|e| e.to_string())?
                .collect::<rusqlite::Result<Vec<String>>>()
                .map_err(|e| e.to_string())?;
            rows
        };
        assert_eq!(remaining, ["keep"]);

        drop(db);
        std::fs::remove_dir_all(&home).ok();
        Ok(())
    }

    /// End-to-end: an omp file with a prepended title line is attributed to
    /// a registered workspace and parsed into the sessions table.
    #[test]
    fn scan_attributes_omp_session_with_title_head() -> Result<(), String> {
        let home = scratch_dir("scan-home");
        let workspace = home.join("ws");
        let sessions_dir = home.join(".omp").join("agent").join("sessions").join("-ws");
        std::fs::create_dir_all(&sessions_dir).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
        std::fs::write(
            sessions_dir.join("s.jsonl"),
            format!(
                "{}\n{}\n{}\n{}\n",
                "{\"type\":\"title\",\"v\":1,\"title\":\"t\"}",
                format!(
                    "{{\"type\":\"session\",\"version\":3,\"id\":\"sid-1\",\"timestamp\":\"2026-09-05T07:13:57.946Z\",\"cwd\":\"{}\"}}",
                    workspace.display().to_string().replace('\\', "\\\\")
                ),
                "{\"type\":\"message\",\"timestamp\":\"2026-09-05T07:14:06.682Z\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"hello\"}]}}",
                "{\"type\":\"message\",\"timestamp\":\"2026-09-05T07:14:07.682Z\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"answer\\n<CCGUI_INTERNAL_abcdefgh>{\\\"pluginId\\\":\\\"bridge\\\"}</CCGUI_INTERNAL_abcdefgh>\"}]}}",
            ),
        )
        .map_err(|e| e.to_string())?;

        let _guard = HomeGuard::set(&home);
        let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
        {
            let conn = db.0.lock();
            conn.execute(
                "INSERT INTO workspaces(id, path, name) VALUES('w1', ?1, 'ws')",
                [workspace.to_string_lossy().to_string()],
            )
            .map_err(|e| e.to_string())?;
        }
        let report = scan_with(&db, || {})?;
        assert_eq!(report.reparsed, 1);
        let (title, preview): (String, String) = {
            let conn = db.0.lock();
            conn.query_row(
                "SELECT title, preview FROM sessions WHERE engine='omp' AND session_id='sid-1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|e| e.to_string())?
        };
        // This rollout's frame was never recorded by a live capture validator,
        // so history keeps it visible: an unrecorded look-alike is model output,
        // not a host-hidden frame.
        let frame = "<CCGUI_INTERNAL_abcdefgh>{\"pluginId\":\"bridge\"}</CCGUI_INTERNAL_abcdefgh>";
        assert_eq!(title, "hello");
        assert_eq!(preview, format!("answer\n{frame}"));

        // Simulate an older cache with an unchanged rollout whose summary still
        // carries the host-only request tail and hides a frame no validator ever
        // accepted. The summary migration must bypass both stat caches and
        // preserve custom titles.
        {
            let conn = db.0.lock();
            conn.execute(
                "UPDATE sessions SET title=?1, preview=?2, custom_title='My title'",
                rusqlite::params![
                    "hello\n\n[CCGUI internal request-tail]\nsecret",
                    "answer",
                ],
            )
            .map_err(|e| e.to_string())?;
            conn.execute("UPDATE meta SET value='7' WHERE key='title_version'", [])
                .map_err(|e| e.to_string())?;
        }
        let report = scan_with(&db, || {})?;
        assert_eq!(report.reparsed, 1);
        {
            let conn = db.0.lock();
            let (title, preview, custom): (String, String, String) = conn
                .query_row(
                    "SELECT title, preview, custom_title FROM sessions WHERE session_id='sid-1'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .map_err(|e| e.to_string())?;
            assert_eq!(title, "hello");
            assert_eq!(preview, format!("answer\n{frame}"));
            assert_eq!(custom, "My title");
            let version: String = conn
                .query_row(
                    "SELECT value FROM meta WHERE key='title_version'",
                    [],
                    |r| r.get(0),
                )
                .map_err(|e| e.to_string())?;
            assert_eq!(version, TITLE_VERSION);
        }
        assert_eq!(scan_with(&db, || {})?.reparsed, 0);

        // Recording the frame's identity is itself a summary input: the next
        // scan re-derives this session even though the file never changed, and
        // only then is the frame hidden.
        assert!(db
            .record_accepted_internal_frame_hash(
                "omp",
                "sid-1",
                &crate::history::internal_frame_hash(frame),
                "",
            )
            .map_err(|e| e.to_string())?);
        assert_eq!(scan_with(&db, || {})?.reparsed, 1);
        {
            let conn = db.0.lock();
            let preview: String = conn
                .query_row(
                    "SELECT preview FROM sessions WHERE session_id='sid-1'",
                    [],
                    |r| r.get(0),
                )
                .map_err(|e| e.to_string())?;
            assert_eq!(preview, "answer");
        }
        assert_eq!(scan_with(&db, || {})?.reparsed, 0);
        drop(db);
        std::fs::remove_dir_all(&home).ok();
        Ok(())
    }

    #[test]
    fn scan_codebuddy_reads_only_new_or_changed_identity_heads() -> Result<(), String> {
        let home = scratch_dir(&format!("scan-codebuddy-cache-{}", uuid::Uuid::new_v4()));
        let workspace_a = home.join("ws-a");
        let workspace_b = home.join("ws-b");
        let config_dir = home.join("codebuddy-config");
        let project_dir = config_dir.join("projects").join("private-project-name");
        std::fs::create_dir_all(&workspace_a).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&workspace_b).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&project_dir).map_err(|e| e.to_string())?;
        let first = project_dir.join("first.jsonl");
        let second = project_dir.join("second.jsonl");
        let write_transcript = |path: &Path, id: &str, cwd: &Path, title: &str| {
            let line = serde_json::json!({
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": title}],
                "sessionId": id,
                "cwd": cwd.to_string_lossy(),
            });
            std::fs::write(path, format!("{line}\n")).map_err(|e| e.to_string())
        };
        write_transcript(&first, "first", &workspace_a, "first title")?;

        let _home_guard = HomeGuard::set(&home);
        struct ConfigGuard(Option<std::ffi::OsString>);
        impl Drop for ConfigGuard {
            fn drop(&mut self) {
                match &self.0 {
                    Some(value) => std::env::set_var("CODEBUDDY_CONFIG_DIR", value),
                    None => std::env::remove_var("CODEBUDDY_CONFIG_DIR"),
                }
            }
        }
        let previous_config = std::env::var_os("CODEBUDDY_CONFIG_DIR");
        std::env::set_var("CODEBUDDY_CONFIG_DIR", &config_dir);
        let _config_guard = ConfigGuard(previous_config);

        let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
        {
            let conn = db.0.lock();
            for (id, workspace) in [("wa", &workspace_a), ("wb", &workspace_b)] {
                conn.execute(
                    "INSERT INTO workspaces(id, path, name) VALUES(?1, ?2, ?2)",
                    rusqlite::params![id, workspace.to_string_lossy()],
                )
                .map_err(|e| e.to_string())?;
            }
        }
        let workspace_for = |id: &str| {
            db.0.lock()
                .query_row(
                    "SELECT workspace_path FROM sessions WHERE engine='codebuddy' AND session_id=?1",
                    [id],
                    |row| row.get::<_, String>(0),
                )
                .map_err(|e| e.to_string())
        };

        super::super::discovery::reset_codebuddy_head_read_count();
        assert_eq!(scan_with(&db, || {})?.reparsed, 1);
        assert_eq!(super::super::discovery::codebuddy_head_read_count(), 1);
        assert_eq!(workspace_for("first")?, workspace_a.to_string_lossy().as_ref());

        // The tier-1 no-op path still enumerates CodeBuddy before its gate, but
        // the unchanged transcript's content must not be opened again.
        super::super::discovery::reset_codebuddy_head_read_count();
        assert_eq!(scan_with(&db, || {})?.reparsed, 0);
        assert_eq!(super::super::discovery::codebuddy_head_read_count(), 0);

        // A newly appearing file changes the tier-1 signature. Identify only
        // that file; the existing head remains cached.
        write_transcript(&second, "second", &workspace_b, "second title")?;
        super::super::discovery::reset_codebuddy_head_read_count();
        assert_eq!(scan_with(&db, || {})?.reparsed, 1);
        assert_eq!(super::super::discovery::codebuddy_head_read_count(), 1);
        assert_eq!(workspace_for("second")?, workspace_b.to_string_lossy().as_ref());

        // Changing size and recorded cwd invalidates just this head and updates
        // the complete history row through the normal scan pipeline.
        write_transcript(&second, "second", &workspace_a, "updated second title")?;
        super::super::discovery::reset_codebuddy_head_read_count();
        assert_eq!(scan_with(&db, || {})?.reparsed, 1);
        assert_eq!(super::super::discovery::codebuddy_head_read_count(), 1);
        assert_eq!(workspace_for("second")?, workspace_a.to_string_lossy().as_ref());
        let title: String = db
            .0
            .lock()
            .query_row(
                "SELECT title FROM sessions WHERE engine='codebuddy' AND session_id='second'",
                [],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        assert_eq!(title, "updated second title");

        drop(workspace_for);
        drop(db);
        std::fs::remove_dir_all(&home).ok();
        Ok(())
    }

    #[test]
    fn retitle_migration_retries_after_partial_parse_failure() -> Result<(), String> {
        let home = scratch_dir("scan-retitle-retry");
        let workspace = home.join("ws");
        let sessions_dir = home.join(".omp").join("agent").join("sessions").join("-ws");
        std::fs::create_dir_all(&sessions_dir).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;

        let session_contents = |id: &str, title: &str| {
            format!(
                "{}\n{}\n",
                format!(
                    "{{\"type\":\"session\",\"version\":3,\"id\":\"{id}\",\"timestamp\":\"2026-09-05T07:13:57.946Z\",\"cwd\":\"{}\"}}",
                    workspace.display().to_string().replace('\\', "\\\\")
                ),
                format!(
                    "{{\"type\":\"message\",\"timestamp\":\"2026-09-05T07:14:06.682Z\",\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"text\",\"text\":\"{title}\"}}]}}}}"
                )
            )
        };
        let valid_path = sessions_dir.join("valid.jsonl");
        let retry_path = sessions_dir.join("retry.jsonl");
        std::fs::write(&valid_path, session_contents("valid", "valid title"))
            .map_err(|e| e.to_string())?;
        std::fs::write(&retry_path, session_contents("retry", "repaired title"))
            .map_err(|e| e.to_string())?;

        let _guard = HomeGuard::set(&home);
        let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
        {
            let conn = db.0.lock();
            conn.execute(
                "INSERT INTO workspaces(id, path, name) VALUES('w1', ?1, 'ws')",
                [workspace.to_string_lossy().to_string()],
            )
            .map_err(|e| e.to_string())?;
        }
        assert_eq!(scan_with(&db, || {})?.reparsed, 2);
        let original_signature: String = {
            let conn = db.0.lock();
            conn.query_row(
                "SELECT value FROM meta WHERE key='stat_signature'",
                [],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?
        };

        {
            let conn = db.0.lock();
            conn.execute(
                "UPDATE sessions SET title='<recommended_plugins>stale' WHERE session_id IN ('valid', 'retry')",
                [],
            )
            .map_err(|e| e.to_string())?;
            conn.execute("UPDATE meta SET value='7' WHERE key='title_version'", [])
                .map_err(|e| e.to_string())?;
        }
        std::fs::write(&retry_path, "not a session\n").map_err(|e| e.to_string())?;
        let workspace_paths = vec![workspace.to_string_lossy().to_string()];
        let (_, malformed_signature) =
            stat_all(&workspace_paths, &gather_candidates(&workspace_paths, &db)?, "");
        assert_ne!(malformed_signature, original_signature);

        let partial = scan_with(&db, || {})?;
        assert_eq!(partial.reparsed, 1);
        {
            let conn = db.0.lock();
            let (version, signature, valid_title, retry_title): (String, String, String, String) = conn
                .query_row(
                    "SELECT
                        (SELECT value FROM meta WHERE key='title_version'),
                        (SELECT value FROM meta WHERE key='stat_signature'),
                        (SELECT title FROM sessions WHERE session_id='valid'),
                        (SELECT title FROM sessions WHERE session_id='retry')",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .map_err(|e| e.to_string())?;
            assert_eq!(version, "7");
            assert_eq!(signature, original_signature);
            assert_eq!(valid_title, "valid title");
            assert_eq!(retry_title, "<recommended_plugins>stale");
        }

        std::fs::write(&retry_path, session_contents("retry", "repaired title"))
            .map_err(|e| e.to_string())?;
        scan_with(&db, || {})?;
        {
            let conn = db.0.lock();
            let (version, signature, retry_title): (String, String, String) = conn
                .query_row(
                    "SELECT
                        (SELECT value FROM meta WHERE key='title_version'),
                        (SELECT value FROM meta WHERE key='stat_signature'),
                        (SELECT title FROM sessions WHERE session_id='retry')",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .map_err(|e| e.to_string())?;
            let (_, repaired_signature) =
                stat_all(&workspace_paths, &gather_candidates(&workspace_paths, &db)?, "");
            assert_eq!(version, TITLE_VERSION);
            assert_eq!(signature, repaired_signature);
            assert_eq!(retry_title, "repaired title");
        }

        drop(db);
        std::fs::remove_dir_all(&home).ok();
        Ok(())
    }

    /// Grok injects `<user_info>` as the first user turn and omits per-line
    /// timestamps. Scan must still title from `<user_query>` and sort by mtime.
    #[test]
    fn scan_grok_titles_from_user_query_and_uses_mtime() -> Result<(), String> {
        let home = scratch_dir("scan-grok-home");
        let workspace = home.join("ws");
        std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
        let encoded: String = workspace
            .to_string_lossy()
            .bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                    (b as char).to_string()
                } else {
                    format!("%{b:02X}")
                }
            })
            .collect();
        let session_dir = home
            .join(".grok")
            .join("sessions")
            .join(&encoded)
            .join("sid-grok");
        std::fs::create_dir_all(&session_dir).map_err(|e| e.to_string())?;
        std::fs::write(
            session_dir.join("chat_history.jsonl"),
            concat!(
                "{\"type\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"<user_info>\\nOS Version: macos\\n</user_info>\"}]}\n",
                "{\"type\":\"user\",\"synthetic_reason\":\"system_reminder\",\"content\":[{\"type\":\"text\",\"text\":\"<system-reminder>x</system-reminder>\"}]}\n",
                "{\"type\":\"user\",\"prompt_index\":0,\"content\":[{\"type\":\"text\",\"text\":\"<user_query>这个鼠标移动上去</user_query>\"}]}\n",
                "{\"type\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"ok\"}]}\n",
            ),
        )
        .map_err(|e| e.to_string())?;

        let _guard = HomeGuard::set(&home);
        let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
        {
            let conn = db.0.lock();
            conn.execute(
                "INSERT INTO workspaces(id, path, name) VALUES('w1', ?1, 'ws')",
                [workspace.to_string_lossy().to_string()],
            )
            .map_err(|e| e.to_string())?;
        }
        let report = scan_with(&db, || {})?;
        assert_eq!(report.reparsed, 1);
        let (title, updated_at): (String, Option<i64>) = {
            let conn = db.0.lock();
            conn.query_row(
                "SELECT title, updated_at FROM sessions WHERE engine='grok' AND session_id='sid-grok'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|e| e.to_string())?
        };
        assert_eq!(title, "这个鼠标移动上去");
        assert!(
            updated_at.is_some() && updated_at.unwrap() > 0,
            "expected mtime fallback, got {updated_at:?}"
        );
        drop(db);
        std::fs::remove_dir_all(&home).ok();
        Ok(())
    }

    #[test]
    fn delete_unscanned_failed_sessions_on_first_attempt() -> Result<(), String> {
        let home = scratch_dir(&format!("delete-unscanned-{}", uuid::Uuid::new_v4()));
        let _home_guard = HomeGuard::set(&home);
        // HomeGuard owns HOME_LOCK; restore engine overrides even on a panic.
        struct EngineHomes(Vec<(&'static str, Option<std::ffi::OsString>)>);
        impl Drop for EngineHomes {
            fn drop(&mut self) {
                for (key, value) in &self.0 {
                    match value {
                        Some(value) => std::env::set_var(key, value),
                        None => std::env::remove_var(key),
                    }
                }
            }
        }
        let _engine_homes = EngineHomes(
            ["CODEX_HOME", "CLAUDE_CONFIG_DIR"]
                .into_iter()
                .map(|key| (key, std::env::var_os(key)))
                .collect(),
        );
        std::env::set_var("CODEX_HOME", home.join(".codex"));
        std::env::set_var("CLAUDE_CONFIG_DIR", home.join(".claude"));
        let workspace = home.join("ws");
        std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
        let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
        db.0.lock()
            .execute(
                "INSERT INTO workspaces(id,path,name) VALUES('w1',?1,'ws')",
                [workspace.to_string_lossy().as_ref()],
            )
            .map_err(|e| e.to_string())?;
        let session_id = "failed-first-turn";
        let claude_path = home
            .join(".claude")
            .join("projects")
            .join(super::super::claude_encode_project_path(
                &workspace.to_string_lossy(),
            ))
            .join(format!("{session_id}.jsonl"));
        let codex_path = home
            .join(".codex")
            .join("sessions")
            .join("2026")
            .join("09")
            .join("18")
            .join(format!("rollout-2026-09-18T00-00-00-{session_id}.jsonl"));
        let fixtures = [
            (
                "claude",
                claude_path,
                vec![serde_json::json!({
                    "type": "user", "sessionId": session_id,
                    "message": {"role": "user", "content": "hello"}
                })],
            ),
            (
                "codex",
                codex_path,
                vec![
                    serde_json::json!({"type": "session_meta", "payload": {
                        "id": session_id, "cwd": workspace.to_string_lossy()
                    }}),
                    serde_json::json!({"type": "response_item", "payload": {
                        "type": "message", "role": "user",
                        "content": [{"type": "input_text", "text": "hello"}]
                    }}),
                ],
            ),
        ];
        for (engine, path, lines) in &fixtures {
            // Each engine starts with a real file and no sessions-table row.
            std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
            let text = lines
                .iter()
                .map(serde_json::Value::to_string)
                .collect::<Vec<_>>()
                .join("\n")
                + "\n";
            std::fs::write(path, text).map_err(|e| e.to_string())?;
            db.remember_session_model(engine, session_id, "model", 1)?;
            db.remember_session_effort(engine, session_id, "high", 1)?;
            db.record_accepted_internal_frame_hash(
                engine, session_id, &"a".repeat(64), &workspace.to_string_lossy(),
            )?;
            let count: i64 = db.0.lock().query_row(
                "SELECT COUNT(*) FROM sessions WHERE engine=?1 AND session_id=?2",
                rusqlite::params![engine, session_id], |r| r.get(0),
            ).map_err(|e| e.to_string())?;
            assert_eq!(count, 0);

            super::super::reader::delete_session_blocking(&db, engine, session_id)?;
            assert!(
                !path.exists(),
                "{engine}: first delete must remove the transcript"
            );
            scan_with(&db, || {})?;
            for table in ["accepted_internal_frames", "sessions", "session_models", "session_efforts"] {
                let count: i64 = db.0.lock().query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE engine=?1 AND session_id=?2"),
                    rusqlite::params![engine, session_id], |r| r.get(0),
                ).map_err(|e| e.to_string())?;
                assert_eq!(count, 0, "{engine}: {table} must stay deleted after scanning");
            }
            // An already deleted session and one that never wrote a transcript
            // both complete without asking the user to delete a second time.
            super::super::reader::delete_session_blocking(&db, engine, session_id)?;
            db.remember_session_model(engine, "never-persisted", "model", 1)?;
            super::super::reader::delete_session_blocking(&db, engine, "never-persisted")?;
            let count: i64 = db.0.lock().query_row(
                "SELECT COUNT(*) FROM session_models WHERE engine=?1 AND session_id='never-persisted'",
                [engine], |r| r.get(0),
            ).map_err(|e| e.to_string())?;
            assert_eq!(count, 0);
        }
        db.0.lock()
            .execute("DROP TABLE meta", [])
            .map_err(|e| e.to_string())?;
        let error =
            super::super::reader::delete_session_blocking(&db, "codex", "scan-failed").unwrap_err();
        assert!(
            error.contains("scan before deleting codex/scan-failed"),
            "{error}"
        );
        assert!(error.contains("no such table"), "{error}");
        drop(db);
        std::fs::remove_dir_all(&home).map_err(|e| e.to_string())?;
        Ok(())
    }

    #[test]
    fn opens_and_indexes_a_new_codex_rollout_before_the_periodic_scan() -> Result<(), String> {
        let home = scratch_dir(&format!("fresh-codex-{}", uuid::Uuid::new_v4()));
        let guard = HomeGuard::set(&home);
        let workspace = home.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
        register_workspace(&db, "workspace", &workspace);

        // Discover in the same active home as the CLI, without reading a
        // user's configured home in this test.
        let saved = std::env::var_os("CODEX_HOME");
        std::env::set_var("CODEX_HOME", home.join(".codex"));
        let rollout = home.join(".codex").join("sessions").join(format!("rollout-2026-12-07T00-00-00-{id}.jsonl"));
        std::fs::create_dir_all(rollout.parent().unwrap()).unwrap();
        let meta = serde_json::json!({"type":"session_meta","payload":{"id":id,"cwd":workspace}});
        let message = serde_json::json!({"type":"response_item","payload":{
            "type":"message","role":"user","content":[{"type":"input_text","text":"first real turn"}],
        }});
        std::fs::write(&rollout, format!("{meta}\n{message}\n")).unwrap();

        assert!(super::super::reader::session_meta_by_id(&db, "codex", &id)?.is_none());
        let page = super::super::reader::load_session_page_blocking(&db, "codex", &id, None, None, false);
        match saved {
            Some(path) => std::env::set_var("CODEX_HOME", path),
            None => std::env::remove_var("CODEX_HOME"),
        }
        assert_eq!(page?.messages[0].text, "first real turn");
        assert_eq!(super::super::reader::session_file_path(&db, "codex", &id)?, rollout);
        assert!(super::super::reader::session_meta_by_id(&db, "claude", &id)?.is_none());
        drop(db);
        drop(guard);
        std::fs::remove_dir_all(&home).ok();
        Ok(())
    }

    /// Codex embeds its full base_instructions system prompt in the
    /// session_meta line, pushing line 1 past the old 16 KiB head-peek cap;
    /// the truncated line failed to parse and the rollout was never
    /// attributed. A >16 KiB session_meta must still scan.
    #[test]
    fn scan_identifies_codex_rollout_with_huge_session_meta() -> Result<(), String> {
        let home = scratch_dir("scan-codex-home");
        let workspace = home.join("ws");
        std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
        let rollout_dir = home
            .join(".codex")
            .join("sessions")
            .join("2026")
            .join("09")
            .join("06");
        std::fs::create_dir_all(&rollout_dir).map_err(|e| e.to_string())?;
        let big_instructions = "x".repeat(40 * 1024);
        let cwd_json = workspace.display().to_string().replace('\\', "\\\\");
        std::fs::write(
            rollout_dir.join("rollout-2026-09-06T21-52-11-sid-codex.jsonl"),
            format!(
                "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"sid-codex\",\"cwd\":\"{cwd_json}\",\"base_instructions\":{{\"text\":\"{big_instructions}\"}}}}}}\n{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"你好啊\"}}]}}}}\n",
            ),
        )
        .map_err(|e| e.to_string())?;

        let _guard = HomeGuard::set(&home);
        let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
        {
            let conn = db.0.lock();
            conn.execute(
                "INSERT INTO workspaces(id, path, name) VALUES('w1', ?1, 'ws')",
                [workspace.to_string_lossy().to_string()],
            )
            .map_err(|e| e.to_string())?;
        }
        let report = scan_with(&db, || {})?;
        assert_eq!(report.reparsed, 1);
        let title: String = {
            let conn = db.0.lock();
            conn.query_row(
                "SELECT title FROM sessions WHERE engine='codex' AND session_id='sid-codex'",
                [],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?
        };
        assert_eq!(title, "你好啊");
        drop(db);
        std::fs::remove_dir_all(&home).ok();
        Ok(())
    }

    #[test]
    fn scan_distinguishes_empty_and_image_only_sessions_after_upgrade() -> Result<(), String> {
        let home = scratch_dir("scan-empty-threads");
        let workspace = home.join("ws");
        let dir = home.join(".codex/sessions");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let _guard = HomeGuard::set(&home);
        let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
        db.0.lock().execute(
            "INSERT INTO workspaces(id, path, name) VALUES('w1', ?1, 'ws')",
            [workspace.to_string_lossy().as_ref()],
        ).unwrap();
        let write = |id: &str, part: Option<serde_json::Value>| {
            let header = serde_json::json!({"type":"session_meta","payload":{"id":id,"cwd":workspace}});
            let mut body = format!("{header}\n");
            if let Some(part) = part {
                let turn = serde_json::json!({"type":"response_item","payload":{
                    "type":"message","role":"user","content":[part]
                }});
                body.push_str(&format!("{turn}\n"));
            }
            std::fs::write(dir.join(format!("rollout-2026-09-06T21-52-11-{id}.jsonl")), body).unwrap();
        };
        write("empty", None);
        write("picture", Some(serde_json::json!({"type":"input_image","image_url":"data:image/png;base64,aGk="})));
        write("text", Some(serde_json::json!({"type":"input_text","text":"hello"})));
        assert_eq!(scan_with(&db, || {})?.reparsed, 3);
        let counts = || {
            let conn = db.0.lock();
            let mut query = conn.prepare("SELECT message_count FROM sessions ORDER BY session_id").unwrap();
            query.query_map([], |r| r.get::<_, i64>(0)).unwrap().collect::<Result<Vec<_>, _>>().unwrap()
        };
        assert_eq!(counts(), [0, 1, 1]);
        db.0.lock().execute_batch(
            "UPDATE sessions SET message_count=0 WHERE session_id='picture';
             UPDATE meta SET value='12' WHERE key='title_version';"
        ).unwrap();
        assert_eq!(scan_with(&db, || {})?.reparsed, 2);
        assert_eq!(counts(), [0, 1, 1]);
        assert_eq!(scan_with(&db, || {})?.reparsed, 0);
        write("empty", Some(serde_json::json!({"type":"input_text","text":"hello"})));
        assert_eq!(scan_with(&db, || {})?.reparsed, 1);
        assert_eq!(counts(), [1, 1, 1]);
        drop(db);
        std::fs::remove_dir_all(&home).ok();
        Ok(())
    }

    /// Spawned Codex subagent rollouts share the parent's first user line.
    /// They must not become extra sidebar rows, and a previously indexed
    /// child must be pruned on the next scan.
    #[test]
    fn scan_skips_and_prunes_codex_subagent_rollouts() -> Result<(), String> {
        let home = scratch_dir("scan-codex-subagent");
        let workspace = home.join("ws");
        std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
        let rollout_dir = home
            .join(".codex")
            .join("sessions")
            .join("2026")
            .join("09")
            .join("10");
        std::fs::create_dir_all(&rollout_dir).map_err(|e| e.to_string())?;
        let cwd = workspace.display().to_string();
        let user = serde_json::json!({
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": "改一下"}]
            }
        });
        std::fs::write(
            rollout_dir.join("rollout-2026-09-10T00-00-00-parent.jsonl"),
            format!(
                "{}\n{}\n",
                serde_json::json!({"type":"session_meta","payload":{"id":"parent","cwd":cwd,"source":"vscode"}}),
                user
            ),
        )
        .map_err(|e| e.to_string())?;
        let child_path = rollout_dir.join("rollout-2026-09-10T00-00-01-child.jsonl");
        std::fs::write(
            &child_path,
            format!(
                "{}\n{}\n",
                serde_json::json!({
                    "type": "session_meta",
                    "payload": {
                        "id": "child",
                        "cwd": cwd,
                        "source": {"subagent": {"thread_spawn": {"parent_thread_id": "parent", "depth": 1}}}
                    }
                }),
                user
            ),
        )
        .map_err(|e| e.to_string())?;

        let _guard = HomeGuard::set(&home);
        let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
        {
            let conn = db.0.lock();
            conn.execute(
                "INSERT INTO workspaces(id, path, name) VALUES('w1', ?1, 'ws')",
                [workspace.to_string_lossy().to_string()],
            )
            .map_err(|e| e.to_string())?;
            conn.execute(
                "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title) VALUES('codex', 'child', ?1, ?2, 1, 1, '改一下')",
                rusqlite::params![workspace.to_string_lossy().to_string(), child_path.to_string_lossy().to_string()],
            )
            .map_err(|e| e.to_string())?;
        }
        let report = scan_with(&db, || {})?;
        assert_eq!(report.reparsed, 1);
        let ids: Vec<String> = {
            let conn = db.0.lock();
            let mut stmt = conn
                .prepare("SELECT session_id FROM sessions WHERE engine='codex' ORDER BY session_id")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?
        };
        assert_eq!(ids, vec!["parent".to_string()]);
        drop(db);
        std::fs::remove_dir_all(&home).ok();
        Ok(())
    }

    /// DSH writes one compressed log per spawned child. Those files must not
    /// become extra sidebar rows, and a previously indexed child must be
    /// pruned on the next scan.
    #[test]
    fn scan_skips_and_prunes_dsh_subagent_sessions() -> Result<(), String> {
        let home = scratch_dir("scan-dsh-subagent");
        let workspace = home.join("ws");
        std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
        let cwd = workspace.display().to_string();
        let escaped = cwd.replace('\\', "\\\\");
        let project = home.join(".dsh").join("sessions").join("--ws--");
        let parent_dir = project.join("parent");
        let child_dir = project.join("child");
        write_zstd_jsonl(
            &parent_dir.join("session.v3.jsonl.zstd"),
            &[
                &format!(
                    r#"{{"type":"session","version":3,"id":"parent","cwd":"{escaped}","createdAt":1,"isSeeded":false,"delegationDepth":0}}"#
                ),
                r#"{"type":"user/message","time":1,"data":{"content":[{"type":"text","text":"review"}]}}"#,
            ],
        );
        let child_path = child_dir.join("session.v3.jsonl.zstd");
        write_zstd_jsonl(
            &child_path,
            &[
                &format!(
                    r#"{{"type":"session","version":3,"id":"child","cwd":"{escaped}","createdAt":1,"isSeeded":false,"origin":"subagent","parentSession":"parent","delegationDepth":1}}"#
                ),
                r#"{"type":"user/message","time":1,"data":{"content":[{"type":"text","text":"你是一名只读代码评审员"}]}}"#,
            ],
        );
        let _guard = HomeGuard::set(&home);
        let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
        {
            let conn = db.0.lock();
            conn.execute(
                "INSERT INTO workspaces(id, path, name) VALUES('w1', ?1, 'ws')",
                [workspace.to_string_lossy().to_string()],
            )
            .map_err(|e| e.to_string())?;
            conn.execute(
                "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title) VALUES('dsh', 'child', ?1, ?2, 1, 1, '你是一名只读代码评审员')",
                rusqlite::params![workspace.to_string_lossy().to_string(), child_path.to_string_lossy().to_string()],
            )
            .map_err(|e| e.to_string())?;
        }
        let report = scan_with(&db, || {})?;
        assert_eq!(report.reparsed, 1);
        let ids: Vec<String> = {
            let conn = db.0.lock();
            let mut stmt = conn
                .prepare("SELECT session_id FROM sessions WHERE engine='dsh' ORDER BY session_id")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?
        };
        assert_eq!(ids, vec!["parent".to_string()]);
        drop(db);
        std::fs::remove_dir_all(&home).ok();
        Ok(())
    }

    /// An earlier scan (before the db arm filtered subagents / empty sessions)
    /// indexed rows that discovery no longer returns. The prune must drop them
    /// from the sidebar while leaving the still-visible session alone.
    #[test]
    fn scan_prunes_hidden_opencode_sessions() -> Result<(), String> {
        let home = scratch_dir("scan-opencode-hidden");
        let workspace = home.join("ws");
        std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
        let ws = workspace.to_string_lossy().to_string();
        let data_root = home.join(".local/share/opencode");
        std::fs::create_dir_all(&data_root).map_err(|e| e.to_string())?;
        let opencode_db = data_root.join("opencode.db");
        {
            let conn = rusqlite::Connection::open(&opencode_db).map_err(|e| e.to_string())?;
            conn.execute_batch(
                "CREATE TABLE session(id TEXT PRIMARY KEY, directory TEXT NOT NULL,
                    parent_id TEXT, time_archived INTEGER, time_updated INTEGER NOT NULL);
                 CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT NOT NULL);",
            )
            .map_err(|e| e.to_string())?;
            let session = |id: &str, parent: Option<&str>, updated: i64| {
                conn.execute(
                    "INSERT INTO session VALUES(?1,?2,?3,NULL,?4)",
                    rusqlite::params![id, ws, parent, updated],
                )
                .map_err(|e| e.to_string())
            };
            session("ses_visible", None, 3)?;
            session("ses_subagent", Some("ses_visible"), 2)?;
            session("ses_empty", None, 1)?;
            conn.execute("INSERT INTO message VALUES('m_visible','ses_visible')", [])
                .map_err(|e| e.to_string())?;
            conn.execute("INSERT INTO message VALUES('m_subagent','ses_subagent')", [])
                .map_err(|e| e.to_string())?;
        }
        let _guard = HomeGuard::set(&home);
        let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
        {
            let conn = db.0.lock();
            conn.execute(
                "INSERT INTO workspaces(id, path, name) VALUES('w1', ?1, 'ws')",
                [&ws],
            )
            .map_err(|e| e.to_string())?;
            let index = |id: &str| {
                conn.execute(
                    "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title) VALUES('opencode', ?1, ?2, ?3, 1, 1, '')",
                    rusqlite::params![
                        id,
                        ws,
                        super::super::opencode_db_session_path(&opencode_db, id)
                            .to_string_lossy()
                            .to_string()
                    ],
                )
                .map_err(|e| e.to_string())
            };
            index("ses_visible")?;
            index("ses_subagent")?;
            index("ses_empty")?;
        }
        scan_with(&db, || {})?;
        let ids: Vec<String> = {
            let conn = db.0.lock();
            let mut stmt = conn
                .prepare("SELECT session_id FROM sessions WHERE engine='opencode' ORDER BY session_id")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?
        };
        assert_eq!(ids, vec!["ses_visible".to_string()]);
        drop(db);
        std::fs::remove_dir_all(&home).ok();
        Ok(())
    }

    /// Rows indexed from the JSON tree before OpenCode 1.2+ migrated it into
    /// opencode.db follow the database copy: a visible one is re-pointed to
    /// its database row, one the database hides (archived) leaves the sidebar
    /// instead of lingering on the frozen file, and a tree newer than the
    /// database (a 1.1 binary still in use) keeps its tree row.
    #[test]
    fn scan_resolves_tree_rows_superseded_by_the_database() -> Result<(), String> {
        let home = scratch_dir("scan-opencode-migrated");
        let workspace = home.join("ws");
        std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
        let ws = workspace.to_string_lossy().to_string();
        // Build every component with `join`, exactly as `opencode_data_roots`
        // does: the row stores discovery's path text verbatim, so a literal
        // `.local/share/opencode` would differ on Windows (`\` vs `/`) even
        // though it names the same directory.
        let data_root = home.join(".local").join("share").join("opencode");
        let project = data_root.join("storage").join("session").join("b8119e41");
        std::fs::create_dir_all(&project).map_err(|e| e.to_string())?;
        for (id, updated) in [("ses_live", 2), ("ses_archived", 1), ("ses_downgraded", 50)] {
            std::fs::write(
                project.join(format!("{id}.json")),
                serde_json::json!({"id": id, "projectID": "b8119e41", "directory": ws, "time": {"updated": updated}})
                    .to_string(),
            )
            .map_err(|e| e.to_string())?;
        }
        let opencode_db = data_root.join("opencode.db");
        {
            let conn = rusqlite::Connection::open(&opencode_db).map_err(|e| e.to_string())?;
            conn.execute_batch(
                "CREATE TABLE session(id TEXT PRIMARY KEY, directory TEXT NOT NULL,
                    parent_id TEXT, time_archived INTEGER, time_updated INTEGER NOT NULL);
                 CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT NOT NULL);",
            )
            .map_err(|e| e.to_string())?;
            for (id, archived, updated) in [("ses_live", None, 2), ("ses_archived", Some(9), 5), ("ses_downgraded", None, 10)] {
                conn.execute(
                    "INSERT INTO session VALUES(?1,?2,NULL,?3,?4)",
                    rusqlite::params![id, ws, archived, updated],
                )
                .map_err(|e| e.to_string())?;
                conn.execute("INSERT INTO message VALUES(?1,?1)", [id])
                    .map_err(|e| e.to_string())?;
            }
        }
        let _guard = HomeGuard::set(&home);
        let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
        {
            let conn = db.0.lock();
            conn.execute(
                "INSERT INTO workspaces(id, path, name) VALUES('w1', ?1, 'ws')",
                [&ws],
            )
            .map_err(|e| e.to_string())?;
            for id in ["ses_live", "ses_archived", "ses_downgraded"] {
                conn.execute(
                    "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title) VALUES('opencode', ?1, ?2, ?3, 1, 1, '')",
                    rusqlite::params![id, ws, project.join(format!("{id}.json")).to_string_lossy().to_string()],
                )
                .map_err(|e| e.to_string())?;
            }
        }
        scan_with(&db, || {})?;
        let rows: Vec<(String, String)> = {
            let conn = db.0.lock();
            let mut stmt = conn
                .prepare("SELECT session_id, file_path FROM sessions WHERE engine='opencode' ORDER BY session_id")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?
        };
        let live = super::super::opencode_db_session_path(&opencode_db, "ses_live");
        assert_eq!(
            rows,
            vec![
                ("ses_downgraded".to_string(), project.join("ses_downgraded.json").to_string_lossy().to_string()),
                ("ses_live".to_string(), live.to_string_lossy().to_string()),
            ]
        );
        drop(db);
        std::fs::remove_dir_all(&home).ok();
        Ok(())
    }

    #[test]
    fn default_codex_home_keeps_indexed_sessions() -> Result<(), String> {
        let home = scratch_dir("scan-codex-default-keep");
        let workspace = home.join("ws");
        std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
        let rollout = home
            .join(".codex")
            .join("sessions")
            .join("rollout-keep.jsonl");
        std::fs::create_dir_all(rollout.parent().unwrap()).map_err(|e| e.to_string())?;
        // The transcript must actually exist: this test verifies the default
        // home is not pruned by path prefix, and a real session has a real
        // file (missing files are now reclaimed by the file-existence GC).
        std::fs::write(&rollout, "{}\n").map_err(|e| e.to_string())?;
        let _guard = HomeGuard::set(&home);
        let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
        {
            let conn = db.0.lock();
            conn.execute(
                "INSERT INTO workspaces(id, path, name) VALUES('w1', ?1, 'ws')",
                [workspace.to_string_lossy().to_string()],
            )
            .map_err(|e| e.to_string())?;
            conn.execute(
                "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title) VALUES('codex', 'keep', ?1, ?2, 1, 1, '默认目录')",
                rusqlite::params![
                    workspace.to_string_lossy().to_string(),
                    rollout.to_string_lossy().to_string()
                ],
            )
            .map_err(|e| e.to_string())?;
        }
        scan_with(&db, || {})?;
        let count: i64 = {
            let conn = db.0.lock();
            conn.query_row(
                "SELECT COUNT(*) FROM sessions WHERE engine='codex' AND session_id='keep'",
                [],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?
        };
        assert_eq!(count, 1);
        drop(db);
        std::fs::remove_dir_all(&home).ok();
        Ok(())
    }

    #[test]
    fn scan_prunes_codex_rows_from_another_home() -> Result<(), String> {
        let home = scratch_dir("scan-codex-wrong-home");
        let workspace = home.join("ws");
        std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
        let _guard = HomeGuard::set(&home);
        let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
        {
            let conn = db.0.lock();
            conn.execute(
                "INSERT INTO workspaces(id, path, name) VALUES('w1', ?1, 'ws')",
                [workspace.to_string_lossy().to_string()],
            )
            .map_err(|e| e.to_string())?;
            conn.execute(
                "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title) VALUES('codex', 'old', ?1, '/Users/demo/.codex/sessions/old.jsonl', 1, 1, '旧目录')",
                [workspace.to_string_lossy().to_string()],
            )
            .map_err(|e| e.to_string())?;
        }
        scan_with(&db, || {})?;
        let count: i64 = {
            let conn = db.0.lock();
            conn.query_row(
                "SELECT COUNT(*) FROM sessions WHERE engine='codex'",
                [],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?
        };
        assert_eq!(count, 0);
        drop(db);
        std::fs::remove_dir_all(&home).ok();
        Ok(())
    }

    fn session_count(db: &crate::db::Db, engine: &str, session_id: &str) -> i64 {
        db.0.lock()
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE engine=?1 AND session_id=?2",
                rusqlite::params![engine, session_id],
                |r| r.get(0),
            )
            .unwrap_or(-1)
    }

    #[test]
    fn scan_prunes_transcripts_deleted_outside_the_app() -> Result<(), String> {
        // A transcript deleted outside the app (CLI cleanup, home migration)
        // must not stay listed forever (upstream #1083 / #1086 / #1103).
        let home = scratch_dir(&format!("gc-external-{}", uuid::Uuid::new_v4()));
        let _guard = HomeGuard::set(&home);
        struct HomeEnv(Option<std::ffi::OsString>);
        impl Drop for HomeEnv {
            fn drop(&mut self) {
                match &self.0 {
                    Some(value) => std::env::set_var("CODEX_HOME", value),
                    None => std::env::remove_var("CODEX_HOME"),
                }
            }
        }
        let _env = HomeEnv(std::env::var_os("CODEX_HOME"));
        std::env::set_var("CODEX_HOME", home.join(".codex"));
        let workspace = home.join("ws");
        std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
        let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
        db.0.lock()
            .execute(
                "INSERT INTO workspaces(id, path, name) VALUES('w1', ?1, 'ws')",
                [workspace.to_string_lossy().to_string()],
            )
            .map_err(|e| e.to_string())?;
        let rollout = |id: &str| -> Result<PathBuf, String> {
            let path = home
                .join(".codex")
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
        };
        let keep = rollout("keep")?;
        let gone = rollout("gone")?;
        scan_with(&db, || {})?;
        assert_eq!(session_count(&db, "codex", "keep"), 1);
        assert_eq!(session_count(&db, "codex", "gone"), 1);
        // Delete outside the app: the next scan drops the dead row and keeps
        // the unchanged (reused) one.
        std::fs::remove_file(&gone).map_err(|e| e.to_string())?;
        scan_with(&db, || {})?;
        assert_eq!(session_count(&db, "codex", "gone"), 0);
        assert_eq!(session_count(&db, "codex", "keep"), 1);
        // Deleting again (already gone) is harmless.
        scan_with(&db, || {})?;
        assert_eq!(session_count(&db, "codex", "keep"), 1);
        drop(db);
        std::fs::remove_dir_all(&home).ok();
        Ok(())
    }

    #[test]
    fn file_gc_skips_remote_and_synthetic_paths() -> Result<(), String> {
        let home = scratch_dir(&format!("gc-shapes-{}", uuid::Uuid::new_v4()));
        let _guard = HomeGuard::set(&home);
        let workspace = home.join("ws");
        std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
        let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
        let live_file = home.join("live.jsonl");
        std::fs::write(&live_file, "{}\n").map_err(|e| e.to_string())?;
        let ghost_file = home.join("ghost.jsonl"); // never created
        let synthetic = super::super::opencode_db_session_path(
            &home.join("opencode.db"),
            "abc123",
        );
        {
            let conn = db.0.lock();
            for (engine, id, path) in [
                ("claude", "live", live_file.to_string_lossy().into_owned()),
                ("claude", "ghost", ghost_file.to_string_lossy().into_owned()),
                ("claude", "unc", "\\\\server\\share\\ghost.jsonl".to_string()),
                ("claude", "extended", "\\\\?\\UNC\\server\\share\\x.jsonl".to_string()),
                ("claude", "extended-local", format!("\\\\?\\{}", ghost_file.to_string_lossy())),
                ("opencode", "synthetic", synthetic.to_string_lossy().into_owned()),
            ] {
                conn.execute(
                    "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title) VALUES(?1, ?2, ?3, ?4, 1, 1, 't')",
                    rusqlite::params![engine, id, workspace.to_string_lossy(), path],
                )
                .map_err(|e| e.to_string())?;
            }
        }
        let candidates = vec![Candidate {
            engine: "claude",
            path: live_file.clone(),
            known_id: Some("live".into()),
            known_workspace: Some(workspace.to_string_lossy().into_owned()),
        }];
        assert!(prune_missing_file_sessions(&db, &candidates)?);
        // Local ghost row removed; live, UNC, extended-UNC and OpenCode's
        // synthetic db#session-id address must survive.
        assert_eq!(session_count(&db, "claude", "ghost"), 0);
        assert_eq!(session_count(&db, "claude", "live"), 1);
        assert_eq!(session_count(&db, "claude", "unc"), 1);
        assert_eq!(session_count(&db, "claude", "extended"), 1);
        // `\\?\C:\...` is a LOCAL extended-length path: still GC-eligible.
        assert_eq!(session_count(&db, "claude", "extended-local"), 0);
        assert_eq!(session_count(&db, "opencode", "synthetic"), 1);
        // Idempotent: nothing left to prune.
        assert!(!prune_missing_file_sessions(&db, &candidates)?);
        drop(db);
        std::fs::remove_dir_all(&home).ok();
        Ok(())
    }

    /// Restores CODEX_HOME on drop (HomeGuard only covers HOME/USERPROFILE).
    struct CodexHomeEnv(Option<std::ffi::OsString>);
    impl Drop for CodexHomeEnv {
        fn drop(&mut self) {
            match &self.0 {
                Some(value) => std::env::set_var("CODEX_HOME", value),
                None => std::env::remove_var("CODEX_HOME"),
            }
        }
    }

    /// A db with one registered workspace and CODEX_HOME at `codex_home`.
    fn codex_gc_fixture(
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

    fn write_codex_rollout(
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

    #[test]
    fn codex_tool_upgrade_retries_unreadable_header_without_a_stat_change() -> Result<(), String> {
        let home = scratch_dir("codex-tool-retry");
        let codex = home.join(".codex");
        let (_guard, _env, workspace, db) = codex_gc_fixture(&home, &codex)?;
        let path = write_codex_rollout(&codex, &workspace, "audit-session")?;
        let bytes = format!(
            "{}{}",
            std::fs::read_to_string(&path).unwrap(),
            include_str!("../../tests/fixtures/codex-tool-history/sample.jsonl")
        );
        std::fs::write(&path, &bytes).unwrap();
        let modified = path.metadata().unwrap().modified().unwrap();
        assert_eq!(scan_with(&db, || {})?.reparsed, 1);
        assert_eq!(crate::history::search::index_pending(&db)?, 1);
        db.0.lock()
            .execute_batch(
                "UPDATE sessions SET message_count=2;
             DELETE FROM meta WHERE key='codex_history_tool_rows_v1';",
            )
            .unwrap();
        drop(db);
        let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
        let replace = |data: &[u8]| {
            std::fs::write(&path, data).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(modified)
                .unwrap();
        };
        replace(&vec![0; bytes.len()]);
        assert_eq!(scan_with(&db, || {})?.reparsed, 0);
        assert_eq!(crate::history::search::index_pending(&db)?, 0);
        let last_good = crate::history::search::search(&db, "auditfinalword", None, None)?;
        assert_eq!(last_good.hits.len(), 1);
        assert_eq!(last_good.pending, 0);
        drop(db);
        let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
        replace(bytes.as_bytes());
        assert_eq!(scan_with(&db, || {})?.reparsed, 1);
        assert_eq!(crate::history::search::index_pending(&db)?, 1);
        assert_eq!(
            crate::history::reader::session_meta_by_id(&db, "codex", "audit-session")?
                .unwrap()
                .message_count,
            3
        );
        assert_eq!(scan_with(&db, || {})?.reparsed, 0);
        drop(db);
        std::fs::remove_dir_all(home).unwrap();
        Ok(())
    }

    #[test]
    fn codex_tool_history_upgrade_rebuilds_one_existing_index_once() {
        check_codex_tool_upgrade(None);
        check_codex_tool_upgrade(Some("4"));
    }

    fn check_codex_tool_upgrade(previous_version: Option<&str>) {
        use crate::db::Db;
        use crate::history::{reader, search};
        use std::io::Write;

        let home = scratch_dir("codex-tools-upgrade");
        let _guard = HomeGuard::set(&home);
        let workspace = home.join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let rollout = write_codex_rollout(&home.join(".codex"), &workspace, "audit-session").unwrap();
        std::fs::OpenOptions::new().append(true).open(&rollout).unwrap()
            .write_all(include_bytes!("../../tests/fixtures/codex-tool-history/sample.jsonl")).unwrap();
        let signature = stat_signature(&rollout).unwrap();
        let other_file = home.join("peer.jsonl");
        std::fs::write(&other_file, b"unchanged").unwrap();

        // The old program indexed the same four Codex records as two rows.
        let database = home.join("app.db");
        let old = include_bytes!("../../tests/fixtures/codex-tool-history/pre-tool-index.db.zst");
        std::fs::write(&database, zstd::stream::decode_all(&old[..]).unwrap()).unwrap();
        {
            let conn = rusqlite::Connection::open(&database).unwrap();
            let workspace_path = workspace.to_string_lossy().into_owned();
            conn.execute("INSERT INTO workspaces(id, path, name) VALUES('w', ?1, 'ws')", [&workspace_path]).unwrap();
            conn.execute(
                "UPDATE sessions SET workspace_path=?1, file_path=?2, file_size=?3, file_mtime_ms=?4,
                    pinned=1, custom_title='保留自定义标题' WHERE engine='codex'",
                rusqlite::params![workspace_path, rollout.to_string_lossy(), signature.0, signature.1],
            ).unwrap();
            conn.execute(
                "UPDATE fts_state SET file_size=?1, file_mtime_ms=?2 WHERE engine='codex'",
                rusqlite::params![signature.0, signature.1],
            ).unwrap();
            conn.execute(
                "INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms,message_count)
                 VALUES('claude','peer',?1,?2,9,101,1)",
                rusqlite::params![workspace_path, other_file.to_string_lossy()],
            ).unwrap();
            conn.execute(
                "INSERT INTO fts_state VALUES ('claude','peer',9,101,?1,12345)",
                [search::INDEX_VERSION],
            ).unwrap();
            conn.execute_batch(
                "INSERT INTO session_messages(engine,session_id,seq,role,text)
                 VALUES('claude','peer',1,'assistant','peersearchterm');
                 INSERT INTO session_models(engine,session_id,model,updated_at)
                 VALUES('codex','audit-session','saved-model',1);"
            ).unwrap();
            if let Some(version) = previous_version {
                conn.execute("UPDATE fts_state SET version=?1", [version]).unwrap();
            }
            let workspaces = vec![workspace_path];
            // gather_candidates only uses the handle for the CodeBuddy cache.
            // A scratch DB keeps the pre-upgrade fixture byte-identical.
            let scratch = Db::open_at(&home.join("scratch.db")).unwrap();
            let candidates = gather_candidates(&workspaces, &scratch).unwrap();
            let (_, scan_signature) = stat_all(&workspaces, &candidates, "");
            conn.execute("INSERT INTO meta(key,value) VALUES('title_version',?1),('stat_signature',?2)",
                rusqlite::params![TITLE_VERSION, scan_signature]).unwrap();
            let old_counts: (i64, i64, i64) = conn.query_row(
                "SELECT (SELECT message_count FROM sessions WHERE engine='codex'),
                        (SELECT count(*) FROM messages_fts WHERE messages_fts MATCH 'auditpainttool'),
                        (SELECT count(*) FROM messages_fts WHERE messages_fts MATCH 'auditfinalword')",
                [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            ).unwrap();
            assert_eq!(old_counts, (2, 0, 1));
        }

        for expected_updates in [1, 0] {
            let db = Db::open_at(&database).unwrap();
            let before = search::search(&db, "auditpainttool", None, None).unwrap();
            assert_eq!(before.pending, expected_updates as i64);
            assert_eq!(scan_with(&db, || {}).unwrap().reparsed, expected_updates);
            assert_eq!(search::index_pending(&db).unwrap(), expected_updates);
            assert_eq!(stat_signature(&rollout), Some(signature));
            let catalog = reader::session_meta_by_id(&db, "codex", "audit-session").unwrap().unwrap();
            assert_eq!(catalog.message_count, 3);
            assert_eq!(catalog.model.as_deref(), Some("saved-model"));
            assert_eq!(catalog.custom_title.as_deref(), Some("保留自定义标题"));
            assert!(catalog.pinned);
            let page = reader::load_session_page_blocking(&db, "codex", "audit-session", None, None, true).unwrap();
            assert_eq!(page.messages.len(), 3);
            assert_eq!(page.messages[1].text, "auditpainttool");
            assert_eq!(page.messages[1].result, Some(serde_json::json!("success")));
            for (query, session, role) in [
                ("auditpainttool", "audit-session", "tool"),
                ("auditfinalword", "audit-session", "assistant"),
                ("peersearchterm", "peer", "assistant"),
            ] {
                let result = search::search(&db, query, None, None).unwrap();
                assert_eq!((result.hits.len(), result.total_messages, result.pending), (1, 4, 0));
                assert_eq!(result.hits[0].session_id, session);
                assert_eq!(result.hits[0].role, role);
            }
            let peer_stamp: i64 = db.read().query_row(
                "SELECT indexed_at FROM fts_state WHERE engine='claude' AND session_id='peer'",
                [], |row| row.get(0),
            ).unwrap();
            assert_eq!(peer_stamp, 12345);
        }
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn codex_zst_incomplete_replacement_keeps_pin_and_retries_same_stat() -> Result<(), String> {
        let home = scratch_dir("codex-zst-retry");
        let codex = home.join(".codex");
        let (_guard, _env, workspace, db) = codex_gc_fixture(&home, &codex)?;
        let path = write_codex_rollout(&codex, &workspace, "compressed")?;
        let bytes = zstd::encode_all(std::fs::File::open(&path).unwrap(), 0).unwrap();
        assert_eq!(scan_with(&db, || {})?.reparsed, 1);
        db.0.lock().execute("UPDATE sessions SET pinned=1, custom_title='keep'", []).unwrap();
        let compressed = path.with_extension("jsonl.zst");
        std::fs::write(&compressed, vec![0; bytes.len()]).unwrap();
        let modified = compressed.metadata().unwrap().modified().unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(scan_with(&db, || {})?.reparsed, 0);
        let meta = || super::super::reader::session_meta_by_id(&db, "codex", "compressed").unwrap().unwrap();
        assert!(meta().pinned);
        assert_eq!(meta().custom_title.as_deref(), Some("keep"));
        std::fs::write(&compressed, &bytes).unwrap();
        std::fs::File::options().write(true).open(&compressed).unwrap().set_modified(modified).unwrap();
        assert_eq!(scan_with(&db, || {})?.reparsed, 1);
        assert_eq!(Path::new(&meta().file_path), compressed);
        assert_eq!(meta().custom_title.as_deref(), Some("keep"));
        assert!(meta().pinned);
        assert_eq!(scan_with(&db, || {})?.reparsed, 0);
        drop(db);
        std::fs::remove_dir_all(home).ok();
        Ok(())
    }

    #[test]
    fn codex_injected_titles_are_rebuilt_once_without_losing_local_metadata() -> Result<(), String> {
        let home = scratch_dir("codex-title-upgrade");
        let codex = home.join(".codex");
        let (_guard, _env, workspace, db) = codex_gc_fixture(&home, &codex)?;
        for (id, text) in [
            ("dirty", "\u{feff}# AGENTS.md instructions for /tmp\n<INSTRUCTIONS>A<INSTRUCTIONS>B</INSTRUCTIONS></INSTRUCTIONS><environment_context>cwd</environment_context>真正问题😀"),
            ("clean", "existing title"),
        ] {
            let path = write_codex_rollout(&codex, &workspace, id)?;
            let user = serde_json::json!({"type":"response_item","payload":{"type":"message",
                "role":"user","content":[{"type":"input_text","text":text}]}});
            std::fs::write(&path, format!("{}{user}\n", std::fs::read_to_string(&path).unwrap())).unwrap();
        }
        assert_eq!(scan_with(&db, || {})?.reparsed, 2);
        assert_eq!(crate::history::search::index_pending(&db)?, 2);
        db.0.lock().execute_batch(
            "UPDATE meta SET value='14' WHERE key='title_version';
             UPDATE sessions SET title='</INSTRUCTIONS><environment_context>', pinned=1, custom_title='local'
             WHERE session_id='dirty';
             UPDATE session_messages SET text='</INSTRUCTIONS><environment_context>' WHERE session_id='dirty';"
        ).unwrap();
        assert_eq!(scan_with(&db, || {})?.reparsed, 1);
        let meta = super::super::reader::session_meta_by_id(&db, "codex", "dirty")?.unwrap();
        assert_eq!(meta.title, "真正问题😀");
        assert!(meta.pinned);
        assert_eq!(meta.custom_title.as_deref(), Some("local"));
        assert_eq!(crate::history::search::index_pending(&db)?, 1);
        let body: String = db.0.lock().query_row(
            "SELECT text FROM session_messages WHERE session_id='dirty'", [], |r| r.get(0)
        ).unwrap();
        assert_eq!(body, "真正问题😀");
        assert_eq!(scan_with(&db, || {})?.reparsed, 0);
        assert_eq!(crate::history::search::index_pending(&db)?, 0);
        drop(db);
        std::fs::remove_dir_all(home).ok();
        Ok(())
    }

    #[test]
    fn codex_state_rename_beats_old_index_without_touching_rollout() -> Result<(), String> {
        let home = scratch_dir("codex-name-wal");
        let codex = home.join(".codex");
        let (_guard, _env, workspace, db) = codex_gc_fixture(&home, &codex)?;
        let file = write_codex_rollout(&codex, &workspace, "test")?;
        std::fs::write(codex.join("session_index.jsonl"), "{\"id\":\"test\",\"thread_name\":\"legacy\"}\n").unwrap();
        for version in [9, 10] {
            let state = rusqlite::Connection::open(codex.join(format!("state_{version}.sqlite"))).unwrap();
            state.execute_batch("CREATE TABLE threads (id TEXT PRIMARY KEY, name TEXT, title TEXT)").unwrap();
            state.execute("INSERT INTO threads VALUES ('test', ?1, 'auto')", [format!("name-{version}")]).unwrap();
        }
        let path = codex.join("state_10.sqlite");
        let state = rusqlite::Connection::open(&path).unwrap();
        state.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;").unwrap();
        assert_eq!(scan_with(&db, || {})?.reparsed, 1);
        let current = || super::super::reader::session_meta_by_id(&db, "codex", "test").unwrap().unwrap();
        let old = current();
        assert_eq!(old.title, "name-10");
        let stamp = stat_signature(&path);
        state.execute_batch("UPDATE threads SET name='外部更新😀'").unwrap();
        assert_eq!(stat_signature(&path), stamp, "only WAL changed");
        let changed = std::cell::Cell::new(0);
        let on_changed = || changed.set(changed.get() + 1);
        assert_eq!(scan_with(&db, on_changed)?.reparsed, 0);
        assert_eq!(current().title, "外部更新😀");
        assert_eq!(current().updated_at, old.updated_at);
        assert_eq!(scan_with(&db, on_changed)?.reparsed, 0);
        assert_eq!(changed.get(), 1);
        std::fs::write(&file, format!("{}\n", std::fs::read_to_string(&file).unwrap())).unwrap();
        assert_eq!(scan_with(&db, || {})?.reparsed, 1);
        assert_eq!(current().title, "外部更新😀");
        drop(state);
        drop(db);
        std::fs::remove_dir_all(home).ok();
        Ok(())
    }

    #[test]
    fn codex_v130_compaction_upgrade_rebuilds_only_codex_once() -> Result<(), String> {
        let home = scratch_dir("codex-v130-compaction");
        let codex = home.join(".codex");
        let (_guard, _env, workspace, db) = codex_gc_fixture(&home, &codex)?;
        let path = write_codex_rollout(&codex, &workspace, "compact")?;
        let header = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, header + r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"B"}}
{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"/compact"}]}}
{"type":"response_item","payload":{"type":"message","id":"msg","role":"assistant","content":[{"type":"output_text","text":"keptanswer"}],"internal_chat_message_metadata_passthrough":{"turn_id":"B"}}}
{"type":"token_usage_record","payload":{"turn_id":"B","response_id":"r2"}}
{"type":"compacted","payload":{"turn_id":"other","message":"contextprefix\nkeptanswer","compaction_response_id":"r2","latest_token_usage_record":{"turn_id":"B","response_id":"r2"}}}
{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"nextquestion"}]}}
"#).unwrap();
        let pi = home.join(".pi/agent/sessions/ws");
        std::fs::create_dir_all(&pi).unwrap();
        let pi_header = serde_json::json!({"type":"session","id":"pi","cwd":workspace});
        let pi_summary = serde_json::json!({"type":"compaction","summary":"unaffectedsummary"});
        std::fs::write(pi.join("pi.jsonl"), format!("{pi_header}\n{pi_summary}\n")).unwrap();
        assert_eq!(scan_with(&db, || {})?.reparsed, 2);
        assert_eq!(super::super::search::index_pending(&db)?, 2);
        // Seed v1.3.0 state without touching either native file or stat stamp.
        db.0.lock().execute_batch(
            "UPDATE meta SET value='1' WHERE key='compaction_version';
             UPDATE sessions SET message_count=3, preview='', custom_title='custom' WHERE engine='codex';
             DELETE FROM session_messages WHERE engine='codex' AND seq=3;
             UPDATE session_messages SET role='__compact_summary__' WHERE engine='codex' AND seq=2;
             UPDATE session_messages SET seq=3 WHERE engine='codex' AND seq=4;
             UPDATE fts_state SET version='3';"
        ).unwrap();
        assert_eq!(scan_with(&db, || {})?.reparsed, 1);
        assert_eq!(super::super::search::index_pending(&db)?, 1);
        let meta = super::super::reader::session_meta_by_id(&db, "codex", "compact")?.unwrap();
        assert_eq!((meta.message_count, meta.preview.as_str()), (4, "keptanswer"));
        assert_eq!(meta.custom_title.as_deref(), Some("custom"));
        // Search returns one best row per session. Check each role separately.
        for (query, role) in [("keptanswer", "assistant"), ("contextprefix", "__compact_summary__")] {
            let page = super::super::search::search(&db, query, None, None)?;
            assert_eq!(page.hits.len(), 1);
            assert_eq!(page.hits[0].role, role);
        }
        let seq: i64 = db.0.lock().query_row(
            "SELECT seq FROM session_messages WHERE engine='codex' AND text='nextquestion'",
            [], |row| row.get(0),
        ).unwrap();
        assert_eq!(seq, 4);
        assert_eq!(scan_with(&db, || {})?.reparsed, 0);
        assert_eq!(super::super::search::index_pending(&db)?, 0);
        drop(db);
        std::fs::remove_dir_all(home).unwrap();
        Ok(())
    }

    #[test]
    fn compaction_upgrade_refreshes_sidebar_and_search_only_for_affected_engines() -> Result<(), String> {
        let home = scratch_dir("compaction-upgrade");
        let codex = home.join(".codex");
        let (_guard, _env, workspace, db) = codex_gc_fixture(&home, &codex)?;
        for engine in ["pi", "omp"] {
            let root = home.join(format!(".{engine}/agent/sessions/ws"));
            std::fs::create_dir_all(&root).unwrap();
            let header = serde_json::json!({"type":"session","id":engine,"cwd":workspace});
            let compact = serde_json::json!({
                "type":"compaction", "summary":"onlysummary", "timestamp":"2026-12-10T00:00:00Z"
            });
            std::fs::write(root.join("old.jsonl"), format!("{header}\n{compact}\n")).unwrap();
        }
        let path = write_codex_rollout(&codex, &workspace, "codex")?;
        let header = std::fs::read_to_string(&path).unwrap();
        std::fs::write(path, header + r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"ask"}]}}
{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"real answer"}]}}
{"type":"event_msg","payload":{"type":"task_started","turn_id":"B"}}
{"type":"response_item","payload":{"type":"message","id":"msg2","role":"assistant","content":[{"type":"output_text","text":"historysummary"}],"internal_chat_message_metadata_passthrough":{"turn_id":"B"}}}
{"type":"token_usage_record","payload":{"turn_id":"B","response_id":"r2"}}
{"type":"compacted","payload":{"message":"preamble\nhistorysummary","replacement_history":[],"compaction_response_id":"r2","latest_token_usage_record":{"turn_id":"B","response_id":"r2"}}}
{"type":"event_msg","payload":{"type":"item_completed","turn_id":"B","item":{"type":"ContextCompaction","id":"c1"}}}
{"type":"event_msg","payload":{"type":"task_complete","turn_id":"B","last_agent_message":null}}
"#).unwrap();
        let dir = home.join(".claude/projects")
            .join(crate::history::claude_encode_project_path(&workspace.to_string_lossy()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("claude.jsonl"), r#"{"type":"user","message":{"content":"unchanged"}}"#).unwrap();
        assert_eq!(scan_with(&db, || {})?.reparsed, 4);
        assert_eq!(crate::history::search::index_pending(&db)?, 4);
        // The files and stat signature stay put. Pi/OMP originally had no
        // visible rows and Codex used the compaction body as a reply.
        db.0.lock().execute_batch(
            "DELETE FROM meta WHERE key='compaction_version';
             UPDATE sessions SET message_count=0, updated_at=0 WHERE engine IN ('pi','omp');
             DELETE FROM session_messages WHERE engine IN ('pi','omp');
             UPDATE sessions SET preview='historysummary', custom_title='keep' WHERE engine='codex';
             UPDATE session_messages SET role='assistant' WHERE engine='codex' AND seq=3;
             UPDATE fts_state SET version=CASE WHEN engine='codex' THEN '2' ELSE '1' END;"
        ).unwrap();
        assert_eq!(scan_with(&db, || {})?.reparsed, 3);
        assert_eq!(crate::history::search::index_pending(&db)?, 3);
        for engine in ["pi", "omp"] {
            let meta = super::super::reader::session_meta_by_id(&db, engine, engine)?.unwrap();
            assert_eq!(meta.message_count, 1);
            assert_eq!(meta.updated_at, super::super::parse_ts_ms_str("2026-12-10T00:00:00Z"));
        }
        let meta = super::super::reader::session_meta_by_id(&db, "codex", "codex")?.unwrap();
        assert_eq!(meta.preview, "real answer");
        assert_eq!(meta.custom_title.as_deref(), Some("keep"));
        for (term, n) in [("onlysummary", 2), ("historysummary", 1)] {
            let page = crate::history::search::search(&db, term, None, None)?;
            assert_eq!(page.hits.len(), n);
            assert!(page.hits.iter().all(|hit| hit.role == "__compact_summary__"));
        }
        assert_eq!(scan_with(&db, || {})?.reparsed, 0);
        assert_eq!(crate::history::search::index_pending(&db)?, 0);
        drop(db);
        std::fs::remove_dir_all(home).unwrap();
        Ok(())
    }

    #[test]
    fn codex_import_upgrade_refreshes_stale_summary_and_search_once() -> Result<(), String> {
        let home = scratch_dir("codex-import-upgrade");
        let codex = home.join(".codex");
        let (_guard, _env, workspace, db) = codex_gc_fixture(&home, &codex)?;
        let file = write_codex_rollout(&codex, &workspace, "imported")?;
        let native = write_codex_rollout(&codex, &workspace, "native")?;
        let prompt = r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"build"}]}}"#;
        let mut text = std::fs::read_to_string(&file).unwrap();
        text.push_str("{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\",\"turn_id\":\"external-import-turn-1\"}}\n");
        text.push_str(prompt);
        text.push_str(r#"
{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"[external_agent_tool_call: Bash]\ncommand: make\n[/external_agent_tool_call]"}]}}
{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"[external_agent_tool_result]\nlog\n[/external_agent_tool_result]"}]}}
"#);
        std::fs::write(&file, text).unwrap();
        std::fs::write(&native, format!("{}{prompt}\n{prompt}\n", std::fs::read_to_string(&native).unwrap())).unwrap();
        assert_eq!(scan_with(&db, || {})?.reparsed, 2);
        assert_eq!(crate::history::search::index_pending(&db)?, 2);
        // v13 had an up-to-date stat stamp but indexed both envelopes as prose.
        db.0.lock().execute_batch(
            "UPDATE meta SET value='13' WHERE key='title_version';
             UPDATE sessions SET message_count=3, preview='[external_agent_tool_result] log',
                 custom_title='keep' WHERE session_id='imported';
             UPDATE session_messages SET role='assistant', text='[external_agent_tool_call: Bash]'
                 WHERE session_id='imported' AND seq=2;
             INSERT INTO session_messages(engine, session_id, seq, role, text)
                 VALUES('codex','imported',3,'assistant','[external_agent_tool_result] log');"
        ).unwrap();
        assert_eq!(scan_with(&db, || {})?.reparsed, 1);
        assert_eq!(crate::history::search::index_pending(&db)?, 1);
        let (count, preview, custom, indexed): (i64, String, String, bool) = db.0.lock().query_row(
            "SELECT message_count, preview, custom_title,
                (SELECT count(*)=2 AND sum(role='tool' AND text='Bash')=1 FROM session_messages WHERE session_id='imported')
             FROM sessions WHERE session_id='imported'", [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        ).unwrap();
        assert_eq!((count, preview, custom, indexed), (2, "".into(), "keep".into(), true));
        assert_eq!(scan_with(&db, || {})?.reparsed, 0);
        assert_eq!(crate::history::search::index_pending(&db)?, 0);
        drop(db);
        std::fs::remove_dir_all(home).ok();
        Ok(())
    }

    #[test]
    fn file_gc_runs_even_when_disk_is_unchanged() -> Result<(), String> {
        // A dead row left by an older version: its file vanished before this
        // build ever scanned, so no stat signature change will announce it.
        let home = scratch_dir(&format!("gc-unchanged-{}", uuid::Uuid::new_v4()));
        let codex_home = home.join(".codex");
        let (_guard, _env, workspace, db) = codex_gc_fixture(&home, &codex_home)?;
        let keep = write_codex_rollout(&codex_home, &workspace, "keep")?;
        scan_with(&db, || {})?;
        let ghost = keep.with_file_name("rollout-2026-10-26T00-00-00-old.jsonl");
        db.0.lock()
            .execute(
                "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title) VALUES('codex', 'old', ?1, ?2, 1, 1, 'ghost')",
                rusqlite::params![workspace.to_string_lossy(), ghost.to_string_lossy()],
            )
            .map_err(|e| e.to_string())?;
        let changed = std::cell::Cell::new(false);
        let report = scan_with(&db, || changed.set(true))?;
        assert_eq!(
            report.reparsed, 0,
            "the disk did not change: tier-1 short-circuit"
        );
        assert_eq!(session_count(&db, "codex", "old"), 0);
        assert_eq!(session_count(&db, "codex", "keep"), 1);
        assert!(changed.get(), "the sidebar must refresh after the GC");
        drop(db);
        std::fs::remove_dir_all(&home).ok();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn file_gc_keeps_rows_on_detached_storage() -> Result<(), String> {
        // The codex home is a symlink onto a disk that later detaches: every
        // transcript reads NotFound, yet nothing was deleted. The rows, with
        // the user's pin and title, must outlive the outage.
        let home = scratch_dir(&format!("gc-detached-{}", uuid::Uuid::new_v4()));
        let disk = home.join("disk");
        std::fs::create_dir_all(disk.join("codex")).map_err(|e| e.to_string())?;
        let codex_home = home.join(".codex");
        std::os::unix::fs::symlink(disk.join("codex"), &codex_home).map_err(|e| e.to_string())?;
        let (_guard, _env, workspace, db) = codex_gc_fixture(&home, &codex_home)?;
        let rollout = write_codex_rollout(&codex_home, &workspace, "pinned")?;
        scan_with(&db, || {})?;
        db.0.lock()
            .execute(
                "UPDATE sessions SET pinned=1, custom_title='my name' WHERE engine='codex' AND session_id='pinned'",
                [],
            )
            .map_err(|e| e.to_string())?;
        let user_fields = |db: &crate::db::Db| -> Result<(i64, Option<String>), String> {
            db.0.lock()
                .query_row(
                    "SELECT pinned, custom_title FROM sessions WHERE engine='codex' AND session_id='pinned'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .map_err(|e| e.to_string())
        };
        let parked = home.join("disk-parked");
        std::fs::rename(&disk, &parked).map_err(|e| e.to_string())?;
        scan_with(&db, || {})?;
        assert_eq!(
            session_count(&db, "codex", "pinned"),
            1,
            "detached is not deleted"
        );
        std::fs::rename(&parked, &disk).map_err(|e| e.to_string())?;
        scan_with(&db, || {})?;
        assert_eq!(user_fields(&db)?, (1, Some("my name".to_string())));
        // Re-attached, a real deletion through the same link is reclaimed.
        std::fs::remove_file(&rollout).map_err(|e| e.to_string())?;
        scan_with(&db, || {})?;
        assert_eq!(session_count(&db, "codex", "pinned"), 0);
        drop(db);
        std::fs::remove_dir_all(&home).ok();
        Ok(())
    }

    #[test]
    fn storage_probe_separates_deleted_from_detached() {
        for dir in [
            "/Volumes",
            "/Volumes/Backup",
            "/mnt",
            "/mnt/nas",
            "/media/alice",
            "/run/media",
            "/run/media/alice",
        ] {
            assert!(is_mount_container(Path::new(dir)), "{dir}");
        }
        for dir in [
            "/",
            "/Users/alice",
            "/Volumes/Backup/.codex",
            "/mnt/nas/codex",
            "/home/alice/.claude",
        ] {
            assert!(!is_mount_container(Path::new(dir)), "{dir}");
        }
        let home = scratch_dir(&format!("gc-probe-{}", uuid::Uuid::new_v4()));
        let mut verdicts = HashMap::new();
        // Missing directories under an existing one: attached storage, so a
        // NotFound there is a real deletion (a whole kimi/grok session dir).
        assert!(storage_attached(
            &home.join("gone").join("deeper"),
            &mut verdicts
        ));
        assert!(storage_attached(&home, &mut verdicts));
        #[cfg(unix)]
        {
            let link = home.join("linked-home");
            std::os::unix::fs::symlink(home.join("detached-disk"), &link).unwrap();
            assert!(!storage_attached(&link.join("sessions"), &mut verdicts));
        }
        #[cfg(target_os = "macos")]
        {
            // An unmounted volume leaves only /Volumes behind.
            let volume = format!("/Volumes/ccgui-missing-{}", uuid::Uuid::new_v4());
            let sessions = Path::new(&volume).join(".codex").join("sessions");
            assert!(!storage_attached(&sessions, &mut verdicts));
        }
        #[cfg(windows)]
        {
            // A drive letter that is not attached fails at its root.
            if let Some(letter) =
                ('D'..='Z').find(|c| std::fs::metadata(format!("{c}:\\")).is_err())
            {
                let sessions = PathBuf::from(format!("{letter}:\\ccgui\\sessions"));
                assert!(!storage_attached(&sessions, &mut verdicts));
            }
        }
        std::fs::remove_dir_all(&home).ok();
    }

    fn write_qoder_session(bucket: &Path, session_id: &str, cwd: &Path) {
        std::fs::create_dir_all(bucket).unwrap();
        std::fs::write(
            bucket.join(format!("{session_id}.jsonl")),
            format!("{}\n", qoder_user_line(session_id, cwd, "第一轮")),
        )
        .unwrap();
    }

    fn qoder_user_line(session_id: &str, cwd: &Path, text: &str) -> serde_json::Value {
        serde_json::json!({
            "type": "user",
            "sessionId": session_id,
            "cwd": cwd.to_string_lossy(),
            "uuid": format!("{session_id}-{text}"),
            "timestamp": "2026-11-01T00:00:00.000Z",
            "message": { "role": "user", "content": text },
        })
    }

    fn register_workspace(db: &crate::db::Db, id: &str, path: &Path) {
        db.0.lock()
            .execute(
                "INSERT INTO workspaces(id, path, name) VALUES(?1, ?2, ?1)",
                rusqlite::params![id, path.to_string_lossy()],
            )
            .unwrap();
    }

    fn qoder_session_workspace(db: &crate::db::Db, session_id: &str) -> Option<String> {
        db.0.lock()
            .query_row(
                "SELECT workspace_path FROM sessions WHERE engine='qoder' AND session_id=?1",
                [session_id],
                |row| row.get(0),
            )
            .ok()
    }

    fn seed_qoder_row(
        db: &crate::db::Db,
        session_id: &str,
        workspace: &Path,
        transcript: &Path,
        custom_title: &str,
    ) {
        let (size, mtime_ms) = stat_signature(transcript).unwrap();
        db.0.lock()
            .execute(
                "INSERT INTO sessions(
                    engine, session_id, workspace_path, file_path, file_size,
                    file_mtime_ms, custom_title
                 ) VALUES('qoder', ?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    session_id,
                    workspace.to_string_lossy(),
                    transcript.to_string_lossy(),
                    size,
                    mtime_ms,
                    custom_title,
                ],
            )
            .unwrap();
    }

    /// 「前端」「后端」编码后是同一个目录，会话必须按转录本里的 cwd 归属。
    #[test]
    fn qoder_colliding_workspaces_keep_their_own_sessions() {
        let home = scratch_dir("qoder-collision-both");
        let _guard = HomeGuard::set(&home);
        let frontend = home.join("项目").join("前端");
        let backend = home.join("项目").join("后端");
        std::fs::create_dir_all(&frontend).unwrap();
        std::fs::create_dir_all(&backend).unwrap();
        let slug = super::super::claude_encode_project_path(&frontend.to_string_lossy());
        assert_eq!(
            slug,
            super::super::claude_encode_project_path(&backend.to_string_lossy())
        );
        let bucket = home.join(".qoder").join("projects").join(&slug);
        write_qoder_session(&bucket, "frontend-session", &frontend);
        write_qoder_session(&bucket, "backend-session", &backend);
        let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
        register_workspace(&db, "w1", &frontend);
        register_workspace(&db, "w2", &backend);

        scan_with(&db, || {}).unwrap();

        assert_eq!(
            qoder_session_workspace(&db, "frontend-session").as_deref(),
            Some(&*frontend.to_string_lossy())
        );
        assert_eq!(
            qoder_session_workspace(&db, "backend-session").as_deref(),
            Some(&*backend.to_string_lossy())
        );
        std::fs::remove_dir_all(&home).ok();
    }

    /// 没有加入 CC GUI 的「后端」只在终端里用过，它的会话不能出现在「前端」名下。
    #[test]
    fn qoder_unregistered_neighbor_stays_out_of_workspace() {
        let home = scratch_dir("qoder-collision-neighbor");
        let _guard = HomeGuard::set(&home);
        let frontend = home.join("项目").join("前端");
        let backend = home.join("项目").join("后端");
        std::fs::create_dir_all(&frontend).unwrap();
        let slug = super::super::claude_encode_project_path(&frontend.to_string_lossy());
        let bucket = home.join(".qoder").join("projects").join(&slug);
        write_qoder_session(&bucket, "backend-session", &backend);
        let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
        register_workspace(&db, "w1", &frontend);

        scan_with(&db, || {}).unwrap();

        assert_eq!(qoder_session_workspace(&db, "backend-session"), None);
        std::fs::remove_dir_all(&home).ok();
    }

    /// 回归：`my-app` 的会话在基线上一直归属正确，加入 `my app` 后再聊一轮也不能跳走。
    #[test]
    fn qoder_new_turn_stays_in_its_workspace_after_colliding_add() {
        let home = scratch_dir("qoder-collision-turn");
        let _guard = HomeGuard::set(&home);
        let dashed = home.join("my-app");
        let spaced = home.join("my app");
        std::fs::create_dir_all(&dashed).unwrap();
        std::fs::create_dir_all(&spaced).unwrap();
        let slug = super::super::claude_encode_project_path(&dashed.to_string_lossy());
        let bucket = home.join(".qoder").join("projects").join(&slug);
        write_qoder_session(&bucket, "dashed-session", &dashed);
        let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
        register_workspace(&db, "w1", &dashed);
        scan_with(&db, || {}).unwrap();

        register_workspace(&db, "w2", &spaced);
        let transcript = bucket.join("dashed-session.jsonl");
        let mut text = std::fs::read_to_string(&transcript).unwrap();
        text.push_str(&format!(
            "{}\n",
            qoder_user_line("dashed-session", &dashed, "第二轮")
        ));
        std::fs::write(&transcript, text).unwrap();
        scan_with(&db, || {}).unwrap();

        assert_eq!(
            qoder_session_workspace(&db, "dashed-session").as_deref(),
            Some(&*dashed.to_string_lossy())
        );
        std::fs::remove_dir_all(&home).ok();
    }

    /// 有损 CLI 目录里的无 cwd 文件不能靠目录名猜归某一个碰撞工作区。
    #[test]
    fn qoder_unknown_cwd_is_not_guessed_from_cli_bucket() {
        let home = scratch_dir("qoder-collision-unknown-cwd");
        let _guard = HomeGuard::set(&home);
        let frontend = home.join("项目").join("前端");
        let backend = home.join("项目").join("后端");
        std::fs::create_dir_all(&frontend).unwrap();
        std::fs::create_dir_all(&backend).unwrap();
        let slug = super::super::claude_encode_project_path(&frontend.to_string_lossy());
        let bucket = home.join(".qoder").join("projects").join(&slug);
        std::fs::create_dir_all(&bucket).unwrap();
        std::fs::write(bucket.join("unknown.jsonl"), "{}\n").unwrap();
        let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
        register_workspace(&db, "w1", &frontend);
        register_workspace(&db, "w2", &backend);

        scan_with(&db, || {}).unwrap();

        assert_eq!(qoder_session_workspace(&db, "unknown"), None);
        std::fs::remove_dir_all(&home).ok();
    }

    /// 旧构建已经写错工作区时，即使文件签名不变也必须重写归属并保留标题。
    #[test]
    fn qoder_unchanged_file_repairs_previous_workspace_attribution() {
        let home = scratch_dir("qoder-repair-unchanged");
        let _guard = HomeGuard::set(&home);
        let frontend = home.join("项目").join("前端");
        let backend = home.join("项目").join("后端");
        std::fs::create_dir_all(&frontend).unwrap();
        std::fs::create_dir_all(&backend).unwrap();
        let slug = super::super::claude_encode_project_path(&frontend.to_string_lossy());
        let bucket = home.join(".qoder").join("projects").join(&slug);
        write_qoder_session(&bucket, "frontend-session", &frontend);
        let transcript = bucket.join("frontend-session.jsonl");
        let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
        register_workspace(&db, "w1", &frontend);
        register_workspace(&db, "w2", &backend);
        seed_qoder_row(&db, "frontend-session", &backend, &transcript, "保留标题");

        scan_with(&db, || {}).unwrap();

        assert_eq!(
            qoder_session_workspace(&db, "frontend-session").as_deref(),
            Some(&*frontend.to_string_lossy())
        );
        let title: String = db
            .0
            .lock()
            .query_row(
                "SELECT custom_title FROM sessions WHERE engine='qoder' AND session_id='frontend-session'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(title, "保留标题");
        std::fs::remove_dir_all(&home).ok();
    }

    /// 实际工作区未注册时，已确认归属别处的旧行也不能继续挂在错误工作区。
    #[test]
    fn qoder_confirmed_old_misattribution_is_pruned() {
        let home = scratch_dir("qoder-prune-misattributed");
        let _guard = HomeGuard::set(&home);
        let frontend = home.join("项目").join("前端");
        let backend = home.join("项目").join("后端");
        std::fs::create_dir_all(&frontend).unwrap();
        let slug = super::super::claude_encode_project_path(&frontend.to_string_lossy());
        let bucket = home.join(".qoder").join("projects").join(&slug);
        write_qoder_session(&bucket, "backend-session", &backend);
        let transcript = bucket.join("backend-session.jsonl");
        let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
        register_workspace(&db, "w1", &frontend);
        seed_qoder_row(&db, "backend-session", &frontend, &transcript, "旧标题");

        scan_with(&db, || {}).unwrap();

        assert_eq!(qoder_session_workspace(&db, "backend-session"), None);
        std::fs::remove_dir_all(&home).ok();
    }

    /// 工作区符号链接的目标暂时脱盘时，路径别名差异不能触发破坏性清理。
    #[cfg(unix)]
    #[test]
    fn qoder_detached_workspace_alias_keeps_indexed_metadata() {
        let home = scratch_dir("qoder-detached-alias");
        let _guard = HomeGuard::set(&home);
        let target = home.join("detached-target");
        let workspace = home.join("workspace-link");
        std::fs::create_dir_all(&target).unwrap();
        std::os::unix::fs::symlink(&target, &workspace).unwrap();
        let slug = super::super::claude_encode_project_path(&target.to_string_lossy());
        let bucket = home.join(".qoder").join("projects").join(&slug);
        write_qoder_session(&bucket, "detached-session", &target);
        let transcript = bucket.join("detached-session.jsonl");
        let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
        register_workspace(&db, "w1", &workspace);
        seed_qoder_row(&db, "detached-session", &workspace, &transcript, "保留标题");
        std::fs::remove_dir_all(&target).unwrap();

        scan_with(&db, || {}).unwrap();

        assert_eq!(
            qoder_session_workspace(&db, "detached-session").as_deref(),
            Some(&*workspace.to_string_lossy())
        );
        std::fs::remove_dir_all(&home).ok();
    }
}
