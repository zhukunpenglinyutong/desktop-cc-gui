use super::INDEX_VERSION;
use crate::history::parse_ts_ms_str;
use rusqlite::OptionalExtension;
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

/// Stamp written when a session's file cannot be parsed. Bound to
/// INDEX_VERSION, so an index-format upgrade retries every failure once;
/// the stat check in PENDING_FROM retries sooner when the file changes.
fn failed_version() -> String {
    format!("failed:{INDEX_VERSION}")
}

/// Sessions whose stored file stat disagrees with the index stamp (or that
/// were never indexed). Shared by the indexer loop and the `pending` count.
/// A failure stamp (?2) clears the session until its stat moves or
/// INDEX_VERSION bumps — otherwise deleted/moved transcript files would
/// re-fail every pass and stay pending forever.
const PENDING_FROM: &str = "
    FROM sessions s
    LEFT JOIN fts_state f ON f.engine = s.engine AND f.session_id = s.session_id
    WHERE f.version IS NULL
       OR (f.version NOT IN (?1, ?2) AND CASE
              WHEN f.version IN ('4', 'failed:4') THEN s.engine='codex'
              WHEN f.version IN ('3', 'failed:3') THEN s.engine='codex'
              WHEN f.version IN ('1', 'failed:1', '2', 'failed:2') THEN
                  s.engine IN ('pi', 'omp', 'codex')
                  OR (s.engine='claude' AND EXISTS (
                      SELECT 1 FROM accepted_internal_frames a
                      WHERE a.engine=s.engine AND a.session_id=s.session_id
                  ))
              ELSE 1 END)
       OR f.file_size != s.file_size
       OR f.file_mtime_ms != s.file_mtime_ms";

struct PendingSession {
    engine: String,
    session_id: String,
    file_path: String,
    file_size: i64,
    file_mtime_ms: i64,
    message_count: i64,
}

/// All sessions awaiting (re)indexing, in one snapshot.
fn pending_batch(db: &crate::db::Db) -> Result<Vec<PendingSession>, String> {
    let conn = db.read();
    let mut stmt = conn
        .prepare(&format!(
            "SELECT s.engine, s.session_id, s.file_path, s.file_size, s.file_mtime_ms, s.message_count
             {PENDING_FROM}"
        ))
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(rusqlite::params![INDEX_VERSION, failed_version()], |r| {
            Ok(PendingSession {
                engine: r.get(0)?,
                session_id: r.get(1)?,
                file_path: r.get(2)?,
                file_size: r.get(3)?,
                file_mtime_ms: r.get(4)?,
                message_count: r.get(5)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

pub(super) fn pending_count(db: &crate::db::Db) -> Result<i64, String> {
    let conn = db.read();
    conn.query_row(
        &format!("SELECT COUNT(*) {PENDING_FROM}"),
        rusqlite::params![INDEX_VERSION, failed_version()],
        |r| r.get(0),
    )
    .map_err(|e| e.to_string())
}

/// Write the fts_state row shared by the success and failure paths.
fn upsert_stamp(
    conn: &rusqlite::Connection,
    row: &PendingSession,
    version: &str,
) -> Result<(), String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    conn.execute(
        "INSERT INTO fts_state(engine, session_id, file_size, file_mtime_ms, version, indexed_at)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(engine, session_id) DO UPDATE SET
            file_size=excluded.file_size,
            file_mtime_ms=excluded.file_mtime_ms,
            version=excluded.version,
            indexed_at=excluded.indexed_at",
        rusqlite::params![
            row.engine,
            row.session_id,
            row.file_size,
            row.file_mtime_ms,
            version,
            now
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Sessions-row stat, re-checked under SCAN_LOCK before any stamp: a file
/// rewritten mid-parse must not be stamped at the new stat.
fn stat_unchanged(conn: &rusqlite::Connection, row: &PendingSession) -> Result<bool, String> {
    let current: Option<(i64, i64, String)> = conn
        .query_row(
            "SELECT file_size, file_mtime_ms, file_path FROM sessions WHERE engine=?1 AND session_id=?2",
            rusqlite::params![row.engine, row.session_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    Ok(current.is_some_and(|(size, mtime, path)| {
        size == row.file_size && mtime == row.file_mtime_ms && path == row.file_path
    }))
}

/// Mark an unparseable session as attempted at its current stat. Previously
/// indexed messages stay (last-good content remains searchable); the stat
/// and version checks in PENDING_FROM re-pend the session when the file
/// changes or INDEX_VERSION bumps. Same SCAN_LOCK + stat re-check as the
/// success path.
fn stamp_failure(db: &crate::db::Db, row: &PendingSession) -> Result<(), String> {
    let _scan_guard = crate::history::scanner::SCAN_LOCK.lock();
    let conn = db.0.lock();
    if stat_unchanged(&conn, row)? {
        upsert_stamp(&conn, row, &failed_version())?;
    }
    Ok(())
}

/// (Re)index one session. Returns true when the index now reflects the
/// file. A lost stat race leaves the session pending for the next pass; a
/// parse failure is failure-stamped so a permanently unparseable file
/// (e.g. deleted transcript) neither retries nor counts as pending until
/// its stat moves.
fn index_one(db: &crate::db::Db, row: &PendingSession) -> Result<bool, String> {
    // Until the scanner can identify this rollout, a damaged header could
    // parse as an empty session and erase the last good index. Its real
    // mtime will requeue the session as soon as a scan succeeds.
    if row.engine == "codex" && row.file_mtime_ms == -1 {
        stamp_failure(db, row)?;
        return Ok(false);
    }
    // Index the same text the reader shows: parse with this session's accepted
    // internal frames, so hidden frames stay out of the index (an empty set
    // would re-reveal every frame the capture validator hid). The signature
    // rides along so `write_index` can prove, while holding the write lock,
    // that no identity was recorded after this read.
    let (accepted_frames, accepted_signature) =
        db.accepted_internal_frames(&row.engine, &row.session_id)?;
    // `message_count` is the scan's count, possibly written by an older
    // release. A count of zero must not veto a newly searchable compaction
    // summary (#1618). Other engines keep the cheap empty-session guard.
    let parse_file = row.message_count > 0 || matches!(row.engine.as_str(), "pi" | "omp" | "codex");
    let parsed = if parse_file {
        match crate::history::extract::parse_for_index(
            &row.engine,
            Path::new(&row.file_path),
            &accepted_frames,
        ) {
            Ok(parsed) => parsed,
            Err(error) => {
                eprintln!(
                    "[search] parse {} failed (stamped, retried on change): {error}",
                    row.file_path
                );
                stamp_failure(db, row)?;
                return Ok(false);
            }
        }
    } else {
        crate::history::ParsedSession { messages: vec![] }
    };

    write_index(db, row, &parsed, &accepted_signature)
}

/// Publish one parsed session. The identity-set re-check runs under the same
/// db lock as the record path: a frame recorded while this file was parsed
/// must not be published as visible text, and the stamp must not mark that
/// stale content as current. A changed set returns `false` without writing,
/// leaving the session pending; `spawn_index` re-drains after a raced request.
fn write_index(
    db: &crate::db::Db,
    row: &PendingSession,
    parsed: &crate::history::ParsedSession,
    accepted_signature: &str,
) -> Result<bool, String> {
    // Deletion paths hold SCAN_LOCK, so under it the sessions row cannot
    // vanish mid-write; the stat re-check keeps a file rewritten mid-parse
    // from being stamped as indexed at the new stat.
    let _scan_guard = crate::history::scanner::SCAN_LOCK.lock();
    let mut conn = db.0.lock();
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    if !stat_unchanged(&tx, row)? {
        return Ok(false);
    }
    let (_, current_signature) =
        crate::db::accepted_internal_frames_from(&tx, &row.engine, &row.session_id)?;
    if current_signature != accepted_signature {
        return Ok(false);
    }
    // Replace-then-insert made every turn rebuild the whole session's FTS
    // index (41 s for a 10k-message transcript). Transcripts are append-mostly,
    // so update only rows whose text/role/timestamp actually changed: the
    // upsert's WHERE suppresses the UPDATE trigger (and its FTS re-tokenize)
    // for identical rows. Deletes are limited to seqs that disappeared.
    let existing: Vec<i64> = {
        let mut stmt = tx
            .prepare("SELECT seq FROM session_messages WHERE engine=?1 AND session_id=?2")
            .map_err(|e| e.to_string())?;
        let seqs = stmt
            .query_map(rusqlite::params![row.engine, row.session_id], |r| r.get(0))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        seqs
    };
    let mut incoming = HashSet::with_capacity(parsed.messages.len());
    {
        let mut stmt = tx
            .prepare(
                "INSERT INTO session_messages(engine, session_id, seq, role, text, ts_ms)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(engine, session_id, seq) DO UPDATE SET
                    role=excluded.role,
                    text=excluded.text,
                    ts_ms=excluded.ts_ms
                 WHERE session_messages.role IS NOT excluded.role
                    OR session_messages.text IS NOT excluded.text
                    OR session_messages.ts_ms IS NOT excluded.ts_ms",
            )
            .map_err(|e| e.to_string())?;
        for message in &parsed.messages {
            if message.text.trim().is_empty() {
                continue;
            }
            incoming.insert(message.seq);
            let ts_ms = message.ts.as_deref().and_then(parse_ts_ms_str);
            stmt.execute(rusqlite::params![
                row.engine,
                row.session_id,
                message.seq,
                message.role,
                message.text,
                ts_ms,
            ])
            .map_err(|e| e.to_string())?;
        }
    }
    {
        let mut stmt = tx
            .prepare(
                "DELETE FROM session_messages
                 WHERE engine=?1 AND session_id=?2 AND seq=?3",
            )
            .map_err(|e| e.to_string())?;
        for seq in existing {
            if !incoming.contains(&seq) {
                stmt.execute(rusqlite::params![row.engine, row.session_id, seq])
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    upsert_stamp(&tx, row, INDEX_VERSION)?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(true)
}

/// Drain every pending session in one up-front snapshot: sessions
/// discovered mid-pass wait for the next pass (spawn_index follows every
/// scan), and each snapshot row is attempted exactly once — a corrupt file
/// can never clog a refetch loop's head batch and stall the whole pass.
/// Each session's parse is lock-free and its write transaction its own
/// short db-lock+SCAN_LOCK section, so a big first-time index never
/// starves ⌘L searches or scans.
pub fn index_pending(db: &crate::db::Db) -> Result<usize, String> {
    let mut indexed = 0usize;
    for row in pending_batch(db)? {
        // One bad session (e.g. FK race with workspace removal) must not
        // abort the pass for everyone behind it.
        match index_one(db, &row) {
            Ok(true) => indexed += 1,
            Ok(false) => {}
            Err(error) => eprintln!(
                "[search] indexing {}/{} failed: {error}",
                row.engine, row.session_id
            ),
        }
    }
    Ok(indexed)
}

/// Background index pass, collapse-safe like spawn_scan: a pass already in
/// flight makes the new call a no-op — but it must not lose the request. A
/// pass takes its pending snapshot up front, and work created after that
/// snapshot (a recorded frame deleting an fts stamp) would otherwise wait for
/// the next unrelated scan; a raced request therefore asks the running pass to
/// drain once more before it exits.
pub fn spawn_index(db: Arc<crate::db::Db>) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static INDEX_RUNNING: AtomicBool = AtomicBool::new(false);
    static INDEX_RERUN: AtomicBool = AtomicBool::new(false);
    if INDEX_RUNNING
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        INDEX_RERUN.store(true, Ordering::SeqCst);
        return;
    }
    tauri::async_runtime::spawn_blocking(move || {
        struct ResetOnDrop;
        impl Drop for ResetOnDrop {
            fn drop(&mut self) {
                INDEX_RUNNING.store(false, Ordering::SeqCst);
            }
        }
        let _guard = ResetOnDrop;
        loop {
            // Reset before draining: a request landing during this drain sets
            // the flag and is caught by the check below.
            INDEX_RERUN.store(false, Ordering::SeqCst);
            if let Err(error) = index_pending(&db) {
                eprintln!("[search] index pass failed: {error}");
            }
            if INDEX_RERUN.swap(false, Ordering::SeqCst) {
                continue;
            }
            // Release the slot, then re-check so a request that observed
            // RUNNING=true and could not start a pass is never dropped: either
            // this loop reclaims the slot, or the requester's CAS wins and its
            // own pass drains the work.
            INDEX_RUNNING.store(false, Ordering::SeqCst);
            if !INDEX_RERUN.swap(false, Ordering::SeqCst) {
                if matches!(pending_count(&db), Ok(0)) {
                    let _ = db.wal_checkpoint_passive();
                }
                break;
            }
            if INDEX_RUNNING
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                break;
            }
        }
    });
}

#[cfg(test)]
mod tests;

#[test]
fn opencode_index_rejects_old_path_at_identical_stat() {
    let scratch = crate::history::fixtures::Scratch::new();
    let app = scratch.db();
    app.0.lock().execute("INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms) VALUES('opencode','ses_x','/ws','old',5,6)",[]).unwrap();
    let pending = pending_batch(&app).unwrap().pop().unwrap();
    app.0
        .lock()
        .execute("UPDATE sessions SET file_path='new'", [])
        .unwrap();
    assert!(!stat_unchanged(&app.read(), &pending).unwrap());
    stamp_failure(&app, &pending).unwrap();
    assert_eq!(pending_count(&app).unwrap(), 1);
}
