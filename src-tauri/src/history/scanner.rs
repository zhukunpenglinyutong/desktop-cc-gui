//! Coordinate history scanning, pruning and notifications under the same deletion lock.

mod candidates;
mod index;
mod pruning;

pub(super) use pruning::alternate_rollout;
use pruning::{prune_missing_file_sessions, prune_stale_sessions};
use serde::Serialize;
use std::path::PathBuf;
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

/// `on_progress` fires throttled during the parse loop and once with
/// `finished: true` when a scan that emitted any progress completes.
fn scan_inner(
    db: &crate::db::Db,
    on_changed: impl Fn(),
    on_progress: impl Fn(crate::event_sink::ScanProgress),
    _guard: &parking_lot::MutexGuard<'_, ()>,
) -> Result<ScanReport, String> {
    let (mut input, signature) = candidates::preflight(db)?;
    let candidates = &input.candidates;
    let total = candidates.len();
    let Some(tier1) = index::tier1_gate(db, signature)? else {
        // An unchanged signature only says no candidate moved. A row whose
        // file vanished before this build ever indexed it (older versions
        // never reclaimed one) is invisible to the signature, so the file GC
        // runs here too; rows still in the candidate set cost no I/O.
        let missing = prune_missing_file_sessions(db, candidates)?;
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

    candidates::refine_opencode_stats(candidates, &mut input.stats);
    let report = index::refresh(db, &input, &tier1, &on_progress)?;
    prune_missing_file_sessions(db, candidates)?;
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

    Ok(report)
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
pub(super) mod tests;
