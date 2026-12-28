//! Keep Codex's persisted tool-result images below the provider request limit.
//!
//! Codex records every `view_image` result as a base64 data URL and resumes a
//! thread by replaying that rollout. Its context accounting charges a fixed
//! 7 KB per resized image, so a long image-edit session can contain tens of
//! megabytes while the context meter still looks healthy. Providers with a
//! request-body cap (DeepSeek's `/responses` is one) then reject the entire
//! turn with HTTP 413 before Codex compacts.
//!
//! Before a Codex thread is resumed, replayable images (tool results and user
//! attachments after the last compaction) are re-encoded as bounded JPEGs. The
//! newest images stay byte-for-byte intact so an active edit still sees its
//! source; older screenshots remain visible in history but no longer consume
//! the whole request budget.
//!
//! Image rewrites happen in place. Every changed JSON line is padded with spaces to
//! its original byte length, because Codex's paginated thread history indexes
//! the rollout by byte offset and keeps the file open while a thread is loaded.
//! Replaced originals are saved to a sidecar before the source is touched.
//! A separate write-ahead journal protects each batch against torn writes.
//! A leaf fork can instead use a private replay prefix (see `fork`), leaving
//! the original pictures in the parent and redirecting just the child link.

mod backup;
mod compression;
mod lexer;
mod replay;
mod rewrite;
mod stream;

pub(super) use backup::original_backup_files;
use replay::{
    codex_home_for_rollout, replay_segments, scan_replay_segments, session_meta_id,
    shared_history_ends,
};
use rewrite::rewrite_pass_window;
mod fork;
mod journal;
pub(crate) use journal::read_guard;

/// Run only after single-instance admission. Unresolved logs are retained;
/// reads and sends also check their own source and refuse unsafe recovery.
pub(crate) fn recover_interrupted_writes() {
    if let Err(error) = journal::recover_home(&crate::engine::codex_home(), None) {
        eprintln!("[codex-image-budget] startup recovery failed: {error}");
    }
}

use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::SystemTime;

// Leave headroom for prompt text, tool metadata and JSON framing inside a
// provider's request-body limit; 20 MiB of image payload alone can still 413.
const MAX_REQUEST_IMAGE_CHARS: usize = 16 * 1024 * 1024;
const RETAINED_IMAGE_CHARS: usize = 8 * 1024 * 1024;
const RETAINED_IMAGE_COUNT: usize = 6;
const STALE_MAX_EDGE: u32 = 896;
const STALE_JPEG_QUALITY: u8 = 80;
const STALE_JPEG_TARGET_BYTES: usize = 256 * 1024;
const SMALL_JPEG_RECOMPRESS_FLOOR: usize = 128 * 1024;
const LARGE_LINE_THRESHOLD: usize = 256 * 1024;
const STREAM_CHUNK_BYTES: usize = 64 * 1024;
const SMALL_STRING_CAP: usize = 256;
const STRING_PREFIX_CAP: usize = 64;
const SCAN_CACHE_LIMIT: usize = 256;
const MAX_PENDING_REWRITE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
struct ScanStamp {
    len: u64,
    modified: Option<SystemTime>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ScanCacheEntry {
    stamp: ScanStamp,
    reserved_chars: usize,
}

static SCANNED: LazyLock<Mutex<HashMap<std::path::PathBuf, ScanCacheEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn scan_stamp(metadata: &std::fs::Metadata) -> ScanStamp {
    ScanStamp {
        len: metadata.len(),
        modified: metadata.modified().ok(),
    }
}

fn already_scanned(path: &Path, stamp: ScanStamp, reserved_chars: usize) -> bool {
    SCANNED
        .lock()
        .ok()
        .and_then(|scanned| scanned.get(path).copied())
        == Some(ScanCacheEntry {
            stamp,
            reserved_chars,
        })
}

fn remember_scan(path: &Path, metadata: &std::fs::Metadata, reserved_chars: usize) {
    if let Ok(mut scanned) = SCANNED.lock() {
        if scanned.len() >= SCAN_CACHE_LIMIT && !scanned.contains_key(path) {
            scanned.clear();
        }
        scanned.insert(
            path.to_path_buf(),
            ScanCacheEntry {
                stamp: scan_stamp(metadata),
                reserved_chars,
            },
        );
    }
}

#[derive(Clone, Copy)]
struct ImageBudget {
    max_chars: usize,
    retained_chars: usize,
    retained_count: usize,
    max_edge: u32,
    quality: u8,
}

const DEFAULT_BUDGET: ImageBudget = ImageBudget {
    max_chars: MAX_REQUEST_IMAGE_CHARS,
    retained_chars: RETAINED_IMAGE_CHARS,
    retained_count: RETAINED_IMAGE_COUNT,
    max_edge: STALE_MAX_EDGE,
    quality: STALE_JPEG_QUALITY,
};

/// Compression is optional. Recovery is mandatory: never resume a rollout
/// whose interrupted patch could cause the CLI to silently skip a message.
pub(crate) async fn limit_rollout(
    home: &Path,
    session_id: Option<&str>,
    reserved_chars: usize,
) -> Result<(), String> {
    let Some(session_id) = session_id.filter(|id| !id.trim().is_empty()) else {
        return Ok(());
    };
    let home = home.to_path_buf();
    let session_id = session_id.to_string();
    tauri::async_runtime::spawn_blocking(move || {
        limit_rollout_blocking(&home, Some(&session_id), reserved_chars)
    })
    .await
    .map_err(|error| {
        eprintln!("[codex-image-budget] background task failed: {error}");
        journal::RECOVERY_FAILED.to_string()
    })?
}

fn limit_rollout_blocking(
    home: &Path,
    session_id: Option<&str>,
    reserved_chars: usize,
) -> Result<(), String> {
    if let Err(error) = try_limit_rollout(home, session_id, reserved_chars) {
        if error == journal::RECOVERY_FAILED {
            return Err(error);
        }
        eprintln!("[codex-image-budget] skipped: {error}");
    }
    Ok(())
}

fn try_limit_rollout(
    home: &Path,
    session_id: Option<&str>,
    reserved_chars: usize,
) -> Result<(), String> {
    let Some(session_id) = session_id.filter(|id| !id.trim().is_empty()) else {
        return Ok(());
    };
    let Some(path) = crate::engine::codex_usage::rollout_path_for_rewrite(home, session_id) else {
        // A busy or ambiguous native index must skip compression, but it
        // must not bypass a pending rollback for this thread. Only a log
        // tied to the exact file identity can authorize recovery.
        return journal::recover_home(home, Some(session_id)).map_err(|error| {
            eprintln!("[codex-image-budget] recovery check failed: {error}");
            journal::RECOVERY_FAILED.to_string()
        });
    };
    drop(read_guard(&path)?);
    let before = std::fs::metadata(&path)
        .ok()
        .map(|metadata| scan_stamp(&metadata));
    if before.is_some_and(|stamp| already_scanned(&path, stamp, reserved_chars)) {
        return Ok(());
    }
    shrink_selected(
        home,
        &path,
        Some(session_id),
        DEFAULT_BUDGET,
        reserved_chars,
    )?;
    if let Ok(metadata) = std::fs::metadata(&path) {
        remember_scan(&path, &metadata, reserved_chars);
    }
    Ok(())
}

pub(crate) fn current_attachment_chars(images: &[String], workspace: &Path) -> usize {
    images
        .iter()
        .filter_map(|raw| crate::engine::images::load_image(raw, workspace).ok())
        .map(|(mime, base64)| "data:".len() + mime.len() + ";base64,".len() + base64.len())
        .sum()
}

fn visit_image_urls(value: &mut Value, visit: &mut impl FnMut(&mut String)) -> usize {
    match value {
        Value::Array(items) => items
            .iter_mut()
            .map(|item| visit_image_urls(item, visit))
            .sum(),
        Value::Object(map) => {
            if map.get("type").and_then(Value::as_str) == Some("input_image") {
                if let Some(Value::String(url)) = map.get_mut("image_url") {
                    if url.starts_with("data:") {
                        visit(url);
                        return 1;
                    }
                    return 0;
                }
            }
            map.values_mut()
                .map(|item| visit_image_urls(item, visit))
                .sum()
        }
        _ => 0,
    }
}

struct RolloutScan {
    snapshot_len: u64,
    writable: bool,
    /// Count images even in shared lines so global newest-image positions stay stable.
    active_offsets: HashMap<u64, usize>,
    shared_end: u64,
    sizes: Vec<usize>,
}

const CONTEXTUAL_PREFIXES: &[&str] = &[
    "<environment_context>",
    "<user_instructions>",
    "<permissions instructions>",
    "<model_switch>",
    "<managed_developer_instructions>",
    "<persistent_mode>",
    "<apps_instructions>",
    "<collaboration_mode>",
    "<multi_agent_role>",
    "<environments_instructions>",
    "<git_attribution>",
    "<plugins_instructions>",
    "<realtime_conversation>",
    "<skills_instructions>",
    "<tools>",
    "<personality_spec>",
    "<token_budget>",
    "<context_window>",
    "<context_window_guidance>",
    "<rollout_budget>",
];

#[derive(Clone, Debug)]
struct ImageSpan {
    start: u64,
    end: u64,
    chars: usize,
}

#[derive(Debug, Default)]
struct StreamedLineInfo {
    owner: Option<String>,
    rollback_turns: Option<usize>,
    user_turn: bool,
    compaction: bool,
    images: Vec<ImageSpan>,
}

enum ClassifiedLine {
    Small(Vec<u8>),
    Large { body_len: u64, total_len: u64 },
}

#[cfg(test)]
fn scan_rollout(path: &Path) -> Result<RolloutScan, String> {
    let owner = session_meta_id(path);
    let segments = vec![ReplaySegment {
        path: path.to_path_buf(),
        limit: None,
    }];
    scan_replay_segments(&segments, owner.as_deref()).map(|mut scans| scans.remove(0))
}

#[derive(Clone)]
struct ReplaySegment {
    path: PathBuf,
    limit: Option<u64>,
}

fn retained_images(sizes: &[usize], budget: ImageBudget) -> usize {
    let mut count = 0;
    let mut bytes: usize = 0;
    for size in sizes.iter().rev() {
        if count >= budget.retained_count {
            break;
        }
        // Keep at least the current image and one predecessor for edit
        // comparisons, even when a single screenshot is unusually large.
        if count > 1 && bytes.saturating_add(*size) > budget.retained_chars {
            break;
        }
        bytes = bytes.saturating_add(*size);
        count += 1;
    }
    count
}

struct RewriteOutcome {
    compressed: usize,
    backup_path: Option<PathBuf>,
}

#[cfg(test)]
fn rewrite_pass_with_limit(
    path: &Path,
    scan: &RolloutScan,
    budget: ImageBudget,
    pending_limit: usize,
) -> Result<Option<RewriteOutcome>, String> {
    let before_chars = scan.sizes.iter().copied().sum::<usize>();
    if before_chars <= budget.max_chars || scan.sizes.len() <= 1 {
        return Ok(None);
    }
    let retained = retained_images(&scan.sizes, budget);
    let compress_before = scan.sizes.len().saturating_sub(retained);
    if compress_before == 0 {
        return Ok(None);
    }
    let target_savings = before_chars.saturating_sub(budget.max_chars);
    let mut saved_chars = 0usize;
    rewrite_pass_window(
        path,
        scan,
        budget,
        pending_limit,
        0,
        compress_before,
        &mut saved_chars,
        target_savings,
        STALE_JPEG_TARGET_BYTES,
        true,
    )
}

fn validate_rewrite_target(path: &Path) -> Result<(), String> {
    for ancestor in path.ancestors().filter(|path| !path.as_os_str().is_empty()) {
        let metadata = std::fs::symlink_metadata(ancestor).map_err(|error| {
            format!("inspect Codex rollout path {}: {error}", ancestor.display())
        })?;
        if metadata.file_type().is_symlink() {
            return Err(format!(
                "Codex rollout path must not be a symlink: {}",
                ancestor.display()
            ));
        }
        if ancestor == path {
            if !metadata.is_file() {
                return Err(format!(
                    "Codex rollout is not a regular file: {}",
                    path.display()
                ));
            }
            if metadata.permissions().readonly() {
                return Err(format!("Codex rollout is read-only: {}", path.display()));
            }
        } else if !metadata.is_dir() {
            return Err(format!(
                "Codex rollout parent is not a directory: {}",
                ancestor.display()
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
fn scan_total(scan: &RolloutScan) -> usize {
    scan.sizes.iter().copied().sum()
}

#[cfg(test)]
fn shrink_file(path: &Path, budget: ImageBudget) -> Result<(), String> {
    let home = codex_home_for_rollout(path)
        .or_else(|| path.parent().map(Path::to_path_buf))
        .unwrap_or_default();
    shrink_rollout(&home, path, budget, 0)
}

#[cfg(test)]
fn shrink_rollout(
    home: &Path,
    selected: &Path,
    budget: ImageBudget,
    reserved_chars: usize,
) -> Result<(), String> {
    shrink_selected(
        home,
        selected,
        session_meta_id(selected).as_deref(),
        budget,
        reserved_chars,
    )
}

/// Validate the selected owner again immediately before preparing writes.
/// Shared bytes may also belong to an older version of this thread.
fn protect_shared_prefixes(
    home: &Path,
    selected: &Path,
    current_owner: Option<&str>,
    segments: &[ReplaySegment],
    scans: &mut [RolloutScan],
) -> Result<(), String> {
    let shared = match current_owner {
        Some(owner) => {
            let shared = shared_history_ends(home, owner)?;
            if crate::engine::codex_usage::rollout_path_for_rewrite(home, owner).as_deref()
                != Some(selected)
                || !scans.last().is_some_and(|scan| scan.writable)
            {
                return Err("Codex rollout selection changed".into());
            }
            shared
        }
        None => HashMap::new(),
    };
    for (segment, scan) in segments.iter().zip(scans) {
        if scan.writable {
            validate_rewrite_target(&segment.path)?;
            if let Some(owner) = current_owner {
                let id = crate::engine::codex_usage::rollout_id_from_path(&segment.path, owner)
                    .ok_or("unverified rollout version")?;
                scan.shared_end = shared.get(&id).copied().unwrap_or(0);
            }
        }
    }

    Ok(())
}

fn protected_image_count(scans: &[RolloutScan]) -> usize {
    let mut protected = 0;
    for scan in scans {
        let frozen = if scan.writable {
            scan.active_offsets
                .iter()
                .filter(|(offset, _)| **offset < scan.shared_end)
                .map(|(_, n)| *n)
                .sum()
        } else {
            scan.sizes.len()
        };
        protected += frozen;
        if frozen < scan.sizes.len() {
            break;
        }
    }

    protected
}

fn choose_image_target(
    sizes: &[usize],
    budget: ImageBudget,
    protected: usize,
    compress_before: usize,
    target_savings: usize,
) -> usize {
    let preferred = sizes.len() - retained_images(sizes, budget);
    let desired = if preferred > protected
        && sizes[preferred..].iter().sum::<usize>() < budget.max_chars / 2
    {
        preferred
    } else {
        compress_before
    };

    image_target(sizes, protected, desired, target_savings)
}

fn shrink_selected(
    home: &Path,
    selected: &Path,
    current_owner: Option<&str>,
    budget: ImageBudget,
    reserved_chars: usize,
) -> Result<(), String> {
    let budget = ImageBudget {
        max_chars: budget.max_chars.saturating_sub(reserved_chars),
        ..budget
    };
    if reserved_chars > 0 {
        eprintln!(
            "[codex-image-budget] reserving {:.1} MiB for this turn's attachments",
            reserved_chars as f64 / (1024.0 * 1024.0),
        );
    }
    let segments = replay_segments(home, selected)?;
    let mut scans = scan_replay_segments(&segments, current_owner)?;
    let sizes: Vec<_> = scans.iter().flat_map(|s| s.sizes.iter().copied()).collect();
    let before_chars = sizes.iter().sum::<usize>();
    let minimum = budget.retained_count.clamp(1, 2);
    // The common case, including a changed text-only thread, must not read
    // every other conversation in this home.
    if before_chars <= budget.max_chars || sizes.len() <= minimum {
        return Ok(());
    }

    protect_shared_prefixes(home, selected, current_owner, &segments, &mut scans)?;
    let target_savings = before_chars - budget.max_chars;
    let mut saved_chars = 0;
    let mut compressed = 0;
    let mut image_start = 0;
    let compress_before = sizes.len() - minimum;

    let target_bytes = choose_image_target(
        &sizes,
        budget,
        protected_image_count(&scans),
        compress_before,
        target_savings,
    );
    for (segment, scan) in segments.iter().zip(&scans) {
        if scan.writable && image_start < compress_before && saved_chars < target_savings {
            if let Some(outcome) = rewrite_pass_window(
                &segment.path,
                scan,
                budget,
                MAX_PENDING_REWRITE_BYTES,
                image_start,
                compress_before,
                &mut saved_chars,
                target_savings,
                target_bytes,
                true,
            )? {
                compressed += outcome.compressed;
                if let Some(backup) = outcome.backup_path {
                    eprintln!(
                        "[codex-image-budget] saved {} originals to {}",
                        outcome.compressed,
                        backup.display()
                    );
                }
            }
        }
        image_start += scan.sizes.len();
    }
    if saved_chars < target_savings {
        if let Some(owner) = current_owner {
            let (saved, changed) = fork::shrink_inherited(
                home,
                owner,
                &segments,
                &scans,
                budget,
                compress_before,
                target_savings - saved_chars,
            )?;
            saved_chars += saved;
            compressed += changed;
        }
    }
    let after_chars = before_chars.saturating_sub(saved_chars);
    eprintln!(
        "[codex-image-budget] {} images, {:.1} MiB -> {:.1} MiB ({} downscaled; {} bytes over budget)",
        sizes.len(), before_chars as f64 / (1024.0 * 1024.0),
        after_chars as f64 / (1024.0 * 1024.0), compressed, after_chars.saturating_sub(budget.max_chars),
    );
    Ok(())
}

/// Distribute the remaining allowance over older, writable pictures only.
/// Convert base64 characters to binary bytes, leaving room for the URL prefix.
fn image_target(sizes: &[usize], start: usize, end: usize, savings: usize) -> usize {
    let Some(eligible) = sizes.get(start..end).filter(|s| !s.is_empty()) else {
        return STALE_JPEG_TARGET_BYTES;
    };
    let available = eligible.iter().sum::<usize>().saturating_sub(savings);
    // When even deleting all eligible pictures would be insufficient,
    // leave their detail intact for a possible private fork replay.
    if available == 0 {
        return STALE_JPEG_TARGET_BYTES;
    }
    let bytes = (available / eligible.len()).saturating_sub(24) / 4 * 3;
    bytes.clamp(8 * 1024, STALE_JPEG_TARGET_BYTES)
}

#[cfg(test)]
mod tests;
