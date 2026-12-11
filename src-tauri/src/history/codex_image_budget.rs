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
const MAX_PENDING_REWRITE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
struct ScanStamp {
    len: u64,
    modified: Option<SystemTime>,
}

static SCANNED: LazyLock<Mutex<HashMap<std::path::PathBuf, ScanStamp>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn scan_stamp(metadata: &std::fs::Metadata) -> ScanStamp {
    ScanStamp {
        len: metadata.len(),
        modified: metadata.modified().ok(),
    }
}

fn already_scanned(path: &Path, stamp: ScanStamp) -> bool {
    SCANNED
        .lock()
        .ok()
        .and_then(|scanned| scanned.get(path).copied())
        == Some(stamp)
}

fn remember_scan(path: &Path, metadata: &std::fs::Metadata) {
    if let Ok(mut scanned) = SCANNED.lock() {
        scanned.insert(path.to_path_buf(), scan_stamp(metadata));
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
pub(crate) async fn limit_rollout(session_id: Option<&str>) {
    let Some(session_id) = session_id.filter(|id| !id.trim().is_empty()) else {
        return;
    };
    let session_id = session_id.to_string();
    match tauri::async_runtime::spawn_blocking(move || limit_rollout_blocking(Some(&session_id)))
        .await
    {
        Ok(()) => {}
        Err(error) => eprintln!("[codex-image-budget] background task failed: {error}"),
    }
}

/// Best-effort variant for callers already running inside a blocking worker.
pub(crate) fn limit_rollout_blocking(session_id: Option<&str>) {
    if let Err(error) = try_limit_rollout(session_id) {
        eprintln!("[codex-image-budget] skipped: {error}");
    }
}

fn try_limit_rollout(session_id: Option<&str>) -> Result<(), String> {
    let Some(session_id) = session_id.filter(|id| !id.trim().is_empty()) else {
        return Ok(());
    };
    let home = crate::engine::codex_home();
    let Some(path) = crate::engine::codex_usage::rollout_path(&home, session_id) else {
        return Ok(());
    };
    let before = std::fs::metadata(&path)
        .ok()
        .map(|metadata| scan_stamp(&metadata));
    if before.is_some_and(|stamp| already_scanned(&path, stamp)) {
        return Ok(());
    }
    shrink_file(&path, DEFAULT_BUDGET)?;
    if let Ok(metadata) = std::fs::metadata(&path) {
        remember_scan(&path, &metadata);
    }
    Ok(())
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
    /// Images before the last compaction are no longer replayed by Codex.
    active_start: u64,
    sizes: Vec<usize>,
}

fn scan_rollout(path: &Path) -> Result<RolloutScan, String> {
    let file = File::open(path)
        .map_err(|error| format!("open Codex rollout {}: {error}", path.display()))?;
    let len = file
        .metadata()
        .map_err(|error| format!("stat Codex rollout {}: {error}", path.display()))?
        .len();
    let mut reader = BufReader::new(
        file.try_clone()
            .map_err(|error| format!("clone Codex rollout reader: {error}"))?,
    );
    let mut offset = 0u64;
    let mut active_start = 0u64;
    let mut sizes = Vec::new();
    let mut line = Vec::new();
    while offset < len {
        line.clear();
        let read = (&mut reader)
            .take(len - offset)
            .read_until(b'\n', &mut line)
            .map_err(|error| format!("read Codex rollout {}: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        let line_start = offset;
        offset = offset.saturating_add(read as u64);
        let Ok(text) = std::str::from_utf8(&line) else {
            continue;
        };
        if text.contains("compacted") {
            if let Ok(mut value) = serde_json::from_str::<Value>(text) {
                if is_compaction(&value) {
                    sizes.clear();
                    // The summary's replacement_history is replayed by Codex;
                    // count and rewrite images in the compaction line too.
                    active_start = line_start;
                    visit_image_urls(&mut value, &mut |url| sizes.push(url.len()));
                    continue;
                }
            }
        }
        if text.contains("data:") {
            if let Ok(mut value) = serde_json::from_str::<Value>(text) {
                visit_image_urls(&mut value, &mut |url| sizes.push(url.len()));
            }
        }
    }
    Ok(RolloutScan {
        snapshot_len: len,
        active_start,
        sizes,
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

fn compress_data_url(raw: &str, budget: ImageBudget) -> Option<String> {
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
    if mime.eq_ignore_ascii_case("image/jpeg")
        && image.width() <= budget.max_edge
        && image.height() <= budget.max_edge
        && decoded.len() <= STALE_JPEG_TARGET_BYTES
    {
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

struct OriginalImage {
    line: u64,
    url: String,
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

    fn append(&mut self, originals: &[OriginalImage]) -> Result<(), String> {
        if originals.is_empty() {
            return Ok(());
        }
        if self.file.is_none() {
            let path = originals_backup_path(&self.source)?;
            let file = super::edit::create_private_backup_file(&path)?;
            self.file = Some(file);
            self.path = Some(path);
        }
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| "image backup file is unavailable".to_string())?;
        for original in originals {
            serde_json::to_writer(
                &mut *file,
                &serde_json::json!({
                    "source": self.source.file_name().map(|name| name.to_string_lossy()).unwrap_or_default(),
                    "line": original.line,
                    "url": original.url,
                }),
            )
            .map_err(|error| format!("encode image original backup: {error}"))?;
            file.write_all(b"\n")
                .map_err(|error| format!("write image original backup: {error}"))?;
        }
        file.sync_all()
            .map_err(|error| format!("flush image original backup: {error}"))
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
    originals: &mut Vec<OriginalImage>,
    compressed: &mut usize,
) -> Result<(), String> {
    if modifications.is_empty() {
        return Ok(());
    }
    writer.append(originals)?;
    apply_line_changes(path, modifications)?;
    *compressed = compressed.saturating_add(originals.len());
    modifications.clear();
    originals.clear();
    Ok(())
}

fn rewrite_pass(
    path: &Path,
    scan: &RolloutScan,
    budget: ImageBudget,
) -> Result<Option<RewriteOutcome>, String> {
    rewrite_pass_with_limit(path, scan, budget, MAX_PENDING_REWRITE_BYTES)
}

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

    let file = File::open(path)
        .map_err(|error| format!("open Codex rollout {}: {error}", path.display()))?;
    let mut reader = BufReader::new(
        file.try_clone()
            .map_err(|error| format!("clone Codex rollout reader: {error}"))?,
    );
    let mut offset = 0u64;
    let mut line_number = 0u64;
    let mut image_index = 0usize;
    let mut saved_chars = 0usize;
    let mut compressed = 0usize;
    let mut modifications = Vec::new();
    let mut originals = Vec::new();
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
        if line_start < scan.active_start {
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
        let mut line_originals = Vec::new();
        let mut line_saved = 0usize;
        visit_image_urls(&mut value, &mut |url| {
            let current = image_index;
            image_index += 1;
            if current >= compress_before
                || saved_chars.saturating_add(line_saved) >= target_savings
            {
                return;
            }
            let Some(smaller) = compress_data_url(url, budget) else {
                return;
            };
            let saved = url.len().saturating_sub(smaller.len());
            line_saved = line_saved.saturating_add(saved);
            line_originals.push(url.clone());
            *url = smaller;
        });
        if line_originals.is_empty() {
            continue;
        }

        let replacement_body = serde_json::to_string(&value)
            .map_err(|error| format!("serialize Codex rollout line: {error}"))?;
        let (body, newline) = split_line_bytes(&line);
        // Codex's paginated history indexes the rollout by byte offset. Never
        // change a line's byte length: pad shorter JSON with spaces before the
        // newline, and leave a line untouched if its payload grew.
        if replacement_body.len() > body.len() {
            continue;
        }
        let mut replacement = Vec::with_capacity(line.len());
        replacement.extend_from_slice(replacement_body.as_bytes());
        replacement.resize(body.len(), b' ');
        replacement.extend_from_slice(newline);
        debug_assert_eq!(replacement.len(), line.len());

        pending_bytes = pending_bytes
            .saturating_add(line.len())
            .saturating_add(replacement.len())
            .saturating_add(line_originals.iter().map(String::len).sum::<usize>());
        saved_chars = saved_chars.saturating_add(line_saved);
        modifications.push(LineChange {
            offset: line_start,
            original: line.clone(),
            replacement,
        });
        originals.extend(line_originals.into_iter().map(|url| OriginalImage {
            line: line_number,
            url,
        }));
        if pending_bytes >= pending_limit.max(1) {
            flush_rewrite_batch(
                path,
                &mut writer,
                &mut modifications,
                &mut originals,
                &mut compressed,
            )?;
            pending_bytes = 0;
        }
    }
    flush_rewrite_batch(
        path,
        &mut writer,
        &mut modifications,
        &mut originals,
        &mut compressed,
    )?;

    if compressed == 0 {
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
        let mut current = vec![0u8; change.original.len()];
        file.read_exact(&mut current)
            .map_err(|error| format!("verify Codex rollout line: {error}"))?;
        if current != change.original {
            return Err("Codex rollout changed while preparing image rewrite".to_string());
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

fn shrink_file(path: &Path, budget: ImageBudget) -> Result<(), String> {
    // Fail before spending seconds re-encoding images when the destination is
    // unsafe to write (read-only file, symlinked CODEX_HOME, ...).
    validate_rewrite_target(path)?;
    let initial = scan_rollout(path)?;
    let before_chars = scan_total(&initial);
    if before_chars <= budget.max_chars || initial.sizes.len() <= 1 {
        return Ok(());
    }

    let mut compressed = 0usize;
    let mut current = budget;
    for phase in 0..2 {
        let scan = scan_rollout(path)?;
        if scan_total(&scan) <= budget.max_chars {
            break;
        }
        if let Some(outcome) = rewrite_pass(path, &scan, current)? {
            compressed += outcome.compressed;
            if let Some(backup) = outcome.backup_path {
                eprintln!(
                    "[codex-image-budget] saved {} originals to {}",
                    outcome.compressed,
                    backup.display(),
                );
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
        }
    }

    if compressed == 0 {
        return Ok(());
    }
    let after_chars = scan_rollout(path)
        .map(|scan| scan_total(&scan))
        .unwrap_or(before_chars);
    eprintln!(
        "[codex-image-budget] {}: {} tool images, {:.1} MiB -> {:.1} MiB ({} downscaled; file length preserved)",
        path.display(),
        initial.sizes.len(),
        before_chars as f64 / (1024.0 * 1024.0),
        after_chars as f64 / (1024.0 * 1024.0),
        compressed,
    );
    Ok(())
}

/// Image originals are sidecars created by this module. They stay until the
/// session is deleted, so later trims never lose images added after the first.
pub(super) fn original_backup_files(source: &Path) -> Vec<PathBuf> {
    let (Some(parent), Some(name)) = (source.parent(), source.file_name()) else {
        return Vec::new();
    };
    let prefix = format!("{}.ccgui-originals-", name.to_string_lossy());
    let mut found = HashSet::new();
    collect_original_backups(parent, &prefix, &mut found);
    // Codex's native archive moves only the rollout. Search both trees by the
    // stable rollout filename so the sidecar remains discoverable after that.
    if let Some(home) = source.ancestors().skip(1).find_map(|ancestor| {
        matches!(
            ancestor.file_name().and_then(|name| name.to_str()),
            Some("sessions" | "archived_sessions")
        )
        .then(|| ancestor.parent().map(Path::to_path_buf))
        .flatten()
    }) {
        for root in [home.join("sessions"), home.join("archived_sessions")] {
            collect_original_backups(&root, &prefix, &mut found);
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
        assert!(!already_scanned(&path, stamp));

        remember_scan(&path, &metadata);
        assert!(already_scanned(&path, stamp));

        std::fs::write(&path, b"two-longer").unwrap();
        let changed = std::fs::metadata(&path).unwrap();
        assert!(!already_scanned(&path, scan_stamp(&changed)));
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
            max_chars: 1,
            retained_chars: 8 * 1024 * 1024,
            retained_count: 2,
            max_edge: 640,
            quality: 78,
        };

        shrink_file(&path, budget).unwrap();
        let first = std::fs::read(&path).unwrap();
        let backups = original_backup_files(&path);
        assert_eq!(backups.len(), 1);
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
