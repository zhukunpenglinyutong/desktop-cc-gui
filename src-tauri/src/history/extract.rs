use super::{content_text, parse_ts_ms_str, Message};
use base64::Engine as _;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::collections::HashSet;
use std::io::{self, BufRead, Read};
use std::path::{Path, PathBuf};

mod codex_import;

pub struct ParsedSession {
    pub messages: Vec<Message>,
}

/// Parse a native session file into the minimal message list. Bad lines are
/// skipped individually.
pub fn parse_session_file(
    engine: &str,
    path: &Path,
    accepted_internal_frames: &HashSet<String>,
) -> Result<ParsedSession, String> {
    parse_with_images(engine, path, accepted_internal_frames, ImageMode::Collect)
}

/// The text index needs the same row positions, but no Codex tool payloads.
pub(super) fn parse_for_index(
    engine: &str,
    path: &Path,
    accepted_internal_frames: &HashSet<String>,
) -> Result<ParsedSession, String> {
    parse_with_images(engine, path, accepted_internal_frames, text_only_mode(engine))
}

fn text_only_mode(engine: &str) -> ImageMode {
    if engine == "codex" {
        ImageMode::SkipDataUrls
    } else {
        ImageMode::Collect
    }
}

fn parse_with_images(
    engine: &str,
    path: &Path,
    accepted_internal_frames: &HashSet<String>,
    mode: ImageMode,
) -> Result<ParsedSession, String> {
    if engine == "agy" {
        return Ok(super::agy::parse_agy_session(path, accepted_internal_frames));
    }
    if engine == "opencode" {
        return parse_opencode_session(path, accepted_internal_frames);
    }
    let _guard = (engine == "codex").then(|| super::codex_image_budget::read_guard(path)).transpose()?;
    let reader = open_line_reader(engine, path)?;
    try_collect_session(
        reader,
        &extractor_for(engine, mode),
        accepted_internal_frames,
    ).map_err(|e| format!("read {}: {e}", path.display()))
}

#[cfg(test)]
thread_local! {
    pub(super) static EXPORT_AFTER_FIRST_LINE_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

fn export_engine_label(engine: &str) -> &str {
    match engine {
        "claude" => "Claude",
        "codex" => "Codex",
        _ => engine,
    }
}

/// Read one bounded snapshot. Count raw bytes below buffering and zstd so a
/// short read ending exactly at a record or frame boundary cannot look complete.
pub(crate) fn parse_session_file_for_export(
    engine: &str,
    path: &Path,
    accepted_internal_frames: &HashSet<String>,
) -> Result<ParsedSession, String> {
    if engine == "agy" {
        return super::agy::parse_agy_session_for_export(path, accepted_internal_frames);
    }
    if engine == "opencode" {
        return parse_opencode_session_strict(path, accepted_internal_frames);
    }
    let _guard = (engine == "codex").then(|| super::codex_image_budget::read_guard(path)).transpose()?;
    let file = std::fs::File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let source = path.display().to_string();
    let label = export_engine_label(engine);
    let inspect_error = |e| format!("incomplete {label} transcript {source}: inspect source: {e}");
    let before = file.metadata().map_err(inspect_error)?;
    let mut raw = (&file).take(before.len());
    let parsed = parse_export_stream(engine, Some(path), &mut raw, accepted_internal_frames);
    // A parse error can stop early even on a stable file. Preserve that line
    // error unless the source itself changed while we were reading it.
    let unchanged = match export_source_unchanged(&file, &before, path) {
        Ok(same) => same,
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(inspect_error(e)),
    };
    if !unchanged || (parsed.is_ok() && raw.limit() != 0) {
        return Err(format!("incomplete {label} transcript {source}: source changed during read; retry export"));
    }
    parsed
}

fn export_source_unchanged(
    file: &std::fs::File,
    before: &std::fs::Metadata,
    path: &Path,
) -> io::Result<bool> {
    let after = file.metadata()?;
    if before.len() != after.len() || before.modified()? != after.modified()? {
        return Ok(false);
    }
    // A rename can leave the original handle and even the path's length and
    // timestamp unchanged. Compare the path's identity while it is still open.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let current = std::fs::metadata(path)?;
        Ok(before.dev() == current.dev() && before.ino() == current.ino()
            && before.ctime() == current.ctime() && before.ctime_nsec() == current.ctime_nsec())
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use super::edit::windows_file_identity;
        let current = std::fs::File::options().access_mode(0).open(path)?;
        Ok(windows_file_identity(file)? == windows_file_identity(&current)?)
    }
}

/// Remote Codex bytes have already been decompressed. DSH always uses zstd.
pub(super) fn parse_session_bytes_for_export(
    engine: &str,
    bytes: &[u8],
    accepted_internal_frames: &HashSet<String>,
) -> Result<ParsedSession, String> {
    if matches!(engine, "agy" | "opencode") {
        return Err(format!("{engine} export requires a local session path"));
    }
    parse_export_stream(engine, None, bytes, accepted_internal_frames)
}

/// Validate visible message structure before the tolerant history extractors
/// can turn a malformed record into a silently missing turn. Tool payloads
/// have their own schemas and are not recursively interpreted as messages.
fn validate_export_message(engine: &str, value: &Value) -> Result<(), String> {
    let message = match (engine, type_str(value)) {
        ("pi" | "omp", "message") => &value["message"],
        ("claude", "user" | "assistant") if value["isMeta"] != true => &value["message"],
        ("codex", "response_item") => match value["payload"]["type"].as_str() {
            Some("message") => &value["payload"],
            Some(_) => return Ok(()),
            None => return Err("invalid response item".into()),
        },
        _ => return Ok(()),
    };
    match message.get("role") {
        None if engine == "claude" => {} // Claude may use the outer role.
        Some(Value::String(role)) if !role.is_empty() => {
            if !matches!(role.as_str(), "user" | "assistant") {
                return Ok(());
            }
        }
        _ => return Err("missing or invalid message role".into()),
    }
    let parts = match &message["content"] {
        Value::String(_) => return Ok(()),
        Value::Array(parts) => parts,
        _ => return Err("missing or invalid message content".into()),
    };
    for part in parts {
        let kind = type_str(part);
        if kind.is_empty() {
            return Err("missing or invalid content block type".into());
        }
        if (kind == "text" || (engine == "codex" && matches!(kind, "input_text" | "output_text")))
            && !part["text"].is_string()
        {
            return Err(format!("{kind} block requires a string text payload"));
        }
    }
    Ok(())
}

fn parse_export_stream(
    engine: &str,
    path: Option<&Path>,
    raw: impl Read,
    accepted_internal_frames: &HashSet<String>,
) -> Result<ParsedSession, String> {
    let label = export_engine_label(engine);
    let source = path.map_or_else(|| "remote".to_string(), |path| path.display().to_string());
    let reader = line_reader(engine, path, raw).map_err(|e| format!("zstd {source}: {e}"))?;
    let extract = extractor_for(engine, ImageMode::Collect);
    let mut rows = Vec::new();
    let mut emit = |value: &Value| {
        for row in extract(value) {
            if let Some(row) = normalize_extracted_row(row, accepted_internal_frames) {
                rows.push(row);
            }
        }
    };
    for (line, text) in reader.lines().enumerate() {
        let text = text.map_err(|error| {
            format!("incomplete {label} transcript {source} line {}: {error}", line + 1)
        })?;
        #[cfg(test)]
        if line == 0 {
            if let Some(hook) = EXPORT_AFTER_FIRST_LINE_HOOK.with(|h| h.borrow_mut().take()) {
                hook();
            }
        }
        let trimmed = text.trim_start_matches('\u{feff}').trim();
        if trimmed.is_empty() {
            continue;
        }
        let value = serde_json::from_str::<Value>(trimmed).map_err(|error| {
            format!("incomplete {label} transcript {source} line {}: {error}", line + 1)
        })?;
        validate_export_message(engine, &value).map_err(|error| {
            format!("incomplete {label} transcript {source} line {}: {error}", line + 1)
        })?;
        emit(&value);
    }
    // Flush any deferred extractor state (e.g. Codex's pending assistant row).
    emit(&Value::Null);
    if engine == "claude" && rows.is_empty() {
        return Err(format!("incomplete Claude transcript {source}: no messages parsed"));
    }
    Ok(fold_rows(rows))
}

/// Everything the sidebar needs from a scan: title/preview/timestamps/count.
/// 标题和消息摘要在同一次流式读取中提取，不加载完整消息或图片数据。
pub struct ScanSummary {
    /// None 表示没有原生改名记录，Some(空串) 表示显式清空名称。
    pub native_title: Option<String>,
    pub native_title_error: Option<String>,
    pub title: String,
    pub preview: String,
    pub first_ts: Option<i64>,
    pub last_ts: Option<i64>,
    pub message_count: i64,
}

/// The scan-time parse: same line walk as `parse_session_file`, but folds
/// each row into a bounded accumulator instead of a Vec<Message>. Count
/// image-only turns without constructing data URLs or resolving blob files.
pub fn scan_summary_file(
    engine: &str,
    path: &Path,
    accepted_internal_frames: &HashSet<String>,
) -> Result<ScanSummary, String> {
    if engine == "agy" {
        return Ok(super::agy::scan_agy_summary(path, accepted_internal_frames));
    }
    if engine == "opencode" {
        return scan_opencode_summary(path, accepted_internal_frames);
    }
    let _guard = (engine == "codex").then(|| super::codex_image_budget::read_guard(path)).transpose()?;
    let reader = open_line_reader(engine, path)?;
    let mut acc = ScanAcc::default();
    let native_title = std::cell::RefCell::new(None);
    let extract = extractor_for(engine, ImageMode::SkipDataUrls);
    let observing: LineExtractor<'_> = Box::new(|value| {
        if engine == "claude" {
            if let Some(title) = super::claude_sessions::title_record(value, path) {
                *native_title.borrow_mut() = Some(title.trim().to_string());
            }
        }
        extract(value)
    });
    walk_lines(reader, &observing, accepted_internal_frames, |_, row| acc.accept(row))
        .map_err(|e| format!("read {}: {e}", path.display()))?;
    drop(observing);
    let mut summary = acc.finish();
    if engine == "claude" {
        let title = match native_title.into_inner() {
            Some(title) => Ok(Some(title)),
            None => super::claude_sessions::read_sidecar_title(path),
        };
        match title {
            Ok(title) => summary.native_title = title,
            Err(error) => summary.native_title_error = Some(error),
        }
    }
    Ok(summary)
}

/// DSH always uses zstd. Codex compresses older rollouts in place.
///
/// dsh 的压缩不是可选项：`Decoder` 默认**跨帧拼接到 EOF**（`single_frame()` 才是
/// 只读第一帧），而真实转录本的第 1 帧通常只有 header 一行（实测：7.4 MB / 3 887
/// 帧 / 首帧 216 B）。分叉也要按行读这个文件（`engine::fork_dsh`），所以按 crate
/// 可见性暴露出去——两处各包一层 zstd 解码必然漂移。
pub(crate) fn open_line_reader(engine: &str, path: &Path) -> Result<Box<dyn BufRead>, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    line_reader(engine, Some(path), file).map_err(|e| format!("zstd {}: {e}", path.display()))
}

fn line_reader<'a>(engine: &str, path: Option<&Path>, raw: impl Read + 'a) -> io::Result<Box<dyn BufRead + 'a>> {
    if engine == "dsh" || (engine == "codex" && path.is_some_and(crate::engine::codex_usage::compressed_rollout)) {
        let decoder = zstd::stream::read::Decoder::new(raw)?;
        Ok(Box::new(io::BufReader::new(decoder)))
    } else {
        Ok(Box::new(io::BufReader::new(raw)))
    }
}

/// Image payloads: the reader renders them, the scanner must not build them.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum ImageMode {
    Collect,
    SkipDataUrls,
}

/// Image presence affects whether an otherwise empty message is visible.
/// Only the reader needs its bytes, so keep that work behind a lazy callback.
#[derive(Default)]
struct RowImages {
    urls: Vec<String>,
    omitted: bool,
}

impl RowImages {
    fn record(&mut self, mode: ImageMode, load: impl FnOnce() -> Option<String>) {
        match mode {
            ImageMode::SkipDataUrls => self.omitted = true,
            ImageMode::Collect => self.urls.extend(load()),
        }
    }

    fn is_empty(&self) -> bool {
        !self.omitted && self.urls.is_empty()
    }

    fn into_row(self, role: &str, text: String, ts: Option<String>) -> LineRow {
        LineRow {
            images: self.urls,
            images_omitted: self.omitted,
            ..LineRow::new(role, text, ts)
        }
    }
}

type LineExtractor<'a> = Box<dyn Fn(&Value) -> LineRows + 'a>;

fn extractor_for(engine: &str, images: ImageMode) -> LineExtractor<'static> {
    if engine == "dsh" {
        Box::new(extract_dsh_line)
    } else if engine == "codex" {
        codex_import::extractor(images)
    } else if engine == "codebuddy" {
        Box::new(move |value| extract_codebuddy_line(value, images))
    } else if engine == "claude" {
        // Local slash commands span several user lines. `Fn` extractors can't
        // capture `&mut`, so the window lives in a Cell across calls.
        let local_command = std::cell::Cell::new(false);
        Box::new(move |value| {
            // The compaction summary is a `user` line the CLI labels with its
            // own marker; the model only writes the body (issue #1603). Tag it
            // before the local-command window runs: a summary that follows a
            // local command must not be swallowed as CLI chrome, and it is
            // host bookkeeping rather than a user prompt.
            if is_claude_compact_summary(value) {
                return claude_compact_summary_rows(value, images);
            }
            let mut open = local_command.get();
            let drop_line = claude_drop_local_command(value, &mut open);
            local_command.set(open);
            if drop_line {
                return Vec::new();
            }
            extract_claude_line(value, images)
        })
    } else {
        let engine = engine.to_string();
        Box::new(move |value| extract_line_messages(&engine, value, images))
    }
}

/// Shared role tag for compaction summaries. The timeline draws it as one grey
/// line ("Conversation compacted") instead of the user bubble it used to render
/// as; the frontend mirrors this constant in `internal-rows.ts`, so the two
/// strings must stay identical. Claude Code tags the row in the transcript
/// itself (`isCompactSummary`); Codex writes the summary as an ordinary
/// assistant turn and `codex_import::Compaction` folds it onto its `compacted`.
const COMPACT_SUMMARY_ROLE: &str = "__compact_summary__";

/// True for the compaction summary the CLI writes into the transcript after
/// `compact_boundary`. The marker is the CLI's own (`isCompactSummary: true`,
/// next to `isVisibleInTranscriptOnly: true`) — model output never carries it —
/// so it identifies the row by structure, not by its text.
fn is_claude_compact_summary(value: &Value) -> bool {
    type_str(value) == "user"
        && value.get("isCompactSummary").and_then(Value::as_bool) == Some(true)
}

/// Extract a line, then retag its user row. The summary body sits in the
/// ordinary user content, so the blocks still walk the shared claude path.
fn claude_compact_summary_rows(value: &Value, images: ImageMode) -> LineRows {
    let mut rows = extract_claude_line(value, images);
    for row in &mut rows {
        if row.role == "user" {
            row.role = COMPACT_SUMMARY_ROLE.to_string();
        }
    }
    rows
}

/// Plain text of a Claude user turn, ignoring tool results and images.
fn claude_plain_user_text(value: &Value) -> Option<String> {
    if type_str(value) != "user" {
        return None;
    }
    let content = value.get("message")?.get("content");
    match content {
        Some(Value::Array(blocks)) => {
            let mut text = String::new();
            for block in blocks {
                if block.get("type").and_then(Value::as_str) != Some("text") {
                    continue;
                }
                if let Some(t) = block.get("text").and_then(Value::as_str) {
                    text.push_str(t);
                }
            }
            Some(text)
        }
        other => Some(content_text(other)),
    }
}

fn wrapped_tag_only(text: &str, tag: &str) -> bool {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let trimmed = text.trim();
    let Some(inner) = trimmed.strip_prefix(&open) else {
        return false;
    };
    let Some(body) = inner.strip_suffix(&close) else {
        return false;
    };
    !body.contains(&open)
}

/// Claude Code logs local slash commands (`/model`, `/login`, `/clear`) as
/// CLI chrome: a `<local-command-caveat>` line, the command envelope, and
/// sometimes `<local-command-stdout>`. None of that belongs in the
/// conversation. The caveat opens a window that swallows the envelope until
/// the next real user turn. Skill commands have no caveat, so `/name args`
/// still shows as what was typed.
fn claude_drop_local_command(value: &Value, open: &mut bool) -> bool {
    let Some(text) = claude_plain_user_text(value) else {
        return false;
    };
    let trimmed = text.trim();
    if trimmed.starts_with("<local-command-caveat>") {
        *open = true;
        return true;
    }
    if wrapped_tag_only(trimmed, "local-command-stdout") {
        return true;
    }
    if *open {
        // Tool-result turns carry no plain text. Leave them for the extractor
        // and keep the window open until the next real prompt.
        if trimmed.is_empty() {
            return false;
        }
        if super::slash_command_envelope_only(trimmed) {
            return true;
        }
        // isMeta expansions inside the window are not the user's next prompt.
        if value.get("isMeta").and_then(Value::as_bool) == Some(true) {
            return true;
        }
        *open = false;
    }
    false
}

/// Line-loop skeleton shared by the full parse and the scan summary: decode
/// one NDJSON line, extract rows, normalize, hand each to `consume`.
/// Returns `true` when an incomplete/truncated Codex `response_item` line was
/// skipped. Browsing may ignore the signal; export callers must fail closed.
///
/// `line` 是该行在文件里的行号（0 起），随每条 row 一起交给 `consume`：会话
/// 分叉要按"锚点轮结束在第几行"复制前缀，行号只有在这一层拿得到（row 一旦
/// 折进 `Message` 就与源码位置脱钩了）。
fn walk_lines(
    reader: impl BufRead,
    extract: &LineExtractor<'_>,
    accepted_internal_frames: &HashSet<String>,
    mut consume: impl FnMut(usize, LineRow),
) -> std::io::Result<bool> {
    let mut incomplete_response_item = false;
    let mut emit = |line, value: &Value| {
        for row in extract(value) {
            if let Some(row) = normalize_extracted_row(row, accepted_internal_frames) {
                consume(line, row);
            }
        }
    };
    // Malformed JSON or non-UTF8 is a bad record. A stream error (including
    // truncated zstd) must stop the scan before a partial title is cached.
    for (line, bytes) in reader.split(b'\n').enumerate() {
        let bytes = bytes?;
        let Ok(text) = std::str::from_utf8(&bytes) else { continue };
        let trimmed = text.trim_start_matches('\u{feff}').trim();
        if trimmed.is_empty() || !trimmed.contains("\"type\"") {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            if trimmed.contains("\"response_item") {
                incomplete_response_item = true;
            }
            continue;
        };
        emit(line, &value);
    }
    // A null value cannot be a typed transcript record. At EOF it flushes
    // the Codex extractor's one pending assistant message, including when
    // reading a still-open rollout. Fork anchors are never deferred.
    emit(usize::MAX, &Value::Null);
    Ok(incomplete_response_item)
}

#[cfg(test)]
mod walk_lines_signal_tests {
    use super::*;

    const CODEX_USER_RECORD: &str = r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"hello"}]}}"#;
    const CODEX_COMPLETE_ASSISTANT_RECORD: &str = r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"complete"}]}}"#;
    const CODEX_TRUNCATED_ASSISTANT_RECORD: &str = r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"truncated"}]}"#;

    fn walk_codex(input: &str) -> (bool, ParsedSession) {
        let extract = extractor_for("codex", ImageMode::Collect);
        let mut rows = Vec::new();
        let incomplete = walk_lines(
            std::io::Cursor::new(input),
            &extract,
            &HashSet::new(),
            |_, row| rows.push(row),
        )
        .unwrap();
        (incomplete, fold_rows(rows))
    }

    #[test]
    fn incomplete_codex_response_item_alone_signals_and_stays_tolerant() {
        let (incomplete, parsed) = walk_codex(CODEX_TRUNCATED_ASSISTANT_RECORD);
        assert!(incomplete);
        assert!(parsed.messages.is_empty());
    }

    #[test]
    fn incomplete_codex_response_item_after_user_still_signals() {
        let input = format!("{CODEX_USER_RECORD}\n{CODEX_TRUNCATED_ASSISTANT_RECORD}");
        let (incomplete, parsed) = walk_codex(&input);
        assert!(incomplete);
        assert_eq!(parsed.messages.len(), 1);
        assert_eq!(parsed.messages[0].role, "user");
        assert_eq!(parsed.messages[0].text, "hello");
    }

    #[test]
    fn complete_codex_records_do_not_signal_incomplete() {
        let input = format!("{CODEX_USER_RECORD}\n{CODEX_COMPLETE_ASSISTANT_RECORD}");
        let (incomplete, parsed) = walk_codex(&input);
        assert!(!incomplete);
        assert_eq!(parsed.messages.len(), 2);
    }

    fn assert_export_detects_change(name: &str, data: &[u8], change: impl FnOnce(&Path) + 'static) {
        let scratch = crate::plugins::test_support::Scratch::new();
        let path = scratch.path(name);
        std::fs::write(&path, data).unwrap();
        let target = path.clone();
        EXPORT_AFTER_FIRST_LINE_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || change(&target)));
        });
        let error = parse_session_file_for_export("codex", &path, &HashSet::new())
            .err().expect("a changing source must not produce a snapshot");
        assert_eq!(error, format!(
            "incomplete Codex transcript {}: source changed during read; retry export", path.display()
        ));
    }

    #[test]
    fn codex_export_snapshot_rejects_truncation_at_a_complete_8192_byte_record() {
        let first = format!("{CODEX_USER_RECORD:<8191}\n");
        assert_eq!(first.len(), 8192);
        let input = format!("{first}{CODEX_COMPLETE_ASSISTANT_RECORD}\n");
        assert_export_detects_change("truncated.jsonl", input.as_bytes(), |path| {
            std::fs::OpenOptions::new().write(true).open(path).unwrap().set_len(8192).unwrap();
        });
    }

    #[test]
    fn codex_export_snapshot_rejects_replacement_even_with_same_extent_and_mtime() {
        assert_export_detects_change("replaced.jsonl", CODEX_USER_RECORD.as_bytes(), |path| {
            let modified = std::fs::metadata(path).unwrap().modified().unwrap();
            let replacement = path.with_extension("new");
            std::fs::write(&replacement, CODEX_USER_RECORD.replace("hello", "other")).unwrap();
            std::fs::OpenOptions::new().write(true).open(&replacement).unwrap().set_modified(modified).unwrap();
            std::fs::rename(path, path.with_extension("old")).unwrap();
            std::fs::rename(replacement, path).unwrap();
        });
    }

    #[test]
    fn codex_export_snapshot_rejects_append_after_the_last_buffered_line() {
        use std::io::Write;
        assert_export_detects_change("appended.jsonl", CODEX_USER_RECORD.as_bytes(), |path| {
            let mut writer = std::fs::OpenOptions::new().append(true).open(path).unwrap();
            writeln!(writer, "\n{CODEX_COMPLETE_ASSISTANT_RECORD}").unwrap();
        });
    }

    #[test]
    fn codex_export_snapshot_checks_compressed_extent_even_if_already_buffered() {
        let mut frames = zstd::stream::encode_all(format!("{CODEX_USER_RECORD}\n").as_bytes(), 1).unwrap();
        let first_len = frames.len() as u64;
        frames.extend(zstd::stream::encode_all(CODEX_COMPLETE_ASSISTANT_RECORD.as_bytes(), 1).unwrap());
        let scratch = crate::plugins::test_support::Scratch::new();
        let path = scratch.path("stable.jsonl.zst");
        std::fs::write(&path, &frames).unwrap();
        let parsed = parse_session_file_for_export("codex", &path, &HashSet::new()).unwrap();
        assert_eq!(parsed.messages.len(), 2);
        assert_eq!(parsed.messages[1].text, "complete");
        assert_export_detects_change("short.jsonl.zst", &frames, move |path| {
            std::fs::OpenOptions::new().write(true).open(path).unwrap().set_len(first_len).unwrap();
        });
    }

    #[test]
    fn remote_export_flushes_pending_codex_text_and_decodes_all_dsh_frames() {
        let frame = r#"<CCGUI_INTERNAL_n-1>{"ok":true}</CCGUI_INTERNAL_n-1>"#;
        let accepted = HashSet::from([internal_frame_hash(frame)]);
        let assistant = serde_json::json!({"type":"response_item", "payload":{
            "type":"message", "role":"assistant",
            "content":[{"type":"output_text", "text":format!("complete {frame}")}]
        }});
        let input = format!("{CODEX_USER_RECORD}\n{assistant}");
        let parsed = parse_session_bytes_for_export("codex", input.as_bytes(), &accepted).unwrap();
        assert_eq!(parsed.messages.len(), 2);
        assert_eq!(parsed.messages[1].text.trim(), "complete");

        let mut frames = zstd::stream::encode_all(&b"{\"type\":\"header\"}\n"[..], 1).unwrap();
        let prompt = br#"{"type":"user/message","data":{"content":"DSH prompt"}}"#;
        frames.extend(zstd::stream::encode_all(&prompt[..], 1).unwrap());
        let parsed = parse_session_bytes_for_export("dsh", &frames, &accepted).unwrap();
        assert_eq!(parsed.messages.len(), 1);
        assert_eq!(parsed.messages[0].text, "DSH prompt");
    }
}

/// 分叉切点用的**用户消息源行号**，按出现顺序排列；最后一个元素是 `usize::MAX`
/// （文件末尾从不是某条消息的起点）。
///
/// 存在的理由：切点只能从**解析器同一条**流水线上推导。另写一份"这条原始记录
/// 算不算用户消息"的判据必然与提取器分家，于是"第 n 条 user 记录"整体错位，分叉
/// 静默地少复制 N 轮、甚至只剩 CLI chrome。行号由提取器自己产出，两个口径就不可能
/// 再分开。
///
/// `engine` 是三个引擎共用的同一个入口：凡是走同一份提取器 + `normalize_extracted_row`
/// 的引擎，计数口径就与 `parse_session_file` 天然一致。**不要**再为某个引擎另写一份
/// "原始行是否算 user 消息"的判据——Codex 曾经这么做过（直接用 `codex_line_is_visible_user`
/// 数原始行），结果 `# AGENTS.md instructions` / `<environment_context>` / `<skill>`
/// 这类会被规范化丢弃的注入行仍被计数，序号比锚点大，切点提前一轮，分支静默丢掉
/// 用户点的那一轮。
pub(crate) fn user_row_lines(
    engine: &str,
    reader: impl BufRead,
    accepted_internal_frames: &HashSet<String>,
) -> Vec<usize> {
    fork_lines(engine, reader, accepted_internal_frames, false)
}

/// Imported background notifications can start a separate Codex turn
/// continuing the previous prompt. Search for its end after the last such
/// notification, without adding another user ordinal.
pub(crate) fn codex_fork_lines(
    reader: impl BufRead,
    accepted_internal_frames: &HashSet<String>,
) -> Vec<usize> {
    fork_lines("codex", reader, accepted_internal_frames, true)
}

fn fork_lines(
    engine: &str,
    reader: impl BufRead,
    accepted_internal_frames: &HashSet<String>,
    include_followups: bool,
) -> Vec<usize> {
    let mut lines = Vec::new();
    if walk_lines(
        reader,
        &extractor_for(engine, text_only_mode(engine)),
        accepted_internal_frames,
        |line, row| {
            // 丢弃条件走 `user_row_is_visible`（与 `fold_rows` 同一个函数）：少算或多算
            // 几条 user 行，"第 n 条 user 记录"就整体错位，分叉会静默切早或切晚一轮。
            // 两个集合必须由构造保证相同，不能靠"实际数据里不会出现空文本行"。
            if row.role == "user" && row.has_content() {
                lines.push(line);
            } else if include_followups && codex_import::is_notification(&row) {
                if let Some(start) = lines.last_mut() {
                    *start = line;
                }
            }
        },
    ).is_err() {
        // An unreadable transcript cannot establish a safe fork boundary.
        return Vec::new();
    }
    // 末尾哨兵：锚点轮是最后一轮时，切点取它（= 整份文件），分支仍**包含**该轮。
    lines.push(usize::MAX);
    lines
}

fn try_collect_session(
    reader: impl BufRead,
    extract: &LineExtractor<'_>,
    accepted_internal_frames: &HashSet<String>,
) -> std::io::Result<ParsedSession> {
    let mut rows = Vec::new();
    let mut calls = HashMap::new();
    walk_lines(reader, extract, accepted_internal_frames, |_, mut row| {
        // Native Codex receipts never use the legacy nearest-unresolved fallback.
        // Resolve after reading so an early receipt and duplicate IDs are safe.
        if let (Some(kind), Some(id)) = (row.codex_tool, &row.tool_call_id) {
            let key = (row.request_scope, kind, id.clone());
            let call = calls.entry(key).or_insert_with(CodexCall::default);
            if row.role == "__tool_result__" {
                if call.output.is_none() {
                    call.output = row.result.take();
                }
                return;
            }
            if call.row.replace(rows.len()).is_some() {
                call.ambiguous = true;
            }
        }
        rows.push(row);
    })?;
    for call in calls.into_values() {
        if let (false, Some(index), Some(result)) = (call.ambiguous, call.row, call.output) {
            let row = &mut rows[index];
            row.todos = crate::engine::parse_todo_result(&row.text, &result);
            row.result = Some(result);
        }
    }
    Ok(fold_rows(rows))
}

#[cfg(test)]
fn collect_session(
    reader: impl BufRead,
    extract: &LineExtractor<'_>,
    accepted_internal_frames: &HashSet<String>,
) -> ParsedSession {
    try_collect_session(reader, extract, accepted_internal_frames).unwrap()
}

/// Shared fold over extracted rows (usage markers, tool-result pairing,
/// durations, seq numbering) — opencode feeds it from its storage-tree walk
/// instead of an NDJSON line reader.
fn fold_rows(rows: Vec<LineRow>) -> ParsedSession {
    let mut messages = Vec::<Message>::new();
    let mut seq = 0i64;
    let mut last_user_ts: Option<i64> = None;
    let mut usage_target: Option<(usize, usize)> = None; // (request scope, message index)
    let mut compact_command = None;
    // tool call id -> index in `messages`. Results arrive in completion order,
    // so pairing them back up by the latest row still missing one mislabels
    // parallel calls; the id is what actually names the call.
    let mut call_rows: HashMap<String, usize> = HashMap::new();
    for row in rows {
        // A request with no output can still report usage. An older turn's
        // reply must never receive that report, even after filtering a row.
        if row.role == "__usage__" {
            if let Some((_, index)) = usage_target.filter(|(scope, _)| *scope == row.request_scope) {
                let last = &mut messages[index];
                let mut new_usage = row.usage;
                if let (Some(prev), Some(next)) = (last.usage.as_ref(), new_usage.as_mut()) {
                    if let (Some(mcw), Some(obj)) =
                        (prev.get("model_context_window"), next.as_object_mut())
                    {
                        if !obj.contains_key("model_context_window") {
                            obj.insert("model_context_window".to_string(), mcw.clone());
                        }
                    }
                }
                last.usage = new_usage;
            }
            continue;
        }
        // Tool result marker: fold onto its named call when the transcript
        // carries toolCallId, else retain the legacy latest-unresolved
        // fallback used by Claude transcripts.
        if row.role == "__tool_result__" {
            if let Some(res) = row.result {
                let id = crate::engine::tool_call_identity(row.tool_call_id.as_deref());
                let index = match id.as_deref() {
                    Some(id) => call_rows
                        .get(id)
                        .copied()
                        .filter(|index| messages[*index].result.is_none()),
                    None => messages
                        .iter()
                        .rposition(|m| m.role == "tool" && m.result.is_none()),
                };
                if let Some(index) = index {
                    if let Some(todos) = crate::engine::parse_todo_result(&messages[index].text, &res) {
                        messages[index].todos = Some(todos);
                    }
                    messages[index].result = Some(res);
                }
            }
            continue;
        }
        // Same predicate as the fork cut's `user_row_lines`: a row dropped here
        // must be dropped there, or "the n-th user message" drifts by a turn.
        // Hidden rows are intentionally textless and must survive: the
        // agent-status delivery, and a compaction whose body was empty (the
        // marker is the information — issues #1618, #1628).
        if row.role != "__agent_status__"
            && row.role != COMPACT_SUMMARY_ROLE
            && !row.has_content()
        {
            continue;
        }
        let parsed_ts = row.ts.as_deref().and_then(super::parse_ts_ms_str);
        if row.role == "user" {
            last_user_ts = parsed_ts;
        }
        let duration_ms = row.duration_ms.or_else(|| {
            if row.role == "assistant" {
                if let (Some(u_ts), Some(a_ts)) = (last_user_ts, parsed_ts) {
                    if a_ts >= u_ts && a_ts - u_ts < 24 * 3600 * 1000 {
                        return Some(a_ts - u_ts);
                    }
                }
            }
            None
        });
        seq += 1;
        if matches!(row.role.as_str(), "assistant" | COMPACT_SUMMARY_ROLE) {
            usage_target = Some((row.request_scope, messages.len()));
        }
        // Keep both records for forks and pagination. Only the immediately
        // preceding, identified command can own this marker.
        let compact_command_seq = compact_command
            .filter(|(scope, _)| {
                *scope == row.request_scope && row.confirmed_compact && row.role == COMPACT_SUMMARY_ROLE
            })
            .map(|(_, seq)| seq);
        compact_command = (row.confirmed_compact && row.role == "user")
            .then_some((row.request_scope, seq));
        let call_id = crate::engine::tool_call_identity(row.tool_call_id.as_deref());
        if row.codex_tool.is_none() {
            if let Some(id) = &call_id {
                call_rows.insert(id.clone(), messages.len());
            }
        }
        messages.push(Message {
            seq,
            compact_command_seq,
            role: row.role,
            text: row.text,
            ts: row.ts,
            path: row.path,
            tool_call_id: call_id,
            args: row.args,
            result: row.result,
            todos: row.todos,
            usage: row.usage,
            model: row.model,
            effort: row.effort,
            duration_ms,
            images: row.images,
        });
    }
    ParsedSession { messages }
}

/// Bounded scan accumulator: keeps only what the sessions table stores.
#[derive(Default)]
struct ScanAcc {
    count: i64,
    first_ts: Option<String>,
    last_ts: Option<String>,
    title: Option<String>,
    last_assistant_text: Option<String>,
}

impl ScanAcc {
    fn accept(&mut self, row: LineRow) {
        if row.role == "__usage__" {
            return;
        }
        if row.role != COMPACT_SUMMARY_ROLE && !row.has_content() {
            return;
        }
        if self.count == 0 {
            self.first_ts = row.ts.clone();
        }
        self.count += 1;
        self.last_ts = row.ts.clone();
        match row.role.as_str() {
            "user" if self.title.is_none() && !row.text.is_empty() => {
                // Never restore the raw text of an attachment or injected
                // context when there is no actual question in the rollout.
                let body = super::strip_title_noise(&row.text);
                if !body.is_empty() {
                    self.title = Some(super::truncate_chars(&body, 80));
                }
            }
            "assistant" if !row.text.trim().is_empty() => self.last_assistant_text = Some(row.text),
            _ => {}
        }
    }

    fn finish(self) -> ScanSummary {
        ScanSummary {
            native_title: None,
            native_title_error: None,
            title: self.title.unwrap_or_default(),
            preview: self
                .last_assistant_text
                .map(|t| super::truncate_chars(&t, 120))
                .unwrap_or_default(),
            first_ts: self.first_ts.as_deref().and_then(parse_ts_ms_str),
            last_ts: self.last_ts.as_deref().and_then(parse_ts_ms_str),
            message_count: self.count,
        }
    }
}

/// 一条 user 行是否**可见**（会被折叠成 `Message`）：空文本且无图片的行不算。
///
/// 这是"可见 user 行"的**唯一一份**定义，三个消费者共用：
/// 1. `fold_rows`——决定产不产出 `Message`；
/// 2. `user_row_lines`（Claude 切点）——决定哪些行进"第 n 条 user 记录"的表；
/// 3. `fork_dsh::keep_count` / `fork_keep_count_codex`——把"锚点是第几条可见 user
///    消息"映射回"它在哪一轮"。
///
/// 前两个必须逐字一致：行表比 `parsed.messages` 多算几条，切点就整体错位。第三个则
/// 关系到"一轮里不止一条 user 消息"时锚点落到哪一轮——分开写会静默切早或切晚。
pub(crate) fn user_row_is_visible(text: &str, has_images: bool) -> bool {
    !(text.trim().is_empty() && !has_images)
}

/// dsh 的 `user/message` 里**用户真正输入**的文本；注入的运行时上下文与空文本返回
/// `None`（那一行不算可见 user 消息）。
///
/// 这个判据**必须只有一份定义**：提取器（`extract_dsh_line`）用它决定哪一行产出可见
/// user 消息。分叉切点**不再**单独调用它——切点走 `user_row_lines("dsh", …)`，与解析器
/// 共用同一条流水线，这样"第几条可见 user 消息"与"第几轮"的口径天然一致（dsh 的一轮里
/// 可以有多条可见 user 消息，两者本就**不是一回事**）。
pub(crate) fn dsh_user_message_text(value: &Value) -> Option<String> {
    if type_str(value) != "user/message" {
        return None;
    }
    let text = content_text(value.get("data").and_then(|d| d.get("content")));
    // Skip injected runtime context / system reminders — not user text.
    let trimmed = text.trim();
    if trimmed.starts_with("<system-reminder>") || trimmed.starts_with("Current runtime context") {
        return None;
    }
    if trimmed.is_empty() {
        return None;
    }
    Some(text)
}

fn extract_dsh_line(value: &Value) -> LineRows {
    let line_type = type_str(value);
    let ts = value
        .get("time")
        .and_then(Value::as_i64)
        .map(|ms| ms.to_string());
    match line_type {
        "user/message" => match dsh_user_message_text(value) {
            None => Vec::new(),
            Some(text) => vec![LineRow::new("user", text, ts)],
        },
        "assistant/message" => {
            let content = value
                .get("data")
                .and_then(|d| d.get("message"))
                .and_then(|m| m.get("content"));
            let text = match content {
                Some(Value::Array(parts)) => text_of_parts(parts, true, ""),
                other => content_text(other),
            };
            if text.trim().is_empty() {
                Vec::new()
            } else {
                vec![LineRow::new("assistant", text, ts)]
            }
        }
        _ => Vec::new(),
    }
}

/// Paths embedded by `kimi_prompt_with_images`, `minimax_prompt_with_images`,
/// or `agy_prompt_with_images` after the marker block, one `<image path="...">`
/// tag per attachment.
pub(crate) fn embedded_image_paths(block: &str) -> Vec<String> {
    const TAG: &str = "<image path=\"";
    let mut out = Vec::new();
    let mut rest = block;
    while let Some(start) = rest.find(TAG) {
        rest = &rest[start + TAG.len()..];
        match rest.find('"') {
            Some(end) => {
                out.push(rest[..end].to_string());
                rest = &rest[end..];
            }
            None => break,
        }
    }
    out
}

/// pi/omp image content part (`{type:"image", data, mimeType}`) -> data URL.
///
/// pi stores inline base64, but omp (its fork) writes a content-addressed
/// reference instead — `blob:sha256:<hex>`, the shape every image this app
/// sends over its rpc prompt lands in — and keeps the bytes in the CLI's own
/// blob store. Resolving those is what lets a reopened session render the
/// picture it sent; without it the reference became a `data:` URL with the
/// reference as payload, i.e. a broken image.
fn pi_image_part(part: &Value, engine: &str, data: &str) -> Option<String> {
    let mime = part
        .get("mimeType")
        .and_then(Value::as_str)
        .unwrap_or("image/png");
    match data.strip_prefix(PI_BLOB_PREFIX) {
        Some(hash) => Some(format!(
            "data:{mime};base64,{}",
            pi_blob_base64(engine, hash, mime)?
        )),
        None => Some(format!("data:{mime};base64,{data}")),
    }
}

/// Content-addressed image references in omp transcripts.
const PI_BLOB_PREFIX: &str = "blob:sha256:";

/// Cap for inlining a resolved blob into a history page. The composer refuses
/// attachments above this same 8 MiB, so every image a send can carry still
/// resolves; an oversized blob yields no image instead of megabytes of base64
/// in the page payload and the parse cache.
const MAX_BLOB_IMAGE_BYTES: u64 = 8 * 1024 * 1024;

/// The CLI's blob file for one reference: `<agent dir>/blobs/<hex>`, with the
/// extension-suffixed sibling some writers keep as a fallback. `None` when the
/// id is not a bare 64-char lowercase hex digest (any option suffix must never
/// reach the filesystem) or no file exists.
fn pi_blob_path(engine: &str, hash: &str, mime: &str) -> Option<PathBuf> {
    if hash.len() != 64
        || !hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    let dir = crate::engine::pi_family_auth::agent_dir(engine)
        .ok()?
        .join("blobs");
    let exact = dir.join(hash);
    if exact.is_file() {
        return Some(exact);
    }
    let ext = match mime {
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "png",
    };
    let with_ext = dir.join(format!("{hash}.{ext}"));
    with_ext.is_file().then_some(with_ext)
}

/// Base64 payload of one referenced blob, or `None` when it is unreadable or
/// above the inline cap — the message keeps its text, and a reference that
/// cannot be resolved locally (e.g. a remote session's transcript) degrades to
/// a missing image rather than a broken one.
fn pi_blob_base64(engine: &str, hash: &str, mime: &str) -> Option<String> {
    let path = pi_blob_path(engine, hash, mime)?;
    if std::fs::metadata(&path).ok()?.len() > MAX_BLOB_IMAGE_BYTES {
        return None;
    }
    let bytes = std::fs::read(&path).ok()?;
    Some(base64::engine::general_purpose::STANDARD.encode(bytes))
}

/// Codex token_count `info` → occupancy + the window the CLI actually used.
/// last_token_usage is this request; total_token_usage is session-billed
/// cumulative and must not fill the context bar.
fn usage_from_codex_token_info(info: Option<&Value>) -> Option<Value> {
    let info = info?;
    let mut usage = info
        .get("last_token_usage")
        .or_else(|| info.get("total_token_usage"))?
        .clone();
    if let Some(window) = info.get("model_context_window") {
        if let Some(obj) = usage.as_object_mut() {
            obj.insert("model_context_window".to_string(), window.clone());
        }
    }
    Some(usage)
}

fn image_field<'a>(part: &'a Value, key: &str) -> Option<&'a str> {
    part.get(key)?.as_str().filter(|value| !value.is_empty())
}

/// `value["type"]` as a string slice, empty when absent.
fn type_str(value: &Value) -> &str {
    value.get("type").and_then(Value::as_str).unwrap_or("")
}

/// First string-valued timestamp among `keys` (engines disagree on the
/// field name; grok alone has used three).
fn ts_string(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| value.get(k).and_then(Value::as_str))
        .map(str::to_string)
}

/// Join the `text` payloads of content parts; `typed_only` keeps only
/// `type == "text"` parts.
fn text_of_parts(parts: &[Value], typed_only: bool, sep: &str) -> String {
    parts
        .iter()
        .filter(|p| !typed_only || type_str(p) == "text")
        .filter_map(|p| p.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join(sep)
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum CodexTool {
    Function,
    Custom,
}

#[derive(Default)]
struct CodexCall {
    row: Option<usize>,
    ambiguous: bool,
    output: Option<Value>,
}

/// One extracted row from a native session line.
struct LineRow {
    role: String,
    /// The Codex adapter separates requests before normalization hides boundaries.
    /// Other formats retain their existing transcript-wide usage association.
    request_scope: usize,
    /// The native turn identity agrees with this command or compaction marker.
    confirmed_compact: bool,
    text: String,
    ts: Option<String>,
    path: Option<String>,
    args: Option<Value>,
    tool_call_id: Option<String>,
    codex_tool: Option<CodexTool>,
    result: Option<Value>,
    todos: Option<crate::engine::TodosPayload>,
    usage: Option<Value>,
    model: Option<String>,
    effort: Option<String>,
    duration_ms: Option<i64>,
    images: Vec<String>,
    images_omitted: bool,
}

impl LineRow {
    fn has_content(&self) -> bool {
        user_row_is_visible(&self.text, self.images_omitted || !self.images.is_empty())
    }

    /// A plain row without usage/model metadata.
    fn new(role: &str, text: String, ts: Option<String>) -> Self {
        Self {
            role: role.to_string(),
            request_scope: 0,
            confirmed_compact: false,
            text,
            ts,
            path: None,
            args: None,
            tool_call_id: None,
            codex_tool: None,
            result: None,
            todos: None,
            usage: None,
            model: None,
            effort: None,
            duration_ms: None,
            images: Vec::new(),
            images_omitted: false,
        }
    }
}

type LineRows = Vec<LineRow>;
const INTERNAL_PROMPT_MARKERS: [&str; 2] = [
    "\n\n[CCGUI internal system-tail]\n",
    "\n\n[CCGUI internal request-tail]\n",
];

/// agy records the full effective prompt (internal tail included) in its own
/// history, so its user turns strip through the same helper every other
/// engine's user rows already pass through.
pub(super) fn strip_internal_prompt_tail(text: &str) -> &str {
    INTERNAL_PROMPT_MARKERS
        .iter()
        .filter_map(|marker| text.find(marker))
        .min()
        .map_or(text, |index| &text[..index])
}

fn valid_internal_nonce(nonce: &str) -> bool {
    (1..=128).contains(&nonce.len())
        && nonce
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// Opening marker of an internal frame. Shared by the recorder (which derives
/// an identity from one complete frame) and the parser (which hides only the
/// frames whose identities were recorded), so both agree on what a frame is.
const INTERNAL_FRAME_OPEN: &str = "<CCGUI_INTERNAL_";

/// Identity of one internal frame: the exact bytes the engine wrote.
pub fn internal_frame_hash(frame: &str) -> String {
    format!("{:x}", Sha256::digest(frame.as_bytes()))
}

/// Prompt identity canonicalizes text line endings only. Never trim or fold
/// whitespace: a changed user body must not authorize a private frame.
pub(crate) fn normalize_text_line_endings(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

pub(crate) fn agent_prompt_hash(prompt: &str) -> String {
    internal_frame_hash(&normalize_text_line_endings(prompt))
}

/// Largest frame the host will ever record an identity for. A capture may
/// declare a smaller `maxBytes`; this is the absolute ceiling that keeps a
/// hostile/buggy caller from filling the table with arbitrary text.
pub const MAX_RECORDED_FRAME_BYTES: usize = 64 * 1024;

/// Accept `frame` only when it is exactly one complete internal frame with a
/// JSON payload, and return its identity. The IPC command is reachable by any
/// enabled plugin, so the host re-derives this instead of trusting the caller.
pub fn recordable_internal_frame_hash(frame: &str) -> Option<String> {
    if frame.len() > MAX_RECORDED_FRAME_BYTES {
        return None;
    }
    let rest = frame.strip_prefix(INTERNAL_FRAME_OPEN)?;
    let open_end = rest.find('>')?;
    let nonce = &rest[..open_end];
    if !valid_internal_nonce(nonce) {
        return None;
    }
    let close = format!("</CCGUI_INTERNAL_{nonce}>");
    let payload = rest[open_end + 1..].strip_suffix(&close)?;
    // A second close tag inside the payload would make the recorded identity
    // cover more than the frame the parser will later find.
    if payload.contains(&close) {
        return None;
    }
    let payload = serde_json::from_str::<Value>(payload).ok()?;
    if nonce == "agentpromptv1" {
        let hash = payload.get("ccguiAgentPromptHash")?.as_str()?;
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
        return Some(format!("agent:{hash}"));
    }
    Some(internal_frame_hash(frame))
}

/// Hide only those internal frames whose exact identities a live capture
/// validator accepted. `text` comes back untouched, without allocating, when
/// no identity is recorded or the row carries no frame marker at all — the
/// case for every ordinary assistant row the scanner walks.
pub(super) fn strip_recorded_internal_frames(
    text: String,
    accepted_internal_frames: &HashSet<String>,
) -> String {
    if accepted_internal_frames.is_empty() || !text.contains(INTERNAL_FRAME_OPEN) {
        return text;
    }
    let mut out = String::with_capacity(text.len());
    let mut removed = false;
    let mut rest = text.as_str();
    while let Some(start) = rest.find(INTERNAL_FRAME_OPEN) {
        out.push_str(&rest[..start]);
        let candidate = &rest[start..];
        let Some(open_end) = candidate.find('>') else {
            out.push_str(candidate);
            rest = "";
            break;
        };
        let nonce = &candidate[INTERNAL_FRAME_OPEN.len()..open_end];
        if !valid_internal_nonce(nonce) {
            out.push_str(&candidate[..open_end + 1]);
            rest = &candidate[open_end + 1..];
            continue;
        }
        let close = format!("</CCGUI_INTERNAL_{nonce}>");
        let payload_start = open_end + 1;
        let Some(close_offset) = candidate[payload_start..].find(&close) else {
            out.push_str(candidate);
            rest = "";
            break;
        };
        let frame_end = payload_start + close_offset + close.len();
        let frame = &candidate[..frame_end];
        if accepted_internal_frames.contains(&internal_frame_hash(frame)) {
            removed = true;
        } else {
            out.push_str(frame);
        }
        rest = &candidate[frame_end..];
    }
    out.push_str(rest);
    // Only a removed frame can leave the surrounding text padded; a row that
    // kept everything it had must keep its own spacing too.
    if !removed {
        return text;
    }
    out.trim().to_string()
}
/// Agent provenance is the exact host-sent prompt, not a generated-looking marker.
/// Old transcripts without a recorded identity are preserved, including templates.
pub(crate) fn strip_recorded_agent_prompt(text: &str, accepted: &HashSet<String>) -> String {
    let normalized = normalize_text_line_endings(text);
    if let Some(stripped) = verified_agent_prompt_prefix(&normalized, accepted) {
        return stripped;
    }
    if let Some(unspaced) = agy_safe_prompt_arg_unwrap(&normalized) {
        if let Some(stripped) = verified_agent_prompt_prefix(unspaced, accepted) {
            return stripped;
        }
    }
    if let Some(inner) = grok_user_query_inner(&normalized) {
        if let Some(stripped) = verified_agent_prompt_prefix(inner, accepted) {
            return stripped;
        }
        if let Some(unspaced) = agy_safe_prompt_arg_unwrap(inner) {
            if let Some(stripped) = verified_agent_prompt_prefix(unspaced, accepted) {
                return stripped;
            }
        }
    }
    text.to_string()
}

fn verified_agent_prompt_prefix(candidate: &str, accepted: &HashSet<String>) -> Option<String> {
    // A pasted body or the bot itself can quote an internal marker. Only an
    // actual suffix following the complete frame may be omitted from the hash.
    let candidate = if let Some((_, footer)) = candidate.rsplit_once("\n<!-- ccgui:agent-end:") {
        let end = candidate.len() - footer.len() + footer.find(" -->")? + " -->".len();
        let suffix = &candidate[end..];
        if !suffix.is_empty() && !INTERNAL_PROMPT_MARKERS.iter().any(|marker| suffix.starts_with(marker)) {
            return None;
        }
        &candidate[..end]
    } else {
        return None;
    };
    if !accepted.contains(&format!("agent:{}", agent_prompt_hash(candidate))) {
        return None;
    }
    let (body, end) = candidate.rsplit_once("\n<!-- ccgui:agent-end:")?;
    let end = end.strip_suffix(" -->")?;
    let (id, length) = end.split_once(':')?;
    if uuid::Uuid::parse_str(id).is_err() { return None; }
    let length = length.parse::<usize>().ok()?;
    let prefix = format!("\n\n<!-- ccgui:agent-start:{id} -->\n");
    let start = body.rfind(&prefix)?;
    if body[start..].encode_utf16().count() != length { return None; }
    Some(body[..start].to_string())
}

/// agy records `safe_prompt_arg` output verbatim: a single leading space is
/// added only when the prompt starts with `-` or `@`. Strip that artifact only
/// after the exact prompt hash authorizes the candidate.
fn agy_safe_prompt_arg_unwrap(text: &str) -> Option<&str> {
    let rest = text.strip_prefix(' ')?;
    (rest.starts_with('@') || rest.starts_with('-')).then_some(rest)
}

/// Grok wraps the submitted prompt as
/// `<image_files>...</image_files>\n\n<user_query>...</user_query>`. Require
/// the exact whole-text envelope so quoted templates and user whitespace stay.
fn grok_user_query_inner(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("<image_files>")?;
    let (_, query) = rest.split_once("</image_files>\n\n<user_query>")?;
    query.strip_suffix("</user_query>")
}

#[cfg(test)]
mod agent_provenance_tests {
    use super::*;

    fn accepted_prompt(prompt: &str) -> HashSet<String> {
        let record = format!(
            "<CCGUI_INTERNAL_agentpromptv1>{}</CCGUI_INTERNAL_agentpromptv1>",
            serde_json::json!({"ccguiAgentPromptHash": internal_frame_hash(prompt)})
        );
        HashSet::from([recordable_internal_frame_hash(&record).unwrap()])
    }

    #[test]
    fn only_the_exact_recorded_prompt_loses_its_host_tail() {
        let id = "e2bc8148-cdac-4828-a9a5-2f2f1280fd0c";
        let frame = format!("\n\n<!-- ccgui:agent-start:{id} -->\n## Agent Role and Instructions\n\nAgent Name: Bot\n\nprivate");
        let prompt = format!("Question\n```ts\n你好{frame}\n<!-- ccgui:agent-end:{id}:{} -->", frame.encode_utf16().count());
        let record = format!("<CCGUI_INTERNAL_agentpromptv1>{}</CCGUI_INTERNAL_agentpromptv1>", serde_json::json!({"ccguiAgentPromptHash":internal_frame_hash(&prompt)}));
        let accepted = HashSet::from([recordable_internal_frame_hash(&record).unwrap()]);
        assert_eq!(strip_recorded_agent_prompt(&prompt, &accepted), "Question\n```ts\n你好");
        assert_eq!(strip_recorded_agent_prompt(&prompt, &HashSet::new()), prompt);
        let quoted = format!("Example template:\n{prompt}");
        assert_eq!(strip_recorded_agent_prompt(&quoted, &accepted), quoted);
        assert_eq!(strip_recorded_agent_prompt(&prompt.replace("\n", "\r\n"), &accepted), "Question\n```ts\n你好");
        let long_prompt = format!("{}{prompt}", "\"\\你好".repeat(100_000));
        let record = format!("<CCGUI_INTERNAL_agentpromptv1>{}</CCGUI_INTERNAL_agentpromptv1>", serde_json::json!({"ccguiAgentPromptHash":internal_frame_hash(&long_prompt)}));
        assert!(record.len() < 256);
        let long_accepted = HashSet::from([recordable_internal_frame_hash(&record).unwrap()]);
        assert!(strip_recorded_agent_prompt(&long_prompt, &long_accepted).ends_with("Question\n```ts\n你好"));
        assert_eq!(strip_recorded_agent_prompt(&format!("{prompt}\n\n[CCGUI internal request-tail]\nplugin"), &accepted), "Question\n```ts\n你好");
        let quoted_marker = prompt.replace("private", "private\n\n[CCGUI internal request-tail]\nexample");
        let (body, _) = quoted_marker.rsplit_once("\n<!-- ccgui:agent-end:").unwrap();
        let len = body[body.find("\n\n<!-- ccgui:agent-start:").unwrap()..].encode_utf16().count();
        let framed = format!("{body}\n<!-- ccgui:agent-end:{id}:{len} -->");
        let registered = accepted_prompt(&framed);
        let sent = format!("{framed}\n\n[CCGUI internal request-tail]\nplugin");
        assert_eq!(strip_recorded_agent_prompt(&sent, &registered), "Question\n\x60\x60\x60ts\n你好");
        let after = format!("{prompt}\nReal question");
        assert_eq!(strip_recorded_agent_prompt(&after, &accepted), after);
    }

    #[test]
    fn grok_wrapper_is_unwrapped_only_for_the_exact_recorded_prompt() {
        let id = "2f8e5c6a-3b7d-4a91-9c14-7d2e8f0a1b23";
        let frame = format!("\n\n<!-- ccgui:agent-start:{id} -->\n## Agent Role and Instructions\n\nAgent Name: Bot\n\nprivate");
        let visible = "  Question\t\n```ts\n你好  ";
        let prompt = format!("{visible}{frame}\n<!-- ccgui:agent-end:{id}:{} -->", frame.encode_utf16().count());
        let accepted = accepted_prompt(&prompt);
        let wrapped = format!("<image_files>\n1. /tmp/a.png\n</image_files>\n\n<user_query>{prompt}</user_query>");
        assert_eq!(strip_recorded_agent_prompt(&wrapped, &accepted), visible);
        assert_eq!(strip_recorded_agent_prompt(&wrapped.replace('\n', "\r\n"), &accepted), visible);

        let quoted = format!("Example template:\n{wrapped}");
        assert_eq!(strip_recorded_agent_prompt(&quoted, &accepted), quoted);
        let padded = format!("{wrapped}\n");
        assert_eq!(strip_recorded_agent_prompt(&padded, &accepted), padded);

        let literal = format!("Example template:\n{wrapped}");
        let literal_prompt = format!("{literal}{frame}\n<!-- ccgui:agent-end:{id}:{} -->", frame.encode_utf16().count());
        let literal_accepted = accepted_prompt(&literal_prompt);
        let outer = format!("<image_files>1. /tmp/b.png</image_files>\n\n<user_query>{literal_prompt}</user_query>");
        assert_eq!(strip_recorded_agent_prompt(&outer, &literal_accepted), literal);
    }

    #[test]
    fn agy_safe_prompt_arg_space_is_unwrapped_without_trimming_user_whitespace() {
        let id = "7d2e8f0a-1b23-4c45-8d67-9e0fa1b2c3d4";
        let frame = format!("\n\n<!-- ccgui:agent-start:{id} -->\n## Agent Role and Instructions\n\nAgent Name: Bot\n\nprivate");
        let visible = "@src/main.rs 请检查";
        let prompt = format!("{visible}{frame}\n<!-- ccgui:agent-end:{id}:{} -->", frame.encode_utf16().count());
        let accepted = accepted_prompt(&prompt);
        let spaced = format!(" {prompt}");
        assert_eq!(strip_recorded_agent_prompt(&spaced, &accepted), visible);

        let typed_space = format!(" @typed{frame}\n<!-- ccgui:agent-end:{id}:{} -->", frame.encode_utf16().count());
        let typed_accepted = accepted_prompt(&typed_space);
        assert_eq!(strip_recorded_agent_prompt(&typed_space, &typed_accepted), " @typed");

        let own_space = format!("  @src/main.rs 保留缩进{frame}\n<!-- ccgui:agent-end:{id}:{} -->", frame.encode_utf16().count());
        let own_accepted = accepted_prompt(&own_space);
        assert_eq!(strip_recorded_agent_prompt(&own_space, &own_accepted), "  @src/main.rs 保留缩进");

        let two_spaces = format!("  {prompt}");
        assert_eq!(strip_recorded_agent_prompt(&two_spaces, &accepted), two_spaces);
        let quoted = format!("Example:\n {prompt}");
        assert_eq!(strip_recorded_agent_prompt(&quoted, &accepted), quoted);
    }

    #[test]
    fn agy_safe_prompt_arg_dash_prefix_is_unwrapped_without_leaking_bot_instructions() {
        let id = "9c4f2a1b-3d5e-4f6a-8b7c-0d1e2f3a4b5c";
        let frame = format!("\n\n<!-- ccgui:agent-start:{id} -->\n## Agent Role and Instructions\n\nAgent Name: SecretBot\n\nPRIVATE-TEST-MARKER");
        let visible = "- check items";
        let prompt = format!("{visible}{frame}\n<!-- ccgui:agent-end:{id}:{} -->", frame.encode_utf16().count());
        let accepted = accepted_prompt(&prompt);
        let recorded = crate::engine::safe_prompt_arg(&prompt);
        assert_eq!(recorded, format!(" {prompt}"));
        let stripped = strip_recorded_agent_prompt(&recorded, &accepted);
        assert_eq!(stripped, visible);
        assert!(!stripped.contains("SecretBot"));
        assert!(!stripped.contains("PRIVATE-TEST-MARKER"));

        // Preserve user-typed leading space before `-`.
        let user_spaced = format!(" - check items{frame}\n<!-- ccgui:agent-end:{id}:{} -->", frame.encode_utf16().count());
        let user_spaced_accepted = accepted_prompt(&user_spaced);
        assert_eq!(strip_recorded_agent_prompt(&user_spaced, &user_spaced_accepted), " - check items");

        // Preserve double space and quoted templates verbatim.
        let two_spaces = format!("  {prompt}");
        assert_eq!(strip_recorded_agent_prompt(&two_spaces, &accepted), two_spaces);
        let quoted = format!("Template:\n{recorded}");
        assert_eq!(strip_recorded_agent_prompt(&quoted, &accepted), quoted);
    }
}

/// Remove host-only prompt tails and only those internal frames whose exact
/// identities were accepted by a live capture validator.
fn normalize_extracted_row(
    mut row: LineRow,
    accepted_internal_frames: &HashSet<String>,
) -> Option<LineRow> {
    if row.role == COMPACT_SUMMARY_ROLE {
        // An exact copy of an accepted frame stays hidden even in a hook
        // summary. An empty marker still records where compaction happened.
        row.text = strip_recorded_internal_frames(row.text, accepted_internal_frames);
        return Some(row);
    }
    if row.role == "assistant" {
        // Nothing recorded, or no marker in the row: the row stands exactly as
        // the engine wrote it. Only a row that lost a hidden frame can end up
        // empty here, and only that row may be dropped — an assistant row the
        // engine itself left blank is the history's business, not ours.
        if accepted_internal_frames.is_empty() || !row.text.contains(INTERNAL_FRAME_OPEN) {
            return Some(row);
        }
        row.text = strip_recorded_internal_frames(row.text, accepted_internal_frames);
        return row.has_content().then_some(row);
    }
    if row.role != "user" {
        return Some(row);
    }
    row.text = strip_recorded_agent_prompt(&row.text, accepted_internal_frames);
    let visible = strip_internal_prompt_tail(&row.text);
    let text = super::clean_user_turn(visible);
    if super::is_injected_user_context(&text) {
        return None;
    }
    row.text = text;
    row.has_content().then_some(row)
}

/// Per-engine NDJSON line -> zero or more (role, text, ts, usage, model) tuples.
fn extract_line_messages(engine: &str, value: &Value, images: ImageMode) -> LineRows {
    match engine {
        "claude" => extract_claude_line(value, images),
        "codebuddy" => extract_codebuddy_line(value, images),
        "kimi" => extract_kimi_line(value),
        "grok" => extract_grok_line(value),
        "pi" | "omp" => extract_pi_family_line(engine, value, images),
        "qoder" | "qoder-cn" => extract_qoder_line(value, images),
        "minimax" => extract_minimax_line(value),
        _ => Vec::new(),
    }
}

// ==================== MiniMax Code ====================

/// MiniMax Code transcript lines: `{message_id, turn_id, message:{role,
/// content:[parts], timestamp(ms), usage?, model?, toolCallId?, toolName?}}`
/// (shape verified against a live install's
/// `~/.minimax/v2/sessions/<…>/messages.jsonl`). Content parts spell
/// `text` / `thinking` / `toolCall`; a `toolResult` message resolves the
/// matching call by its `toolCallId`.
fn extract_minimax_line(value: &Value) -> LineRows {
    let Some(message) = value.get("message") else {
        return Vec::new();
    };
    let role = message.get("role").and_then(Value::as_str).unwrap_or("");
    let ts = message
        .get("timestamp")
        .and_then(Value::as_i64)
        .map(|ms| ms.to_string());
    match role {
        "user" => {
            let text = minimax_text_of_content(message.get("content"));
            // Strip the ACP image-injection marker block (same `<image
            // path>` tag format as kimi, so one tag parser serves both).
            let (display, images) = match text.find(crate::engine::images::MINIMAX_IMAGE_MARKER) {
                Some(idx) => (
                    text[..idx].trim_end().to_string(),
                    embedded_image_paths(&text[idx..]),
                ),
                None => (text, Vec::new()),
            };
            if display.trim().is_empty() && images.is_empty() {
                Vec::new()
            } else {
                vec![LineRow {
                    images,
                    ..LineRow::new("user", display, ts)
                }]
            }
        }
        "assistant" => {
            let mut out = Vec::new();
            let mut text = String::new();
            for part in message
                .get("content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                match part.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(t) = part.get("text").and_then(Value::as_str) {
                            text.push_str(t);
                        }
                    }
                    Some("thinking") => {
                        pi_flush_text(&mut out, &mut text, &ts, "assistant");
                        if let Some(t) = part.get("thinking").and_then(Value::as_str) {
                            out.push(LineRow::new("thinking", t.to_string(), ts.clone()));
                        }
                    }
                    Some("toolCall") => {
                        pi_flush_text(&mut out, &mut text, &ts, "assistant");
                        let name = part.get("name").and_then(Value::as_str).unwrap_or("tool");
                        let arguments = part.get("arguments");
                        out.push(LineRow {
                            path: arguments.and_then(crate::engine::tool_path_arg),
                            args: arguments.and_then(crate::engine::parse_tool_args_value),
                            tool_call_id: part
                                .get("id")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                            todos: arguments.and_then(crate::engine::parse_todo_args),
                            ..LineRow::new("tool", name.to_string(), ts.clone())
                        });
                    }
                    _ => {}
                }
            }
            pi_flush_text(&mut out, &mut text, &ts, "assistant");
            if let Some(row) = out.iter_mut().rev().find(|row| row.role == "assistant") {
                row.model = message
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
            if let Some(usage) = minimax_usage(message.get("usage")) {
                out.push(LineRow {
                    usage: Some(usage),
                    ..LineRow::new("__usage__", String::new(), ts)
                });
            }
            out
        }
        "toolResult" => {
            let text = minimax_text_of_content(message.get("content"));
            let mut result = serde_json::Map::new();
            result.insert("text".to_string(), serde_json::Value::String(text));
            if message.get("isError").and_then(Value::as_bool) == Some(true) {
                result.insert("isError".to_string(), serde_json::Value::Bool(true));
            }
            vec![LineRow {
                tool_call_id: message
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                result: Some(serde_json::Value::Object(result)),
                ..LineRow::new("__tool_result__", String::new(), ts)
            }]
        }
        _ => Vec::new(),
    }
}

/// Join the `text` payloads of a minimax content block list.
fn minimax_text_of_content(content: Option<&Value>) -> String {
    content
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .filter(|part| type_str(part) == "text")
                .filter_map(|part| part.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default()
}

/// minimax usage `{input, output, totalTokens, cacheRead…}` → the snake_case
/// keys the history ledger stores.
fn minimax_usage(usage: Option<&Value>) -> Option<Value> {
    let usage = usage?.as_object()?;
    let get = |key: &str| usage.get(key).and_then(Value::as_u64);
    let input = get("input")?;
    let output = get("output")?;
    let total = usage.get("totalTokens").and_then(Value::as_u64)?;
    Some(serde_json::json!({
        "input_tokens": input,
        "output_tokens": output,
        "total_tokens": total,
        "cache_read": get("cacheRead"),
    }))
}

// ==================== Codex ====================

/// Codex rollout lines: {timestamp, type, payload}.
fn extract_codex_line(value: &Value, images: ImageMode) -> LineRows {
    let line_type = type_str(value);
    let ts = ts_string(value, &["timestamp"]);
    match line_type {
        "response_item" => {
            let Some(payload) = value.get("payload") else {
                return Vec::new();
            };
            let kind = type_str(payload);
            // Reasoning items persist the visible summary; encrypted
            // content is skipped.
            if kind == "reasoning" {
                let text = match payload.get("summary") {
                    Some(Value::Array(parts)) => text_of_parts(parts, false, "\n"),
                    _ => String::new(),
                };
                return if text.trim().is_empty() {
                    Vec::new()
                } else {
                    vec![LineRow::new("thinking", text, ts)]
                };
            }
            if matches!(kind, "function_call" | "custom_tool_call") {
                let name = payload["name"].as_str().filter(|s| !s.trim().is_empty()).unwrap_or("tool");
                let mut row = LineRow::new("tool", name.to_owned(), ts);
                if images == ImageMode::Collect {
                    row.tool_call_id = crate::engine::tool_call_identity(payload["call_id"].as_str());
                    if kind == "function_call" {
                        row.codex_tool = Some(CodexTool::Function);
                        row.args = crate::engine::parse_tool_args_value(&payload["arguments"]);
                    } else {
                        row.codex_tool = Some(CodexTool::Custom);
                        row.args = payload.get("input").filter(|input| !input.is_null()).cloned();
                    }
                    row.path = row.args.as_ref().and_then(crate::engine::tool_path_arg);
                }
                return vec![row];
            }
            if matches!(kind, "function_call_output" | "custom_tool_call_output") {
                if images == ImageMode::SkipDataUrls || payload["output"].is_null() {
                    return Vec::new();
                }
                let Some(id) = crate::engine::tool_call_identity(payload["call_id"].as_str()) else {
                    return Vec::new();
                };
                return vec![LineRow {
                    tool_call_id: Some(id),
                    codex_tool: Some(if kind == "function_call_output" {
                        CodexTool::Function
                    } else {
                        CodexTool::Custom
                    }),
                    result: Some(payload["output"].clone()),
                    ..LineRow::new("__tool_result__", String::new(), ts)
                }];
            }
            if kind != "message" {
                return Vec::new();
            }
            let role = payload
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if role != "user" && role != "assistant" {
                return Vec::new();
            }
            // content blocks: input_text / output_text
            let content = payload.get("content");
            let text = match content {
                Some(Value::Array(parts)) => text_of_parts(parts, false, ""),
                other => content_text(other),
            };
            let mut collected = RowImages::default();
            if let Some(Value::Array(parts)) = content {
                for part in parts.iter().filter(|p| type_str(p) == "input_image") {
                    if let Some(url) = image_field(part, "image_url") {
                        collected.record(images, || Some(url.to_owned()));
                    }
                }
            }
            if !user_row_is_visible(&text, !collected.is_empty()) {
                Vec::new()
            } else {
                vec![collected.into_row(&role, text, ts)]
            }
        }
        "event_msg" => {
            let Some(payload) = value.get("payload") else {
                return Vec::new();
            };
            if payload.get("type").and_then(Value::as_str) == Some("token_count") {
                if let Some(usage) = usage_from_codex_token_info(payload.get("info")) {
                    return vec![LineRow {
                        usage: Some(usage),
                        ..LineRow::new("__usage__", String::new(), ts)
                    }];
                }
            }
            Vec::new()
        }
        _ => Vec::new(),
    }
}

/// Flush buffered assistant text ahead of a toolCall/thinking part so the
/// timeline keeps calls where they actually happened.
fn pi_flush_text(out: &mut LineRows, text: &mut String, ts: &Option<String>, role: &str) {
    if !text.trim().is_empty() {
        out.push(LineRow::new(role, std::mem::take(text), ts.clone()));
    }
}

/// One pi/omp assistant content part -> rows appended to `out`, with plain
/// text accumulating into `text`.
fn pi_assistant_part(part: &Value, out: &mut LineRows, text: &mut String, ts: &Option<String>) {
    match part.get("type").and_then(Value::as_str) {
        Some("text") => {
            if let Some(t) = part.get("text").and_then(Value::as_str) {
                text.push_str(t);
            }
        }
        Some("toolCall") => {
            pi_flush_text(out, text, ts, "assistant");
            let name = part.get("name").and_then(Value::as_str).unwrap_or("tool");
            let intent = part.get("intent").and_then(Value::as_str);
            let arguments = part.get("arguments");
            out.push(LineRow {
                path: arguments.and_then(crate::engine::tool_path_arg),
                args: arguments.and_then(crate::engine::parse_tool_args_value),
                tool_call_id: part.get("id").and_then(Value::as_str).map(str::to_string),
                // Session files store `arguments` as an already-parsed object.
                todos: arguments.and_then(crate::engine::parse_todo_args),
                ..LineRow::new(
                    "tool",
                    crate::engine::pi_family::tool_label(name, intent),
                    ts.clone(),
                )
            });
        }
        Some("thinking") => {
            pi_flush_text(out, text, ts, "assistant");
            if let Some(t) = part.get("thinking").and_then(Value::as_str) {
                out.push(LineRow::new("thinking", t.to_string(), ts.clone()));
            }
        }
        _ => {}
    }
}

/// Match the same state vocabulary as the frontend's `agentState`, while
/// accepting the duration/exit annotations and merge prefix in task summaries.
fn pi_async_status(status: &str) -> Option<&'static str> {
    let summary = status.split(['(', '>']).next()?.trim();
    let mut words = summary.split_whitespace();
    let first = words.next()?;
    let state = if first.eq_ignore_ascii_case("merge") { words.next()? } else { first };
    if words.next().is_some() {
        return None;
    }
    [
        "active", "in_progress", "pending", "queued", "running", "aborted",
        "canceled", "cancelled", "complete", "completed", "done", "error",
        "errored", "failed", "finished", "idle", "killed", "parked", "stopped",
        "succeeded", "success", "timed_out", "timeout",
    ].into_iter().find(|known| state.eq_ignore_ascii_case(known))
}

struct PiAsyncTaskResult<'a> {
    range: std::ops::Range<usize>,
    id: Option<&'a str>,
    status: Option<&'static str>,
}

/// Only outer result envelopes carry status. A closed envelope discards any
/// nested examples; output/preview blocks are quoted even if truncated. Bare
/// opening-tag fragments have no closing envelope proving nesting, so retain
/// the legacy adjacent-fragment format rather than treating it as a tree.
fn pi_async_task_results(text: &str) -> Vec<PiAsyncTaskResult<'_>> {
    static TAG: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"<(/?)(task-result|output|preview)\b((?:[^>"']|"[^"]*"|'[^']*')*)>"#).unwrap()
    });
    static ATTRIBUTE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        // Consume entire attribute values, including attributes we ignore, so
        // quoted text such as `agent="example id=Other"` cannot supply an id.
        regex::Regex::new(r#"(?:^|\s)([^\s=]+)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+))"#).unwrap()
    });
    let mut results: Vec<PiAsyncTaskResult<'_>> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    let mut quoted_depth = 0usize;
    for tag in TAG.captures_iter(text) {
        let closing = &tag[1] == "/";
        if &tag[2] != "task-result" {
            if closing {
                quoted_depth = quoted_depth.saturating_sub(1);
            } else if !tag[3].trim_end().ends_with('/') {
                quoted_depth += 1;
            }
            continue;
        }
        // A sample need not be balanced markup. Even its closing result tags
        // are opaque until the surrounding output/preview block ends.
        if quoted_depth != 0 {
            continue;
        }
        if closing {
            if let Some(index) = open.pop() {
                results[index].range.end = tag.get(0).unwrap().end();
                results.truncate(index + 1);
            }
            continue;
        }
        let index = results.len();
        let mut result = PiAsyncTaskResult {
            range: tag.get(0).unwrap().range(),
            id: None,
            status: None,
        };
        for attribute in ATTRIBUTE.captures_iter(tag.get(3).unwrap().as_str()) {
            let value = attribute.get(2)
                .or_else(|| attribute.get(3))
                .or_else(|| attribute.get(4))
                .unwrap().as_str().trim();
            match &attribute[1] {
                "id" => result.id = (!value.is_empty()).then_some(value),
                "status" => result.status = pi_async_status(value),
                _ => {}
            }
        }
        results.push(result);
        if !tag[3].trim_end().ends_with('/') {
            open.push(index);
        }
    }
    results
}

/// Async completions are status snapshots, not user/assistant chat bodies.
/// Job headers associate each result with its background handle: job-manager
/// may suffix that handle on collision without changing the actual agent id.
fn pi_async_result_rows(value: &Value) -> LineRows {
    static JOB_HEADER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?m)^(?:Background job (\S+) has completed[^\r\n]*|── Job (\S+)(?: \([^\r\n]*\))? ──)[ \t]*\r?$").unwrap()
    });
    let mut jobs = value
        .get("details")
        .and_then(|details| details.get("jobs"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let scoped = !jobs.is_empty();
    let text = content_text(value.get("content"));
    let mut headers = JOB_HEADER.captures_iter(&text).peekable();
    let mut job_id = None;
    let mut previous_end = 0;
    for result in pi_async_task_results(&text) {
        while headers.peek().is_some_and(|header| header.get(0).unwrap().start() < result.range.start) {
            let header = headers.next().unwrap();
            // A result body can quote an entire job delivery, including its
            // header. It must not change the owner of the next outer result.
            if header.get(0).unwrap().start() >= previous_end {
                job_id = header.get(1).or_else(|| header.get(2)).map(|id| id.as_str());
            }
        }
        previous_end = result.range.end;
        let Some(id) = result.id else { continue };
        if scoped {
            // `jobId` is the background handle and may carry a collision
            // suffix; `agentId` is the real agent identity. Both match a tag,
            // and the explicit agent identity wins over the handle when no
            // header disambiguates them.
            let job = jobs.iter_mut().find(|job| {
                let identity = job.get("id").and_then(Value::as_str)
                    .or_else(|| job.get("agentId").and_then(Value::as_str));
                let handle = job.get("jobId").and_then(Value::as_str);
                match job_id {
                    Some(owner) => handle == Some(owner) || identity == Some(owner),
                    None => identity == Some(id) || handle == Some(id),
                }
            });
            let Some(job) = job.and_then(Value::as_object_mut) else { continue };
            if job.get("type").and_then(Value::as_str).is_some_and(|kind| kind != "task") {
                continue;
            }
            // An explicit structured agent id is authoritative, just like a
            // structured status; only a jobId-only row needs identity repair.
            if job.get("id").is_some_and(|explicit| explicit.as_str() != Some(id)) {
                continue;
            }
            if let Some(agent) = job.get("agentId").and_then(Value::as_str).map(str::to_string) {
                job.insert("id".into(), Value::String(agent));
            } else {
                job.entry("id").or_insert_with(|| Value::String(id.to_string()));
            }
            if let Some(status) = result.status {
                job.entry("status").or_insert_with(|| Value::String(status.to_string()));
            }
        } else if let Some(status) = result.status {
            let mut job = serde_json::json!({"id": id, "type": "task", "status": status});
            if let Some(job_id) = job_id {
                job["jobId"] = Value::String(job_id.to_string());
            }
            jobs.push(job);
        }
    }
    for job in &mut jobs {
        let Some(job) = job.as_object_mut() else { continue };
        if !job.contains_key("id") {
            // No tag settled this row: the real agent identity is still the
            // one the panel's dispatch knows, not the suffixed job handle.
            if let Some(id) = job.get("agentId").or_else(|| job.get("jobId"))
                .and_then(Value::as_str).map(str::to_string) {
                job.insert("id".into(), Value::String(id));
            }
        }
    }
    if jobs.is_empty() {
        return Vec::new();
    }
    vec![LineRow {
        result: Some(serde_json::json!({"details": {"jobs": jobs}})),
        ..LineRow::new("__agent_status__", String::new(), ts_string(value, &["timestamp"]))
    }]
}

/// pi/omp session lines: {type:"message", timestamp, message:{role, content, usage?}}
fn extract_pi_family_line(engine: &str, value: &Value, images: ImageMode) -> LineRows {
    if value.get("type").and_then(Value::as_str) == Some("custom_message")
        && value.get("customType").and_then(Value::as_str) == Some("async-result")
    {
        return pi_async_result_rows(value);
    }
    // pi records a compaction as its own entry type (`type:"compaction"` with a
    // structured `summary`), not as a message, so the message gate below used
    // to drop it and the transcript lost the point where context was compacted
    // (issue #1618). Retag it exactly like Claude's reloaded summary (#1603) so
    // the timeline draws the same grey line; the body rides along unrendered.
    // A `fromHook` compaction can carry an empty body — the marker still stands,
    // because the compaction itself happened.
    if value.get("type").and_then(Value::as_str) == Some("compaction") {
        let summary = value.get("summary").and_then(Value::as_str).unwrap_or("");
        return vec![LineRow::new(
            COMPACT_SUMMARY_ROLE,
            summary.to_string(),
            ts_string(value, &["timestamp"]),
        )];
    }
    if value.get("type").and_then(Value::as_str) != Some("message") {
        return Vec::new();
    }
    let ts = ts_string(value, &["timestamp"]);
    let Some(message) = value.get("message") else {
        return Vec::new();
    };
    let role = message.get("role").and_then(Value::as_str).unwrap_or("");
    let usage = message.get("usage").cloned();
    let model = message
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string);
    let effort = value
        .get("effort")
        .or_else(|| message.get("effort"))
        .or_else(|| message.get("thinking_effort"))
        .and_then(Value::as_str)
        .map(str::to_string);
    match role {
        "user" => {
            let content = message.get("content");
            let text = match content {
                Some(Value::Array(parts)) => text_of_parts(parts, true, ""),
                other => content_text(other),
            };
            let mut collected = RowImages::default();
            if let Some(Value::Array(parts)) = content {
                for part in parts.iter().filter(|p| type_str(p) == "image") {
                    if let Some(data) = image_field(part, "data") {
                        collected.record(images, || pi_image_part(part, engine, data));
                    }
                }
            }
            if text.trim().is_empty() && collected.is_empty() {
                Vec::new()
            } else {
                vec![LineRow {
                    usage,
                    ..collected.into_row("user", text, ts)
                }]
            }
        }
        // Assistant content interleaves text and toolCall parts; walk it in
        // order so the timeline shows tool calls where they actually happened.
        "assistant" => match message.get("content") {
            Some(Value::Array(parts)) => {
                let mut out: LineRows = Vec::new();
                let mut text = String::new();
                for part in parts {
                    pi_assistant_part(part, &mut out, &mut text, &ts);
                }
                if !text.trim().is_empty() {
                    out.push(LineRow {
                        usage,
                        model,
                        effort,
                        ..LineRow::new("assistant", text, ts)
                    });
                }
                out
            }
            other => {
                let text = content_text(other);
                if text.trim().is_empty() {
                    Vec::new()
                } else {
                    vec![LineRow {
                        usage,
                        model,
                        effort,
                        ..LineRow::new("assistant", text, ts)
                    }]
                }
            }
        },
        "toolResult" => {
            let content = message.get("content").cloned();
            let text = match content.as_ref() {
                Some(Value::Array(parts)) => text_of_parts(parts, false, "\n"),
                other => content_text(other),
            };
            let details = message.get("details").filter(|v| !v.is_null());
            let failed = message.get("isError").and_then(Value::as_bool) == Some(true);
            let result = if failed || details.is_some() {
                let mut result = serde_json::json!({"text": text});
                if let Some(details) = details {
                    result["details"] = details.clone();
                }
                if failed {
                    result["isError"] = Value::Bool(true);
                }
                Some(result)
            } else {
                Some(Value::String(text))
            };
            vec![LineRow {
                tool_call_id: message
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                result,
                ..LineRow::new("__tool_result__", String::new(), ts)
            }]
        }
        _ => Vec::new(),
    }
}

/// Flush buffered claude text as a row carrying the line's usage/model/effort.
fn claude_flush_text(
    out: &mut LineRows,
    text: &mut String,
    role: &str,
    ts: &Option<String>,
    usage: &Option<Value>,
    model: &Option<String>,
    effort: &Option<String>,
) {
    if !text.trim().is_empty() {
        out.push(LineRow {
            usage: usage.clone(),
            model: model.clone(),
            effort: effort.clone(),
            ..LineRow::new(role, std::mem::take(text), ts.clone())
        });
    }
}

/// One claude content block; text accumulates, thinking/tool_use flush it.
fn claude_block_rows(
    block: &Value,
    images: ImageMode,
    out: &mut LineRows,
    text: &mut String,
    collected_images: &mut RowImages,
    role: &str,
    ts: &Option<String>,
    usage: &Option<Value>,
    model: &Option<String>,
    effort: &Option<String>,
) {
    match block.get("type").and_then(Value::as_str) {
        Some("thinking") => {
            claude_flush_text(out, text, role, ts, usage, model, effort);
            if let Some(t) = block.get("thinking").and_then(Value::as_str) {
                out.push(LineRow::new("thinking", t.to_string(), ts.clone()));
            }
        }
        Some("tool_use") => {
            claude_flush_text(out, text, role, ts, usage, model, effort);
            let name = block
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_string();
            let input = block.get("input");
            out.push(LineRow {
                path: input.and_then(crate::engine::tool_path_arg),
                args: input.and_then(crate::engine::parse_tool_args_value),
                todos: input.and_then(crate::engine::parse_todo_args),
                // The CLI stamps every call with the id its result comes
                // back on. Without it `fold_rows` can only guess at the
                // pairing (latest unanswered row), and parallel calls of
                // one tool — four `TaskCreate` in a row, say — hand their
                // results to whichever row happened to be last.
                tool_call_id: block.get("id").and_then(Value::as_str).map(str::to_string),
                ..LineRow::new("tool", name, ts.clone())
            });
        }
        Some("tool_result") => {
            let res = block.get("content").cloned();
            out.push(LineRow {
                tool_call_id: block
                    .get("tool_use_id")
                    .or_else(|| block.get("toolUseId"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                result: res,
                ..LineRow::new("__tool_result__", String::new(), ts.clone())
            });
        }
        Some("image") => {
            if let Some(source) = block.get("source") {
                if let Some(data) = image_field(source, "data") {
                    collected_images.record(images, || {
                        let mime = source.get("media_type").and_then(Value::as_str).unwrap_or("image/png");
                        Some(format!("data:{mime};base64,{data}"))
                    });
                }
            }
        }
        _ => {
            if let Some(t) = block.get("text").and_then(Value::as_str) {
                text.push_str(t);
            }
        }
    }
}

fn extract_claude_line(value: &Value, images: ImageMode) -> LineRows {
    let line_type = type_str(value);
    if line_type == "system" {
        if value.get("subtype").and_then(Value::as_str) == Some("compact_boundary") {
            let post_tokens = value
                .get("compactMetadata")
                .and_then(|m| m.get("postTokens").or_else(|| m.get("post_tokens")))
                .and_then(Value::as_i64);
            if let Some(tokens) = post_tokens {
                let ts = ts_string(value, &["timestamp"]);
                let usage = serde_json::json!({
                    "input_tokens": tokens,
                    "total_tokens": tokens,
                });
                return vec![LineRow {
                    usage: Some(usage),
                    ..LineRow::new("__usage__", String::new(), ts)
                }];
            }
        }
        return Vec::new();
    }
    if line_type != "user" && line_type != "assistant" {
        return Vec::new();
    }
    // Slash-command expansions and other CLI-internal turns are logged with
    // `isMeta`; Claude Code itself never renders them in the transcript.
    if value.get("isMeta").and_then(Value::as_bool) == Some(true) {
        return Vec::new();
    }
    let Some(message) = value.get("message") else {
        return Vec::new();
    };
    let role = message
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or(line_type)
        .to_string();
    let ts = ts_string(value, &["timestamp"]);
    let usage = message.get("usage").cloned();
    let model = message
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string);
    let effort = value
        .get("effort")
        .or_else(|| message.get("effort"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let content = message.get("content");
    let mut out = Vec::new();
    match content {
        Some(Value::Array(blocks)) => {
            // Walk content blocks in order so thinking and tool calls land
            // where they actually happened relative to the text.
            let mut text = String::new();
            let mut collected = RowImages::default();
            for block in blocks {
                claude_block_rows(
                    block,
                    images,
                    &mut out,
                    &mut text,
                    &mut collected,
                    &role,
                    &ts,
                    &usage,
                    &model,
                    &effort,
                );
            }
            if !text.trim().is_empty() {
                out.push(LineRow {
                    usage,
                    model,
                    effort,
                    ..collected.into_row(&role, text, ts)
                });
            } else if !collected.is_empty() {
                out.push(collected.into_row(&role, String::new(), ts));
            }
        }
        _ => {
            let text = content_text(content);
            if !text.trim().is_empty() {
                out.push(LineRow {
                    usage,
                    model,
                    effort,
                    ..LineRow::new(&role, text, ts)
                });
            }
        }
    }
    out
}

// ==================== CodeBuddy ====================

/// CodeBuddy transcripts are NOT Claude-shaped. Conversation lines are
/// `{"type":"message","role":"user|assistant","content":[{"type":"input_text"|
/// "output_text","text":...}],"sessionId":...,"cwd":...,"timestamp":<ms>}`
/// (user parts are `input_text`, assistant parts `output_text`); tool
/// activity arrives as `function_call` / `function_call_output` items (both
/// top-level and, defensively, inside message content); `file-history-snapshot`
/// and `ai-title` lines are CLI bookkeeping. Verified against real CLI
/// v2.175.0 transcripts.
fn extract_codebuddy_line(value: &Value, images: ImageMode) -> LineRows {
    let ts = codebuddy_ts(value);
    match type_str(value) {
        "message" => codebuddy_message_rows(value, images, ts),
        "function_call" => vec![codebuddy_tool_row(value, ts)],
        "function_call_output" => codebuddy_tool_result_row(value, ts).into_iter().collect(),
        _ => Vec::new(),
    }
}

/// CodeBuddy stamps milliseconds-since-epoch (numeric); accept the stringly
/// forms too so a schema tweak degrades instead of zeroing timestamps.
fn codebuddy_ts(value: &Value) -> Option<String> {
    for key in ["timestamp", "ts"] {
        if let Some(n) = value.get(key).and_then(Value::as_i64) {
            return Some(n.to_string());
        }
    }
    ts_string(value, &["timestamp", "ts"])
}

fn codebuddy_call_id(value: &Value) -> Option<String> {
    value
        .get("call_id")
        .or_else(|| value.get("callId"))
        .or_else(|| value.get("id"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn codebuddy_tool_row(value: &Value, ts: Option<String>) -> LineRow {
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("tool")
        .to_string();
    let args = value
        .get("arguments")
        .or_else(|| value.get("input"))
        .and_then(crate::engine::parse_tool_args_value);
    LineRow {
        path: args.as_ref().and_then(crate::engine::tool_path_arg),
        todos: args.as_ref().and_then(crate::engine::parse_todo_args),
        args,
        tool_call_id: codebuddy_call_id(value),
        ..LineRow::new("tool", name, ts)
    }
}

fn codebuddy_tool_result_row(value: &Value, ts: Option<String>) -> Option<LineRow> {
    let result = value.get("output").or_else(|| value.get("result")).cloned();
    result.map(|result| LineRow {
        tool_call_id: codebuddy_call_id(value),
        result: Some(result),
        ..LineRow::new("__tool_result__", String::new(), ts)
    })
}

fn codebuddy_message_rows(value: &Value, images: ImageMode, ts: Option<String>) -> LineRows {
    let role = match value.get("role").and_then(Value::as_str) {
        Some(role @ ("user" | "assistant")) => role,
        _ => return Vec::new(),
    };
    let usage = value.get("usage").cloned();
    let model = value
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string);
    let Some(blocks) = value.get("content").and_then(Value::as_array) else {
        let text = content_text(value.get("content"));
        return if text.trim().is_empty() {
            Vec::new()
        } else {
            vec![LineRow {
                usage,
                model,
                ..LineRow::new(role, text, ts)
            }]
        };
    };
    let mut out: LineRows = Vec::new();
    let mut text = String::new();
    let mut collected = RowImages::default();
    // Flush buffered text/images before every tool row so the transcript keeps
    // its content order (the history view renders rows in emission order).
    let flush_text = |out: &mut LineRows, text: &mut String, collected: &mut RowImages| {
        if !text.trim().is_empty() {
            out.push(std::mem::take(collected).into_row(role, std::mem::take(text), ts.clone()));
        } else if !collected.is_empty() {
            out.push(std::mem::take(collected).into_row(role, String::new(), ts.clone()));
        }
    };
    for block in blocks {
        match block.get("type").and_then(Value::as_str) {
            Some("input_text") | Some("output_text") | Some("text") => {
                if let Some(t) = block.get("text").and_then(Value::as_str) {
                    text.push_str(t);
                }
            }
            Some("input_image") => {
                if let Some(url) = image_field(block, "image_url") {
                    collected.record(images, || Some(url.to_owned()));
                }
            }
            Some("function_call") => {
                flush_text(&mut out, &mut text, &mut collected);
                out.push(codebuddy_tool_row(block, ts.clone()));
            }
            Some("function_call_output") => {
                flush_text(&mut out, &mut text, &mut collected);
                out.extend(codebuddy_tool_result_row(block, ts.clone()));
            }
            _ => {}
        }
    }
    flush_text(&mut out, &mut text, &mut collected);
    // usage/model belong to the turn, not to one block: attach them to the
    // message's last content row, or to its last row when the content holds
    // only tool blocks (otherwise a tool-only turn loses its usage entirely).
    let target = out
        .iter()
        .rposition(|row| row.role == role)
        .or_else(|| (!out.is_empty()).then(|| out.len() - 1));
    if let Some(index) = target {
        let row = &mut out[index];
        row.usage = usage;
        row.model = model;
    }
    out
}

fn extract_kimi_line(value: &Value) -> LineRows {
    let line_type = type_str(value);
    let ts = value
        .get("time")
        .and_then(Value::as_i64)
        .map(|ms| ms.to_string());
    match line_type {
        "turn.prompt" => {
            let text = content_text(value.get("input"));
            // Strip our image-injection marker block.
            let (display, images) = match text.find(crate::engine::images::KIMI_IMAGE_MARKER) {
                Some(idx) => (
                    text[..idx].trim_end().to_string(),
                    embedded_image_paths(&text[idx..]),
                ),
                None => (text, Vec::new()),
            };
            if display.trim().is_empty() && images.is_empty() {
                Vec::new()
            } else {
                vec![LineRow {
                    images,
                    ..LineRow::new("user", display, ts)
                }]
            }
        }
        "context.append_loop_event" => {
            let Some(event) = value.get("event") else {
                return Vec::new();
            };
            if event.get("type").and_then(Value::as_str) != Some("content.part") {
                return Vec::new();
            }
            let Some(part) = event.get("part") else {
                return Vec::new();
            };
            match part.get("type").and_then(Value::as_str) {
                Some("text") => {
                    let text = part
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if text.trim().is_empty() {
                        Vec::new()
                    } else {
                        vec![LineRow::new("assistant", text, ts)]
                    }
                }
                Some("tool_call") => {
                    let name = part
                        .get("name")
                        .or_else(|| part.get("tool_name"))
                        .and_then(Value::as_str)
                        .unwrap_or("tool")
                        .to_string();
                    let args = part
                        .get("arguments")
                        .or_else(|| part.get("input"))
                        .or_else(|| part.get("args"));
                    vec![LineRow {
                        path: args.and_then(crate::engine::tool_path_arg),
                        args: args.and_then(crate::engine::parse_tool_args_value),
                        todos: args.and_then(crate::engine::parse_todo_args),
                        ..LineRow::new("tool", name, ts)
                    }]
                }
                _ => Vec::new(),
            }
        }
        _ => Vec::new(),
    }
}

fn extract_grok_line(value: &Value) -> LineRows {
    let line_type = type_str(value);
    let ts = ts_string(value, &["timestamp", "created_at", "createdAt"]);
    match line_type {
        "user" => {
            // Envelope stripping (`<user_info>` / `<user_query>`) lives in
            // `normalize_extracted_row` so it is shared across engines.
            if value.get("synthetic_reason").is_some() {
                return Vec::new();
            }
            let text = content_text(value.get("content"));
            if text.trim().is_empty() {
                Vec::new()
            } else {
                vec![LineRow::new("user", text, ts)]
            }
        }
        "reasoning" => {
            let text = match value.get("summary") {
                Some(Value::Array(parts)) => text_of_parts(parts, false, "\n"),
                Some(Value::String(s)) => s.clone(),
                _ => String::new(),
            };
            if text.trim().is_empty() {
                Vec::new()
            } else {
                vec![LineRow::new("thinking", text, ts)]
            }
        }
        "assistant" => {
            let mut out = Vec::new();
            let text = content_text(value.get("content"));
            if !text.trim().is_empty() {
                let usage = value.get("usage").cloned();
                out.push(LineRow {
                    usage,
                    ..LineRow::new("assistant", text, ts.clone())
                });
            }
            if let Some(calls) = value.get("tool_calls").and_then(Value::as_array) {
                for call in calls {
                    let function = call.get("function");
                    let name = function
                        .and_then(|f| f.get("name"))
                        .or_else(|| call.get("name"))
                        .and_then(Value::as_str)
                        .unwrap_or("tool")
                        .to_string();
                    let args = function
                        .and_then(|f| f.get("arguments"))
                        .or_else(|| call.get("arguments"))
                        .or_else(|| call.get("input"));
                    out.push(LineRow {
                        path: args.and_then(crate::engine::tool_path_arg),
                        args: args.and_then(crate::engine::parse_tool_args_value),
                        todos: args.and_then(crate::engine::parse_todo_args),
                        ..LineRow::new("tool", name, ts.clone())
                    });
                }
            }
            out
        }
        _ => Vec::new(),
    }
}

// ==================== Qoder ====================

/// Qoder jsonl records are Claude-shaped (`type`, `message.content`, `uuid`,
/// `timestamp`) with three extras (reference engine/qoder_history.rs):
/// `isSidechain` marks subagent transcripts, `toolUseResult` envelopes carry
/// tool output, and the typed prompt is mirrored under `humanInput.text`.
fn qoder_is_sidechain(value: &Value) -> bool {
    match value.get("isSidechain") {
        Some(Value::Bool(true)) => true,
        Some(Value::String(s)) => s.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

/// A `toolUseResult` user record: forward its tool_result blocks, keeping the
/// call id so results pair with their call instead of arrival order.
fn qoder_tool_result_rows(value: &Value, ts: &Option<String>) -> LineRows {
    let mut out = Vec::new();
    let Some(blocks) = value
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
    else {
        return out;
    };
    for block in blocks {
        if block.get("type").and_then(Value::as_str) != Some("tool_result") {
            continue;
        }
        out.push(LineRow {
            tool_call_id: block
                .get("tool_use_id")
                .or_else(|| block.get("toolUseId"))
                .and_then(Value::as_str)
                .map(str::to_string),
            result: block.get("content").cloned(),
            ..LineRow::new("__tool_result__", String::new(), ts.clone())
        });
    }
    out
}

fn extract_qoder_line(value: &Value, images: ImageMode) -> LineRows {
    if qoder_is_sidechain(value) {
        return Vec::new();
    }
    let line_type = type_str(value);
    if line_type != "user" && line_type != "assistant" {
        return Vec::new();
    }
    let ts = ts_string(value, &["timestamp"]);
    if line_type == "user" && value.get("toolUseResult").is_some() {
        return qoder_tool_result_rows(value, &ts);
    }
    let mut rows = extract_claude_line(value, images);
    if line_type == "assistant" {
        // Stamp tool rows with their tool_use block ids (emitted in block
        // order by the claude walk) so qoder's id-keyed toolUseResult
        // envelopes pair by id, not arrival order.
        let mut call_ids = value
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
            .filter_map(|b| b.get("id").and_then(Value::as_str));
        for row in rows.iter_mut() {
            if row.role == "tool" {
                row.tool_call_id = call_ids.next().map(str::to_string);
            }
        }
    }
    if !rows.is_empty() || line_type != "user" {
        return rows;
    }
    // The typed prompt also lives under humanInput.text; use it when the
    // claude-shaped message.content carried nothing.
    match value
        .get("humanInput")
        .and_then(|input| input.get("text"))
        .and_then(Value::as_str)
        .map(str::trim)
    {
        Some(text) if !text.is_empty() => vec![LineRow::new("user", text.to_string(), ts)],
        _ => Vec::new(),
    }
}

// ==================== OpenCode ====================

/// OpenCode stores one session as a JSON tree under `<data>/storage/`:
/// `session/<projectId>/<sessionId>.json` (metadata: id, directory, title,
/// time), `message/<sessionId>/<messageId>.json` (role, time, model), and
/// `part/<messageId>/<partId>.json` (text / reasoning / tool / step-finish).
/// Shapes verified against ~/.local/share/opencode/storage (opencode 1.1.16)
/// and the reference delete path (commands_opencode_catalog.rs removes
/// `storage/<parent>/<id>[.json]`). The db row points at the session
/// metadata file; everything else hangs off it.
fn opencode_storage_root(session_meta: &Path) -> Option<PathBuf> {
    let project_dir = session_meta.parent()?;
    let session_dir = project_dir.parent()?;
    if session_dir.file_name()?.to_str()? != "session" {
        return None;
    }
    Some(session_dir.parent()?.to_path_buf())
}

// Tree-walk budgets: a real session is tens of messages; the caps keep a
// corrupt/huge tree from turning one sidebar refresh into a disk crawl.
const MAX_OPENCODE_MESSAGES: usize = 4096;
const MAX_OPENCODE_PARTS_PER_MESSAGE: usize = 512;
/// Scan-mode cap on one part file — tool outputs run to MB and the scanner
/// only keeps title/preview/count.
const SCAN_OPENCODE_PART_BYTES: u64 = 256 * 1024;
/// Scan-mode read budget for one serialized part. Oversized parts are skipped
/// instead of failing the whole session; export passes no cap so strict
/// completeness checks still parse and validate every part.
const SCAN_OPENCODE_PART_READ_BYTES: u64 = 2 * 1024 * 1024;

/// A missing child directory is OpenCode's representation of zero records.
/// All other I/O, malformed JSON and budget exhaustion are incomplete reads.
fn read_json_file_opt(path: &Path, byte_cap: Option<u64>) -> Result<Option<Value>, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("Read {}: {e}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(byte_cap.unwrap_or(u64::MAX).saturating_add(1))
        .read_to_end(&mut bytes).map_err(|e| format!("Read {}: {e}", path.display()))?;
    if byte_cap.is_some_and(|cap| bytes.len() as u64 > cap) {
        return Ok(None);
    }
    serde_json::from_slice(&bytes).map(Some).map_err(|e| format!("Parse {}: {e}", path.display()))
}

fn read_json_file(path: &Path, byte_cap: Option<u64>) -> Result<Value, String> {
    read_json_file_opt(path, byte_cap)?
        .ok_or_else(|| format!("Incomplete OpenCode read: {} exceeds part budget", path.display()))
}

/// Scan mode skips an oversized part body while keeping one row so the
/// sidebar still shows the message. Export parses the full part (no cap) and
/// remains strict about malformed or incomplete data.
fn opencode_skipped_part() -> Value {
    serde_json::json!({"type": "tool"})
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OpenCodeReadMode {
    /// Scan and browsing keep readable history up to the per-session/message
    /// budget caps (matching v1.3.1), while still rejecting corrupt JSON/SQLite.
    Tolerant,
    /// Markdown export fails closed when a session exceeds budget caps so an
    /// incomplete transcript can never overwrite an existing export.
    StrictExport,
}

#[cfg(test)]
fn opencode_list_json(dir: &Path, cap: usize) -> Result<Vec<PathBuf>, String> {
    opencode_list_json_mode(dir, cap, OpenCodeReadMode::StrictExport)
}

fn opencode_list_json_mode(dir: &Path, cap: usize, mode: OpenCodeReadMode) -> Result<Vec<PathBuf>, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("Read OpenCode directory {}: {e}", dir.display())),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let path = entry.map_err(|e| format!("Read OpenCode entry {}: {e}", dir.display()))?.path();
        if path.extension().and_then(|e| e.to_str()) == Some("json") {
            paths.push(path);
        }
    }
    paths.sort();
    if paths.len() > cap {
        if mode == OpenCodeReadMode::StrictExport {
            return Err(format!("Incomplete OpenCode read: {} exceeds record budget", dir.display()));
        }
        paths.truncate(cap);
    }
    Ok(paths)
}

/// Epoch-millis field as the string form `LineRow.ts` carries.
fn opencode_ts(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| value.get(k).and_then(Value::as_i64))
        .map(|ms| ms.to_string())
}

/// `step-finish` tokens → the claude-shaped usage object the context bar reads.
fn opencode_usage(part: &Value) -> Option<Value> {
    let tokens = part.get("tokens")?;
    let input = tokens.get("input").and_then(Value::as_i64).unwrap_or(0);
    let output = tokens.get("output").and_then(Value::as_i64).unwrap_or(0);
    let reasoning = tokens.get("reasoning").and_then(Value::as_i64).unwrap_or(0);
    let cache_read = tokens
        .get("cache")
        .and_then(|c| c.get("read"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let cache_write = tokens
        .get("cache")
        .and_then(|c| c.get("write"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    Some(serde_json::json!({
        "input_tokens": input,
        "output_tokens": output,
        "cache_read_input_tokens": cache_read,
        "cache_creation_input_tokens": cache_write,
        "total_tokens": input + output + reasoning,
    }))
}

struct OpenCodeMessages {
    entries: Vec<(Value, Vec<Value>)>,
    // A bounded prefix's last message is not the session's live tail.
    truncated: bool,
}

/// Walk one OpenCode session into extracted rows. `part_byte_cap` bounds
/// per-part reads (scan mode; oversized parts are skipped without failing);
/// None reads fully and strictly (reader/export mode). The session is
/// addressed either by a legacy storage-tree metadata path or by the virtual
/// SQLite address emitted by `discover_opencode`.
fn opencode_rows(
    session_path: &Path,
    images: ImageMode,
    part_byte_cap: Option<u64>,
    mode: OpenCodeReadMode,
    accepted_internal_frames: &HashSet<String>,
) -> Result<LineRows, String> {
    let messages = match super::split_opencode_db_path(session_path) {
        Some((db, session_id)) => opencode_db_messages(&db, &session_id, part_byte_cap, mode)?,
        None => opencode_tree_messages(session_path, part_byte_cap, mode)?,
    };
    let mut out = Vec::new();
    let count = messages.entries.len();
    for (index, (message, parts)) in messages.entries.into_iter().enumerate() {
        if !matches!(message.get("role").and_then(Value::as_str), Some("user" | "assistant")) {
            return Err(format!("Incomplete OpenCode read {}: invalid message role", session_path.display()));
        }
        // OpenCode publishes an assistant message before its first part. Only
        // that live tail may be absent from a browse/scan until the next read.
        if parts.is_empty()
            && mode == OpenCodeReadMode::Tolerant
            && !messages.truncated
            && index + 1 == count
            && message["role"] == "assistant"
            && message["time"]["completed"].is_null()
            && message["finish"].is_null()
            && message["error"].is_null()
        {
            continue;
        }
        if parts.is_empty() || parts.iter().any(|part| !part.get("type").is_some_and(Value::is_string)) {
            return Err(format!("Incomplete OpenCode read {}: missing or invalid message parts", session_path.display()));
        }
        if parts.iter().any(|part| part.get("type").and_then(Value::as_str) == Some("text")
            && !part.get("text").is_some_and(Value::is_string)) {
            return Err(format!("Incomplete OpenCode read {}: text part requires a string text payload", session_path.display()));
        }
        out.extend(opencode_message_rows(&message, &parts, images, accepted_internal_frames));
    }
    Ok(out)
}

fn opencode_tree_messages(
    session_meta: &Path,
    part_byte_cap: Option<u64>,
    mode: OpenCodeReadMode,
) -> Result<OpenCodeMessages, String> {
    let storage = opencode_storage_root(session_meta).ok_or("Invalid OpenCode storage layout")?;
    let session_id = session_meta.file_stem().and_then(|s| s.to_str())
        .filter(|id| super::edit::safe_opencode_id(id)).ok_or("Invalid OpenCode session id")?;
    // Resolve the indexed root only. No session, message or part beneath it
    // may redirect a read through a junction, symlink or embedded path.
    let root = storage.canonicalize().map_err(|e| format!("Read OpenCode storage: {e}"))?;
    let meta = root.join(session_meta.strip_prefix(&storage).map_err(|e| e.to_string())?);
    super::edit::checked_opencode_path(&root, &meta, true)?;
    let session = read_json_file(&meta, None)?;
    if session.get("id").is_some_and(|id| id != session_id) {
        return Err("OpenCode session does not match its filename".into());
    }
    let list = |dir: PathBuf, limit| -> Result<Vec<PathBuf>, String> {
        if !super::edit::checked_opencode_path(&root, &dir, false)? {
            return Ok(Vec::new());
        }
        let paths = opencode_list_json_mode(&dir, limit, mode)?;
        for path in &paths {
            let info = std::fs::symlink_metadata(path).map_err(|e| format!("Inspect OpenCode record: {e}"))?;
            if !info.is_file() || crate::paths::is_link_or_reparse_point(&info) {
                return Err("OpenCode record is not a regular file".into());
            }
        }
        Ok(paths)
    };
    let mut messages = Vec::new();
    let limit = MAX_OPENCODE_MESSAGES + usize::from(mode == OpenCodeReadMode::Tolerant);
    let paths = list(root.join("message").join(session_id), limit)?;
    let truncated = paths.len() > MAX_OPENCODE_MESSAGES;
    for path in paths.into_iter().take(MAX_OPENCODE_MESSAGES) {
        let value = read_json_file(&path, None)?;
        let created = value.get("time").and_then(|t| t.get("created")).and_then(Value::as_i64).unwrap_or(i64::MAX);
        messages.push((created, path, value));
    }
    messages.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut out = Vec::new();
    for (_, path, message) in messages {
        let id = message.get("id").and_then(Value::as_str)
            .filter(|id| super::edit::safe_opencode_id(id)).ok_or("Invalid OpenCode message id")?;
        if path.file_stem().and_then(|s| s.to_str()) != Some(id)
            || message.get("sessionID").is_some_and(|owner| owner != session_id)
        {
            return Err("OpenCode message does not match its filename or session".into());
        }
        let mut parts = Vec::new();
        for path in list(root.join("part").join(id), MAX_OPENCODE_PARTS_PER_MESSAGE)? {
            let part = read_json_file_opt(&path, part_byte_cap)?.unwrap_or_else(opencode_skipped_part);
            if part.get("sessionID").is_some_and(|owner| owner != session_id)
                || part.get("messageID").is_some_and(|owner| owner != id)
                || part.get("id").is_some_and(|part_id| part_id.as_str() != path.file_stem().and_then(|s| s.to_str()))
            {
                return Err("OpenCode part does not match its filename or owner".into());
            }
            parts.push(part);
        }
        out.push((message, parts));
    }
    Ok(OpenCodeMessages { entries: out, truncated })
}

fn opencode_db_messages(
    db: &Path,
    session_id: &str,
    part_byte_cap: Option<u64>,
    mode: OpenCodeReadMode,
) -> Result<OpenCodeMessages, String> {
    let read = || -> Result<_, String> {
        let mut conn = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| e.to_string())?;
        // One snapshot across message/part queries, including a concurrent WAL writer.
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let exists = tx.query_row("SELECT EXISTS(SELECT 1 FROM session WHERE id=?1)", [session_id], |r| r.get::<_, bool>(0))
            .map_err(|e| e.to_string())?;
        if !exists { return Err("OpenCode session no longer exists".into()); }
        let msg_limit = MAX_OPENCODE_MESSAGES + 1;
        let mut stmt = tx.prepare("SELECT id, data FROM message WHERE session_id=?1 ORDER BY time_created, id LIMIT ?2").map_err(|e| e.to_string())?;
        let mut rows = stmt.query(rusqlite::params![session_id, msg_limit as i64]).map_err(|e| e.to_string())?;
        let mut raw = Vec::new();
        let mut truncated = false;
        while let Some(row) = rows.next().map_err(|e| e.to_string())? {
            if raw.len() == MAX_OPENCODE_MESSAGES {
                if mode == OpenCodeReadMode::StrictExport {
                    return Err("Incomplete OpenCode read: message budget exceeded".into());
                }
                truncated = true;
                break;
            }
            let id = row.get::<_, String>(0).map_err(|e| e.to_string())?;
            let data = row.get::<_, String>(1).map_err(|e| e.to_string())?;
            let message = serde_json::from_str::<Value>(&data)
                .map_err(|e| format!("message JSON: {e}"))?;
            if message.get("id").is_some_and(|value| value.as_str() != Some(id.as_str()))
                || message.get("sessionID").is_some_and(|value| value.as_str() != Some(session_id))
            {
                return Err(format!("message {id} does not match its database row or session"));
            }
            raw.push((id, message));
        }
        drop(rows);
        let part_limit = if mode == OpenCodeReadMode::StrictExport {
            MAX_OPENCODE_PARTS_PER_MESSAGE + 1
        } else {
            MAX_OPENCODE_PARTS_PER_MESSAGE
        };
        // Older databases only link a part to its message. When a session
        // column exists, check it even if the part JSON omits ownership or
        // exceeds the scan budget. Filtering it out would hide corruption.
        let has_session = tx.prepare("SELECT * FROM part LIMIT 0").map_err(|e| e.to_string())?
            .column_names().iter().any(|name| name.eq_ignore_ascii_case("session_id"));
        let part_sql = if has_session {
            "SELECT id, data, session_id FROM part WHERE message_id=?1 ORDER BY time_created, id LIMIT ?2"
        } else {
            "SELECT id, data FROM part WHERE message_id=?1 ORDER BY time_created, id LIMIT ?2"
        };
        let mut parts_stmt = tx.prepare(part_sql).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for (id, message) in raw {
            let mut rows = parts_stmt.query(rusqlite::params![id, part_limit as i64]).map_err(|e| e.to_string())?;
            let mut parts = Vec::new();
            while let Some(row) = rows.next().map_err(|e| e.to_string())? {
                let part_id = row.get::<_, String>(0).map_err(|e| e.to_string())?;
                if has_session && row.get::<_, String>(2).map_err(|e| e.to_string())? != session_id {
                    return Err(format!("part {part_id} does not match its message session"));
                }
                let data = row.get::<_, String>(1).map_err(|e| e.to_string())?;
                if part_byte_cap.is_some_and(|cap| data.len() as u64 > cap) {
                    parts.push(opencode_skipped_part());
                } else {
                    let part = serde_json::from_str::<Value>(&data)
                        .map_err(|e| format!("part JSON: {e}"))?;
                    if part.get("id").is_some_and(|value| value.as_str() != Some(part_id.as_str()))
                        || part.get("sessionID").is_some_and(|value| value.as_str() != Some(session_id))
                        || part.get("messageID").is_some_and(|value| value.as_str() != Some(id.as_str()))
                    {
                        return Err(format!("part {part_id} does not match its message or session"));
                    }
                    parts.push(part);
                }
                if mode == OpenCodeReadMode::StrictExport && parts.len() > MAX_OPENCODE_PARTS_PER_MESSAGE {
                    return Err("Incomplete OpenCode read: part budget exceeded".into());
                }
            }
            out.push((message, parts));
        }
        Ok(OpenCodeMessages { entries: out, truncated })
    };
    read().map_err(|e| format!("Read OpenCode {} session {session_id}: {e}", db.display()))
}

/// Project one OpenCode `(message, parts)` pair onto extracted rows. Shared by
/// the tree reader and the SQLite reader.
fn opencode_message_rows(
    message: &Value,
    parts: &[Value],
    images: ImageMode,
    accepted_internal_frames: &HashSet<String>,
) -> LineRows {
    let mut out = Vec::new();
    let role = message.get("role").and_then(Value::as_str).unwrap_or("");
    if role != "user" && role != "assistant" {
        return out;
    }
    let time = message.get("time");
    let created_ms = time.and_then(|t| t.get("created")).and_then(Value::as_i64);
    let created = created_ms.map(|ms| ms.to_string());
    let duration_ms = time
        .and_then(|t| t.get("completed"))
        .and_then(Value::as_i64)
        .zip(created_ms)
        .and_then(|(completed, created)| (completed >= created).then_some(completed - created));
    // Tree files nest `model.modelID`; the db stores a flat `modelID`.
    let model = message
        .get("model")
        .and_then(|m| m.get("modelID"))
        .or_else(|| message.get("modelID"))
        .and_then(Value::as_str)
        .map(str::to_string);
    // Parts carry the content. Text accumulates per message so several
    // text parts land as one row; reasoning/tool parts flush it first,
    // keeping calls where they happened.
    let mut text = String::new();
    let mut collected_images = RowImages::default();
    let mut message_rows: Vec<LineRow> = Vec::new();
    // step-finish usage lands after the message's own text row exists;
    // buffered here and attached below (a mid-loop __usage__ row would
    // fold onto the *previous* message's assistant row).
    let mut pending_usage: Option<Value> = None;
    for part in parts {
        let part_ts = part
            .get("time")
            .and_then(|t| opencode_ts(t, &["start"]))
            .or_else(|| created.clone());
        match part.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(t) = part.get("text").and_then(Value::as_str) {
                    text.push_str(t);
                }
            }
            Some("reasoning") => {
                pi_flush_text(&mut message_rows, &mut text, &part_ts, role);
                if let Some(t) = part.get("text").and_then(Value::as_str) {
                    if !t.trim().is_empty() {
                        message_rows.push(LineRow::new("thinking", t.to_string(), part_ts));
                    }
                }
            }
            Some("tool") => {
                pi_flush_text(&mut message_rows, &mut text, &part_ts, role);
                let name = part
                    .get("tool")
                    .and_then(Value::as_str)
                    .unwrap_or("tool")
                    .to_string();
                let state = part.get("state");
                let input = state.and_then(|s| s.get("input"));
                let output = state
                    .and_then(|s| s.get("output"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                message_rows.push(LineRow {
                    path: input.and_then(crate::engine::tool_path_arg),
                    args: input.and_then(crate::engine::parse_tool_args_value),
                    todos: input.and_then(crate::engine::parse_todo_args),
                    tool_call_id: part
                        .get("callID")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    result: if output.trim().is_empty() {
                        None
                    } else {
                        Some(Value::String(output.to_string()))
                    },
                    ..LineRow::new("tool", name, part_ts)
                });
            }
            Some("step-finish") => {
                if let Some(usage) = opencode_usage(part) {
                    pending_usage = Some(usage);
                }
            }
            // [INFERENCE] shape from upstream opencode: image attachments
            // arrive as `{type:"file", mime, url}` with a data URL.
            Some("file") => {
                let is_image = part
                    .get("mime")
                    .and_then(Value::as_str)
                    .is_some_and(|mime| mime.starts_with("image/"));
                if is_image {
                    if let Some(url) = image_field(part, "url") {
                        collected_images.record(images, || Some(url.to_owned()));
                    }
                }
            }
            _ => {}
        }
    }
    if !text.trim().is_empty() || !collected_images.is_empty() {
        message_rows.push(LineRow {
            model,
            duration_ms,
            ..collected_images.into_row(role, text, created)
        });
    }
    if let Some(usage) = pending_usage {
        // Attach to this message's own last content row (the flushed text
        // when present); fall back to the shared __usage__ fold.
        match message_rows
            .iter_mut()
            .rev()
            .find(|row| row.role == role || row.role == "thinking")
        {
            Some(row) => row.usage = Some(usage),
            None => message_rows.push(LineRow {
                usage: Some(usage),
                ..LineRow::new("__usage__", String::new(), None)
            }),
        }
    }
    for row in message_rows {
        let Some(row) = normalize_extracted_row(row, accepted_internal_frames) else {
            continue;
        };
        out.push(row);
    }
    out
}

fn parse_opencode_session_strict(
    path: &Path,
    accepted_internal_frames: &HashSet<String>,
) -> Result<ParsedSession, String> {
    Ok(fold_rows(opencode_rows(
        path,
        ImageMode::Collect,
        None,
        OpenCodeReadMode::StrictExport,
        accepted_internal_frames,
    )?))
}

fn parse_opencode_session(
    path: &Path,
    accepted_internal_frames: &HashSet<String>,
) -> Result<ParsedSession, String> {
    Ok(fold_rows(opencode_rows(
        path,
        ImageMode::Collect,
        None,
        OpenCodeReadMode::Tolerant,
        accepted_internal_frames,
    )?))
}

fn scan_opencode_summary(
    path: &Path,
    accepted_internal_frames: &HashSet<String>,
) -> Result<ScanSummary, String> {
    let mut acc = ScanAcc::default();
    let mut rows = opencode_rows(
        path,
        ImageMode::SkipDataUrls,
        Some(SCAN_OPENCODE_PART_READ_BYTES),
        OpenCodeReadMode::Tolerant,
        accepted_internal_frames,
    )?;
    for row in &mut rows {
        if row.role == "tool" && row.result.as_ref().is_some_and(|result| result.to_string().len() > SCAN_OPENCODE_PART_BYTES as usize) {
            row.result = None;
        }
    }
    for row in rows {
        acc.accept(row);
    }
    Ok(acc.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn export_message(engine: &str, role: &str, content: Value) -> Value {
        use serde_json::json;
        match engine {
            "codex" => json!({"type":"response_item","payload":{"type":"message","role":role,"content":content}}),
            "claude" => json!({"type":role,"message":{"content":content}}),
            "pi" | "omp" => json!({"type":"message","message":{"role":role,"content":content}}),
            _ => unreachable!(),
        }
    }

    #[test]
    fn strict_export_rejects_bad_text_blocks_before_lossy_extraction() {
        use serde_json::json;
        let scratch = crate::plugins::test_support::Scratch::new();
        let path = scratch.path("messages.jsonl");
        let frames = HashSet::new();
        for (engine, label, role, kind) in [
            ("pi", "pi", "assistant", "text"),
            ("omp", "omp", "user", "text"),
            ("claude", "Claude", "assistant", "text"),
            ("codex", "Codex", "user", "input_text"),
            ("codex", "Codex", "assistant", "output_text"),
        ] {
            let valid = json!({"type":kind,"text":"private transcript body"});
            let first = export_message(engine, role, json!([valid]));
            for bad in [json!({"type":kind}), json!({"type":kind,"text":null}),
                json!({"type":kind,"text":123}), json!({"type":kind,"text":{"private":"body"}})] {
                let broken = export_message(engine, role, json!([valid, bad]));
                let data = format!("{first}\n\n{broken}\n");
                std::fs::write(&path, &data).unwrap();
                assert!(!parse_session_file(engine, &path, &frames).unwrap().messages.is_empty());
                let expected = |source: &str| format!(
                    "incomplete {label} transcript {source} line 3: {kind} block requires a string text payload"
                );
                assert_eq!(
                    parse_session_file_for_export(engine, &path, &frames).err().unwrap(),
                    expected(&path.display().to_string())
                );
                assert_eq!(
                    parse_session_bytes_for_export(engine, data.as_bytes(), &frames).err().unwrap(),
                    expected("remote")
                );
            }
        }
    }

    #[test]
    fn strict_export_rejects_damaged_message_containers_after_a_good_turn() {
        use serde_json::json;
        for engine in ["pi", "omp", "claude", "codex"] {
            let first = export_message(engine, "user", json!("hello"));
            for content in [json!(123), Value::Null, json!({}), json!([null]),
                            json!([{"type":123,"text":"lost"}]), json!([{"text":123}])] {
                let bad = export_message(engine, "assistant", content);
                let transcript = format!("{first}\n{bad}");
                let error = parse_session_bytes_for_export(engine, transcript.as_bytes(), &HashSet::new())
                    .err().expect("damaged visible message must not be skipped");
                assert!(error.contains("line 2"), "{error}");
            }
        }
    }

    #[test]
    fn strict_export_leaves_non_message_records_and_non_text_parts_to_the_extractor() {
        use serde_json::json;
        for engine in ["pi", "omp", "claude", "codex"] {
            let (kind, parts, other) = match engine {
                "codex" => ("input_text", json!([
                    {"type":"input_image","image_url":"data:image/png;base64,AA=="}
                ]), json!({"type":"response_item","payload":{"type":"reasoning",
                    "content":[{"type":"output_text"}],"summary":[{"type":"summary_text","text":"thinking"}]}})),
                "claude" => ("text", json!([
                    {"type":"image","source":{"data":"AA==","media_type":"image/png"}},
                    {"type":"tool_result","content":[{"type":"text"}]}
                ]), json!({"type":"system","message":{"content":[{"type":"text"}]}})),
                _ => ("text", json!([
                    {"type":"image","data":"AA==","mimeType":"image/png"}
                ]), json!({"type":"message","message":{"role":"toolResult","content":[{"type":"image"}]}})),
            };
            let image = export_message(engine, "user", parts);
            let prompt = export_message(engine, "user", json!([{"type":kind,"text":"hello"}]));
            let data = format!("{other}\n{image}\n{prompt}");
            let parsed = parse_session_bytes_for_export(engine, data.as_bytes(), &HashSet::new()).unwrap();
            assert!(parsed.messages.iter().any(|m| m.text == "hello"), "{engine}");
            assert!(parsed.messages.iter().any(|m| !m.images.is_empty()), "{engine}");
        }
    }

    #[test]
    fn opencode_tree_rejects_redirected_parts_and_mismatched_ownership() {
        let (dir, meta) = opencode_fixture();
        let root = opencode_storage_root(&meta).unwrap();
        let msg = root.join("message/ses_x/msg_1000.json");
        let good = std::fs::read(&msg).unwrap();
        let rejects = || {
            assert!(parse_session_file_for_export("opencode", &meta, &HashSet::new()).is_err());
            assert!(scan_summary_file("opencode", &meta, &HashSet::new()).is_err());
        };
        for id in ["../part/msg_2000", "msg_2000", r"..\part\msg_2000"] {
            std::fs::write(&msg, serde_json::json!({"id":id,"role":"user"}).to_string()).unwrap();
            rejects();
        }
        std::fs::write(&msg, good).unwrap();
        let part = root.join("part/msg_1000/prt_01.json");
        std::fs::write(&part, r#"{"type":"text","text":"other","sessionID":"ses_other"}"#).unwrap();
        rejects();
        let parts = part.parent().unwrap();
        let moved = dir.join("foreign");
        std::fs::rename(parts, &moved).unwrap();
        std::fs::write(moved.join("prt_01.json"), r#"{"type":"text","text":"other"}"#).unwrap();
        // NTFS junctions need a physical target when TEMP uses a drive alias.
        let link = dunce::canonicalize(parts.parent().unwrap()).unwrap().join("msg_1000");
        let physical_target = dunce::canonicalize(&moved).unwrap();
        assert!(crate::plugins::test_support::create_dir_link(&link, &physical_target));
        rejects();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn opencode_live_tail_refreshes_from_three_to_four_without_duplicates() {
        let (dir, db) = opencode_db_fixture();
        let address = super::super::opencode_db_session_path(&db, "ses_db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(r#"
            DELETE FROM part WHERE id IN ('prt_02','prt_03');
            INSERT INTO message VALUES ('m3','ses_db',1700000003000,'{"role":"user"}');
            INSERT INTO part VALUES ('p3','m3',6,'{"type":"text","text":"next"}');
            INSERT INTO message VALUES ('m4','ses_db',1700000004000,'{"role":"assistant","time":{"created":1700000004000}}');
        "#).unwrap();
        let frames = HashSet::new();
        let check_history = |expected: &[&str], last_reply: &str| {
            let parsed = parse_session_file("opencode", &address, &frames).unwrap();
            assert_eq!(parsed.messages.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), expected);
            let summary = scan_summary_file("opencode", &address, &frames).unwrap();
            assert_eq!(summary.message_count, expected.len() as i64);
            assert_eq!(summary.preview, last_reply);
        };
        check_history(&["hello opencode", "done", "next"], "done");
        assert_eq!(
            parse_session_file_for_export("opencode", &address, &frames).err().unwrap(),
            format!("Incomplete OpenCode read {}: missing or invalid message parts", address.display())
        );
        conn.execute_batch(r#"INSERT INTO part VALUES ('p4','m4',7,'{"type":"text","text":"final"}')"#).unwrap();
        check_history(&["hello opencode", "done", "next", "final"], "final");
        assert_eq!(parse_session_file_for_export("opencode", &address, &frames).unwrap().messages.len(), 4);
        drop(conn);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn opencode_only_tolerates_a_partless_unfinished_assistant_at_the_end() {
        let (dir, meta) = opencode_fixture();
        let storage = opencode_storage_root(&meta).unwrap();
        let tail = storage.join("message/ses_x/msg_3000.json");
        let frames = HashSet::new();
        let reject = || {
            for error in [
                parse_session_file("opencode", &meta, &frames).err().unwrap(),
                scan_summary_file("opencode", &meta, &frames).err().unwrap(),
            ] {
                assert!(error.contains("missing or invalid message parts"), "{error}");
            }
        };
        for record in [
            r#"{"id":"msg_3000","role":"user"}"#,
            r#"{"id":"msg_3000","role":"assistant","time":{"completed":1700000004000}}"#,
            r#"{"id":"msg_3000","role":"assistant","finish":"stop"}"#,
            r#"{"id":"msg_3000","role":"assistant","error":{"name":"aborted"}}"#,
            r#"{"id":"msg_3000","role":"assistant","time":{"created":1700000000500}}"#,
        ] {
            std::fs::write(&tail, record).unwrap();
            reject();
        }
        std::fs::write(&tail, r#"{"id":"msg_3000","role":"assistant"}"#).unwrap();
        assert_eq!(parse_session_file("opencode", &meta, &frames).unwrap().messages.len(), 4);
        let parts = storage.join("part/msg_3000");
        std::fs::create_dir_all(&parts).unwrap();
        std::fs::write(parts.join("bad.json"), "{}").unwrap();
        reject();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn opencode_errors_and_incomplete_reads_are_not_empty_sessions() {
        let scratch = crate::plugins::test_support::Scratch::new();
        let missing = scratch.path("opencode.db");
        let address = super::super::opencode_db_session_path(&missing, "empty");
        assert!(parse_session_file("opencode", &address, &HashSet::new()).is_err());
        std::fs::write(&missing, "not sqlite").unwrap();
        assert!(parse_session_file("opencode", &address, &HashSet::new()).is_err());
        let (dir, db) = opencode_db_fixture();
        let address = super::super::opencode_db_session_path(&db, "ses_db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        for malformed in [r#"{"type":"text"}"#, r#"{"type":"text","text":123}"#] {
            conn.execute("UPDATE part SET data=?1 WHERE id='prt_05'", [malformed]).unwrap();
            assert!(parse_session_file("opencode", &address, &HashSet::new())
                .err().unwrap().contains("text part requires a string"));
        }
        conn.execute("UPDATE part SET data='{broken' WHERE id='prt_05'", []).unwrap();
        assert!(parse_session_file("opencode", &address, &HashSet::new()).err().unwrap().contains("part JSON"));
        conn.execute("DELETE FROM part", []).unwrap();
        assert!(parse_session_file("opencode", &address, &HashSet::new()).err().unwrap().contains("missing or invalid message parts"));
        conn.execute("DELETE FROM message", []).unwrap();
        assert!(parse_session_file("opencode", &address, &HashSet::new()).unwrap().messages.is_empty());
        let absent = super::super::opencode_db_session_path(&db, "absent");
        assert!(parse_session_file("opencode", &absent, &HashSet::new()).is_err());
        conn.execute("DROP TABLE part", []).unwrap();
        assert!(parse_session_file("opencode", &address, &HashSet::new()).is_err());
        drop(conn);
        std::fs::remove_dir_all(dir).unwrap();
        let (dir, meta) = opencode_fixture();
        let storage = opencode_storage_root(&meta).unwrap();
        let part = opencode_list_json(&storage.join("part/msg_1000"), MAX_OPENCODE_PARTS_PER_MESSAGE).unwrap();
        assert!(!part.is_empty());
        std::fs::write(&part[0], "{broken").unwrap();
        assert!(parse_session_file("opencode", &meta, &HashSet::new()).is_err());
        assert!(opencode_list_json(&storage.join("message/ses_x"), 0).is_err());
        let huge = scratch.path("huge.json");
        std::fs::write(&huge, r#"{"text":"oversized"}"#).unwrap();
        assert!(read_json_file(&huge, Some(4)).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn opencode_sqlite_513_parts_browse_and_scan_succeed_while_export_fails_closed() {
        let (dir, db) = opencode_db_fixture();
        let address = super::super::opencode_db_session_path(&db, "ses_513");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute(
            "INSERT INTO session(id) VALUES ('ses_513')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message(id, session_id, time_created, data) VALUES ('msg_user', 'ses_513', 1, ?1)",
            [r#"{"id":"msg_user","role":"user","time":{"created":1}}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part(id, message_id, time_created, data) VALUES ('prt_u0', 'msg_user', 1, ?1)",
            [r#"{"type":"text","text":"ask"}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message(id, session_id, time_created, data) VALUES ('msg_big', 'ses_513', 2, ?1)",
            [r#"{"id":"msg_big","role":"assistant","time":{"created":2}}"#],
        )
        .unwrap();
        for i in 0..513 {
            let pid = format!("prt_{i:04}");
            let data = serde_json::json!({"type": "text", "text": format!("part-{i}")}).to_string();
            conn.execute(
                "INSERT INTO part(id, message_id, time_created, data) VALUES (?1, 'msg_big', ?2, ?3)",
                rusqlite::params![pid, i as i64 + 1, data],
            )
            .unwrap();
        }
        drop(conn);

        let summary = scan_summary_file("opencode", &address, &HashSet::new())
            .expect("sidebar summary must tolerate >512 parts");
        assert!(summary.message_count >= 2);
        let parsed = parse_session_file("opencode", &address, &HashSet::new())
            .expect("history browsing must return bounded history for >512 parts");
        assert!(parsed.messages.iter().any(|m| m.role == "assistant"));
        let export_err = parse_session_file_for_export("opencode", &address, &HashSet::new())
            .err()
            .expect("strict export must fail closed on >512 parts");
        assert!(export_err.contains("part budget exceeded"), "{export_err}");

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn normalization_hides_internal_prompt_contributions_from_user_history() {
        let row = LineRow::new(
            "user",
            "visible request\n\n[CCGUI internal request-tail]\nsecret handoff\n\n[CCGUI internal request-tail]\nsemantic protocol".into(),
            None,
        );

        let normalized = normalize_extracted_row(row, &HashSet::new()).expect("visible user row");
        assert_eq!(normalized.text, "visible request");
    }

    #[test]
    fn summaries_keep_the_marker_but_not_recorded_frames_or_previous_reply_usage() {
        let frame = "<CCGUI_INTERNAL_n-1>{\"ok\":true}</CCGUI_INTERNAL_n-1>";
        let accepted = HashSet::from([internal_frame_hash(frame)]);
        let summary = |body: &str| {
            normalize_extracted_row(
                LineRow::new(COMPACT_SUMMARY_ROLE, body.into(), None),
                &accepted,
            )
            .expect("the marker survives even when the entire body was internal")
        };
        let other = frame.replace("n-1", "n-2");
        assert_eq!(summary(&format!("前{frame}文🙂 {other}")).text, format!("前文🙂 {other}"));
        assert_eq!(summary(frame).text, "");
        let mut acc = ScanAcc::default();
        acc.accept(summary(frame));
        assert_eq!(acc.finish().message_count, 1);

        let usage = |n| LineRow {
            usage: Some(serde_json::json!({"total_tokens": n})),
            ..LineRow::new("__usage__", String::new(), None)
        };
        let parsed = fold_rows(vec![
            LineRow::new("assistant", "真实回复".into(), None),
            usage(124),
            summary(frame),
            usage(12),
        ]);
        assert_eq!(parsed.messages[0].usage.as_ref().unwrap()["total_tokens"], 124);
        assert_eq!(parsed.messages[1].usage.as_ref().unwrap()["total_tokens"], 12);
    }

    #[test]
    fn normalization_hides_only_recorded_internal_frames_from_assistant_history() {
        let accepted = "<CCGUI_INTERNAL_n-1>{\"ok\":true}</CCGUI_INTERNAL_n-1>";
        let unrecorded = "<CCGUI_INTERNAL_n-2>{\"ok\":true}</CCGUI_INTERNAL_n-2>";
        let row = LineRow::new(
            "assistant",
            format!("visible {accepted} keep {unrecorded}"),
            None,
        );
        let accepted_frames = HashSet::from([internal_frame_hash(accepted)]);

        assert_eq!(
            normalize_extracted_row(row, &accepted_frames)
                .expect("visible assistant row")
                .text,
            format!("visible  keep {unrecorded}")
        );

        let malformed = LineRow::new(
            "assistant",
            "keep <CCGUI_INTERNAL_n-1>{bad}</CCGUI_INTERNAL_n-1>".into(),
            None,
        );
        assert_eq!(
            normalize_extracted_row(malformed, &accepted_frames)
                .expect("unrecorded malformed frame remains visible")
                .text,
            "keep <CCGUI_INTERNAL_n-1>{bad}</CCGUI_INTERNAL_n-1>"
        );
    }

    /// The overwhelmingly common case: nothing recorded. The frame filter must
    /// then be invisible — an assistant row keeps its own bytes, spacing
    /// included, and is never dropped for looking empty. Both are observable
    /// as sidebar message counts and rendered text, and both regressed when
    /// the filter trimmed and dropped rows unconditionally.
    #[test]
    fn assistant_rows_are_untouched_when_no_frame_identity_is_recorded() {
        let padded = LineRow::new("assistant", "  spaced reply\n".into(), None);
        assert_eq!(
            normalize_extracted_row(padded, &HashSet::new())
                .expect("assistant row survives")
                .text,
            "  spaced reply\n"
        );

        // A frame present but unrecorded is still ordinary text: keeping it is
        // what leaves the row non-empty.
        let only_frame = LineRow::new(
            "assistant",
            "<CCGUI_INTERNAL_n-1>{\"ok\":true}</CCGUI_INTERNAL_n-1>".into(),
            None,
        );
        assert_eq!(
            normalize_extracted_row(only_frame, &HashSet::new())
                .expect("unrecorded frame keeps the row")
                .text,
            "<CCGUI_INTERNAL_n-1>{\"ok\":true}</CCGUI_INTERNAL_n-1>"
        );
    }

    #[test]
    fn pi_family_line_extracts_thinking_in_order() {
        let line: Value = serde_json::json!({
            "type": "message",
            "timestamp": "2026-09-05T11:12:16.469Z",
            "message": {
                "role": "assistant",
                "content": [
                    {"type": "thinking", "thinking": "first thought", "thinkingSignature": "sig"},
                    {"type": "text", "text": "answer one"},
                    {"type": "toolCall", "name": "read", "intent": "Listing root", "arguments": {"path": "src/main.rs"}},
                    {"type": "text", "text": "answer two"}
                ]
            }
        });
        let rows = extract_pi_family_line("omp", &line, ImageMode::Collect);
        let roles: Vec<&str> = rows.iter().map(|r| r.role.as_str()).collect();
        assert_eq!(roles, ["thinking", "assistant", "tool", "assistant"]);
        assert_eq!(rows[0].text, "first thought");
        assert_eq!(rows[1].text, "answer one");
        assert_eq!(rows[2].text, "read · Listing root");
        assert_eq!(rows[2].path.as_deref(), Some("src/main.rs"));
        assert_eq!(
            rows[2].args,
            Some(serde_json::json!({"path": "src/main.rs"}))
        );
        assert_eq!(rows[3].text, "answer two");
        assert_eq!(rows[3].path, None);
    }

    /// Issue #1618: pi records a compaction as its own entry type
    /// (`type:"compaction"` with `summary`), not as a message. The timeline
    /// draws that point as the same grey curtain Claude's reloaded summary
    /// gets (#1603), so it must survive as a `__compact_summary__` row.
    #[test]
    fn pi_compaction_line_becomes_the_compact_summary_row() {
        // Shape copied from a real pi compaction (pi 1.8.0, session
        // 01a262dc-8837-77b0-87d1-a8737ce2d44e).
        let line = serde_json::json!({
            "type": "compaction",
            "id": "c1",
            "parentId": "a1",
            "timestamp": "2026-12-11T02:09:31.484Z",
            "summary": "## Goal\nThe user asked for one character.",
            "firstKeptEntryId": "c839d9f0",
            "tokensBefore": 6310,
            "details": {"readFiles": [], "modifiedFiles": []},
            "usage": {"input": 536, "output": 459, "totalTokens": 995},
            "fromHook": false
        });
        let rows = extract_pi_family_line("pi", &line, ImageMode::Collect);
        // Sidebar identity: the row counts, but title and preview keep coming
        // from user/assistant rows only, so the summary's file paths never leak
        // into a session title.
        let mut acc = ScanAcc::default();
        for row in extract_pi_family_line("pi", &line, ImageMode::Collect) {
            acc.accept(row);
        }
        let scan = acc.finish();
        assert_eq!(scan.message_count, 1);
        assert_eq!(scan.title, "");
        assert_eq!(scan.preview, "");
        let parsed = fold_rows(rows);
        assert_eq!(parsed.messages.len(), 1, "the compaction must keep its place");
        assert_eq!(parsed.messages[0].role, COMPACT_SUMMARY_ROLE);
        // The body is the CLI's own summary, kept for search but never rendered:
        // the row shows the grey i18n line instead.
        assert!(
            parsed.messages[0].text.contains("## Goal"),
            "the summary body rides along: {}",
            parsed.messages[0].text
        );
        assert_eq!(
            parsed.messages[0].ts.as_deref(),
            Some("2026-12-11T02:09:31.484Z")
        );
    }

    #[test]
    fn adjacent_commands_in_other_transcripts_do_not_imply_a_pair() {
        for engine in ["claude", "pi", "omp"] {
            let (user, marker) = if engine == "claude" {
                (claude_user("/compact", false), claude_compact_summary("摘要"))
            } else {
                (
                    serde_json::json!({"type":"message","message":{"role":"user","content":"/compact"}}),
                    serde_json::json!({"type":"compaction","summary":"摘要"}),
                )
            };
            let input = format!("{user}\n{marker}");
            let parsed = collect_session(
                input.as_bytes(),
                &extractor_for(engine, ImageMode::Collect),
                &HashSet::new(),
            );
            assert_eq!(parsed.messages.len(), 2, "{engine}");
            assert_eq!(parsed.messages[0].role, "user");
            assert_eq!(parsed.messages[1].role, COMPACT_SUMMARY_ROLE);
            assert_eq!(parsed.messages[1].compact_command_seq, None);
        }
    }

    /// A compaction entry with no summary body (`fromHook` compactions can be
    /// empty) is still a finished compaction: the grey marker must not vanish
    /// with the text. Both the extractor and `fold_rows` dropped empty rows.
    #[test]
    fn pi_empty_summary_compaction_keeps_the_marker() {
        let line = serde_json::json!({
            "type": "compaction",
            "id": "c2",
            "parentId": "a1",
            "timestamp": "2026-12-11T02:20:00.000Z",
            "summary": "",
            "firstKeptEntryId": "c839d9f0",
            "tokensBefore": 6310,
            "fromHook": true
        });
        let parsed = fold_rows(extract_pi_family_line("pi", &line, ImageMode::Collect));
        assert_eq!(parsed.messages.len(), 1, "the marker survives an empty body");
        assert_eq!(parsed.messages[0].role, COMPACT_SUMMARY_ROLE);
        assert!(parsed.messages[0].text.is_empty());
        assert_eq!(
            parsed.messages[0].ts.as_deref(),
            Some("2026-12-11T02:20:00.000Z")
        );
    }

    /// The same file's ordinary rows keep the roles they had.
    #[test]
    fn pi_messages_next_to_a_compaction_keep_their_roles() {
        let user = serde_json::json!({
            "type": "message",
            "timestamp": "2026-12-11T02:09:09.900Z",
            "message": {"role": "user", "content": [{"type": "text", "text": "hi"}]}
        });
        let assistant = serde_json::json!({
            "type": "message",
            "timestamp": "2026-12-11T02:09:10.900Z",
            "message": {"role": "assistant", "content": [{"type": "text", "text": "hello"}]}
        });
        let parsed = fold_rows(
            [user, assistant]
                .iter()
                .flat_map(|line| extract_pi_family_line("pi", line, ImageMode::Collect))
                .collect(),
        );
        let roles: Vec<&str> = parsed.messages.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(roles, ["user", "assistant"]);
        let texts: Vec<&str> = parsed.messages.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(texts, ["hi", "hello"]);
    }

    #[test]
    fn pi_async_results_preserve_structured_status_and_scope_tag_fallbacks() {
        let line = serde_json::json!({
            "type": "custom_message",
            "customType": "async-result",
            "timestamp": "2026-10-28T10:00:01Z",
            "content": [{"type": "text", "text": concat!(
                "<task-result id=\"Reviewer\" status=\"failed (exit 1)\">stale</task-result>",
                "<task-result id=\"TagOnly\" agent=\"reviewer\" status=\"failed (exit 1)\" duration=\"9m22s\">",
                "quoted <task-result id=\"OtherJob\" status=\"completed\">unrelated</task-result>",
                "</task-result>"
            )}],
            "details": {"jobs": [
                {"jobId": "bg_2", "type": "bash", "status": "completed", "label": "Build"},
                {"jobId": "Reviewer", "type": "task", "status": "running", "label": "Review"},
                {"jobId": "TagOnly", "type": "task", "label": "Late result"}
            ]}
        });
        for engine in ["pi", "omp"] {
            let parsed = fold_rows(extract_line_messages(engine, &line, ImageMode::Collect));
            assert_eq!(parsed.messages.len(), 1, "{engine}");
            let row = &parsed.messages[0];
            assert_eq!(row.role, "__agent_status__");
            assert!(row.text.is_empty());
            assert_eq!(row.seq, 1);
            assert_eq!(row.ts.as_deref(), Some("2026-10-28T10:00:01Z"));
            let jobs = row.result.as_ref().unwrap()["details"]["jobs"].as_array().unwrap();
            assert_eq!(jobs.len(), 3);
            assert_eq!(jobs[0]["id"], "bg_2");
            assert_eq!(jobs[0]["status"], "completed");
            assert_eq!(jobs[0]["type"], "bash");
            assert_eq!(jobs[1]["id"], "Reviewer");
            assert_eq!(jobs[1]["status"], "running");
            assert_eq!(jobs[1]["label"], "Review");
            assert_eq!(jobs[2]["id"], "TagOnly");
            assert_eq!(jobs[2]["status"], "failed");
            assert!(jobs.iter().all(|job| job["id"] != "OtherJob"));
        }
    }

    #[test]
    fn pi_async_results_match_a_tag_through_the_agent_identity() {
        // omp suffixes the background handle on collision (`Worker-2`) but the
        // agent it belongs to is still `Worker`; a tag names the agent.
        let line = serde_json::json!({
            "type": "custom_message",
            "customType": "async-result",
            "content": [{"type": "text", "text": concat!(
                "<task-result id=\"Worker\" status=\"completed\">done</task-result>"
            )}],
            "details": {"jobs": [
                {"jobId": "Worker-2", "agentId": "Worker", "type": "task"}
            ]}
        });
        let parsed = fold_rows(extract_line_messages("omp", &line, ImageMode::Collect));
        let jobs = parsed.messages[0].result.as_ref().unwrap()["details"]["jobs"]
            .as_array().unwrap();
        assert_eq!(jobs[0]["id"], "Worker");
        assert_eq!(jobs[0]["status"], "completed");
    }

    #[test]
    fn pi_async_results_prefer_agent_identity_when_no_tag_matches() {
        let line = serde_json::json!({
            "type": "custom_message",
            "customType": "async-result",
            "content": [],
            "details": {"jobs": [
                {"jobId": "Worker-2", "agentId": "Worker", "type": "task", "status": "completed"}
            ]}
        });
        let parsed = fold_rows(extract_line_messages("omp", &line, ImageMode::Collect));
        let jobs = parsed.messages[0].result.as_ref().unwrap()["details"]["jobs"]
            .as_array().unwrap();
        assert_eq!(jobs[0]["id"], "Worker");
        assert_eq!(jobs[0]["status"], "completed");
    }

    #[test]
    fn pi_async_results_accept_all_tags_when_job_entries_are_absent() {
        for details in [serde_json::json!({}), serde_json::json!({"jobs": []})] {
            let line = serde_json::json!({
                "type": "custom_message",
                "customType": "async-result",
                "content": concat!(
                    "<task-result status='failed (exit 1)' id='First'>failed</task-result>",
                    "<task-result id=\"Second\" status=\"completed\">done</task-result>"
                ),
                "details": details
            });
            let parsed = fold_rows(extract_pi_family_line("omp", &line, ImageMode::Collect));
            assert_eq!(parsed.messages.len(), 1);
            let jobs = &parsed.messages[0].result.as_ref().unwrap()["details"]["jobs"];
            assert_eq!(jobs.as_array().unwrap().len(), 2);
            assert_eq!(jobs[0]["id"], "First");
            assert_eq!(jobs[0]["status"], "failed");
            assert_eq!(jobs[1]["id"], "Second");
            assert_eq!(jobs[1]["status"], "completed");
        }
    }

    #[test]
    fn pi_async_results_parse_bare_and_quoted_attributes() {
        let line = serde_json::json!({
            "type": "custom_message",
            "customType": "async-result",
            "content": [{"type": "text", "text": concat!(
                "<task-result id=Bare status=completed>",
                "<task-result id=\"Quoted\" status=\"failed > 1m (exit 2)\">",
                "<task-result id=\"Merged\" status=\"merge failed\">"
            )}],
            "details": {"jobs": []}
        });
        let parsed = fold_rows(extract_pi_family_line("omp", &line, ImageMode::Collect));
        assert_eq!(parsed.messages.len(), 1);
        let jobs = parsed.messages[0].result.as_ref().unwrap()["details"]["jobs"].as_array().unwrap();
        assert_eq!(jobs.len(), 3);
        assert_eq!(jobs[0]["id"], "Bare");
        assert_eq!(jobs[0]["status"], "completed");
        assert_eq!(jobs[1]["id"], "Quoted");
        assert_eq!(jobs[1]["status"], "failed");
        // `merge failed` is a state *phrase*: the leading word is not a state.
        assert_eq!(jobs[2]["id"], "Merged");
        assert_eq!(jobs[2]["status"], "failed");
    }

    #[test]
    fn pi_async_results_resolve_single_job_handle_collisions() {
        for status in [None, Some("running"), Some("unrecognized")] {
            let mut job = serde_json::json!({"jobId": "bg_1-2", "type": "task", "label": "Collision"});
            if let Some(status) = status {
                job["status"] = serde_json::json!(status);
            }
            let line = serde_json::json!({
                "type": "custom_message", "customType": "async-result",
                "content": concat!(
                    "Background job bg_1-2 has completed\n\n",
                    "<task-result id=\"bg_1\" status=\"completed\"><output>done</output></task-result>"
                ),
                "details": {"jobs": [job]}
            });
            let parsed = fold_rows(extract_pi_family_line("omp", &line, ImageMode::Collect));
            let jobs = parsed.messages[0].result.as_ref().unwrap()["details"]["jobs"].as_array().unwrap();
            assert_eq!(jobs.len(), 1);
            assert_eq!(jobs[0]["jobId"], "bg_1-2");
            assert_eq!(jobs[0]["id"], "bg_1");
            assert_eq!(jobs[0]["status"], status.unwrap_or("completed"));
            assert_eq!(jobs[0]["label"], "Collision");
        }
    }

    #[test]
    fn pi_async_results_match_batch_headers_not_tag_or_job_order() {
        let line = serde_json::json!({
            "type": "custom_message", "customType": "async-result",
            "content": concat!(
                "── Job Unlisted (not in this delivery) ──\n",
                "<task-result id=\"Waiting\" status=\"completed\">unrelated</task-result>\n",
                "── Job bg_1-2 (Collision) ──\n",
                "<task-result id=\"bg_1\" status=\"completed\"><output>\n",
                "── Job Real-2 (quoted header) ──\n",
                "<task-result id=\"Real-2\" status=\"running\">example</task-result>\n",
                "</output></task-result>\n",
                "── Job Build ──\n",
                "<task-result id=\"NotAnAgent\" status=\"failed\">shell output</task-result>\n",
                "── Job Real-2 ──\n",
                "<task-result id=\"Real-2\" status=\"failed (exit 2)\">failed</task-result>"
            ),
            "details": {"jobs": [
                {"jobId": "Real-2", "type": "task"},
                {"jobId": "Waiting", "type": "task"},
                {"jobId": "Build", "type": "bash", "status": "completed"},
                {"jobId": "bg_1-2", "type": "task"}
            ]}
        });
        let parsed = fold_rows(extract_pi_family_line("omp", &line, ImageMode::Collect));
        let jobs = parsed.messages[0].result.as_ref().unwrap()["details"]["jobs"].as_array().unwrap();
        assert_eq!(jobs.len(), 4);
        assert_eq!(jobs[0]["jobId"], "Real-2");
        assert_eq!(jobs[0]["id"], "Real-2");
        assert_eq!(jobs[0]["status"], "failed");
        assert_eq!(jobs[1]["id"], "Waiting");
        assert!(jobs[1].get("status").is_none());
        assert_eq!(jobs[2]["id"], "Build");
        assert_eq!(jobs[2]["status"], "completed");
        assert_eq!(jobs[2]["type"], "bash");
        assert_eq!(jobs[3]["jobId"], "bg_1-2");
        assert_eq!(jobs[3]["id"], "bg_1");
        assert_eq!(jobs[3]["status"], "completed");
    }

    #[test]
    fn pi_async_results_do_not_take_same_batch_status_from_nested_examples() {
        let balanced = "<task-result id=\"B\" status=\"running\">example</task-result>";
        let bare = "<task-result id=\"B\" status=\"running\">";
        for (wrapper, sample) in [
            ("output", balanced), ("preview", balanced), ("", balanced),
            ("output", bare), ("preview", bare),
        ] {
            for details in [None, Some(serde_json::json!({"jobs": [
                {"jobId": "A", "type": "task"},
                {"jobId": "B", "type": "task"}
            ]}))] {
                let quoted = if wrapper.is_empty() {
                    sample.to_string()
                } else {
                    format!("<{wrapper}>{sample}</{wrapper}>")
                };
                let mut line = serde_json::json!({
                    "type": "custom_message", "customType": "async-result",
                    "content": format!(
                        "<task-result id=\"A\" status=\"completed\">{quoted}</task-result>\n\
                         <task-result id=\"B\" status=\"completed\">done</task-result>"
                    )
                });
                if let Some(details) = details {
                    line["details"] = details;
                }
                let parsed = fold_rows(extract_pi_family_line("omp", &line, ImageMode::Collect));
                let jobs = parsed.messages[0].result.as_ref().unwrap()["details"]["jobs"].as_array().unwrap();
                assert_eq!(jobs.len(), 2, "{wrapper}");
                assert_eq!(jobs[0]["id"], "A");
                assert_eq!(jobs[0]["status"], "completed");
                assert_eq!(jobs[1]["id"], "B");
                assert_eq!(jobs[1]["status"], "completed");
            }
        }
    }

    #[test]
    fn pi_async_results_normalize_only_known_state_phrases() {
        for state in [
            "active", "in_progress", "pending", "queued", "running", "aborted",
            "canceled", "cancelled", "complete", "completed", "done", "error",
            "errored", "failed", "finished", "idle", "killed", "parked", "stopped",
            "succeeded", "success", "timed_out", "timeout",
        ] {
            assert_eq!(pi_async_status(state), Some(state));
        }
        for (phrase, expected) in [
            ("failed > 1m (exit 2)", "failed"),
            ("merge failed", "failed"),
            ("running > 1m", "running"),
            (" COMPLETED (2s) ", "completed"),
        ] {
            let line = serde_json::json!({
                "type": "custom_message", "customType": "async-result",
                "content": format!("<task-result id='Agent' status='{phrase}'>result</task-result>")
            });
            let rows = extract_pi_family_line("omp", &line, ImageMode::Collect);
            assert_eq!(rows[0].result.as_ref().unwrap()["details"]["jobs"][0]["status"], expected);
        }
        for unknown in ["", "unrecognized", "not completed", "almost done", "merge unknown", "1m"] {
            assert_eq!(pi_async_status(unknown), None);
            let line = serde_json::json!({
                "type": "custom_message", "customType": "async-result",
                "content": format!("<task-result id='Agent' status='{unknown}'>result</task-result>")
            });
            assert!(extract_pi_family_line("omp", &line, ImageMode::Collect).is_empty());
        }
    }

    #[test]
    fn pi_async_results_ignore_empty_and_damaged_lines() {
        let damaged = serde_json::json!({
            "type": "custom_message", "customType": "async-result",
            "content": "<task-result id='Broken' status='completed'"
        });
        let valid = serde_json::json!({
            "type": "custom_message", "customType": "async-result",
            "content": "<task-result id='Agent' status='completed'>done</task-result>"
        });
        let input = format!("\nnot json\nnull\n{{}}\n{damaged}\n\n{valid}\n");
        let extractor: LineExtractor<'_> =
            Box::new(|value| extract_pi_family_line("omp", value, ImageMode::Collect));
        let parsed = collect_session(std::io::Cursor::new(input), &extractor, &HashSet::new());
        assert_eq!(parsed.messages.len(), 1);
        assert_eq!(parsed.messages[0].role, "__agent_status__");
        assert_eq!(parsed.messages[0].seq, 1);
        assert_eq!(parsed.messages[0].result.as_ref().unwrap()["details"]["jobs"][0]["id"], "Agent");
    }

    #[test]
    fn pi_async_results_keep_structured_jobs_without_content() {
        // Some deliveries carry the jobs payload with an empty body. The
        // structured status is the notification; dropping the row would leave
        // the subagent pill running forever.
        let line = serde_json::json!({
            "type": "custom_message", "customType": "async-result", "timestamp": 1_761_000_000_000i64,
            "content": "", "details": {"jobs": [
                {"jobId": "Worker-2", "agentId": "Worker", "type": "task", "status": "completed"}
            ]}
        });
        let rows = extract_pi_family_line("omp", &line, ImageMode::Collect);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].role, "__agent_status__");
        let job = &rows[0].result.as_ref().unwrap()["details"]["jobs"][0];
        assert_eq!(job["id"], "Worker");
        assert_eq!(job["jobId"], "Worker-2");
        assert_eq!(job["status"], "completed");
    }

    #[test]
    fn pi_async_status_does_not_consume_tool_results_or_chat_timestamps() {
        let lines = [
            serde_json::json!({"type": "message", "timestamp": "2026-10-28T10:00:00Z",
                "message": {"role": "user", "content": "Run the task"}}),
            serde_json::json!({"type": "message", "message": {"role": "assistant", "content": [
                {"type": "toolCall", "id": "dispatch", "name": "task", "arguments": {}}
            ]}}),
            serde_json::json!({"type": "custom_message", "customType": "async-result",
                "timestamp": "2026-10-28T10:00:01Z", "details": {"jobs": [
                    {"id": "Worker", "status": "completed"}
                ]}}),
            serde_json::json!({"type": "message", "message": {"role": "toolResult",
                "toolCallId": "dispatch", "content": "Spawned"}}),
            serde_json::json!({"type": "message", "timestamp": "2026-10-28T10:00:02Z",
                "message": {"role": "assistant", "content": "Done"}}),
        ];
        let input = lines.iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
        let extractor: LineExtractor<'_> =
            Box::new(|value| extract_pi_family_line("omp", value, ImageMode::Collect));
        let parsed = collect_session(std::io::Cursor::new(input), &extractor, &HashSet::new());
        assert_eq!(parsed.messages.len(), 4);
        assert_eq!(parsed.messages[1].result, Some(serde_json::json!("Spawned")));
        assert_eq!(parsed.messages[2].role, "__agent_status__");
        assert_eq!(parsed.messages[3].duration_ms, Some(2000));
        assert_eq!(parsed.messages[3].seq, 4);
        let unrelated = serde_json::json!({"type": "custom_message", "customType": "notice",
            "details": {"jobs": [{"id": "Worker", "status": "completed"}]}});
        assert!(extract_pi_family_line("omp", &unrelated, ImageMode::Collect).is_empty());
    }

    #[test]
    fn pi_family_history_serializes_pending_call_identity_and_failed_edit_details() {
        for engine in ["pi", "omp"] {
            let call = serde_json::json!({
                "type":"message", "message":{"role":"assistant","content":[
                    {"type":"toolCall","id":" call-1 ","name":"edit","arguments":{"path":"a.md"}},
                    {"type":"toolCall","id":"call-2","name":"edit","arguments":{"path":"b.md"}},
                    {"type":"toolCall","id":"call-3","name":"edit","arguments":{"path":"c.md"}}
                ]}
            });
            let failure = |id: &str, details: Value| serde_json::json!({
                "type":"message","message":{"role":"toolResult","toolCallId":id,
                "content":[{"type":"text","text":"Validation failed"}],"isError":true,"details":details}
            });
            let details = serde_json::json!({"diff":"-1 old\n+1 new"});
            let input = format!("{call}\n{}\n{}", failure("call-2", details.clone()), failure("call-1", Value::Null));
            let parsed = collect_session(
                std::io::Cursor::new(input),
                &extractor_for(engine, ImageMode::Collect),
                &HashSet::new(),
            );
            let rows = serde_json::to_value(&parsed.messages).unwrap();
            assert_eq!(rows[0]["toolCallId"], "call-1");
            assert_eq!(rows[0]["result"], serde_json::json!({"text":"Validation failed","isError":true}));
            assert_eq!(rows[1]["result"]["isError"], true);
            assert_eq!(rows[1]["result"]["details"], details);
            assert_eq!(rows[2]["toolCallId"], "call-3");
            assert!(rows[2].get("result").is_none());
        }
    }

    /// Results pair with their call by id, not by arrival order: parallel tool
    /// calls finish in whatever order they finish, and the fallback (attach to
    /// the latest row still without a result) mislabels them when they do.
    /// The `details` payload is what the subagent panel reads for job status.
    #[test]
    fn pi_tool_results_pair_with_their_call_ids() {
        let call = |id: &str| {
            serde_json::json!({
                "type": "message",
                "message": {"role": "assistant", "content": [{
                    "type": "toolCall",
                    "id": id,
                    "name": "hub",
                    "intent": "Waiting for workers",
                    "arguments": {"op": "wait"}
                }]}
            })
        };
        let result = |id: &str, text: &str, status: &str| {
            serde_json::json!({
                "type": "message",
                "message": {
                    "role": "toolResult",
                    "toolCallId": id,
                    "content": [{"type": "text", "text": text}],
                    "details": {"jobs": [{"id": id, "status": status}]}
                }
            })
        };
        let lines = vec![
            call("call_a"),
            call("call_b"),
            // Out of order: `a` answers first even though `b` was called later.
            result("call_a", "## Still Running (1)", "running"),
            // Replayed or unmatched results must not consume another call.
            result("call_a", "duplicate", "failed"),
            result("unknown_call", "unmatched", "failed"),
            result("call_b", "done", "completed"),
        ];
        let input = lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        let extractor: LineExtractor<'_> =
            Box::new(|value: &Value| extract_pi_family_line("omp", value, ImageMode::Collect));
        let parsed = collect_session(std::io::Cursor::new(input), &extractor, &HashSet::new());

        let (first, second) = (&parsed.messages[0], &parsed.messages[1]);
        assert_eq!(
            first.result.as_ref().unwrap()["details"]["jobs"][0]["status"],
            "running"
        );
        assert_eq!(
            second.result.as_ref().unwrap()["details"]["jobs"][0]["status"],
            "completed"
        );
    }

    #[test]
    fn pi_tool_results_populate_todos_from_details_phases() {
        let call = serde_json::json!({
            "type": "message",
            "message": {"role": "assistant", "content": [{
                "type": "toolCall",
                "id": "todo_call_1",
                "name": "todo",
                "intent": "Initialize todos",
                "arguments": {"op": "init", "list": [{"phase": "P1", "items": ["Task 1"]}]}
            }]}
        });
        let result = serde_json::json!({
            "type": "message",
            "message": {
                "role": "toolResult",
                "toolCallId": "todo_call_1",
                "content": [{"type": "text", "text": "Done"}],
                "details": {
                    "phases": [
                        {
                            "name": "P1",
                            "tasks": [{"content": "Task 1", "status": "completed"}]
                        }
                    ]
                }
            }
        });
        let input = format!("{}\n{}", call, result);
        let extractor: LineExtractor<'_> =
            Box::new(|value: &Value| extract_pi_family_line("omp", value, ImageMode::Collect));
        let parsed = collect_session(std::io::Cursor::new(input), &extractor, &HashSet::new());
        assert_eq!(parsed.messages.len(), 1);
        let todos = parsed.messages[0].todos.as_ref().expect("todos must be populated");
        assert_eq!(todos.items.len(), 1);
        assert_eq!(todos.items[0].content, "Task 1");
        assert_eq!(todos.items[0].status, "complete");
    }

    #[test]
    fn claude_line_extracts_thinking_and_tool_in_order() {
        let line: Value = serde_json::json!({
            "type": "assistant",
            "timestamp": "2026-09-05T11:12:16.469Z",
            "message": {
                "role": "assistant",
                "content": [
                    {"type": "thinking", "thinking": "ponder", "signature": "sig"},
                    {"type": "text", "text": "reply"},
                    {"type": "tool_use", "name": "Bash", "input": {"command": "ls"}}
                ]
            }
        });
        let rows = extract_claude_line(&line, ImageMode::Collect);
        let roles: Vec<&str> = rows.iter().map(|r| r.role.as_str()).collect();
        assert_eq!(roles, ["thinking", "assistant", "tool"]);
        assert_eq!(rows[0].text, "ponder");
        assert_eq!(rows[1].text, "reply");
        assert_eq!(rows[2].text, "Bash");
        assert_eq!(rows[2].args, Some(serde_json::json!({"command": "ls"})));
    }

    #[test]
    fn pi_toolcall_row_carries_todo_patch() {
        let line: Value = serde_json::json!({
            "type": "message",
            "timestamp": "2026-09-05T11:12:16.469Z",
            "message": {
                "role": "assistant",
                "content": [
                    {"type": "toolCall", "name": "todo", "arguments": {"op": "done", "task": "scan files"}}
                ]
            }
        });
        let rows = extract_pi_family_line("omp", &line, ImageMode::Collect);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].role, "tool");
        let todos = rows[0].todos.as_ref().expect("todos payload");
        assert!(!todos.replace);
        assert_eq!(todos.items.len(), 1);
        assert_eq!(todos.items[0].content, "scan files");
        assert_eq!(todos.items[0].status, "complete");
    }

    #[test]
    fn claude_tool_use_row_carries_todowrite_snapshot() {
        let line: Value = serde_json::json!({
            "type": "assistant",
            "timestamp": "2026-09-05T11:12:16.469Z",
            "message": {
                "role": "assistant",
                "content": [
                    {"type": "tool_use", "name": "TodoWrite", "input": {"todos": [
                        {"content": "scan files", "status": "completed"},
                        {"content": "write code", "status": "in_progress"},
                        {"content": "run tests", "status": "pending"},
                        {"content": "deploy", "status": "blocked"}
                    ]}}
                ]
            }
        });
        let rows = extract_claude_line(&line, ImageMode::Collect);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].role, "tool");
        let todos = rows[0].todos.as_ref().expect("todos payload");
        assert!(todos.replace);
        let statuses: Vec<&str> = todos.items.iter().map(|i| i.status.as_str()).collect();
        assert_eq!(statuses, ["complete", "active", "pending", "blocked"]);
        assert_eq!(todos.items[1].content, "write code");
    }

    /// A batch of parallel TaskCreate calls
    /// settles by id. Pairing on "the latest unanswered row" instead hands
    /// every result to the last call of the batch, which is what left the
    /// run-status task list stuck on "pending".
    #[test]
    fn claude_parallel_tool_results_pair_with_their_call_ids() {
        let call = |id: &str, subject: &str| {
            serde_json::json!({
                "type": "assistant", "timestamp": "2026-10-21T08:10:10Z",
                "message": {"role": "assistant", "content": [
                    {"type": "tool_use", "id": id, "name": "TaskCreate",
                     "input": {"subject": subject, "description": "", "activeForm": subject}}
                ]}
            })
        };
        let result = |call_id: &str, text: &str| {
            serde_json::json!({
                "type": "user", "timestamp": "2026-10-21T08:10:11Z",
                "message": {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": call_id, "content": text}
                ]}
            })
        };
        let lines = vec![
            call("call-a", "实测 Python 版"),
            call("call-b", "打包 exe"),
            // Results arrive in completion order, not call order.
            result("call-b", "Task #2 created successfully: 打包 exe"),
            result("call-a", "Task #1 created successfully: 实测 Python 版"),
        ];
        let input = lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        let extractor: LineExtractor<'_> =
            Box::new(|value: &Value| extract_claude_line(value, ImageMode::Collect));
        let parsed = collect_session(std::io::Cursor::new(input), &extractor, &HashSet::new());

        assert_eq!(parsed.messages.len(), 2);
        let (first, second) = (&parsed.messages[0], &parsed.messages[1]);
        assert_eq!(first.text, "TaskCreate");
        assert_eq!(first.result, Some(serde_json::json!("Task #1 created successfully: 实测 Python 版")));
        assert_eq!(second.result, Some(serde_json::json!("Task #2 created successfully: 打包 exe")));
        // The result also teaches the row the id every later TaskUpdate names.
        let first_todos = first.todos.as_ref().expect("create payload");
        assert_eq!(first_todos.items[0].id.as_deref(), Some("1"));
        let second_todos = second.todos.as_ref().expect("create payload");
        assert_eq!(second_todos.items[0].id.as_deref(), Some("2"));
    }

    /// Reading a task back (TaskGet) is not an update: its row carries no todo
    /// patch, so replaying history cannot reset a finished task to pending.
    #[test]
    fn claude_task_get_row_carries_no_todo_patch() {
        let call = |id: &str, name: &str, input: Value| {
            serde_json::json!({
                "type": "assistant", "timestamp": "2026-10-21T08:10:10Z",
                "message": {"role": "assistant", "content": [
                    {"type": "tool_use", "id": id, "name": name, "input": input}
                ]}
            })
        };
        let result = |call_id: &str, text: &str| {
            serde_json::json!({
                "type": "user", "timestamp": "2026-10-21T08:10:11Z",
                "message": {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": call_id, "content": text}
                ]}
            })
        };
        let lines = vec![
            call("call-c", "TaskCreate", serde_json::json!({"subject": "A", "description": ""})),
            result("call-c", "Task #1 created successfully: A"),
            call("call-u", "TaskUpdate", serde_json::json!({"taskId": "1", "status": "completed"})),
            result("call-u", "Updated task #1 status"),
            call("call-g", "TaskGet", serde_json::json!({"taskId": "1"})),
            result("call-g", "Task #1: A\nStatus: completed\nDescription: "),
        ];
        let input = lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        let extractor: LineExtractor<'_> =
            Box::new(|value: &Value| extract_claude_line(value, ImageMode::Collect));
        let parsed = collect_session(std::io::Cursor::new(input), &extractor, &HashSet::new());

        assert_eq!(parsed.messages.len(), 3);
        assert_eq!(parsed.messages[0].todos.as_ref().unwrap().items[0].id.as_deref(), Some("1"));
        assert_eq!(parsed.messages[1].todos.as_ref().unwrap().items[0].status, "complete");
        assert_eq!(parsed.messages[2].text, "TaskGet");
        assert!(parsed.messages[2].todos.is_none());
    }

    #[test]
    fn claude_line_drops_is_meta_command_expansion() {
        let expansion: Value = serde_json::json!({
            "type": "user",
            "isMeta": true,
            "timestamp": "2026-09-08T10:00:00.000Z",
            "message": {
                "role": "user",
                "content": [{"type": "text", "text": "# 代码审查\n对未提交更改进行全面的安全和质量审查"}]
            }
        });
        assert!(extract_claude_line(&expansion, ImageMode::Collect).is_empty());
    }

    fn claude_user(text: &str, is_meta: bool) -> Value {
        serde_json::json!({
            "type": "user",
            "isMeta": is_meta,
            "timestamp": "2026-09-28T11:51:19.751Z",
            "message": {
                "role": "user",
                "content": [{"type": "text", "text": text}]
            }
        })
    }

    fn claude_texts(lines: &[Value]) -> Vec<String> {
        let input = lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        let extractor = extractor_for("claude", ImageMode::Collect);
        collect_session(std::io::Cursor::new(input), &extractor, &HashSet::new())
            .messages
            .into_iter()
            .map(|m| m.text)
            .collect()
    }

    /// The summary line exactly as Claude Code 2.1.337 writes it: an ordinary
    /// `user` turn (string content) plus the CLI's own marker. The marker is the
    /// identity; its body is never matched.
    fn claude_compact_summary(text: &str) -> Value {
        serde_json::json!({
            "type": "user",
            "isCompactSummary": true,
            "isVisibleInTranscriptOnly": true,
            "timestamp": "2026-12-11T10:00:00.000Z",
            "message": {"role": "user", "content": text}
        })
    }

    fn claude_summary_body() -> String {
        "This session is being continued from a previous conversation that ran out of context. The summary below covers the earlier portion of the conversation.".to_string()
    }

    #[test]
    fn claude_local_commands_stay_out_of_the_conversation() {
        let caveat = "<local-command-caveat>Caveat: The messages below were generated by the user while running local commands.</local-command-caveat>";
        let model = "<command-name>/model</command-name>\n            <command-message>model</command-message>\n            <command-args></command-args>";
        let stdout = "<local-command-stdout>Set model to `Opus 5.5` and saved as your default for new sessions</local-command-stdout>";
        let login = "<command-name>/login</command-name>\n            <command-message>login</command-message>\n            <command-args></command-args>";
        let lines = vec![
            claude_user(caveat, true),
            claude_user(model, false),
            claude_user(stdout, false),
            claude_user("review下本地代码", false),
            serde_json::json!({
                "type": "assistant",
                "timestamp": "2026-09-28T12:00:25.817Z",
                "message": {"role": "assistant", "content": [{"type": "text", "text": "看过了"}]}
            }),
            claude_user(caveat, true),
            claude_user(login, false),
            claude_user("<local-command-stdout>Login successful</local-command-stdout>", false),
            claude_user("你能干啥", false),
        ];
        assert_eq!(
            claude_texts(&lines),
            ["review下本地代码", "看过了", "你能干啥"]
        );

        let input = lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        let mut acc = ScanAcc::default();
        walk_lines(
            std::io::Cursor::new(input),
            &extractor_for("claude", ImageMode::SkipDataUrls),
            &HashSet::new(),
            |_, row| acc.accept(row),
        ).unwrap();
        assert_eq!(acc.finish().title, "review下本地代码");
    }

    #[test]
    fn claude_skill_command_without_caveat_stays_visible() {
        let text = "<command-message>aimax:code-review</command-message>\n<command-name>/aimax:code-review</command-name>\n<command-args>审查1772</command-args>";
        assert_eq!(
            claude_texts(&[claude_user(text, false)]),
            ["/aimax:code-review 审查1772"]
        );
    }

    /// 分叉切点用的「可见 user 行号」必须与提取器同源：列出的行号就是
    /// `parse_session_file` 里那些 user 消息所在的原始行，末尾再加一个"文件
    /// 末尾"哨兵。会话分叉整条链路都压在这上面（切点 = 第 n+1 条可见 user 行），
    /// 所以把每种形状钉在确切行号上：CLI chrome（caveat / 窗内信封 / stdout）、
    /// 工具结果轮、`isMeta` 展开都不占行号；真实提问、窗外的 skill 信封、纯图片轮
    /// 各占一行。行号一旦与解析口径分家，分叉就会静默少复制若干轮。
    #[test]
    fn claude_user_row_lines_match_the_visible_rows() {
        let caveat = "<local-command-caveat>Caveat: local command.</local-command-caveat>";
        let model = "<command-name>/model</command-name>\n<command-message>model</command-message>\n<command-args></command-args>";
        let skill = "<command-message>aimax:code-review</command-message>\n<command-name>/aimax:code-review</command-name>\n<command-args>审查1772</command-args>";
        let image = serde_json::json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": [
                    {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "aGk="}}
                ]
            }
        });
        let tool_result = serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": [{"type": "tool_result", "content": "输出"}]}
        });
        let lines = vec![
            claude_user(caveat, true),  // 0 CLI chrome：开窗
            claude_user(model, false),  // 1 CLI chrome：窗内信封
            claude_user(
                "<local-command-stdout>Set model to Opus</local-command-stdout>",
                false,
            ), // 2 CLI chrome：stdout
            claude_user("先看一眼仓库结构", false), // 3 可见（同时关掉上面的窗口）
            tool_result,                // 4 工具结果轮：不占行号
            claude_user(skill, false),  // 5 可见：窗口已关，信封按 `命令 参数` 显示
            claude_user("被展开的命令", true), // 6 isMeta 展开：不占行号
            image,                      // 7 可见：纯图片轮（文本为空）
            claude_user("你能干啥", false), // 8 可见
        ];
        let input = lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");

        let cursor = || std::io::Cursor::new(input.clone());
        assert_eq!(
            user_row_lines("claude", cursor(), &HashSet::new()),
            [3, 5, 7, 8, usize::MAX],
            "可见 user 行的行号（0 起）+ 末尾哨兵"
        );
        // 与解析同源：去掉哨兵后的条数必须等于解析出的 user 消息数。
        let parsed = collect_session(
            cursor(),
            &extractor_for("claude", ImageMode::Collect),
            &HashSet::new(),
        );
        let texts: Vec<String> = parsed
            .messages
            .iter()
            .filter(|m| m.role == "user")
            .map(|m| m.text.clone())
            .collect();
        assert_eq!(
            texts,
            [
                "先看一眼仓库结构",
                "/aimax:code-review 审查1772",
                "",
                "你能干啥"
            ],
            "行号表与解析结果必须是同一批 user 轮"
        );
    }

    #[test]
    fn claude_local_command_string_content_is_dropped() {
        let lines = vec![
            serde_json::json!({
                "type": "user",
                "isMeta": true,
                "message": {"role": "user", "content": "<local-command-caveat>Caveat: local command.</local-command-caveat>"}
            }),
            serde_json::json!({
                "type": "user",
                "message": {"role": "user", "content": "<command-name>/effort</command-name>\n            <command-message>effort</command-message>\n            <command-args></command-args>"}
            }),
            serde_json::json!({
                "type": "user",
                "message": {"role": "user", "content": "<local-command-stdout>Set effort level to xhigh</local-command-stdout>"}
            }),
            serde_json::json!({
                "type": "user",
                "message": {"role": "user", "content": "你再设计下看看"}
            }),
        ];
        assert_eq!(claude_texts(&lines), ["你再设计下看看"]);
    }

    #[test]
    fn claude_clear_without_stdout_does_not_become_the_title() {
        let caveat = "<local-command-caveat>Caveat: local command.</local-command-caveat>";
        let clear = "<command-name>/clear</command-name>\n            <command-message>clear</command-message>\n            <command-args></command-args>";
        let lines = vec![
            claude_user(caveat, true),
            claude_user(clear, false),
            claude_user("你好", false),
        ];
        assert_eq!(claude_texts(&lines), ["你好"]);
    }

    #[test]
    fn codex_reasoning_item_becomes_thinking_row() {
        let line: Value = serde_json::json!({
            "type": "response_item",
            "timestamp": "2026-09-05T11:12:16.469Z",
            "payload": {
                "type": "reasoning",
                "summary": [
                    {"type": "summary_text", "text": "plan step one"},
                    {"type": "summary_text", "text": "plan step two"}
                ]
            }
        });
        let rows = extract_codex_line(&line, ImageMode::Collect);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].role, "thinking");
        assert_eq!(rows[0].text, "plan step one\nplan step two");

        // Encrypted reasoning carries no visible summary -> no row.
        let encrypted: Value = serde_json::json!({
            "type": "response_item",
            "timestamp": "2026-09-05T11:12:16.469Z",
            "payload": {"type": "reasoning", "summary": [], "content": [{"type": "reasoning_text", "text": "hidden"}]}
        });
        assert!(extract_codex_line(&encrypted, ImageMode::Collect).is_empty());
    }

    #[test]
    fn codex_receipts_require_same_kind_id_and_request_even_when_reordered() {
        use serde_json::json;
        let call = |id| json!({"type":"function_call","name":"read","call_id":id,"arguments":"{}"});
        let output = |id, text| json!({"type":"function_call_output","call_id":id,"output":text});
        let records = [
            call("unfinished"),
            json!({"type":"event_msg","payload":{"type":"turn_aborted"}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"next"}}),
            output("unfinished", "late"),
            call("A"),
            call("B"),
            output("  ", "stray"),
            output("", "also stray"),
            json!({"type":"custom_tool_call_output","call_id":"B","output":"wrong kind"}),
            output(" B ", "second"),
            output("B", "duplicate"),
            output("A", "first"),
            output("early", "early result"),
            call("early"),
            call("repeated"),
            call("repeated"),
            output("repeated", "ambiguous"),
        ];
        let log = records
            .into_iter()
            .map(|payload| {
                if payload["type"] == "event_msg" {
                    payload.to_string()
                } else {
                    json!({"type":"response_item", "payload":payload}).to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let rows = collect_session(
            std::io::Cursor::new(log),
            &extractor_for("codex", ImageMode::Collect),
            &HashSet::new(),
        )
        .messages;
        assert_eq!(
            rows.iter()
                .map(|m| m.result.as_ref().and_then(Value::as_str))
                .collect::<Vec<_>>(),
            [
                None,
                Some("first"),
                Some("second"),
                Some("early result"),
                None,
                None
            ]
        );
    }

    #[test]
    fn codex_summary_and_search_skip_tool_payloads_but_keep_the_same_rows() {
        let mut input = include_str!("../../tests/fixtures/codex-tool-history/sample.jsonl").to_owned();
        input = input.replace(
            "\"success\"",
            &format!(
                r#"[{{"type":"input_image","image_url":"data:image/png;base64,{}"}}]"#,
                "A".repeat(50000)
            ),
        );
        let path = std::env::temp_dir().join(format!("codex-index-{}.jsonl", uuid::Uuid::new_v4()));
        std::fs::write(&path, input).unwrap();
        let frames = HashSet::new();
        let summary = scan_summary_file("codex", &path, &frames).unwrap();
        let indexed = parse_for_index("codex", &path, &frames).unwrap().messages;
        let full = parse_session_file("codex", &path, &frames).unwrap().messages;
        std::fs::remove_file(path).unwrap();
        assert_eq!(summary.message_count as usize, full.len());
        for row in &indexed {
            assert!(row.args.is_none() && row.result.is_none());
        }
        assert!(full[1].args.is_some());
        assert!(
            full[1].result.as_ref().unwrap()[0]["image_url"]
                .as_str()
                .unwrap()
                .len()
                > 50000
        );
        let projection = |messages: &[Message]| {
            messages
                .iter()
                .map(|m| (m.seq, m.role.clone(), m.text.clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(projection(&indexed), projection(&full));
    }

    #[test]
    fn codex_custom_tool_input_preserves_literal_text_in_history() {
        for input in [r#""example""#, "  first line\n  中文🚀\n", "  ", "", "null", "{\"x\": 1}"] {
            let transcript = serde_json::json!({
                "type": "response_item",
                "payload": { "type": "custom_tool_call", "name": "editor", "call_id": "a", "input": input },
            });
            let parsed = collect_session(
                std::io::Cursor::new(transcript.to_string()),
                &extractor_for("codex", ImageMode::Collect),
                &HashSet::new(),
            );
            assert_eq!(parsed.messages.len(), 1);
            assert_eq!(parsed.messages[0].args, Some(serde_json::json!(input)));
        }
    }

    #[test]
    fn codex_history_restores_tool_calls_and_matches_results_by_call_id() {
        let payloads = [
            serde_json::json!({"type":"function_call", "name":"exec_command", "call_id":"first", "arguments":"{\"cmd\":\"one\"}"}),
            serde_json::json!({"type":"function_call", "name":"exec_command", "call_id":"second", "arguments":"{\"cmd\":\"two\"}"}),
            serde_json::json!({"type":"function_call_output", "call_id":"second", "output":{"text":"second output"}}),
            serde_json::json!({"type":"function_call_output", "call_id":"first", "output":"first output"}),
            serde_json::json!({"type":"custom_tool_call", "name":"apply_patch", "call_id":"patch", "input":"patch text"}),
            serde_json::json!({"type":"custom_tool_call_output", "call_id":"patch", "output":"changed"}),
        ];
        let transcript = payloads
            .into_iter()
            .map(|payload| serde_json::json!({"type":"response_item", "payload":payload}).to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let messages = collect_session(
            std::io::Cursor::new(transcript.into_bytes()),
            &extractor_for("codex", ImageMode::Collect),
            &HashSet::new(),
        ).messages;
        assert_eq!(messages.len(), 3);
        assert!(messages.iter().all(|message| message.role == "tool"));
        assert_eq!(messages[0].args, Some(serde_json::json!({"cmd":"one"})));
        assert_eq!(messages[0].result, Some(serde_json::json!("first output")));
        assert_eq!(messages[1].result, Some(serde_json::json!({"text":"second output"})));
        assert_eq!(messages[2].args, Some(serde_json::json!("patch text")));
        assert_eq!(messages[2].result, Some(serde_json::json!("changed")));
    }

    #[test]
    fn kimi_prompt_row_recovers_image_paths() {
        let prompt = crate::engine::images::kimi_prompt_with_images(
            "what is this",
            &["/tmp/a.png".to_string(), "b.jpg".to_string()],
            Path::new("/tmp"),
        );
        let line: Value = serde_json::json!({
            "type": "turn.prompt",
            "time": 1757493136000i64,
            "input": prompt,
        });
        let rows = extract_kimi_line(&line);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].role, "user");
        assert_eq!(rows[0].text, "what is this");
        // `PathBuf::join` normalizes "/"-rooted refs per platform ("/tmp/a.png"
        // stays verbatim, "b.jpg" joins with the platform separator), so
        // compare Path equality instead of string equality.
        let got: Vec<std::path::PathBuf> = rows[0]
            .images
            .iter()
            .map(std::path::PathBuf::from)
            .collect();
        assert_eq!(
            got,
            vec![
                std::path::PathBuf::from("/tmp/a.png"),
                std::path::Path::new("/tmp").join("b.jpg"),
            ]
        );
    }

    #[test]
    fn image_only_turns_count_in_summaries_without_loading_the_payload() {
        use serde_json::json;
        let claude = json!({"type":"user","message":{"role":"user","content":[
            {"type":"image","source":{"data":"aGk="}}
        ]}});
        let pi = json!({"type":"message","message":{"role":"user","content":[
            {"type":"image","data":"aGk="}
        ]}});
        let buddy = json!({"type":"message","role":"user","content":[
            {"type":"input_image","image_url":"data:image/png;base64,aGk="}
        ]});
        let codex = json!({"type":"response_item","payload":buddy});
        let check = |engine: &str, rows: LineRows| {
            assert_eq!(rows.len(), 1, "{engine}");
            assert!(rows[0].images.is_empty(), "{engine} loaded image data");
            let mut acc = ScanAcc::default();
            for row in rows {
                acc.accept(normalize_extracted_row(row, &HashSet::new()).unwrap());
            }
            let summary = acc.finish();
            assert_eq!(summary.message_count, 1, "{engine}");
            assert!(summary.title.is_empty() && summary.preview.is_empty(), "{engine}");
        };
        for (engine, line) in [
            ("codex", &codex), ("claude", &claude), ("qoder", &claude),
            ("pi", &pi), ("omp", &pi), ("codebuddy", &buddy),
        ] {
            check(engine, extractor_for(engine, ImageMode::SkipDataUrls)(line));
        }
        check("opencode", opencode_message_rows(
            &json!({"role":"user"}),
            &[json!({"type":"file","mime":"image/png","url":"data:image/png;base64,aGk="})],
            ImageMode::SkipDataUrls,
            &HashSet::new(),
        ));
        let mut empty = codex;
        empty["payload"]["content"][0]["image_url"] = json!("");
        assert!(extract_codex_line(&empty, ImageMode::SkipDataUrls).is_empty());
    }

    #[test]
    fn claude_user_image_block_becomes_data_url() {
        let line: Value = serde_json::json!({
            "type": "user",
            "timestamp": "2026-09-05T11:12:16.469Z",
            "message": {
                "role": "user",
                "content": [
                    {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "aGk="}},
                    {"type": "text", "text": "这是什么?"}
                ]
            }
        });
        let rows = extract_claude_line(&line, ImageMode::Collect);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].text, "这是什么?");
        assert_eq!(rows[0].images, ["data:image/png;base64,aGk="]);

        // Image-only message still yields a row.
        let image_only: Value = serde_json::json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": [
                    {"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": "eGk="}}
                ]
            }
        });
        let rows = extract_claude_line(&image_only, ImageMode::Collect);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].images, ["data:image/jpeg;base64,eGk="]);
    }

    #[test]
    fn pi_user_image_part_becomes_data_url() {
        let line: Value = serde_json::json!({
            "type": "message",
            "timestamp": "2026-09-05T11:12:16.469Z",
            "message": {
                "role": "user",
                "content": [
                    {"type": "image", "data": "aGk=", "mimeType": "image/webp"},
                    {"type": "text", "text": "look"}
                ]
            }
        });
        let rows = extract_pi_family_line("pi", &line, ImageMode::Collect);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].text, "look");
        assert_eq!(rows[0].images, ["data:image/webp;base64,aGk="]);
    }

    /// omp writes `blob:sha256:<hex>` where pi writes inline base64 (every
    /// image the app sends over the rpc prompt lands there). The referenced
    /// bytes must come back as a renderable data URL — the bug this guards was
    /// the reference itself being wrapped as payload, so the reopened session
    /// showed a broken image.
    #[test]
    fn omp_blob_image_ref_resolves_against_the_cli_blob_store() {
        let agent = blob_scratch("resolve");
        let _env = BlobDirGuard::set(&agent);
        // A real 1x1 PNG: the assertion below compares bytes, so the fixture
        // must be a decodable image rather than a header prefix.
        let png = base64::engine::general_purpose::STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=")
            .unwrap();
        let hash = "82ec3bc7b7179684ad63fdc690fc17a776f7a1cd208a58d0862c262859cfa562";
        let blobs = agent.join("blobs");
        std::fs::create_dir_all(&blobs).unwrap();
        std::fs::write(blobs.join(hash), &png).unwrap();

        let line: Value = serde_json::json!({
            "type": "message",
            "timestamp": "2026-10-16T08:42:05.620Z",
            "message": {
                "role": "user",
                "content": [
                    {"type": "text", "text": "关掉客户端再打开"},
                    {"type": "image", "data": format!("blob:sha256:{hash}"), "mimeType": "image/png"}
                ]
            }
        });
        let rows = extract_pi_family_line("omp", &line, ImageMode::Collect);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].text, "关掉客户端再打开");
        let url = rows[0].images.first().expect("resolved image").clone();
        let payload = url
            .strip_prefix("data:image/png;base64,")
            .expect("data URL payload");
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(payload)
                .unwrap(),
            png
        );

        // The extension-suffixed sibling a pruned store may keep still works.
        std::fs::remove_file(blobs.join(hash)).unwrap();
        std::fs::write(blobs.join(format!("{hash}.png")), png).unwrap();
        let rows = extract_pi_family_line("omp", &line, ImageMode::Collect);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].images[0].starts_with("data:image/png;base64,"));
    }

    /// A reference that cannot be resolved must yield no image at all: the
    /// alternative (wrapping the reference as base64) is what rendered broken.
    #[test]
    fn unresolvable_blob_refs_yield_no_image_instead_of_a_broken_data_url() {
        let agent = blob_scratch("missing");
        let _env = BlobDirGuard::set(&agent);
        let hash = "f".repeat(64);

        for data in [
            // Blob file absent (swept / GC'd store, remote session transcript).
            format!("blob:sha256:{hash}"),
            // Not a bare digest: a relative or suffixed id must never reach
            // the filesystem.
            "blob:sha256:../../../../etc/passwd".to_string(),
            "blob:sha256:".to_string(),
        ] {
            let line: Value = serde_json::json!({
                "type": "message",
                "timestamp": "2026-10-16T08:42:05.620Z",
                "message": {
                    "role": "user",
                    "content": [
                        {"type": "text", "text": "text only"},
                        {"type": "image", "data": data, "mimeType": "image/png"}
                    ]
                }
            });
            let rows = extract_pi_family_line("omp", &line, ImageMode::Collect);
            assert_eq!(rows.len(), 1, "text still renders for {data}");
            assert!(rows[0].images.is_empty(), "no image for {data}");
        }
    }

    /// The scan path never builds image payloads, blob refs included: the
    /// sidebar counts the row without reading any image bytes.
    #[test]
    fn scan_mode_skips_blob_refs_entirely() {
        let agent = blob_scratch("scan");
        let _env = BlobDirGuard::set(&agent);
        let hash = "82ec3bc7b7179684ad63fdc690fc17a776f7a1cd208a58d0862c262859cfa562";
        let blobs = agent.join("blobs");
        std::fs::create_dir_all(&blobs).unwrap();
        std::fs::write(blobs.join(hash), [0u8; 8]).unwrap();

        let line: Value = serde_json::json!({
            "type": "message",
            "timestamp": "2026-10-16T08:42:05.620Z",
            "message": {
                "role": "user",
                "content": [
                    {"type": "text", "text": "count me"},
                    {"type": "image", "data": format!("blob:sha256:{hash}"), "mimeType": "image/png"}
                ]
            }
        });
        let rows = extract_pi_family_line("omp", &line, ImageMode::SkipDataUrls);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].images.is_empty());
    }

    fn blob_scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ccgui-blob-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Steer `PI_CODING_AGENT_DIR` (what the CLI and `agent_dir` both read)
    /// at a scratch agent dir for the duration of a test. Held under the
    /// crate-wide env lock: HOME-steering tests elsewhere share it, since two
    /// tests mutating engine-home env in parallel would clobber each other.
    struct BlobDirGuard {
        _lock: parking_lot::MutexGuard<'static, ()>,
        prev: Option<std::ffi::OsString>,
    }

    impl BlobDirGuard {
        fn set(agent: &Path) -> Self {
            let lock = crate::paths::HOME_ENV_LOCK.lock();
            let prev = std::env::var_os("PI_CODING_AGENT_DIR");
            std::env::set_var("PI_CODING_AGENT_DIR", agent);
            Self { _lock: lock, prev }
        }
    }

    impl Drop for BlobDirGuard {
        fn drop(&mut self) {
            match &self.prev {
                Some(value) => std::env::set_var("PI_CODING_AGENT_DIR", value),
                None => std::env::remove_var("PI_CODING_AGENT_DIR"),
            }
        }
    }

    #[test]
    fn codex_input_image_part_is_collected() {
        let line: Value = serde_json::json!({
            "type": "response_item",
            "timestamp": "2026-09-05T11:12:16.469Z",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [
                    {"type": "input_image", "image_url": "data:image/png;base64,aGk="},
                    {"type": "input_text", "text": "see this"}
                ]
            }
        });
        let rows = extract_codex_line(&line, ImageMode::Collect);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].text, "see this");
        assert_eq!(rows[0].images, ["data:image/png;base64,aGk="]);
    }

    /// Real CLI v2.175.0 transcript schema: message lines with input_text /
    /// output_text parts, top-level function_call / function_call_output,
    /// file-history-snapshot / ai-title bookkeeping, ms epoch timestamps.
    fn codebuddy_fixture_file(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ccgui-codebuddy-extract-{tag}-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sess-1.jsonl");
        std::fs::write(
            &file,
            concat!(
                "{\"type\":\"file-history-snapshot\",\"messageId\":\"m0\",\"snapshot\":{}}\n",
                "{\"type\":\"ai-title\",\"title\":\"会话标题\"}\n",
                "{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"帮我看看这个文件\"}],\"sessionId\":\"sess-1\",\"cwd\":\"/tmp/ws\",\"timestamp\":1761200000000}\n",
                "{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"好的，先读一下\"}],\"sessionId\":\"sess-1\",\"cwd\":\"/tmp/ws\",\"timestamp\":1761200001000,\"model\":\"hy4-preview\",\"usage\":{\"input_tokens\":12,\"output_tokens\":3}}\n",
                "{\"type\":\"function_call\",\"name\":\"Read\",\"arguments\":\"{\\\"path\\\":\\\"/tmp/ws/a.rs\\\"}\",\"call_id\":\"call-1\",\"timestamp\":1761200001500}\n",
                "{\"type\":\"function_call_output\",\"call_id\":\"call-1\",\"output\":\"file bytes\",\"timestamp\":1761200002000}\n",
                "{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"再看这张图\"},{\"type\":\"input_image\",\"image_url\":\"data:image/png;base64,aGk=\"}],\"sessionId\":\"sess-1\",\"cwd\":\"/tmp/ws\",\"timestamp\":1761200003000}\n",
            ),
        )
        .unwrap();
        file
    }

    #[test]
    fn codebuddy_transcript_parses_messages_tools_and_images() {
        let file = codebuddy_fixture_file("parse");
        let parsed = parse_session_file("codebuddy", &file, &HashSet::new()).unwrap();
        let roles: Vec<&str> = parsed.messages.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(roles, ["user", "assistant", "tool", "user"]);

        let user = &parsed.messages[0];
        assert_eq!(user.text, "帮我看看这个文件");
        assert_eq!(user.ts.as_deref(), Some("1761200000000"));

        let assistant = &parsed.messages[1];
        assert_eq!(assistant.text, "好的，先读一下");
        assert_eq!(assistant.model.as_deref(), Some("hy4-preview"));
        assert_eq!(
            assistant.usage.as_ref().unwrap()["input_tokens"],
            serde_json::json!(12)
        );

        let tool = &parsed.messages[2];
        assert_eq!(tool.text, "Read");
        assert_eq!(tool.path.as_deref(), Some("/tmp/ws/a.rs"));
        // function_call_output pairs back onto its call by call_id.
        assert_eq!(
            tool.result.as_ref().unwrap(),
            &serde_json::json!("file bytes")
        );

        let image_turn = &parsed.messages[3];
        assert_eq!(image_turn.text, "再看这张图");
        assert_eq!(image_turn.images, ["data:image/png;base64,aGk="]);

        std::fs::remove_dir_all(file.parent().unwrap()).ok();
    }

    #[test]
    fn codebuddy_scan_summary_uses_first_user_text_and_ms_timestamps() {
        let file = codebuddy_fixture_file("scan");
        let summary = scan_summary_file("codebuddy", &file, &HashSet::new()).unwrap();
        assert_eq!(summary.title, "帮我看看这个文件");
        assert_eq!(summary.preview, "好的，先读一下");
        assert_eq!(summary.message_count, 4);
        assert_eq!(summary.first_ts, Some(1761200000000));
        assert_eq!(summary.last_ts, Some(1761200003000));
        std::fs::remove_dir_all(file.parent().unwrap()).ok();
    }

    #[test]
    fn codebuddy_message_keeps_text_tool_order_and_usage() {
        let line = serde_json::json!({
            "type": "message",
            "role": "assistant",
            "content": [
                {"type": "output_text", "text": "先读文件"},
                {"type": "function_call", "name": "Read", "arguments": "{\"path\":\"/a\"}", "call_id": "c1"},
                {"type": "output_text", "text": "读完了"}
            ],
            "usage": {"input_tokens": 5, "output_tokens": 2},
            "model": "hy4-preview",
            "timestamp": 1761200000000_i64
        });
        let rows = extract_codebuddy_line(&line, ImageMode::Collect);
        let kinds: Vec<&str> = rows.iter().map(|row| row.role.as_str()).collect();
        assert_eq!(kinds, ["assistant", "tool", "assistant"]);
        assert_eq!(rows[0].text, "先读文件");
        assert_eq!(rows[2].text, "读完了");
        // usage/model ride the message's last content row, not the tool row.
        assert!(rows[0].usage.is_none());
        assert_eq!(
            rows[2].usage.as_ref().unwrap()["input_tokens"],
            serde_json::json!(5)
        );
        assert_eq!(rows[2].model.as_deref(), Some("hy4-preview"));

        // Tool-only content must not lose the turn's usage/model.
        let tool_only = serde_json::json!({
            "type": "message",
            "role": "assistant",
            "content": [
                {"type": "function_call", "name": "Read", "arguments": "{}", "call_id": "c2"}
            ],
            "usage": {"input_tokens": 1, "output_tokens": 1},
            "model": "glm-5.3"
        });
        let rows = extract_codebuddy_line(&tool_only, ImageMode::Collect);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].usage.is_some());
        assert_eq!(rows[0].model.as_deref(), Some("glm-5.3"));
    }

    #[test]
    fn codebuddy_skips_bookkeeping_lines() {
        for line in [
            serde_json::json!({"type": "file-history-snapshot", "messageId": "m0", "snapshot": {}}),
            serde_json::json!({"type": "ai-title", "title": "t"}),
            serde_json::json!({"type": "message", "role": "system", "content": [{"type": "output_text", "text": "sys"}]}),
        ] {
            assert!(extract_codebuddy_line(&line, ImageMode::Collect).is_empty());
        }
    }

    #[test]
    fn codex_token_count_uses_last_turn_not_session_total() {
        let line: Value = serde_json::json!({
            "type": "event_msg",
            "timestamp": "2026-09-10T04:54:08.090Z",
            "payload": {
                "type": "token_count",
                "info": {
                    "total_token_usage": {
                        "input_tokens": 2741100,
                        "output_tokens": 11900,
                        "total_tokens": 2753000
                    },
                    "last_token_usage": {
                        "input_tokens": 34660,
                        "cached_input_tokens": 27520,
                        "output_tokens": 85,
                        "total_tokens": 34745
                    },
                    "model_context_window": 475000
                }
            }
        });
        let rows = extract_codex_line(&line, ImageMode::Collect);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].role, "__usage__");
        assert_eq!(rows[0].usage.as_ref().unwrap()["input_tokens"], 34660);
        assert_eq!(rows[0].usage.as_ref().unwrap()["total_tokens"], 34745);
        assert_eq!(
            rows[0].usage.as_ref().unwrap()["model_context_window"],
            475000
        );
    }

    #[test]
    fn grok_skips_synthetic_reason_and_leaves_envelope_to_normalize() {
        let reminder: Value = serde_json::json!({
            "type": "user",
            "synthetic_reason": "system_reminder",
            "content": [{"type": "text", "text": "<system-reminder>skills</system-reminder>"}]
        });
        assert!(extract_grok_line(&reminder).is_empty());

        let context: Value = serde_json::json!({
            "type": "user",
            "content": [{"type": "text", "text": "<user_info>\nOS Version: macos\n</user_info>"}]
        });
        let context_rows = extract_grok_line(&context);
        assert_eq!(context_rows.len(), 1);
        assert!(normalize_extracted_row(context_rows.into_iter().next().unwrap(), &HashSet::new()).is_none());

        let query: Value = serde_json::json!({
            "type": "user",
            "prompt_index": 0,
            "content": [{
                "type": "text",
                "text": "<image_files>\n1. /tmp/a.png\n</image_files>\n\n<user_query>Grok CLI 的历史记录怎么没出现？</user_query>"
            }]
        });
        let rows = extract_grok_line(&query);
        assert_eq!(rows.len(), 1);
        let normalized = normalize_extracted_row(rows.into_iter().next().unwrap(), &HashSet::new()).unwrap();
        assert_eq!(normalized.role, "user");
        assert_eq!(normalized.text, "Grok CLI 的历史记录怎么没出现？");

        let mentioned = LineRow::new(
            "user",
            "please look at <user_info> in grok logs, not the typed <user_query>".into(),
            None,
        );
        let kept = normalize_extracted_row(mentioned, &HashSet::new()).unwrap();
        assert_eq!(
            kept.text,
            "please look at <user_info> in grok logs, not the typed <user_query>"
        );
    }

    #[test]
    fn grok_reasoning_summary_becomes_thinking() {
        let line: Value = serde_json::json!({
            "type": "reasoning",
            "summary": [
                {"type": "summary_text", "text": "first thought"},
                {"type": "summary_text", "text": "second thought"}
            ]
        });
        let rows = extract_grok_line(&line);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].role, "thinking");
        assert_eq!(rows[0].text, "first thought\nsecond thought");
    }

    #[test]
    fn codex_token_count_prefers_last_usage_and_attaches_context_window() {
        let line: Value = serde_json::json!({
            "type": "event_msg",
            "timestamp": "2026-09-05T11:12:16.469Z",
            "payload": {
                "type": "token_count",
                "info": {
                    "total_token_usage": {
                        "input_tokens": 200000,
                        "output_tokens": 5000,
                        "total_tokens": 205000
                    },
                    "last_token_usage": {
                        "input_tokens": 30000,
                        "cached_input_tokens": 15000,
                        "output_tokens": 500,
                        "total_tokens": 30500
                    },
                    "model_context_window": 1000000
                }
            }
        });
        let rows = extract_codex_line(&line, ImageMode::Collect);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].role, "__usage__");
        let usage = rows[0].usage.as_ref().expect("usage object");
        assert_eq!(
            usage.get("input_tokens").and_then(Value::as_i64),
            Some(30000)
        );
        assert_eq!(
            usage.get("cached_input_tokens").and_then(Value::as_i64),
            Some(15000)
        );
        assert_eq!(
            usage.get("total_tokens").and_then(Value::as_i64),
            Some(30500)
        );
        assert_eq!(
            usage.get("model_context_window").and_then(Value::as_i64),
            Some(1000000)
        );
    }

    #[test]
    fn claude_compact_boundary_extracts_post_tokens_into_usage() {
        let line: Value = serde_json::json!({
            "type": "system",
            "subtype": "compact_boundary",
            "timestamp": "2026-09-10T05:55:55.956Z",
            "compactMetadata": {
                "preTokens": 30190,
                "postTokens": 8038,
                "durationMs": 4207
            }
        });
        let rows = extract_claude_line(&line, ImageMode::Collect);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].role, "__usage__");
        let usage = rows[0].usage.as_ref().expect("usage object");
        assert_eq!(
            usage.get("input_tokens").and_then(Value::as_i64),
            Some(8038)
        );
        assert_eq!(
            usage.get("total_tokens").and_then(Value::as_i64),
            Some(8038)
        );
    }

    /// Issue #1603: history reload turns the CLI's compaction summary into a
    /// plain `user` row, so it used to render as a user bubble. The marker
    /// retags it for the timeline's grey line.
    #[test]
    fn claude_compact_summary_row_is_tagged_not_a_user_turn() {
        let lines = vec![
            claude_compact_summary(&claude_summary_body()),
            claude_user("继续之前的任务", false),
        ];
        let input = lines.iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
        let extractor = extractor_for("claude", ImageMode::Collect);
        let parsed = collect_session(std::io::Cursor::new(input), &extractor, &HashSet::new());

        assert_eq!(parsed.messages[0].role, COMPACT_SUMMARY_ROLE);
        assert_eq!(parsed.messages[0].text, claude_summary_body());
        // A user turn without the marker keeps its role and its text.
        assert_eq!(parsed.messages[1].role, "user");
        assert_eq!(parsed.messages[1].text, "继续之前的任务");
    }

    /// The summary is no longer a user turn: the fork cut's row table and the
    /// anchor's candidate set (`role == "user"`, matched by user-text SHA-256
    /// in `engine::fork::anchor::anchor_hit_index`) both keep only the real
    /// prompts, so an ordinary anchor still lands on its own turn.
    #[test]
    fn claude_compact_summary_never_counts_as_a_user_turn() {
        let lines = vec![
            claude_user("第一轮", false),
            claude_compact_summary(&claude_summary_body()),
            claude_user("第二轮", false),
        ];
        let input = lines.iter().map(Value::to_string).collect::<Vec<_>>().join("\n");

        assert_eq!(
            user_row_lines("claude", std::io::Cursor::new(input.clone()), &HashSet::new()),
            [0, 2, usize::MAX],
            "摘要行不占 user 行号，切点仍落在两条真实提问上"
        );

        let extractor = extractor_for("claude", ImageMode::Collect);
        let parsed = collect_session(std::io::Cursor::new(input), &extractor, &HashSet::new());
        let anchors: Vec<&str> = parsed
            .messages
            .iter()
            .filter(|m| m.role == "user")
            .map(|m| m.text.as_str())
            .collect();
        assert_eq!(anchors, ["第一轮", "第二轮"], "分叉锚点候选集不变");
    }

    /// `ScanAcc::accept` counts every text-bearing row regardless of role and
    /// draws titles only from `user` rows: the summary still adds the same 1 to
    /// the sidebar count, and can no longer become a session title.
    #[test]
    fn claude_compact_summary_keeps_the_sidebar_count() {
        let dir = std::env::temp_dir().join(format!(
            "ccgui-extract-summary-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("session.jsonl");
        let lines = vec![
            claude_user("第一轮", false),
            claude_compact_summary(&claude_summary_body()),
            claude_user("第二轮", false),
        ];
        std::fs::write(
            &path,
            lines.iter().map(Value::to_string).collect::<Vec<_>>().join("\n"),
        )
        .expect("write transcript");

        let scan = scan_summary_file("claude", &path, &HashSet::new()).expect("scan");
        assert_eq!(scan.message_count, 3, "摘要行文本非空，计数口径不变");
        assert_eq!(scan.title, "第一轮", "标题仍取第一条真实提问");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn qoder_line_skips_sidechains_and_reads_user_prompt() {
        let sidechain = serde_json::json!({
            "type": "user", "uuid": "hidden", "isSidechain": true,
            "humanInput": {"text": "hidden prompt"},
            "message": {"content": "hidden prompt"}
        });
        assert!(extract_qoder_line(&sidechain, ImageMode::Collect).is_empty());
        let sidechain_str = serde_json::json!({
            "type": "assistant", "isSidechain": "true",
            "message": {"content": "hidden answer"}
        });
        assert!(extract_qoder_line(&sidechain_str, ImageMode::Collect).is_empty());

        let user = serde_json::json!({
            "type": "user", "uuid": "user-1", "timestamp": "2026-08-22T00:00:00Z",
            "humanInput": {"text": "first prompt"},
            "message": {"content": "first prompt"}
        });
        let rows = extract_qoder_line(&user, ImageMode::Collect);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].role, "user");
        assert_eq!(rows[0].text, "first prompt");
    }

    #[test]
    fn qoder_human_input_is_user_text_fallback() {
        let line = serde_json::json!({
            "type": "user", "uuid": "u1", "timestamp": "2026-08-22T00:00:00Z",
            "humanInput": {"text": "typed body"}
        });
        let rows = extract_qoder_line(&line, ImageMode::Collect);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].role, "user");
        assert_eq!(rows[0].text, "typed body");
    }

    /// qoder's toolUseResult envelope pairs with its tool_use call by id —
    /// parallel calls finishing out of order must not cross-label.
    #[test]
    fn qoder_tool_result_pairs_with_call_id() {
        let call = |id: &str| {
            serde_json::json!({
                "type": "assistant", "uuid": id, "timestamp": "2026-08-22T00:00:01Z",
                "message": {"content": [
                    {"type": "tool_use", "id": id, "name": "Read", "input": {"path": "README.md"}}
                ]}
            })
        };
        let result = |id: &str, body: &str| {
            serde_json::json!({
                "type": "user", "timestamp": "2026-08-22T00:00:02Z",
                "toolUseResult": {"ok": true},
                "message": {"content": [
                    {"type": "tool_result", "tool_use_id": id, "content": body}
                ]}
            })
        };
        let lines = vec![
            call("tool-a"),
            call("tool-b"),
            result("tool-b", "body b"),
            result("tool-a", "body a"),
        ];
        let input = lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        let extractor: LineExtractor<'_> =
            Box::new(|value: &Value| extract_qoder_line(value, ImageMode::Collect));
        let parsed = collect_session(std::io::Cursor::new(input), &extractor, &HashSet::new());
        assert_eq!(parsed.messages.len(), 2);
        assert_eq!(parsed.messages[0].result, Some(serde_json::json!("body a")));
        assert_eq!(parsed.messages[1].result, Some(serde_json::json!("body b")));
    }

    /// OpenCode fixture tree: storage/session + message + part jsons, shaped
    /// like opencode 1.1.16 on disk.
    fn opencode_fixture() -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("ccgui-extract-{}", uuid::Uuid::new_v4()));
        let storage = dir.join("storage");
        let meta = storage.join("session").join("proj1").join("ses_x.json");
        std::fs::create_dir_all(meta.parent().unwrap()).unwrap();
        std::fs::write(
            &meta,
            serde_json::json!({
                "id": "ses_x", "projectID": "proj1", "directory": "/ws",
                "title": "t", "time": {"created": 1_700_000_000_000i64, "updated": 1_700_000_004_000i64}
            })
            .to_string(),
        )
        .unwrap();
        let write = |path: PathBuf, value: Value| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, value.to_string()).unwrap();
        };
        write(
            storage.join("message/ses_x/msg_1000.json"),
            serde_json::json!({"id": "msg_1000", "sessionID": "ses_x", "role": "user",
                "time": {"created": 1_700_000_000_000i64}}),
        );
        write(
            storage.join("part/msg_1000/prt_01.json"),
            serde_json::json!({"id": "prt_01", "sessionID": "ses_x", "messageID": "msg_1000",
                "type": "text", "text": "hello opencode"}),
        );
        write(
            storage.join("message/ses_x/msg_2000.json"),
            serde_json::json!({"id": "msg_2000", "sessionID": "ses_x", "role": "assistant",
                "time": {"created": 1_700_000_001_000i64, "completed": 1_700_000_002_000i64},
                "model": {"providerID": "anthropic", "modelID": "claude-sonnet-4-5"}}),
        );
        write(
            storage.join("part/msg_2000/prt_01.json"),
            serde_json::json!({"id": "prt_01", "sessionID": "ses_x", "messageID": "msg_2000",
                "type": "reasoning", "text": "ponder"}),
        );
        write(
            storage.join("part/msg_2000/prt_02.json"),
            serde_json::json!({"id": "prt_02", "sessionID": "ses_x", "messageID": "msg_2000",
                "type": "tool", "callID": "c1", "tool": "read",
                "state": {"status": "completed", "input": {"path": "src/main.rs"}, "output": "file body"}}),
        );
        write(
            storage.join("part/msg_2000/prt_03.json"),
            serde_json::json!({"id": "prt_03", "sessionID": "ses_x", "messageID": "msg_2000",
                "type": "text", "text": "done", "time": {"start": 1_700_000_001_900i64}}),
        );
        write(
            storage.join("part/msg_2000/prt_04.json"),
            serde_json::json!({"id": "prt_04", "sessionID": "ses_x", "messageID": "msg_2000",
                "type": "step-finish",
                "tokens": {"input": 10, "output": 5, "reasoning": 0, "cache": {"read": 1, "write": 2}}}),
        );
        (dir, meta)
    }

    #[test]
    fn opencode_parse_reads_storage_tree() {
        let (dir, meta) = opencode_fixture();
        let parsed = parse_session_file("opencode", &meta, &HashSet::new()).unwrap();
        let roles: Vec<&str> = parsed.messages.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(roles, ["user", "thinking", "tool", "assistant"]);
        assert_eq!(parsed.messages[0].text, "hello opencode");
        assert_eq!(parsed.messages[2].text, "read");
        assert_eq!(parsed.messages[2].path.as_deref(), Some("src/main.rs"));
        assert_eq!(parsed.messages[2].result, Some(serde_json::json!("file body")));
        let answer = &parsed.messages[3];
        assert_eq!(answer.text, "done");
        assert_eq!(answer.model.as_deref(), Some("claude-sonnet-4-5"));
        assert_eq!(answer.duration_ms, Some(1000));
        // step-finish tokens fold onto the last assistant message.
        let usage = answer.usage.as_ref().expect("usage folded");
        assert_eq!(usage.get("input_tokens").and_then(Value::as_i64), Some(10));
        assert_eq!(
            usage.get("cache_read_input_tokens").and_then(Value::as_i64),
            Some(1)
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn opencode_scan_summary_from_storage_tree() {
        let (dir, meta) = opencode_fixture();
        let tool_part = opencode_storage_root(&meta).unwrap().join("part/msg_2000/prt_02.json");
        let mut tool: Value = serde_json::from_slice(&std::fs::read(&tool_part).unwrap()).unwrap();
        tool["state"]["output"] = Value::String("x".repeat(270_000));
        std::fs::write(&tool_part, tool.to_string()).unwrap();
        let summary = scan_summary_file("opencode", &meta, &HashSet::new()).unwrap();
        assert_eq!(summary.title, "hello opencode");
        assert_eq!(summary.preview, "done");
        assert_eq!(summary.first_ts, Some(1_700_000_000_000));
        assert_eq!(summary.last_ts, Some(1_700_000_001_000));
        assert_eq!(summary.message_count, 4);
        let full = parse_session_file("opencode", &meta, &HashSet::new()).unwrap();
        assert_eq!(full.messages[2].result.as_ref().unwrap().as_str().unwrap().len(), 270_000);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn opencode_scan_skips_oversized_tree_tool_output_while_export_stays_strict() {
        let (dir, meta) = opencode_fixture();
        let tool_part = opencode_storage_root(&meta).unwrap().join("part/msg_2000/prt_02.json");
        let mut tool: Value = serde_json::from_slice(&std::fs::read(&tool_part).unwrap()).unwrap();
        tool["state"]["output"] = Value::String("x".repeat(2_100_000));
        std::fs::write(&tool_part, tool.to_string()).unwrap();

        let summary = scan_summary_file("opencode", &meta, &HashSet::new()).unwrap();
        assert_eq!(summary.title, "hello opencode");
        assert_eq!(summary.preview, "done");
        assert_eq!(summary.message_count, 4);

        let full = parse_session_file("opencode", &meta, &HashSet::new()).unwrap();
        assert_eq!(full.messages[2].text, "read");
        assert_eq!(full.messages[2].result.as_ref().unwrap().as_str().unwrap().len(), 2_100_000);

        // Scan skips an oversized incomplete part, while export still rejects it.
        let broken = format!("{{\"type\":\"tool\",\"state\":{{\"output\":\"{}", "x".repeat(2_100_000));
        std::fs::write(&tool_part, broken).unwrap();
        let summary = scan_summary_file("opencode", &meta, &HashSet::new()).unwrap();
        assert_eq!(summary.message_count, 4);
        assert!(parse_session_file("opencode", &meta, &HashSet::new()).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// minimax transcript line: content parts spell text/thinking/toolCall,
    /// usage rides the assistant message, toolResult resolves by toolCallId,
    /// and the ACP image-injection marker is stripped from user turns.
    #[test]
    fn minimax_lines_project_roles_parts_usage_and_images() {
        let rows = extract_line_messages(
            "minimax",
            &serde_json::json!({
                "message_id": "m1", "turn_id": "t1",
                "message": {"role": "user", "content": [
                    {"type": "text", "text": "看这张图"},
                    {"type": "text", "text": "\n\n<!-- ccgui:minimax-image-attachments -->\n附件如下\n1. /tmp/pic.png\n<image path=\"/tmp/pic.png\"></image>\n"}
                ], "timestamp": 1_700_000_000_000i64}
            }),
            ImageMode::SkipDataUrls,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].role, "user");
        assert_eq!(rows[0].text, "看这张图");
        assert_eq!(rows[0].images, vec!["/tmp/pic.png".to_string()]);

        let rows = extract_line_messages(
            "minimax",
            &serde_json::json!({
                "message_id": "m2", "turn_id": "t1",
                "message": {"role": "assistant", "content": [
                    {"type": "thinking", "thinking": "想一下"},
                    {"type": "text", "text": "答案是 "},
                    {"type": "text", "text": "42"},
                    {"type": "toolCall", "id": "call-9", "name": "read_file", "arguments": {"path": "/tmp/a"}}
                ], "timestamp": 1_700_000_001_000i64,
                "model": "minimax/MiniMax-M2.7",
                "usage": {"input": 10, "output": 5, "totalTokens": 15, "cacheRead": 2}}
            }),
            ImageMode::SkipDataUrls,
        );
        assert_eq!(
            rows.iter().map(|r| r.role.as_str()).collect::<Vec<_>>(),
            ["thinking", "assistant", "tool", "__usage__"]
        );
        assert_eq!(rows[1].text, "答案是 42");
        assert_eq!(rows[1].model.as_deref(), Some("minimax/MiniMax-M2.7"));
        assert_eq!(rows[2].text, "read_file");
        assert_eq!(rows[2].tool_call_id.as_deref(), Some("call-9"));
        assert_eq!(rows[3].usage.as_ref().unwrap()["total_tokens"], 15);

        let rows = extract_line_messages(
            "minimax",
            &serde_json::json!({
                "message_id": "m3", "turn_id": "t1",
                "message": {"role": "toolResult", "toolCallId": "call-9",
                    "content": [{"type": "text", "text": "文件内容"}],
                    "timestamp": 1_700_000_002_000i64}
            }),
            ImageMode::SkipDataUrls,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].role, "__tool_result__");
        assert_eq!(rows[0].tool_call_id.as_deref(), Some("call-9"));
        assert_eq!(rows[0].result.as_ref().unwrap()["text"], "文件内容");
    }

    /// OpenCode ≥1.18 SQLite fixture: `message.data` / `part.data` carry the
    /// same JSON shapes the tree files held; ids and order live in columns.
    /// Also covers the flat `modelID` the db rows use versus the tree's nested
    /// `model.modelID`.
    fn opencode_db_fixture() -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("ccgui-extract-db-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("opencode.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE session(id TEXT PRIMARY KEY);
             INSERT INTO session VALUES('ses_db');
             CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL, data TEXT NOT NULL);
             CREATE TABLE part(id TEXT PRIMARY KEY, message_id TEXT NOT NULL,
                time_created INTEGER NOT NULL, data TEXT NOT NULL);",
        )
        .unwrap();
        let insert_message = |id: &str, created: i64, data: Value| {
            conn.execute(
                "INSERT INTO message VALUES(?1,'ses_db',?2,?3)",
                rusqlite::params![id, created, data.to_string()],
            )
            .unwrap();
        };
        insert_message(
            "msg_1000",
            1_700_000_000_000,
            serde_json::json!({"role": "user", "time": {"created": 1_700_000_000_000i64}}),
        );
        insert_message(
            "msg_2000",
            1_700_000_001_000,
            serde_json::json!({"role": "assistant", "modelID": "claude-sonnet-4-5",
                "time": {"created": 1_700_000_001_000i64, "completed": 1_700_000_002_000i64}}),
        );
        let insert_part = |id: &str, message_id: &str, created: i64, data: Value| {
            conn.execute(
                "INSERT INTO part VALUES(?1,?2,?3,?4)",
                rusqlite::params![id, message_id, created, data.to_string()],
            )
            .unwrap();
        };
        insert_part(
            "prt_01",
            "msg_1000",
            1,
            serde_json::json!({"type": "text", "text": "hello opencode"}),
        );
        insert_part(
            "prt_02",
            "msg_2000",
            2,
            serde_json::json!({"type": "reasoning", "text": "ponder"}),
        );
        insert_part(
            "prt_03",
            "msg_2000",
            3,
            serde_json::json!({"type": "tool", "callID": "c1", "tool": "read",
                "state": {"status": "completed", "input": {"path": "src/main.rs"},
                "output": "file body"}}),
        );
        insert_part(
            "prt_04",
            "msg_2000",
            4,
            serde_json::json!({"type": "text", "text": "done"}),
        );
        insert_part(
            "prt_05",
            "msg_2000",
            5,
            serde_json::json!({"type": "step-finish",
                "tokens": {"input": 10, "output": 5, "reasoning": 0, "cache": {"read": 1, "write": 2}}}),
        );
        drop(conn);
        (dir, db)
    }

    #[test]
    fn opencode_db_parse_reads_sqlite_rows() {
        let (dir, db) = opencode_db_fixture();
        let address = super::super::opencode_db_session_path(&db, "ses_db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute("UPDATE part SET data=?1 WHERE id='prt_03'", [serde_json::json!({"type":"tool","callID":"c1","tool":"read","state":{"status":"completed","input":{"path":"src/main.rs"},"output":"x".repeat(270_000)}}).to_string()]).unwrap();
        drop(conn);
        let parsed = parse_session_file("opencode", &address, &HashSet::new()).unwrap();
        let roles: Vec<&str> = parsed.messages.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(roles, ["user", "thinking", "tool", "assistant"]);
        assert_eq!(parsed.messages[0].text, "hello opencode");
        assert_eq!(parsed.messages[2].text, "read");
        assert_eq!(parsed.messages[2].path.as_deref(), Some("src/main.rs"));
        assert_eq!(parsed.messages[2].result, Some(serde_json::json!("x".repeat(270_000))));
        let answer = &parsed.messages[3];
        assert_eq!(answer.text, "done");
        assert_eq!(answer.model.as_deref(), Some("claude-sonnet-4-5"));
        assert_eq!(answer.duration_ms, Some(1000));
        let usage = answer.usage.as_ref().expect("usage folded");
        assert_eq!(usage.get("input_tokens").and_then(Value::as_i64), Some(10));
        assert_eq!(
            usage.get("cache_read_input_tokens").and_then(Value::as_i64),
            Some(1)
        );

        let summary = scan_summary_file("opencode", &address, &HashSet::new()).unwrap();
        assert_eq!(summary.title, "hello opencode");
        assert_eq!(summary.preview, "done");
        assert_eq!(summary.first_ts, Some(1_700_000_000_000));
        assert_eq!(summary.last_ts, Some(1_700_000_001_000));
        assert_eq!(summary.message_count, 4);
        assert_eq!(parsed.messages[2].result.as_ref().unwrap().as_str().unwrap().len(), 270_000);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn opencode_db_rejects_json_identity_redirects_in_scan_and_export() {
        for (table, data) in [
            ("message", serde_json::json!({"id": "msg_other", "role": "user"})),
            ("message", serde_json::json!({"sessionID": "ses_other", "role": "user"})),
            ("part", serde_json::json!({"id": "prt_other", "type": "text", "text": "wrong"})),
            ("part", serde_json::json!({"sessionID": "ses_other", "type": "text", "text": "wrong"})),
            ("part", serde_json::json!({"messageID": "msg_other", "type": "text", "text": "wrong"})),
        ] {
            let (dir, db) = opencode_db_fixture();
            let address = super::super::opencode_db_session_path(&db, "ses_db");
            let conn = rusqlite::Connection::open(&db).unwrap();
            if table == "message" {
                conn.execute("UPDATE message SET data=?1 WHERE id='msg_1000'", [data.to_string()]).unwrap();
            } else {
                conn.execute("UPDATE part SET data=?1 WHERE id='prt_01'", [data.to_string()]).unwrap();
            }
            drop(conn);
            let export_error = parse_session_file_for_export("opencode", &address, &HashSet::new())
                .err().expect("mismatched OpenCode JSON identity must fail export");
            assert!(export_error.contains("does not match"), "{export_error}");
            let scan_error = scan_summary_file("opencode", &address, &HashSet::new())
                .err().expect("mismatched OpenCode JSON identity must fail scan");
            assert!(scan_error.contains("does not match"), "{scan_error}");
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn opencode_db_checks_part_session_column_even_without_json_ids() {
        let (dir, db) = opencode_db_fixture();
        let address = super::super::opencode_db_session_path(&db, "ses_db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch("
            ALTER TABLE part ADD COLUMN session_id TEXT NOT NULL DEFAULT 'ses_db';
            UPDATE part SET session_id='ses_other' WHERE id='prt_01';
        ").unwrap();
        let frames = HashSet::new();
        for error in [
            parse_session_file_for_export("opencode", &address, &frames).err(),
            scan_summary_file("opencode", &address, &frames).err(),
            parse_session_file("opencode", &address, &frames).err(),
        ] {
            let error = error.expect("cross-session part must not enter history");
            assert!(error.contains("does not match"), "{error}");
        }
        conn.execute("UPDATE part SET session_id='ses_db'", []).unwrap();
        assert!(parse_session_file_for_export("opencode", &address, &frames).is_ok());
        drop(conn);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn opencode_db_scan_skips_oversized_tool_output_while_export_stays_strict() {
        let (dir, db) = opencode_db_fixture();
        let address = super::super::opencode_db_session_path(&db, "ses_db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        let data = serde_json::json!({"type": "tool", "callID": "c1", "tool": "read",
            "state": {"status": "completed", "input": {"path": "src/main.rs"},
            "output": "x".repeat(2_100_000)}}).to_string();
        conn.execute("UPDATE part SET data=?1 WHERE id='prt_03'", [&data]).unwrap();
        drop(conn);

        let summary = scan_summary_file("opencode", &address, &HashSet::new()).unwrap();
        assert_eq!(summary.title, "hello opencode");
        assert_eq!(summary.preview, "done");
        assert_eq!(summary.message_count, 4);

        let parsed = parse_session_file("opencode", &address, &HashSet::new()).unwrap();
        assert_eq!(parsed.messages[2].text, "read");
        assert_eq!(parsed.messages[2].result.as_ref().unwrap().as_str().unwrap().len(), 2_100_000);

        // Scan skips an oversized incomplete part, while export still rejects it.
        let conn = rusqlite::Connection::open(&db).unwrap();
        let broken = format!("{{\"type\":\"tool\",\"state\":{{\"output\":\"{}", "x".repeat(2_100_000));
        conn.execute("UPDATE part SET data=?1 WHERE id='prt_03'", [&broken]).unwrap();
        drop(conn);
        let summary = scan_summary_file("opencode", &address, &HashSet::new()).unwrap();
        assert_eq!(summary.message_count, 4);
        assert!(parse_session_file("opencode", &address, &HashSet::new())
            .err().unwrap().contains("part JSON"));
        std::fs::remove_dir_all(&dir).ok();
    }
}
