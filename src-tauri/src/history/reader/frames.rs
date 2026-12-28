use super::*;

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
pub(super) const MAX_RECORDED_SESSION_ID_LEN: usize = 128;

/// Normalize and bound the scope one recorded identity is stored under: the
/// engine must be one this app runs, and the session id must be short enough
/// to be a native id. Without both, a caller could turn the table into
/// arbitrary unbounded storage that slows every later scan.
pub(super) fn recordable_frame_scope(
    engine: &str,
    session_id: &str,
) -> Result<(String, String), String> {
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
    record_accepted_internal_frames(state, engine, session_id, vec![frame], workspace_path).await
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
            crate::history::recordable_internal_frame_hash(frame).ok_or_else(|| {
                "frame is not one complete internal frame with a JSON payload".to_string()
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let db = Arc::clone(&state.db);
    let sink = Arc::clone(&state.sink);
    let stale_summary = tauri::async_runtime::spawn_blocking(move || {
        store_frame_hashes(&db, &engine, &session_id, frame_hashes, &workspace_path)
    })
    .await
    .map_err(|error| error.to_string())??;
    if stale_summary {
        // This session's stored summary still hides only the previously
        // recorded frames; rebuild it from the enlarged identity set.
        crate::history::scanner::spawn_scan(Arc::clone(&state.db), Arc::clone(&sink));
    }
    Ok(())
}

/// Insert one validated batch atomically and report whether a summary is stale.
fn store_frame_hashes(
    db: &crate::db::Db,
    engine: &str,
    session_id: &str,
    frame_hashes: Vec<String>,
    workspace_path: &str,
) -> Result<bool, String> {
    let mut conn = db.0.lock();
    let tx = conn.transaction().map_err(|error| error.to_string())?;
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_and_index_invalidation_commit_or_roll_back_together() {
        let dir = std::env::temp_dir().join(format!("ccgui-frames-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = crate::db::Db::open_at(&dir.join("db.sqlite")).unwrap();
        db.0.lock().execute_batch(
            "INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms)
                 VALUES('omp','saved','/ws','fixture',0,0);
             INSERT INTO fts_state VALUES('omp','saved',0,0,'v1',0);
             CREATE TRIGGER block_fts_change BEFORE DELETE ON fts_state
                 BEGIN SELECT RAISE(ABORT, 'simulated index error'); END;",
        ).unwrap();
        let record = |id: &str| {
            store_frame_hashes(
                &db,
                "omp",
                id,
                vec!["a".repeat(64), "b".repeat(64), "a".repeat(64)],
                "/ws",
            )
        };
        let stamp_count = || {
            db.0.lock()
                .query_row("SELECT COUNT(*) FROM fts_state", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap()
        };
        assert!(record("saved")
            .unwrap_err()
            .contains("simulated index error"));
        assert!(db
            .accepted_internal_frames("omp", "saved")
            .unwrap()
            .0
            .is_empty());
        assert_eq!(stamp_count(), 1);
        db.0.lock()
            .execute("DROP TRIGGER block_fts_change", [])
            .unwrap();
        assert!(record("saved").unwrap());
        assert_eq!(
            db.accepted_internal_frames("omp", "saved").unwrap().0.len(),
            2
        );
        assert_eq!(stamp_count(), 0);
        assert!(
            !record("saved").unwrap(),
            "a duplicate batch must not rescan"
        );
        assert!(
            !record("unindexed").unwrap(),
            "an unknown session has no stale summary"
        );
        assert_eq!(
            db.accepted_internal_frames("omp", "unindexed")
                .unwrap()
                .0
                .len(),
            2
        );
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
