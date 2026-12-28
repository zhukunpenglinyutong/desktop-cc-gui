use super::{
    backup::OriginalBackupWriter,
    compression::compress_to_target,
    journal,
    stream::{read_line_classified, scan_streamed_line},
    visit_image_urls, BufReader, ClassifiedLine, Digest, File, ImageBudget, ImageSpan, Path, Read,
    RewriteOutcome, RolloutScan, Seek, SeekFrom, Sha256, Value, MAX_PENDING_REWRITE_BYTES,
    STREAM_CHUNK_BYTES,
};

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

/// Small lines are staged together. A batch is counted only after both the
/// originals and the checked replacements have reached disk.
#[derive(Default)]
struct PendingBatch {
    changes: Vec<LineChange>,
    bytes: usize,
    images: usize,
}

impl PendingBatch {
    fn push(&mut self, change: LineChange, images: usize) {
        self.bytes = self
            .bytes
            .saturating_add(change.original.len())
            .saturating_add(change.replacement.len());
        self.changes.push(change);
        self.images += images;
    }

    fn flush(
        &mut self,
        path: &Path,
        writer: &mut OriginalBackupWriter,
        compressed: &mut usize,
    ) -> Result<(), String> {
        if self.changes.is_empty() {
            return Ok(());
        }
        writer.sync()?;
        apply_line_changes(path, &self.changes)?;
        *compressed = compressed.saturating_add(self.images);
        self.images = 0;
        self.bytes = 0;
        self.changes.clear();
        Ok(())
    }
}

/// Image positions span all replay segments. Both line formats must advance
/// them even when the current URL cannot be recompressed.
struct RewriteWindow<'a> {
    budget: ImageBudget,
    image_index: usize,
    compress_before: usize,
    saved_chars: &'a mut usize,
    target_savings: usize,
    target_bytes: usize,
}

impl RewriteWindow<'_> {
    fn complete(&self) -> bool {
        self.image_index >= self.compress_before || *self.saved_chars >= self.target_savings
    }

    fn next_image(&mut self, line_saved: usize) -> Option<usize> {
        let current = self.image_index;
        self.image_index += 1;
        (current < self.compress_before
            && self.saved_chars.saturating_add(line_saved) < self.target_savings)
            .then_some(current)
    }

    fn plan_small_line(
        &mut self,
        line: Vec<u8>,
        line_start: u64,
        line_number: u64,
        writer: &mut OriginalBackupWriter,
    ) -> Result<Option<(LineChange, usize)>, String> {
        let Ok(text) = std::str::from_utf8(&line) else {
            return Ok(None);
        };
        let Ok(mut value) = serde_json::from_str::<Value>(text) else {
            // Codex can leave a truncated final line after a hard kill. Keep
            // it byte-for-byte and shrink the lines that are still readable.
            return Ok(None);
        };
        let mut line_saved = 0usize;
        let mut line_compressed = 0usize;
        let mut backup_error = None;
        let first_image = self.image_index;
        visit_image_urls(&mut value, &mut |url| {
            let Some(current) = self.next_image(line_saved) else {
                return;
            };
            let Some(smaller) = compress_to_target(url, self.budget, self.target_bytes) else {
                return;
            };
            if let Err(error) = writer.write_one(line_number, current - first_image, url) {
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
            return Ok(None);
        }

        let mut replacement = serde_json::to_vec(&value)
            .map_err(|error| format!("serialize Codex rollout line: {error}"))?;
        drop(value);
        let (body, newline) = split_line_bytes(&line);
        // Codex's paginated history indexes the rollout by byte offset. Never
        // change a line's byte length: pad shorter JSON with spaces before the
        // newline, and leave a line untouched if its payload grew.
        if replacement.len() > body.len() {
            return Ok(None);
        }
        replacement.resize(body.len(), b' ');
        replacement.extend_from_slice(newline);
        debug_assert_eq!(replacement.len(), line.len());

        *self.saved_chars = self.saved_chars.saturating_add(line_saved);
        let change = LineChange {
            offset: line_start,
            original: line,
            replacement,
        };
        Ok(Some((change, line_compressed)))
    }

    fn rewrite_large_line(
        &mut self,
        path: &Path,
        line_start: u64,
        body_len: u64,
        total_len: u64,
        line_number: u64,
        writer: &mut OriginalBackupWriter,
    ) -> Result<usize, String> {
        let spans = scan_streamed_line(path, line_start, body_len)?.images;
        if spans.is_empty() {
            return Ok(0);
        }
        let before_hash = hash_file_range(path, line_start, total_len)?;
        let mut read_file = File::open(path)
            .map_err(|error| format!("open Codex rollout {}: {error}", path.display()))?;
        let mut line_saved = 0usize;
        let mut selected = Vec::new();
        let mut buffered = 0;
        for (index, span) in spans.iter().enumerate() {
            if self.next_image(line_saved).is_none() {
                continue;
            }
            let url = read_image_url(&mut read_file, span)?;
            let Some(smaller) = compress_to_target(&url, self.budget, self.target_bytes) else {
                continue;
            };
            if smaller.len() >= url.len() {
                continue;
            }
            writer.write_one(line_number, index, &url)?;
            line_saved = line_saved.saturating_add(url.len().saturating_sub(smaller.len()));
            // Keep only a bounded amount of encoded output, falling back to a
            // second encode for unusually large summaries.
            let cached = if buffered + smaller.len() <= MAX_PENDING_REWRITE_BYTES {
                buffered += smaller.len();
                Some(smaller)
            } else {
                None
            };
            selected.push((span, url.len(), cached));
        }
        if selected.is_empty() {
            return Ok(0);
        }
        writer.sync()?;
        let compressed = selected.len();
        let mut actual_saved = 0usize;
        journal::rewrite(path, |patch| {
            for (span, original_len, cached) in selected {
                let smaller = match cached {
                    Some(bytes) => bytes,
                    None => {
                        let url = read_image_url(&mut read_file, span)?;
                        compress_to_target(&url, self.budget, self.target_bytes)
                            .ok_or("changed image during rewrite")?
                    }
                };
                stage_quoted_replacement(patch, span, &smaller)?;
                actual_saved += original_len.saturating_sub(smaller.len());
            }
            if hash_file_range(path, line_start, total_len)? != before_hash {
                return Err("Codex rollout changed while preparing image rewrite".into());
            }
            Ok(())
        })?;
        *self.saved_chars = self.saved_chars.saturating_add(actual_saved);
        Ok(compressed)
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn rewrite_pass_window(
    path: &Path,
    scan: &RolloutScan,
    budget: ImageBudget,
    pending_limit: usize,
    image_start: usize,
    compress_before: usize,
    saved_chars: &mut usize,
    target_savings: usize,
    target_bytes: usize,
    keep_originals: bool,
) -> Result<Option<RewriteOutcome>, String> {
    let file = File::open(path)
        .map_err(|error| format!("open Codex rollout {}: {error}", path.display()))?;
    let mut reader = BufReader::new(
        file.try_clone()
            .map_err(|error| format!("clone Codex rollout reader: {error}"))?,
    );
    let mut offset = 0u64;
    let mut line_number = 0u64;

    let mut window = RewriteWindow {
        budget,
        image_index: image_start,
        compress_before,
        saved_chars,
        target_savings,
        target_bytes,
    };
    let mut compressed = 0usize;
    let mut pending = PendingBatch::default();
    let mut writer = OriginalBackupWriter::new(path, keep_originals);

    while offset < scan.snapshot_len && !window.complete() {
        let line_start = offset;
        let Some(classified) = read_line_classified(&mut reader, scan.snapshot_len - offset)
            .map_err(|error| format!("read Codex rollout {}: {error}", path.display()))?
        else {
            break;
        };

        offset = offset.saturating_add(classified.len());
        line_number += 1;
        let Some(count) = scan.active_offsets.get(&line_start) else {
            continue;
        };
        if line_start < scan.shared_end {
            window.image_index = window.image_index.saturating_add(*count);
            continue;
        }
        match classified {
            ClassifiedLine::Large {
                body_len,
                total_len,
            } => {
                compressed += window.rewrite_large_line(
                    path,
                    line_start,
                    body_len,
                    total_len,
                    line_number,
                    &mut writer,
                )?;
            }
            ClassifiedLine::Small(line) => {
                let Some((change, images)) =
                    window.plan_small_line(line, line_start, line_number, &mut writer)?
                else {
                    continue;
                };
                pending.push(change, images);
                if pending.bytes >= pending_limit.max(1) {
                    pending.flush(path, &mut writer, &mut compressed)?;
                }
            }
        }
    }
    pending.flush(path, &mut writer, &mut compressed)?;

    if compressed == 0 {
        writer.discard();
        return Ok(None);
    }
    Ok(Some(RewriteOutcome {
        compressed,
        backup_path: writer.path().map(Path::to_path_buf),
    }))
}

fn hash_file_range(path: &Path, start: u64, len: u64) -> Result<[u8; 32], String> {
    let mut file = File::open(path)
        .map_err(|error| format!("open Codex rollout {}: {error}", path.display()))?;
    file.seek(SeekFrom::Start(start))
        .map_err(|error| format!("seek Codex rollout {}: {error}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; STREAM_CHUNK_BYTES];
    let mut remaining = len;
    while remaining > 0 {
        let take = (remaining as usize).min(buffer.len());
        file.read_exact(&mut buffer[..take])
            .map_err(|error| format!("hash Codex rollout {}: {error}", path.display()))?;
        hasher.update(&buffer[..take]);
        remaining = remaining.saturating_sub(take as u64);
    }
    Ok(hasher.finalize().into())
}

fn read_image_url(file: &mut File, span: &ImageSpan) -> Result<String, String> {
    let raw_len = span
        .end
        .checked_sub(span.start)
        .and_then(|len| usize::try_from(len).ok())
        .ok_or_else(|| "invalid image URL span".to_string())?;
    if raw_len < 2 {
        return Err("invalid image URL span".to_string());
    }
    if raw_len - 2 == span.chars {
        let mut bytes = vec![0u8; raw_len - 2];
        file.seek(SeekFrom::Start(span.start + 1))
            .map_err(|error| format!("seek image URL: {error}"))?;
        file.read_exact(&mut bytes)
            .map_err(|error| format!("read image URL: {error}"))?;
        return String::from_utf8(bytes).map_err(|_| "image URL is not UTF-8".to_string());
    }
    let mut raw = vec![0u8; raw_len];
    file.seek(SeekFrom::Start(span.start))
        .map_err(|error| format!("seek image URL: {error}"))?;
    file.read_exact(&mut raw)
        .map_err(|error| format!("read image URL: {error}"))?;
    serde_json::from_slice::<String>(&raw).map_err(|error| format!("decode image URL: {error}"))
}

fn stage_quoted_replacement(
    patch: &mut journal::Patch<'_>,
    span: &ImageSpan,
    url: &str,
) -> Result<(), String> {
    let len = span
        .end
        .checked_sub(span.start)
        .ok_or("invalid image URL span")?;
    if url.len() as u64 + 2 > len {
        return Err("compressed image URL grew past its source span".into());
    }
    let bytes = b"\""
        .as_slice()
        .chain(url.as_bytes())
        .chain(b"\"".as_slice())
        .chain(std::io::repeat(b' '));
    patch
        .replace(span.start, len, bytes)
        .map_err(|e| e.to_string())
}

fn apply_line_changes(path: &Path, changes: &[LineChange]) -> Result<(), String> {
    journal::rewrite(path, |patch| {
        for change in changes {
            patch.replace_checked(change.offset, &change.original, &change.replacement)?;
        }
        Ok(())
    })
}
