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
//! Rewrites happen in place. Every changed JSON line is padded with spaces to
//! its original byte length, because Codex's paginated thread history indexes
//! the rollout by byte offset and keeps the file open while a thread is loaded.
//! Replaced originals are saved to a sidecar before the source is touched.

use base64::Engine as _;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Cursor, Read, Seek, SeekFrom, Write};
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

/// Shrink the rollout for one Codex thread when its inline tool images exceed
/// the request budget. This is an optimization before a resume, never a
/// prerequisite: a rollout we cannot rewrite must still be sent, because the
/// provider may be fine with it and failing here would block the session.
pub(crate) async fn limit_rollout(home: &Path, session_id: Option<&str>, reserved_chars: usize) {
    let Some(session_id) = session_id.filter(|id| !id.trim().is_empty()) else {
        return;
    };
    let home = home.to_path_buf();
    let session_id = session_id.to_string();
    match tauri::async_runtime::spawn_blocking(move || {
        limit_rollout_blocking(&home, Some(&session_id), reserved_chars)
    })
    .await
    {
        Ok(()) => {}
        Err(error) => eprintln!("[codex-image-budget] background task failed: {error}"),
    }
}

/// Best-effort variant for callers already running inside a blocking worker.
pub(crate) fn limit_rollout_blocking(home: &Path, session_id: Option<&str>, reserved_chars: usize) {
    if let Err(error) = try_limit_rollout(home, session_id, reserved_chars) {
        eprintln!("[codex-image-budget] skipped: {error}");
    }
}

fn try_limit_rollout(
    home: &Path,
    session_id: Option<&str>,
    reserved_chars: usize,
) -> Result<(), String> {
    let Some(session_id) = session_id.filter(|id| !id.trim().is_empty()) else {
        return Ok(());
    };
    let Some(path) = crate::engine::codex_usage::rollout_path(home, session_id) else {
        return Ok(());
    };
    let before = std::fs::metadata(&path)
        .ok()
        .map(|metadata| scan_stamp(&metadata));
    if before.is_some_and(|stamp| already_scanned(&path, stamp, reserved_chars)) {
        return Ok(());
    }
    shrink_rollout(home, &path, DEFAULT_BUDGET, reserved_chars)?;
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

fn is_compaction(line: &Value) -> bool {
    line.get("type").and_then(Value::as_str) == Some("compacted")
        || line
            .get("payload")
            .and_then(|payload| payload.get("type"))
            .and_then(Value::as_str)
            == Some("compacted")
}

struct RolloutScan {
    snapshot_len: u64,
    writable: bool,
    active_offsets: HashSet<u64>,
    sizes: Vec<usize>,
}

struct ReplayLine {
    segment: usize,
    offset: u64,
    user_turn: bool,
    compaction: bool,
    image_sizes: Vec<usize>,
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

fn scan_replay_segments(
    segments: &[ReplaySegment],
    current_owner: Option<&str>,
) -> Result<Vec<RolloutScan>, String> {
    let mut lines = Vec::new();
    let mut segment_meta = Vec::new();
    for (index, segment) in segments.iter().enumerate() {
        let file = File::open(&segment.path)
            .map_err(|error| format!("open Codex rollout {}: {error}", segment.path.display()))?;
        let file_len = file
            .metadata()
            .map_err(|error| format!("stat Codex rollout {}: {error}", segment.path.display()))?
            .len();
        let len = segment.limit.unwrap_or(file_len).min(file_len);
        let mut reader = BufReader::new(
            file.try_clone()
                .map_err(|error| format!("clone Codex rollout reader: {error}"))?,
        );
        let mut owner = None;
        let mut offset = 0u64;
        let mut line = Vec::new();
        while offset < len {
            line.clear();
            let read = (&mut reader)
                .take(len - offset)
                .read_until(b'\n', &mut line)
                .map_err(|error| {
                    format!("read Codex rollout {}: {error}", segment.path.display())
                })?;
            if read == 0 {
                break;
            }
            let line_start = offset;
            offset = offset.saturating_add(read as u64);
            let Ok(text) = std::str::from_utf8(&line) else {
                continue;
            };
            let Ok(mut value) = serde_json::from_str::<Value>(text) else {
                continue;
            };
            if owner.is_none() {
                owner = line_owner(&value).map(str::to_string);
            }
            if line_rollback_turns(&value)
                .is_some_and(|turns| apply_turn_rollback(&mut lines, turns))
            {
                continue;
            }
            let user_turn = is_user_turn_boundary(&value);
            let compaction = is_compaction(&value);
            let mut image_sizes = Vec::new();
            visit_image_urls(&mut value, &mut |url| image_sizes.push(url.len()));
            lines.push(ReplayLine {
                segment: index,
                offset: line_start,
                user_turn,
                compaction,
                image_sizes,
            });
        }
        segment_meta.push((len, owner));
    }

    let active_start = lines.iter().rposition(|line| line.compaction).unwrap_or(0);
    let mut scans = segment_meta
        .into_iter()
        .enumerate()
        .map(|(index, (snapshot_len, owner))| {
            let writable = if index + 1 == segments.len() {
                current_owner.is_none() || owner.as_deref() == current_owner
            } else {
                current_owner.is_some() && owner.as_deref() == current_owner
            };
            RolloutScan {
                snapshot_len,
                writable,
                active_offsets: HashSet::new(),
                sizes: Vec::new(),
            }
        })
        .collect::<Vec<_>>();
    for line in lines.into_iter().skip(active_start) {
        if let Some(scan) = scans.get_mut(line.segment) {
            scan.active_offsets.insert(line.offset);
            scan.sizes.extend(line.image_sizes);
        }
    }
    Ok(scans)
}

fn apply_turn_rollback(lines: &mut Vec<ReplayLine>, num_turns: usize) -> bool {
    if num_turns == 0 {
        return false;
    }
    let positions = lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| line.user_turn.then_some(index))
        .collect::<Vec<_>>();
    let keep = positions.len().saturating_sub(num_turns);
    let cut = if keep == 0 {
        0
    } else {
        positions.get(keep).copied().unwrap_or(lines.len())
    };
    lines.truncate(cut);
    true
}

fn line_rollback_turns(value: &Value) -> Option<usize> {
    if value.get("type").and_then(Value::as_str) != Some("event_msg")
        || value.pointer("/payload/type").and_then(Value::as_str) != Some("thread_rolled_back")
    {
        return None;
    }
    value
        .pointer("/payload/num_turns")
        .and_then(Value::as_u64)
        .map(|turns| usize::try_from(turns).unwrap_or(usize::MAX))
}

fn line_owner(value: &Value) -> Option<&str> {
    if value.get("type").and_then(Value::as_str) != Some("session_meta") {
        return None;
    }
    value.pointer("/payload/id").and_then(Value::as_str)
}

fn session_meta_id(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    reader.read_until(b'\n', &mut line).ok()?;
    let value = serde_json::from_slice::<Value>(&line).ok()?;
    line_owner(&value).map(str::to_string)
}

fn is_user_turn_boundary(value: &Value) -> bool {
    if value.get("type").and_then(Value::as_str) != Some("response_item")
        || value.pointer("/payload/type").and_then(Value::as_str) != Some("message")
        || value.pointer("/payload/role").and_then(Value::as_str) != Some("user")
    {
        return false;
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
    let content = value
        .pointer("/payload/content")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    !content.iter().any(|item| {
        let text = item
            .get("text")
            .or_else(|| item.get("input_text"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim_start();
        CONTEXTUAL_PREFIXES.iter().any(|prefix| {
            text.get(..prefix.len())
                .is_some_and(|candidate| candidate.eq_ignore_ascii_case(prefix))
        })
    })
}

#[derive(Clone)]
struct ReplaySegment {
    path: PathBuf,
    limit: Option<u64>,
}

/// Codex's revert keeps the thread id but creates a new rollout whose
/// `history_base` points at the immutable prefix it replays. Walk that chain so
/// the compressor sees exactly the history the resumed thread will send.
fn replay_segments(home: &Path, selected: &Path) -> Vec<ReplaySegment> {
    let mut chain = Vec::new();
    let mut current = selected.to_path_buf();
    let mut limit = None;
    let mut seen = HashSet::new();
    loop {
        chain.push(ReplaySegment {
            path: current.clone(),
            limit,
        });
        if !seen.insert(current.clone()) {
            break;
        }
        let Some((base_id, end_byte_offset)) = history_base(&current) else {
            break;
        };
        let Some(base) = find_rollout_by_id(home, &base_id) else {
            break;
        };
        current = base;
        limit = Some(end_byte_offset);
    }
    chain.reverse();
    chain
}

fn history_base(path: &Path) -> Option<(String, u64)> {
    let file = File::open(path).ok()?;
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    reader.read_until(b'\n', &mut line).ok()?;
    let value = serde_json::from_slice::<Value>(&line).ok()?;
    let base = value.pointer("/payload/history_base")?;
    Some((
        base.get("thread_id")?.as_str()?.to_string(),
        base.get("end_byte_offset")?.as_u64()?,
    ))
}

fn find_rollout_by_id(home: &Path, rollout_id: &str) -> Option<PathBuf> {
    let suffixes = [
        format!("-{rollout_id}.jsonl"),
        format!("_{rollout_id}.jsonl"),
    ];
    for root in [home.join("sessions"), home.join("archived_sessions")] {
        let mut stack = vec![root];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(file_type) = entry.file_type() else {
                    continue;
                };
                if file_type.is_dir() && !file_type.is_symlink() {
                    stack.push(entry.path());
                } else if file_type.is_file() {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    if name.starts_with("rollout-")
                        && suffixes.iter().any(|suffix| name.ends_with(suffix))
                    {
                        return Some(entry.path());
                    }
                }
            }
        }
    }
    None
}

fn codex_home_for_rollout(path: &Path) -> Option<PathBuf> {
    path.ancestors().skip(1).find_map(|ancestor| {
        matches!(
            ancestor.file_name().and_then(|name| name.to_str()),
            Some("sessions" | "archived_sessions")
        )
        .then(|| ancestor.parent().map(Path::to_path_buf))
        .flatten()
    })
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

fn encode_jpeg(image: &image::DynamicImage, edge: u32, quality: u8) -> Option<Vec<u8>> {
    let resized = if image.width() > edge || image.height() > edge {
        image.thumbnail(edge, edge)
    } else {
        image.clone()
    };
    // Codex shows JPEGs without an alpha channel. Composite transparent pixels
    // over white instead of turning them black.
    let rgba = resized.to_rgba8();
    let mut prepared = image::RgbImage::new(rgba.width(), rgba.height());
    for (x, y, pixel) in rgba.enumerate_pixels() {
        let alpha = u32::from(pixel[3]);
        let blend = |channel: u8| -> u8 {
            ((u32::from(channel) * alpha + 255 * (255 - alpha) + 127) / 255) as u8
        };
        prepared.put_pixel(
            x,
            y,
            image::Rgb([blend(pixel[0]), blend(pixel[1]), blend(pixel[2])]),
        );
    }
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(Cursor::new(&mut bytes), quality)
        .encode_image(&prepared)
        .ok()?;
    (!bytes.is_empty()).then_some(bytes)
}

#[cfg(test)]
fn compress_data_url(raw: &str, budget: ImageBudget) -> Option<String> {
    compress_data_url_mode(raw, budget, false)
}

fn compress_data_url_mode(
    raw: &str,
    budget: ImageBudget,
    force_small_jpeg: bool,
) -> Option<String> {
    let rest = raw.strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(',')?;
    let mut parts = meta.split(';');
    let mime = parts.next()?;
    if !(mime.starts_with("image/") || mime == "application/octet-stream")
        || !parts.any(|part| part.eq_ignore_ascii_case("base64"))
    {
        return None;
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(payload.trim())
        .ok()?;
    let image = image::load_from_memory(&decoded).ok()?;
    // Already one of our bounded JPEGs: re-encoding it can only lose quality
    // and may even grow the file. Leave it byte-for-byte alone.
    let already_bounded = mime.eq_ignore_ascii_case("image/jpeg")
        && image.width() <= budget.max_edge
        && image.height() <= budget.max_edge
        && decoded.len() <= STALE_JPEG_TARGET_BYTES;
    if already_bounded && !(force_small_jpeg && decoded.len() > SMALL_JPEG_RECOMPRESS_FLOOR) {
        return None;
    }
    let mut best = encode_jpeg(&image, budget.max_edge, budget.quality)?;
    if best.len() > STALE_JPEG_TARGET_BYTES {
        for (edge, quality) in [(640, 72), (512, 68)] {
            if best.len() <= STALE_JPEG_TARGET_BYTES {
                break;
            }
            let edge = edge.min(budget.max_edge);
            let quality = quality.min(budget.quality);
            if edge == budget.max_edge && quality == budget.quality {
                continue;
            }
            if let Some(next) = encode_jpeg(&image, edge, quality) {
                if next.len() < best.len() {
                    best = next;
                }
            }
        }
    }
    if best.len() >= decoded.len() {
        return None;
    }
    Some(format!(
        "data:image/jpeg;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(best)
    ))
}

fn split_line_bytes(bytes: &[u8]) -> (&[u8], &[u8]) {
    if let Some(body) = bytes.strip_suffix(b"\r\n") {
        (body, b"\r\n")
    } else if let Some(body) = bytes.strip_suffix(b"\n") {
        (body, b"\n")
    } else {
        (bytes, b"")
    }
}

struct LineChange {
    offset: u64,
    original: Vec<u8>,
    replacement: Vec<u8>,
}

struct RewriteOutcome {
    compressed: usize,
    backup_path: Option<PathBuf>,
}

struct OriginalBackupWriter {
    source: PathBuf,
    file: Option<File>,
    path: Option<PathBuf>,
}

impl OriginalBackupWriter {
    fn new(source: &Path) -> Self {
        Self {
            source: source.to_path_buf(),
            file: None,
            path: None,
        }
    }

    fn ensure_file(&mut self) -> Result<&mut File, String> {
        if self.file.is_none() {
            let path = originals_backup_path(&self.source)?;
            let file = super::edit::create_private_backup_file(&path)?;
            self.file = Some(file);
            self.path = Some(path);
        }
        self.file
            .as_mut()
            .ok_or_else(|| "image backup file is unavailable".to_string())
    }

    fn write_one(&mut self, line: u64, url: &str) -> Result<(), String> {
        let source = self
            .source
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_default()
            .into_owned();
        let file = self.ensure_file()?;
        serde_json::to_writer(
            &mut *file,
            &serde_json::json!({ "source": source, "line": line, "url": url }),
        )
        .map_err(|error| format!("encode image original backup: {error}"))?;
        file.write_all(b"\n")
            .map_err(|error| format!("write image original backup: {error}"))
    }

    fn sync(&mut self) -> Result<(), String> {
        let Some(file) = self.file.as_mut() else {
            return Ok(());
        };
        file.sync_all()
            .map_err(|error| format!("flush image original backup: {error}"))?;
        #[cfg(unix)]
        if let Some(parent) = self.path.as_deref().and_then(Path::parent) {
            File::open(parent)
                .and_then(|directory| directory.sync_all())
                .map_err(|error| format!("flush image backup directory: {error}"))?;
        }
        Ok(())
    }

    fn discard(&mut self) {
        self.file = None;
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(path);
        }
    }

    fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
}

fn originals_backup_path(source: &Path) -> Result<PathBuf, String> {
    let name = source
        .file_name()
        .ok_or_else(|| "Codex rollout has no filename".to_string())?
        .to_string_lossy();
    Ok(source.with_file_name(format!(
        "{name}.ccgui-originals-{}",
        uuid::Uuid::new_v4().simple()
    )))
}

fn flush_rewrite_batch(
    path: &Path,
    writer: &mut OriginalBackupWriter,
    modifications: &mut Vec<LineChange>,
    pending_compressed: &mut usize,
    compressed: &mut usize,
) -> Result<(), String> {
    if modifications.is_empty() {
        return Ok(());
    }
    writer.sync()?;
    apply_line_changes(path, modifications)?;
    *compressed = compressed.saturating_add(*pending_compressed);
    *pending_compressed = 0;
    modifications.clear();
    Ok(())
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
        false,
        &scan.active_offsets,
    )
}

#[allow(clippy::too_many_arguments)]
fn rewrite_pass_window(
    path: &Path,
    scan: &RolloutScan,
    budget: ImageBudget,
    pending_limit: usize,
    image_start: usize,
    compress_before: usize,
    saved_chars: &mut usize,
    target_savings: usize,
    force_small_jpeg: bool,
    active_offsets: &HashSet<u64>,
) -> Result<Option<RewriteOutcome>, String> {
    let file = File::open(path)
        .map_err(|error| format!("open Codex rollout {}: {error}", path.display()))?;
    let mut reader = BufReader::new(
        file.try_clone()
            .map_err(|error| format!("clone Codex rollout reader: {error}"))?,
    );
    let mut offset = 0u64;
    let mut line_number = 0u64;
    let mut image_index = image_start;
    let mut compressed = 0usize;
    let mut pending_compressed = 0usize;
    let mut modifications = Vec::new();
    let mut pending_bytes = 0usize;
    let mut writer = OriginalBackupWriter::new(path);
    let mut line = Vec::new();

    while offset < scan.snapshot_len {
        line.clear();
        let read = (&mut reader)
            .take(scan.snapshot_len - offset)
            .read_until(b'\n', &mut line)
            .map_err(|error| format!("read Codex rollout {}: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        let line_start = offset;
        offset = offset.saturating_add(read as u64);
        line_number += 1;
        if !active_offsets.contains(&line_start) {
            continue;
        }
        let Ok(text) = std::str::from_utf8(&line) else {
            continue;
        };
        if !text.contains("data:") {
            continue;
        }
        let Ok(mut value) = serde_json::from_str::<Value>(text) else {
            // Codex can leave a truncated final line after a hard kill. Keep
            // it byte-for-byte and shrink the lines that are still readable.
            continue;
        };
        let mut line_saved = 0usize;
        let mut line_compressed = 0usize;
        let mut backup_error = None;
        visit_image_urls(&mut value, &mut |url| {
            let current = image_index;
            image_index += 1;
            if current >= compress_before
                || saved_chars.saturating_add(line_saved) >= target_savings
            {
                return;
            }
            let Some(smaller) = compress_data_url_mode(url, budget, force_small_jpeg) else {
                return;
            };
            if let Err(error) = writer.write_one(line_number, url) {
                backup_error = Some(error);
                return;
            }
            line_saved = line_saved.saturating_add(url.len().saturating_sub(smaller.len()));
            line_compressed += 1;
            *url = smaller;
        });
        if let Some(error) = backup_error {
            return Err(error);
        }
        if line_compressed == 0 {
            continue;
        }

        let mut replacement = serde_json::to_vec(&value)
            .map_err(|error| format!("serialize Codex rollout line: {error}"))?;
        drop(value);
        let (body, newline) = split_line_bytes(&line);
        // Codex's paginated history indexes the rollout by byte offset. Never
        // change a line's byte length: pad shorter JSON with spaces before the
        // newline, and leave a line untouched if its payload grew.
        if replacement.len() > body.len() {
            continue;
        }
        replacement.resize(body.len(), b' ');
        replacement.extend_from_slice(newline);
        debug_assert_eq!(replacement.len(), line.len());

        pending_bytes = pending_bytes
            .saturating_add(line.len())
            .saturating_add(replacement.len());
        *saved_chars = saved_chars.saturating_add(line_saved);
        modifications.push(LineChange {
            offset: line_start,
            original: std::mem::take(&mut line),
            replacement,
        });
        pending_compressed += line_compressed;
        if pending_bytes >= pending_limit.max(1) {
            flush_rewrite_batch(
                path,
                &mut writer,
                &mut modifications,
                &mut pending_compressed,
                &mut compressed,
            )?;
            pending_bytes = 0;
        }
    }
    flush_rewrite_batch(
        path,
        &mut writer,
        &mut modifications,
        &mut pending_compressed,
        &mut compressed,
    )?;

    if compressed == 0 {
        writer.discard();
        return Ok(None);
    }
    Ok(Some(RewriteOutcome {
        compressed,
        backup_path: writer.path().map(Path::to_path_buf),
    }))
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

fn apply_line_changes(path: &Path, changes: &[LineChange]) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|error| format!("open Codex rollout for in-place rewrite: {error}"))?;
    // Validate every target line before writing any of them, so an unrelated
    // edit or replacement cannot leave a half-applied rewrite.
    for change in changes {
        file.seek(SeekFrom::Start(change.offset))
            .map_err(|error| format!("seek Codex rollout: {error}"))?;
        let mut compared = 0usize;
        let mut current = [0u8; 64 * 1024];
        while compared < change.original.len() {
            let take = (change.original.len() - compared).min(current.len());
            file.read_exact(&mut current[..take])
                .map_err(|error| format!("verify Codex rollout line: {error}"))?;
            if current[..take] != change.original[compared..compared + take] {
                return Err("Codex rollout changed while preparing image rewrite".to_string());
            }
            compared += take;
        }
    }
    for change in changes {
        file.seek(SeekFrom::Start(change.offset))
            .map_err(|error| format!("seek Codex rollout for write: {error}"))?;
        file.write_all(&change.replacement)
            .map_err(|error| format!("write Codex rollout line: {error}"))?;
    }
    file.sync_data()
        .map_err(|error| format!("flush Codex rollout: {error}"))
}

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

fn shrink_rollout(
    home: &Path,
    selected: &Path,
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
    let segments = replay_segments(home, selected);
    let current_owner = session_meta_id(selected);
    let initial = scan_replay_segments(&segments, current_owner.as_deref())?;
    for (segment, scan) in segments.iter().zip(&initial) {
        if scan.writable {
            validate_rewrite_target(&segment.path)?;
        }
    }
    let before_chars = initial.iter().map(scan_total).sum::<usize>();
    let image_count = initial.iter().map(|scan| scan.sizes.len()).sum::<usize>();
    if before_chars <= budget.max_chars || image_count <= 1 {
        return Ok(());
    }

    let mut compressed = 0usize;
    let mut current = budget;
    for phase in 0..3 {
        let scans = scan_replay_segments(&segments, current_owner.as_deref())?;
        let total = scans.iter().map(scan_total).sum::<usize>();
        if total <= budget.max_chars {
            break;
        }
        let sizes = scans
            .iter()
            .flat_map(|scan| scan.sizes.iter().copied())
            .collect::<Vec<_>>();
        let retained = retained_images(&sizes, current);
        let compress_before = sizes.len().saturating_sub(retained);
        if compress_before > 0 {
            let target_savings = total.saturating_sub(budget.max_chars);
            let mut saved_chars = 0usize;
            let mut image_start = 0usize;
            for (segment, scan) in segments.iter().zip(&scans) {
                if !scan.writable {
                    image_start += scan.sizes.len();
                    continue;
                }
                if let Some(outcome) = rewrite_pass_window(
                    &segment.path,
                    scan,
                    current,
                    MAX_PENDING_REWRITE_BYTES,
                    image_start,
                    compress_before,
                    &mut saved_chars,
                    target_savings,
                    phase >= 1,
                    &scan.active_offsets,
                )? {
                    compressed += outcome.compressed;
                    if let Some(backup) = outcome.backup_path {
                        eprintln!(
                            "[codex-image-budget] saved {} originals to {}",
                            outcome.compressed,
                            backup.display(),
                        );
                    }
                }
                image_start += scan.sizes.len();
            }
        }
        if phase == 0 {
            current = ImageBudget {
                retained_count: budget.retained_count.clamp(1, 2),
                retained_chars: budget.retained_chars,
                max_edge: budget.max_edge.min(512),
                quality: budget.quality.min(68),
                ..budget
            };
        } else if phase == 1 {
            current = ImageBudget {
                retained_count: budget.retained_count.clamp(1, 2),
                retained_chars: budget.retained_chars,
                max_edge: budget.max_edge.min(384),
                quality: budget.quality.min(55),
                ..budget
            };
        }
    }

    if compressed == 0 {
        return Ok(());
    }
    let after_chars = scan_replay_segments(&segments, current_owner.as_deref())
        .map(|scans| scans.iter().map(scan_total).sum::<usize>())
        .unwrap_or(before_chars);
    eprintln!(
        "[codex-image-budget] {}: {} tool images, {:.1} MiB -> {:.1} MiB ({} downscaled; file length preserved)",
        selected.display(),
        image_count,
        before_chars as f64 / (1024.0 * 1024.0),
        after_chars as f64 / (1024.0 * 1024.0),
        compressed,
    );
    Ok(())
}

/// Image originals are sidecars created by this module. They stay until the
/// session is deleted, so later trims never lose images added after the first.
pub(super) fn original_backup_files(source: &Path) -> Vec<PathBuf> {
    if source.file_name().is_none() {
        return Vec::new();
    }
    let mut found = HashSet::new();
    let home = codex_home_for_rollout(source);
    let segments = home
        .as_deref()
        .map(|home| replay_segments(home, source))
        .unwrap_or_else(|| {
            vec![ReplaySegment {
                path: source.to_path_buf(),
                limit: None,
            }]
        });
    let owner = session_meta_id(source);
    let prefixes = segments
        .iter()
        .enumerate()
        .filter(|(index, segment)| {
            *index + 1 == segments.len()
                || owner
                    .as_deref()
                    .is_some_and(|owner| session_meta_id(&segment.path).as_deref() == Some(owner))
        })
        .filter_map(|(_, segment)| {
            segment.path.file_name().map(|name| {
                (
                    segment.path.clone(),
                    format!("{}.ccgui-originals-", name.to_string_lossy()),
                )
            })
        })
        .collect::<Vec<_>>();
    for (path, prefix) in &prefixes {
        if let Some(parent) = path.parent() {
            collect_original_backups(parent, prefix, &mut found);
        }
    }
    // Codex's native archive moves only the rollout. Search both trees by the
    // stable rollout filename so sidecars for any replays remain discoverable.
    if let Some(home) = home {
        for root in [home.join("sessions"), home.join("archived_sessions")] {
            for (_, prefix) in &prefixes {
                collect_original_backups(&root, prefix, &mut found);
            }
        }
    }
    let mut paths = found.into_iter().collect::<Vec<_>>();
    paths.sort();
    paths
}

fn collect_original_backups(root: &Path, prefix: &str, found: &mut HashSet<PathBuf>) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() && !file_type.is_symlink() {
                stack.push(entry.path());
            } else if file_type.is_file() && entry.file_name().to_string_lossy().starts_with(prefix)
            {
                found.insert(entry.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};
    use std::path::{Path, PathBuf};

    fn scratch(tag: &str) -> PathBuf {
        let temp = std::env::temp_dir()
            .canonicalize()
            .unwrap_or_else(|_| std::env::temp_dir());
        let dir = temp.join(format!(
            "ccgui-codex-image-budget-{tag}-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(dir.join("sessions/2026/11/24")).unwrap();
        dir
    }

    fn select_rollout(home: &Path, thread: &str, rollout: &Path) {
        let conn = rusqlite::Connection::open(home.join("state_7.sqlite")).unwrap();
        conn.execute(
            "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO threads (id, rollout_path) VALUES (?1, ?2)",
            rusqlite::params![thread, rollout.to_string_lossy()],
        )
        .unwrap();
    }

    fn session_meta(thread: &str) -> String {
        serde_json::json!({
            "type": "session_meta",
            "payload": { "id": thread }
        })
        .to_string()
            + "\n"
    }

    fn user_turn(text: &str) -> String {
        serde_json::json!({
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{ "type": "input_text", "text": text }]
            }
        })
        .to_string()
            + "\n"
    }

    fn rollback(turns: u32) -> String {
        serde_json::json!({
            "type": "event_msg",
            "payload": { "type": "thread_rolled_back", "num_turns": turns }
        })
        .to_string()
            + "\n"
    }

    fn noise_png(seed: u32, width: u32, height: u32) -> Vec<u8> {
        let image = RgbImage::from_fn(width, height, |x, y| {
            Rgb([
                ((x * 17 + y * 31 + seed * 13) % 256) as u8,
                ((x * 29 + y * 7 + seed * 47) % 256) as u8,
                ((x * 3 + y * 19 + seed * 61) % 256) as u8,
            ])
        });
        let mut png = Vec::new();
        image::DynamicImage::ImageRgb8(image)
            .write_to(Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        png
    }

    fn data_url(png: &[u8]) -> String {
        format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(png)
        )
    }

    fn rollout(images: &[Vec<u8>]) -> String {
        images
            .iter()
            .enumerate()
            .map(|(index, png)| {
                serde_json::json!({
                    "timestamp": "2026-11-24T13:21:15.605Z",
                    "ordinal": index,
                    "type": "response_item",
                    "payload": {
                        "type": "function_call_output",
                        "id": format!("fco_{index}"),
                        "call_id": format!("call_{index}"),
                        "title": "本地截图",
                        "output": [{
                            "type": "input_image",
                            "image_url": data_url(png),
                            "detail": "high"
                        }]
                    }
                })
                .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
            + "\n"
    }

    fn user_rollout(images: &[Vec<u8>]) -> String {
        let content = images
            .iter()
            .map(|png| {
                serde_json::json!({
                    "type": "input_image",
                    "image_url": data_url(png),
                })
            })
            .collect::<Vec<_>>();
        serde_json::json!({
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": content,
            }
        })
        .to_string()
            + "\n"
    }

    fn image_urls(text: &str) -> Vec<String> {
        text.lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .flat_map(|mut line| {
                let mut urls = Vec::new();
                visit_image_urls(&mut line, &mut |url| urls.push(url.clone()));
                urls
            })
            .collect()
    }

    fn line_ends(text: &str) -> Vec<usize> {
        text.match_indices('\n').map(|(at, _)| at).collect()
    }

    fn sibling_text(path: &Path) -> String {
        std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
            .collect()
    }

    fn backup_text(path: &Path) -> String {
        original_backup_files(path)
            .into_iter()
            .filter_map(|path| std::fs::read_to_string(path).ok())
            .collect()
    }

    fn png_data_url(image: image::DynamicImage) -> String {
        let mut png = Vec::new();
        image
            .write_to(Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        data_url(&png)
    }

    fn decode_url(url: &str) -> image::DynamicImage {
        let (_, payload) = url.split_once(',').unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(payload)
            .unwrap();
        image::load_from_memory(&bytes).unwrap()
    }

    fn four_images(first_seed: u32) -> String {
        rollout(
            &(first_seed..first_seed + 4)
                .map(|seed| noise_png(seed, 640, 480))
                .collect::<Vec<_>>(),
        )
    }

    fn jpeg_noise(seed: u32, width: u32, height: u32, quality: u8) -> Vec<u8> {
        let image = RgbImage::from_fn(width, height, |x, y| {
            let n = (x.wrapping_mul(2_654_435_761)
                ^ y.wrapping_mul(40_503)
                ^ seed.wrapping_mul(2_246_822_519))
            .wrapping_mul(2_246_822_519);
            Rgb([(n >> 24) as u8, (n >> 16) as u8, (n >> 8) as u8])
        });
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(Cursor::new(&mut jpeg), quality)
            .encode_image(&image)
            .unwrap();
        jpeg
    }

    fn jpeg_photo(seed: u32, width: u32, height: u32, quality: u8) -> Vec<u8> {
        let image = RgbImage::from_fn(width, height, |x, y| {
            let wave = (((x / 8 + y / 8 + seed) % 64) as i32 * 3) as u8;
            let grain = (x
                .wrapping_mul(1_103_515_245)
                .wrapping_add(y.wrapping_mul(12_345))
                .wrapping_add(seed.wrapping_mul(2_654_435_761))
                % 40) as u8;
            Rgb([
                wave.saturating_add(grain),
                wave.saturating_add(grain / 2),
                wave.saturating_sub(grain / 3),
            ])
        });
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(Cursor::new(&mut jpeg), quality)
            .encode_image(&image)
            .unwrap();
        jpeg
    }

    fn jpeg_rollout(images: &[Vec<u8>]) -> String {
        images
            .iter()
            .enumerate()
            .map(|(index, jpeg)| {
                serde_json::json!({
                    "timestamp": "2026-11-24T13:21:15.605Z",
                    "ordinal": index,
                    "type": "response_item",
                    "payload": {
                        "type": "function_call_output",
                        "id": format!("fco_{index}"),
                        "call_id": format!("call_{index}"),
                        "title": "本地截图",
                        "output": [{
                            "type": "input_image",
                            "image_url": format!(
                                "data:image/jpeg;base64,{}",
                                base64::engine::general_purpose::STANDARD.encode(jpeg)
                            ),
                            "detail": "high"
                        }]
                    }
                })
                .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
            + "\n"
    }

    fn compaction_with_images(images: &[Vec<u8>]) -> String {
        let replacement_history = images
            .iter()
            .enumerate()
            .map(|(index, png)| {
                serde_json::json!({
                    "type": "message",
                    "role": "user",
                    "content": [{
                        "type": "input_image",
                        "image_url": data_url(png),
                    }],
                    "ordinal": index,
                })
            })
            .collect::<Vec<_>>();
        serde_json::json!({
            "type": "compacted",
            "payload": {
                "message": "summary",
                "replacement_history": replacement_history,
            }
        })
        .to_string()
            + "\n"
    }

    const ONE_RETAINED: ImageBudget = ImageBudget {
        max_chars: 2 * 1024 * 1024,
        retained_chars: 100,
        retained_count: 1,
        max_edge: 640,
        quality: 78,
    };

    #[test]
    fn old_images_are_downscaled_and_newest_stay_exact() {
        let dir = scratch("shrink");
        let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-thread.jsonl");
        let original_images = (0..8)
            .map(|seed| noise_png(seed, 640, 480))
            .collect::<Vec<_>>();
        let original = rollout(&original_images);
        std::fs::write(&path, &original).unwrap();
        let original_urls = image_urls(&original);
        assert!(original_urls.iter().map(String::len).sum::<usize>() > 4 * 1024 * 1024);

        let budget = ImageBudget {
            max_chars: 4 * 1024 * 1024,
            retained_chars: 3_000_000,
            retained_count: 2,
            max_edge: 640,
            quality: 78,
        };
        shrink_file(&path, budget).unwrap();

        let rewritten = std::fs::read_to_string(&path).unwrap();
        let rewritten_urls = image_urls(&rewritten);
        assert_eq!(rewritten.len(), original.len());
        assert_eq!(line_ends(&rewritten), line_ends(&original));
        assert_eq!(rewritten_urls.len(), original_urls.len());
        assert!(rewritten_urls.iter().map(String::len).sum::<usize>() < 4 * 1024 * 1024);
        assert!(rewritten_urls[6..]
            .iter()
            .zip(&original_urls[6..])
            .all(|(rewritten, original)| rewritten == original));
        assert!(rewritten_urls[..6]
            .iter()
            .all(|url| url.starts_with("data:image/jpeg;base64,")));
        for url in &rewritten_urls {
            let (_, payload) = url.split_once(',').unwrap();
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(payload)
                .unwrap();
            assert!(image::load_from_memory(&bytes).is_ok());
        }
        let saved = backup_text(&path);
        for url in &original_urls[..6] {
            assert!(saved.contains(url), "compressed original was not backed up");
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn under_budget_rollouts_are_not_modified() {
        let dir = scratch("small");
        let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-small.jsonl");
        let original = rollout(&[noise_png(1, 8, 8), noise_png(2, 8, 8)]);
        std::fs::write(&path, &original).unwrap();

        shrink_file(&path, DEFAULT_BUDGET).unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        assert!(original_backup_files(&path).is_empty());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn retained_count_never_keeps_more_than_the_byte_budget() {
        let sizes = vec![1_000_000; 10];
        let budget = ImageBudget {
            retained_chars: 2_500_000,
            retained_count: 6,
            ..DEFAULT_BUDGET
        };
        assert_eq!(retained_images(&sizes, budget), 2);
        assert_eq!(retained_images(&sizes[..1], budget), 1);
    }

    #[test]
    fn unchanged_rollouts_are_skipped_until_their_metadata_changes() {
        let dir = scratch("scan-cache");
        let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-cache.jsonl");
        std::fs::write(&path, b"one").unwrap();
        let metadata = std::fs::metadata(&path).unwrap();
        let stamp = scan_stamp(&metadata);
        assert!(!already_scanned(&path, stamp, 0));

        remember_scan(&path, &metadata, 0);
        assert!(already_scanned(&path, stamp, 0));
        assert!(!already_scanned(&path, stamp, 1));

        std::fs::write(&path, b"two-longer").unwrap();
        let changed = std::fs::metadata(&path).unwrap();
        assert!(!already_scanned(&path, scan_stamp(&changed), 0));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn malformed_lines_are_preserved_without_blocking_the_shrink() {
        let dir = scratch("broken-line");
        let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-broken.jsonl");
        let images = (0..4)
            .map(|seed| noise_png(seed, 640, 480))
            .collect::<Vec<_>>();
        let mut original = rollout(&images);
        let broken = "{not json data:image/png;base64,AAAA";
        original.push_str(broken);
        original.push('\n');
        std::fs::write(&path, &original).unwrap();
        let budget = ImageBudget {
            max_chars: 2 * 1024 * 1024,
            retained_chars: 100,
            retained_count: 1,
            max_edge: 640,
            quality: 78,
        };
        shrink_file(&path, budget).unwrap();

        let rewritten = std::fs::read_to_string(&path).unwrap();
        assert!(rewritten.ends_with(&format!("{broken}\n")));
        assert_eq!(rewritten.len(), original.len());
        assert_eq!(line_ends(&rewritten), line_ends(&original));
        assert!(
            image_urls(&rewritten)
                .iter()
                .map(String::len)
                .sum::<usize>()
                <= budget.max_chars
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn emergency_pass_keeps_the_newest_two_images() {
        let dir = scratch("emergency");
        let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-emergency.jsonl");
        let original = rollout(
            &(0..8)
                .map(|seed| noise_png(seed, 640, 480))
                .collect::<Vec<_>>(),
        );
        std::fs::write(&path, &original).unwrap();
        let original_urls = image_urls(&original);
        let budget = ImageBudget {
            max_chars: 2 * 1024 * 1024,
            retained_chars: 8 * 1024 * 1024,
            retained_count: 6,
            max_edge: 640,
            quality: 78,
        };
        shrink_file(&path, budget).unwrap();

        let rewritten = std::fs::read_to_string(&path).unwrap();
        let rewritten_urls = image_urls(&rewritten);
        assert!(
            rewritten_urls.iter().map(String::len).sum::<usize>()
                < original_urls.iter().map(String::len).sum::<usize>()
        );
        assert_eq!(&rewritten_urls[6..], &original_urls[6..]);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn second_pass_does_not_reencode_or_replace_originals() {
        let dir = scratch("idempotent");
        let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-idempotent.jsonl");
        let images = (0..4)
            .map(|seed| noise_png(seed, 640, 480))
            .collect::<Vec<_>>();
        let original = rollout(&images);
        std::fs::write(&path, &original).unwrap();
        let budget = ImageBudget {
            max_chars: 3 * 1024 * 1024,
            retained_chars: 8 * 1024 * 1024,
            retained_count: 2,
            max_edge: 640,
            quality: 78,
        };

        shrink_file(&path, budget).unwrap();
        let first = std::fs::read(&path).unwrap();
        let backups = original_backup_files(&path);
        assert!(!backups.is_empty());
        let saved = std::fs::read_to_string(&backups[0]).unwrap();
        for url in &image_urls(&original)[..2] {
            assert!(saved.contains(url), "compressed original was not backed up");
        }

        shrink_file(&path, budget).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), first);
        assert_eq!(original_backup_files(&path), backups);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn rewrite_keeps_every_line_at_its_byte_offset() {
        // Codex paginated history stores byte offsets into the rollout.
        let dir = scratch("offsets");
        let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-offsets.jsonl");
        let original = four_images(0);
        std::fs::write(&path, &original).unwrap();

        shrink_file(&path, ONE_RETAINED).unwrap();

        let rewritten = std::fs::read_to_string(&path).unwrap();
        assert!(image_urls(&rewritten)[0].len() < image_urls(&original)[0].len());
        assert_eq!(line_ends(&rewritten), line_ends(&original));
        assert_eq!(rewritten.len(), original.len());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn lines_written_through_an_open_handle_survive_the_rewrite() {
        // A loaded codex app-server keeps the rollout open and appends to it.
        let dir = scratch("open-handle");
        let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-handle.jsonl");
        std::fs::write(&path, four_images(0)).unwrap();
        let mut other = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();

        shrink_file(&path, ONE_RETAINED).unwrap();
        other
            .write_all(b"{\"type\":\"written-by-the-other-client\"}\n")
            .unwrap();
        drop(other);

        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains("written-by-the-other-client"));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn originals_added_after_the_first_trim_stay_recoverable() {
        let dir = scratch("later-originals");
        let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-later.jsonl");
        std::fs::write(&path, four_images(0)).unwrap();
        shrink_file(&path, ONE_RETAINED).unwrap();

        let later = four_images(10);
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(later.as_bytes())
            .unwrap();
        shrink_file(&path, ONE_RETAINED).unwrap();

        let on_disk = sibling_text(&path);
        for url in image_urls(&later) {
            assert!(
                on_disk.contains(&url),
                "an original image is gone from disk"
            );
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn transparent_pixels_do_not_turn_black() {
        let cutout = image::RgbaImage::from_fn(1000, 700, |x, y| {
            if (300..700).contains(&x) && (200..500).contains(&y) {
                image::Rgba([
                    (x * 37 + y * 91) as u8,
                    (x * 53 + y * 17) as u8,
                    (x * 11 + y * 73) as u8,
                    255,
                ])
            } else {
                image::Rgba([0, 0, 0, 0])
            }
        });
        let url = png_data_url(cutout.into());

        let out = compress_data_url(&url, DEFAULT_BUDGET).unwrap_or(url);

        let corner = decode_url(&out).to_rgba8().get_pixel(5, 5).0;
        assert!(
            corner[3] == 0 || corner[0] > 200,
            "transparent corner became {corner:?}"
        );
    }

    #[test]
    fn small_images_are_never_upscaled() {
        let noise = image::RgbImage::from_fn(400, 300, |x, y| {
            let n = (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503))
                .wrapping_mul(2_246_822_519);
            Rgb([(n >> 24) as u8, (n >> 16) as u8, (n >> 8) as u8])
        });
        let url = png_data_url(noise.into());

        let out = compress_data_url(&url, DEFAULT_BUDGET).unwrap_or(url);

        let image = decode_url(&out);
        assert!(
            image.width() <= 400 && image.height() <= 300,
            "400x300 became {}x{}",
            image.width(),
            image.height()
        );
    }

    #[test]
    fn images_dropped_by_compaction_do_not_trigger_a_rewrite() {
        let dir = scratch("compacted");
        let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-compacted.jsonl");
        let mut original = four_images(0);
        original.push_str(
            "{\"type\":\"compacted\",\"payload\":{\"message\":\"summary\",\"replacement_history\":[]}}\n",
        );
        std::fs::write(&path, &original).unwrap();

        shrink_file(&path, ONE_RETAINED).unwrap();

        assert!(
            std::fs::read_to_string(&path).unwrap() == original,
            "images before the last compaction were rewritten"
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn user_attached_images_count_toward_the_budget() {
        let dir = scratch("user-images");
        let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-user.jsonl");
        let images = (0..4)
            .map(|seed| noise_png(seed, 640, 480))
            .collect::<Vec<_>>();
        let original = user_rollout(&images);
        std::fs::write(&path, &original).unwrap();

        shrink_file(&path, ONE_RETAINED).unwrap();

        let rewritten = std::fs::read_to_string(&path).unwrap();
        let rewritten_urls = image_urls(&rewritten);
        assert!(rewritten_urls[..3]
            .iter()
            .all(|url| url.starts_with("data:image/jpeg;base64,")));
        assert_eq!(rewritten_urls[3], image_urls(&original)[3]);
        assert_eq!(rewritten.len(), original.len());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn original_backup_files_are_registered_for_session_deletion() {
        let dir = scratch("backup-cleanup");
        let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-cleanup.jsonl");
        std::fs::write(&path, four_images(0)).unwrap();
        shrink_file(&path, ONE_RETAINED).unwrap();

        let backups = original_backup_files(&path);
        assert_eq!(backups.len(), 1);
        assert!(backups[0]
            .file_name()
            .unwrap()
            .to_string_lossy()
            .contains(".ccgui-originals-"));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn default_budget_recompresses_896px_jpegs_and_stays_idempotent() {
        let dir = scratch("jpeg-896");
        let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-jpeg.jsonl");
        let original = jpeg_rollout(
            &(0..24)
                .map(|seed| jpeg_noise(seed, 896, 800, 95))
                .collect::<Vec<_>>(),
        );
        std::fs::write(&path, &original).unwrap();
        let original_urls = image_urls(&original);
        let before_chars = original_urls.iter().map(String::len).sum::<usize>();
        assert!(before_chars > DEFAULT_BUDGET.max_chars);

        shrink_file(&path, DEFAULT_BUDGET).unwrap();

        let rewritten = std::fs::read_to_string(&path).unwrap();
        let rewritten_urls = image_urls(&rewritten);
        let after_chars = rewritten_urls.iter().map(String::len).sum::<usize>();
        eprintln!(
            "[codex-image-budget-test] 896px JPEG payload: {:.2} MiB -> {:.2} MiB",
            before_chars as f64 / (1024.0 * 1024.0),
            after_chars as f64 / (1024.0 * 1024.0),
        );
        assert!(after_chars <= DEFAULT_BUDGET.max_chars);
        assert!(after_chars < before_chars);
        assert_eq!(&rewritten_urls[22..], &original_urls[22..]);
        assert_eq!(rewritten.len(), original.len());
        assert_eq!(line_ends(&rewritten), line_ends(&original));

        let first = std::fs::read(&path).unwrap();
        let backups = original_backup_files(&path);
        shrink_file(&path, DEFAULT_BUDGET).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), first);
        assert_eq!(original_backup_files(&path), backups);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn images_inside_the_last_compaction_are_rewritten() {
        let dir = scratch("compaction-images");
        let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-compaction.jsonl");
        let before = four_images(0);
        let summary_images = (10..14)
            .map(|seed| noise_png(seed, 640, 480))
            .collect::<Vec<_>>();
        let summary = compaction_with_images(&summary_images);
        let original = format!("{before}{summary}");
        std::fs::write(&path, &original).unwrap();
        let original_urls = image_urls(&original);

        shrink_file(&path, ONE_RETAINED).unwrap();

        let rewritten = std::fs::read_to_string(&path).unwrap();
        let rewritten_urls = image_urls(&rewritten);
        eprintln!(
            "[codex-image-budget-test] compaction payload: {:.2} MiB -> {:.2} MiB",
            original_urls[4..].iter().map(String::len).sum::<usize>() as f64 / (1024.0 * 1024.0),
            rewritten_urls[4..].iter().map(String::len).sum::<usize>() as f64 / (1024.0 * 1024.0),
        );
        assert_eq!(&rewritten_urls[..4], &original_urls[..4]);
        assert!(rewritten_urls[4..7]
            .iter()
            .all(|url| url.starts_with("data:image/jpeg;base64,")));
        assert_eq!(rewritten_urls[7], original_urls[7]);
        assert_eq!(rewritten.len(), original.len());
        assert_eq!(line_ends(&rewritten), line_ends(&original));
        let saved = backup_text(&path);
        for url in &original_urls[4..7] {
            assert!(saved.contains(url), "summary original was not backed up");
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn tiny_batch_limit_preserves_every_change() {
        let dir = scratch("batched");
        let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-batched.jsonl");
        let original = four_images(0);
        std::fs::write(&path, &original).unwrap();
        let scan = scan_rollout(&path).unwrap();

        let outcome = rewrite_pass_with_limit(&path, &scan, ONE_RETAINED, 1)
            .unwrap()
            .expect("rewrite");
        assert!(outcome.compressed > 1);

        let rewritten = std::fs::read_to_string(&path).unwrap();
        assert_eq!(rewritten.len(), original.len());
        assert_eq!(line_ends(&rewritten), line_ends(&original));
        assert!(outcome.backup_path.is_some());
        let saved = backup_text(&path);
        for url in &image_urls(&original)[..3] {
            assert!(saved.contains(url));
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn archived_rollout_sidecar_is_found_from_the_archive_location() {
        let dir = scratch("archived-lookup");
        let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-archive.jsonl");
        std::fs::write(&path, four_images(0)).unwrap();
        shrink_file(&path, ONE_RETAINED).unwrap();
        let sidecar = original_backup_files(&path).pop().expect("sidecar");

        let archived_dir = dir.join("archived_sessions");
        std::fs::create_dir_all(&archived_dir).unwrap();
        let archived = archived_dir.join(path.file_name().unwrap());
        std::fs::rename(&path, &archived).unwrap();

        let backups = super::super::edit::session_backup_files("codex", &archived);
        assert!(backups.contains(&sidecar), "{backups:?}");
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn image_original_backup_is_private_in_a_shared_directory() {
        use std::os::unix::fs::PermissionsExt;

        let dir = scratch("private-backup");
        let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-private.jsonl");
        std::fs::write(&path, four_images(0)).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::set_permissions(
            path.parent().unwrap(),
            std::fs::Permissions::from_mode(0o777),
        )
        .unwrap();

        shrink_file(&path, ONE_RETAINED).unwrap();

        let backup = original_backup_files(&path).pop().expect("sidecar");
        let mode = std::fs::metadata(backup).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn emergency_pass_handles_512px_jpegs_below_the_normal_skip_threshold() {
        let dir = scratch("jpeg-512");
        let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-jpeg512.jsonl");
        let original = jpeg_rollout(
            &(0..95)
                .map(|seed| jpeg_photo(seed, 512, 512, 96))
                .collect::<Vec<_>>(),
        );
        std::fs::write(&path, &original).unwrap();
        let original_urls = image_urls(&original);
        let before = original_urls.iter().map(String::len).sum::<usize>();
        eprintln!(
            "[codex-image-budget-test] 512px payload: {:.2} MiB (avg {:.1} KiB/image)",
            before as f64 / (1024.0 * 1024.0),
            before as f64 / original_urls.len() as f64 / 1024.0,
        );
        assert!(before > DEFAULT_BUDGET.max_chars);

        shrink_file(&path, DEFAULT_BUDGET).unwrap();

        let rewritten = std::fs::read_to_string(&path).unwrap();
        let rewritten_urls = image_urls(&rewritten);
        let after = rewritten_urls.iter().map(String::len).sum::<usize>();
        assert!(after <= DEFAULT_BUDGET.max_chars, "{before} -> {after}");
        assert_eq!(&rewritten_urls[93..], &original_urls[93..]);
        assert_eq!(rewritten.len(), original.len());
        let first = std::fs::read(&path).unwrap();
        shrink_file(&path, DEFAULT_BUDGET).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), first);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn current_attachments_reduce_the_history_budget() {
        let dir = scratch("mixed-attachments");
        let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-mixed.jsonl");
        let images = (0..14)
            .map(|seed| noise_png(seed, 640, 480))
            .collect::<Vec<_>>();
        let original = rollout(&images);
        std::fs::write(&path, &original).unwrap();
        let original_urls = image_urls(&original);
        let reserved = 10 * 1024 * 1024;

        shrink_rollout(&dir, &path, DEFAULT_BUDGET, reserved).unwrap();

        let rewritten = std::fs::read_to_string(&path).unwrap();
        let rewritten_urls = image_urls(&rewritten);
        assert!(
            rewritten_urls.iter().map(String::len).sum::<usize>()
                <= DEFAULT_BUDGET.max_chars.saturating_sub(reserved)
        );
        assert_eq!(&rewritten_urls[12..], &original_urls[12..]);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn reverted_summary_uses_the_replayed_prefix_not_the_withdrawn_summary() {
        let dir = scratch("revert-summary");
        let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
        let day = dir.join("sessions/2026/11/24");
        let original_path = day.join(format!("rollout-2026-11-24T13-21-15-{thread}.jsonl"));
        let prefix = format!(
            "{}{}",
            session_meta(thread),
            rollout(
                &(0..4)
                    .map(|seed| noise_png(seed, 640, 480))
                    .collect::<Vec<_>>(),
            )
        );
        let summary = compaction_with_images(
            &(10..14)
                .map(|seed| noise_png(seed, 640, 480))
                .collect::<Vec<_>>(),
        );
        let original = format!("{prefix}{summary}");
        std::fs::write(&original_path, &original).unwrap();
        let cutoff = prefix.len() as u64;
        let reverted_path = day.join(format!(
            "rollout-2026-11-24T13-22-00-{thread}_01a20d5d-9999-7000-8000-000000000002.jsonl"
        ));
        let meta = serde_json::json!({
            "type": "session_meta",
            "payload": {
                "id": thread,
                "history_base": {
                    "thread_id": thread,
                    "end_ordinal_exclusive": 4,
                    "end_byte_offset": cutoff,
                }
            }
        })
        .to_string()
            + "\n";
        std::fs::write(&reverted_path, meta).unwrap();
        select_rollout(&dir, thread, &reverted_path);

        let selected = crate::engine::codex_usage::rollout_path(&dir, thread).unwrap();
        assert_eq!(selected, reverted_path);
        shrink_rollout(&dir, &selected, ONE_RETAINED, 0).unwrap();

        let rewritten = std::fs::read_to_string(&original_path).unwrap();
        assert!(rewritten.ends_with(&summary));
        let rewritten_prefix = &rewritten[..cutoff as usize];
        let urls = image_urls(rewritten_prefix);
        assert!(urls[..3]
            .iter()
            .all(|url| url.starts_with("data:image/jpeg;base64,")));
        assert_eq!(urls[3], image_urls(&prefix)[3]);
        assert!(!original_backup_files(&reverted_path).is_empty());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn reverted_image_turn_is_not_rewritten() {
        let dir = scratch("revert-images");
        let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
        let day = dir.join("sessions/2026/11/24");
        let original_path = day.join(format!("rollout-2026-11-24T13-21-15-{thread}.jsonl"));
        let prefix = format!(
            "{}{}",
            session_meta(thread),
            "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[]}}\n"
        );
        let reverted_turn = rollout(
            &(0..13)
                .map(|seed| noise_png(seed, 640, 480))
                .collect::<Vec<_>>(),
        );
        let original = format!("{prefix}{reverted_turn}");
        std::fs::write(&original_path, &original).unwrap();
        let reverted_path = day.join(format!(
            "rollout-2026-11-24T13-22-00-{thread}_01a20d5d-9999-7000-8000-000000000003.jsonl"
        ));
        let meta = serde_json::json!({
            "type": "session_meta",
            "payload": {
                "id": thread,
                "history_base": {
                    "thread_id": thread,
                    "end_ordinal_exclusive": 1,
                    "end_byte_offset": prefix.len(),
                }
            }
        })
        .to_string()
            + "\n";
        std::fs::write(&reverted_path, meta).unwrap();
        select_rollout(&dir, thread, &reverted_path);

        let selected = crate::engine::codex_usage::rollout_path(&dir, thread).unwrap();
        shrink_rollout(&dir, &selected, ONE_RETAINED, 0).unwrap();

        assert_eq!(std::fs::read_to_string(&original_path).unwrap(), original);
        assert!(original_backup_files(&reverted_path).is_empty());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn in_file_rollback_of_a_summary_restores_the_pre_summary_images() {
        let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
        let dir = scratch("in-file-rollback-summary");
        let path = dir.join(format!(
            "sessions/2026/11/24/rollout-2026-11-24T13-21-15-{thread}.jsonl"
        ));
        let old_images = rollout(
            &(0..4)
                .map(|seed| noise_png(seed, 640, 480))
                .collect::<Vec<_>>(),
        );
        let summary = compaction_with_images(
            &(10..14)
                .map(|seed| noise_png(seed, 640, 480))
                .collect::<Vec<_>>(),
        );
        let text = format!(
            "{}{}{}{}{}{}",
            session_meta(thread),
            user_turn("first"),
            old_images,
            user_turn("compact this"),
            summary,
            rollback(1),
        );
        std::fs::write(&path, &text).unwrap();

        shrink_file(&path, ONE_RETAINED).unwrap();

        let rewritten = std::fs::read_to_string(&path).unwrap();
        assert!(rewritten.ends_with(&rollback(1)));
        assert!(rewritten.contains(&summary), "withdrawn summary changed");
        let before_summary = rewritten.split(&summary).next().unwrap();
        let urls = image_urls(before_summary);
        assert!(urls[..3]
            .iter()
            .all(|url| url.starts_with("data:image/jpeg;base64,")));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn in_file_rollback_of_an_image_turn_leaves_the_file_unchanged() {
        let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
        let dir = scratch("in-file-rollback-images");
        let path = dir.join(format!(
            "sessions/2026/11/24/rollout-2026-11-24T13-21-15-{thread}.jsonl"
        ));
        let images = rollout(
            &(0..13)
                .map(|seed| noise_png(seed, 640, 480))
                .collect::<Vec<_>>(),
        );
        let text = format!(
            "{}{}{}{}",
            session_meta(thread),
            user_turn("first"),
            user_turn("with images"),
            images,
        ) + &rollback(1);
        std::fs::write(&path, &text).unwrap();

        shrink_file(&path, ONE_RETAINED).unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        assert!(original_backup_files(&path).is_empty());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn one_summary_line_with_many_images_stays_byte_stable() {
        let dir = scratch("single-line-summary");
        let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-one-line.jsonl");
        let summary = compaction_with_images(
            &(0..24)
                .map(|seed| jpeg_photo(seed, 896, 800, 100))
                .collect::<Vec<_>>(),
        );
        std::fs::write(&path, &summary).unwrap();
        let before_len = summary.len();
        assert!(
            image_urls(&summary).iter().map(String::len).sum::<usize>() > DEFAULT_BUDGET.max_chars
        );

        shrink_file(&path, DEFAULT_BUDGET).unwrap();

        let rewritten = std::fs::read_to_string(&path).unwrap();
        assert_eq!(rewritten.len(), before_len);
        assert_eq!(line_ends(&rewritten).len(), 1);
        assert!(
            image_urls(&rewritten)
                .iter()
                .map(String::len)
                .sum::<usize>()
                <= DEFAULT_BUDGET.max_chars
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn rollout_lookup_uses_the_explicit_home() {
        let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
        let mut homes = Vec::new();
        let mut contents = Vec::new();
        for tag in ["home-a", "home-b"] {
            let home = scratch(tag);
            let day = home.join("sessions/2026/11/24");
            let path = day.join(format!("rollout-2026-11-24T13-21-15-{thread}.jsonl"));
            let original = four_images(if tag == "home-a" { 0 } else { 10 });
            std::fs::write(&path, &original).unwrap();
            contents.push(original);
            homes.push(home);
        }
        let reserved = DEFAULT_BUDGET
            .max_chars
            .saturating_sub(ONE_RETAINED.max_chars);
        limit_rollout_blocking(&homes[0], Some(thread), reserved);
        assert_ne!(
            std::fs::read_to_string(
                homes[0]
                    .join("sessions/2026/11/24")
                    .join(format!("rollout-2026-11-24T13-21-15-{thread}.jsonl"))
            )
            .unwrap(),
            contents[0]
        );
        assert_eq!(
            std::fs::read_to_string(
                homes[1]
                    .join("sessions/2026/11/24")
                    .join(format!("rollout-2026-11-24T13-21-15-{thread}.jsonl"))
            )
            .unwrap(),
            contents[1]
        );
        for home in homes {
            std::fs::remove_dir_all(home).ok();
        }
    }

    fn fork_child(
        parent_id: &str,
        child_id: &str,
        parent: &Path,
        parent_len: usize,
        suffix: &str,
    ) -> (PathBuf, String) {
        let child = parent.parent().unwrap().join(format!(
            "rollout-2026-11-24T13-22-00-{child_id}_01a20d5d-9999-7000-8000-000000000010.jsonl"
        ));
        let meta = serde_json::json!({
            "type": "session_meta",
            "payload": {
                "id": child_id,
                "history_base": {
                    "thread_id": parent_id,
                    "end_ordinal_exclusive": 4,
                    "end_byte_offset": parent_len,
                }
            }
        })
        .to_string()
            + "\n";
        let text = format!("{meta}{suffix}");
        std::fs::write(&child, &text).unwrap();
        (child, text)
    }

    #[test]
    fn fork_parent_is_read_only_without_a_child_summary() {
        let parent_id = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
        let child_id = "01a20d5d-1111-7000-8000-000000000011";
        let home = scratch("fork-parent");
        let day = home.join("sessions/2026/11/24");
        let parent = day.join(format!("rollout-2026-11-24T13-21-15-{parent_id}.jsonl"));
        let parent_text = format!("{}{}", session_meta(parent_id), four_images(0));
        std::fs::write(&parent, &parent_text).unwrap();
        let (child, _) = fork_child(parent_id, child_id, &parent, parent_text.len(), "");

        shrink_rollout(&home, &child, ONE_RETAINED, 0).unwrap();

        assert_eq!(std::fs::read_to_string(&parent).unwrap(), parent_text);
        assert!(original_backup_files(&parent).is_empty());
        std::fs::remove_dir_all(home).ok();
    }

    #[test]
    fn child_summary_replaces_parent_images_without_rewriting_parent() {
        let parent_id = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
        let child_id = "01a20d5d-1111-7000-8000-000000000011";
        let home = scratch("fork-summary");
        let day = home.join("sessions/2026/11/24");
        let parent = day.join(format!("rollout-2026-11-24T13-21-15-{parent_id}.jsonl"));
        let parent_text = format!("{}{}", session_meta(parent_id), four_images(0));
        std::fs::write(&parent, &parent_text).unwrap();
        let summary = compaction_with_images(
            &(10..14)
                .map(|seed| noise_png(seed, 640, 480))
                .collect::<Vec<_>>(),
        );
        let (child, child_before) =
            fork_child(parent_id, child_id, &parent, parent_text.len(), &summary);

        shrink_rollout(&home, &child, ONE_RETAINED, 0).unwrap();

        assert_eq!(std::fs::read_to_string(&parent).unwrap(), parent_text);
        assert!(original_backup_files(&parent).is_empty());
        assert_ne!(std::fs::read_to_string(&child).unwrap(), child_before);
        assert!(!original_backup_files(&child).is_empty());
        std::fs::remove_dir_all(home).ok();
    }

    #[test]
    fn stale_cross_home_pointer_never_rewrites_the_other_home() {
        let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
        let home_a = scratch("stale-home-a");
        let home_b = scratch("stale-home-b");
        let day_a = home_a.join("sessions/2026/11/24");
        let day_b = home_b.join("sessions/2026/11/24");
        let file_a = day_a.join(format!("rollout-2026-11-24T13-21-15-{thread}.jsonl"));
        let file_b = day_b.join(format!("rollout-2026-11-24T13-21-15-{thread}.jsonl"));
        let original_a = format!("{}{}", session_meta(thread), four_images(0));
        let original_b = format!("{}{}", session_meta(thread), four_images(10));
        std::fs::write(&file_a, &original_a).unwrap();
        std::fs::write(&file_b, &original_b).unwrap();
        select_rollout(&home_b, thread, &file_a);
        let reserved = DEFAULT_BUDGET
            .max_chars
            .saturating_sub(ONE_RETAINED.max_chars);

        limit_rollout_blocking(&home_b, Some(thread), reserved);

        assert_eq!(std::fs::read_to_string(&file_a).unwrap(), original_a);
        assert_ne!(std::fs::read_to_string(&file_b).unwrap(), original_b);
        std::fs::remove_dir_all(home_a).ok();
        std::fs::remove_dir_all(home_b).ok();
    }

    #[test]
    fn mismatched_rollout_header_is_left_untouched() {
        let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
        let other = "01a20d5d-9999-7000-8000-000000000099";
        let home = scratch("wrong-header");
        let day = home.join("sessions/2026/11/24");
        let path = day.join(format!("rollout-2026-11-24T13-21-15-{thread}.jsonl"));
        let original = format!("{}{}", session_meta(other), four_images(0));
        std::fs::write(&path, &original).unwrap();
        select_rollout(&home, thread, &path);
        let reserved = DEFAULT_BUDGET
            .max_chars
            .saturating_sub(ONE_RETAINED.max_chars);

        limit_rollout_blocking(&home, Some(thread), reserved);

        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        assert!(original_backup_files(&path).is_empty());
        std::fs::remove_dir_all(home).ok();
    }

    #[test]
    fn attachment_budget_change_bypasses_the_scan_cache() {
        let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
        let home = scratch("cache-attachments");
        let day = home.join("sessions/2026/11/24");
        let path = day.join(format!("rollout-2026-11-24T13-21-15-{thread}.jsonl"));
        let original = format!(
            "{}{}",
            session_meta(thread),
            rollout(
                &(0..14)
                    .map(|seed| noise_png(seed, 640, 480))
                    .collect::<Vec<_>>()
            )
        );
        std::fs::write(&path, &original).unwrap();

        limit_rollout_blocking(&home, Some(thread), 0);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

        limit_rollout_blocking(&home, Some(thread), 10 * 1024 * 1024);
        assert_ne!(std::fs::read_to_string(&path).unwrap(), original);
        std::fs::remove_dir_all(home).ok();
    }

    #[test]
    #[ignore = "manual real-session image payload check"]
    fn real_rollout_copy_stays_under_budget() {
        let path = std::env::var_os("CCGUI_CODEX_IMAGE_FIXTURE")
            .map(PathBuf::from)
            .expect("set CCGUI_CODEX_IMAGE_FIXTURE to a copied rollout");
        let before_len = std::fs::metadata(&path).unwrap().len();
        let before_chars = scan_total(&scan_rollout(&path).unwrap());
        assert!(before_chars > DEFAULT_BUDGET.max_chars);

        shrink_file(&path, DEFAULT_BUDGET).unwrap();

        let after_chars = scan_total(&scan_rollout(&path).unwrap());
        assert!(
            after_chars <= DEFAULT_BUDGET.max_chars,
            "{after_chars} chars remained after shrinking"
        );
        assert_eq!(std::fs::metadata(&path).unwrap().len(), before_len);
    }
}
