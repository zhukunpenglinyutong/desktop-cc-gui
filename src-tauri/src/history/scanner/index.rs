//! Reuse matching summaries, parse changed candidates outside the database lock,
//! then commit their summaries and migration markers together.

use super::{
    alternate_rollout, candidates::ScanInput, Candidate, ScanReport, COMPACTION_VERSION,
    TITLE_VERSION,
};
use crate::history::discovery::identify_head;
use crate::history::{same_or_child, scan_summary_file, ScanSummary};
use std::collections::HashSet;
use std::path::Path;

/// Tier-1 gate (brief lock): a matching global signature means nothing
/// changed unless indexed summaries were produced by an older derivation.
pub(super) struct Tier1 {
    signature: String,
    title_version: Option<String>,
    compaction_version: Option<String>,
    codex_reindex: HashSet<String>,
}

/// Find stale titles directly, and use the old trigram index for affected
/// messages hidden behind a clean title. Retain the v14 import migration
/// when upgrading from an older release.
fn possible_codex_reindex(
    conn: &rusqlite::Connection,
    before_v14: bool,
) -> rusqlite::Result<HashSet<String>> {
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
    let mut terms =
        r##""INSTRUCTIONS>" OR "<environment_context>" OR "# AGENTS.md instructions""##.to_string();
    if before_v14 {
        terms.push_str(r#" OR "[external_agent_tool_" OR "<task-notification>""#);
    }
    let rows = stmt.query_map(rusqlite::params![terms, before_v14], |row| row.get(0))?;
    rows.collect()
}

pub(super) fn tier1_gate(db: &crate::db::Db, signature: String) -> Result<Option<Tier1>, String> {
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
        possible_codex_reindex(
            &conn,
            !matches!(title_version.as_deref(), Some("14" | "15")),
        )
        .map_err(|e| e.to_string())?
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
) -> Result<
    (
        std::collections::HashMap<String, IndexedFile>,
        HashSet<String>,
    ),
    String,
> {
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
                            || (indexed.engine == "codex"
                                && tier1.codex_reindex.contains(&indexed.session_id))
                    }
                    (previous, current) => previous != Some(current),
                };
                let stale_compaction = match tier1.compaction_version.as_deref() {
                    Some(COMPACTION_VERSION) => false,
                    Some("1") => indexed.engine == "codex",
                    _ => {
                        matches!(indexed.engine.as_str(), "pi" | "omp" | "codex")
                            || (indexed.engine == "claude"
                                && !indexed.accepted_signature.is_empty())
                    }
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
    if cand.engine == "claude" {
        crate::history::claude_sessions::title_signature(&cand.path)
    } else {
        String::new()
    }
}

fn prepare_candidate(
    cand: &Candidate,
    sig: (i64, i64),
    stat_keys: &std::collections::HashMap<String, IndexedFile>,
    stale_paths: &HashSet<String>,
    input: &ScanInput,
) -> Result<Option<PreparedUpsert>, String> {
    let ScanInput {
        workspaces,
        pi_aliases,
        accepted,
        ..
    } = input;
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

pub(super) fn refresh(
    db: &crate::db::Db,
    input: &ScanInput,
    tier1: &Tier1,
    on_progress: &impl Fn(crate::event_sink::ScanProgress),
) -> Result<ScanReport, String> {
    let (stat_keys, stale_paths) = prefetch_stat_keys(db, tier1)?;

    // Phase A (lock-free): parse changed files, collect rows to upsert.
    let total = input.candidates.len();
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
    for (index, (cand, sig)) in input.candidates.iter().zip(&input.stats).enumerate() {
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
        match prepare_candidate(cand, *sig, &stat_keys, &stale_paths, input) {
            Ok(Some(row)) => {
                if let Some(error) = &row.summary.native_title_error {
                    native_titles_complete = false;
                    eprintln!(
                        "[scanner] {} title metadata failed; message summary retained: {error}",
                        cand.engine
                    );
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
        tier1,
        retitle_complete && native_titles_complete,
        retitle_complete,
    )?;
    Ok(ScanReport {
        scanned: total,
        reparsed,
        reused,
    })
}

/// Phase B (one lock, one transaction): upsert every prepared row, then
/// record the global scan markers only when every stale title was rebuilt.
fn upsert_rows(
    db: &crate::db::Db,
    rows: &[PreparedUpsert],
    tier1: &Tier1,
    advance_signature: bool,
    advance_title_version: bool,
) -> Result<(), String> {
    let mut conn = db.0.lock();
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    for row in rows {
        if row.engine == "opencode" {
            tx.execute(
                "DELETE FROM fts_state WHERE engine='opencode' AND session_id=?1 AND EXISTS (
                    SELECT 1 FROM sessions WHERE engine='opencode' AND session_id=?1 AND file_path<>?2)",
                rusqlite::params![row.session_id,row.path_str],
            ).map_err(|e|e.to_string())?;
        }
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
        if row.engine == "codex" && tier1.codex_reindex.contains(&row.session_id) {
            // The source stat didn't change. Let the regular indexer replace
            // old message roles and remove superseded seqs after this commit.
            tx.execute(
                "DELETE FROM fts_state WHERE engine='codex' AND session_id=?1",
                [&row.session_id],
            )
            .map_err(|e| e.to_string())?;
        }
    }
    if advance_signature {
        tx.execute(
            "INSERT INTO meta(key, value) VALUES('stat_signature', ?1)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            rusqlite::params![tier1.signature],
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
        if tier1.compaction_version.as_deref() != Some(COMPACTION_VERSION) {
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
