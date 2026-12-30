use super::{content_text, AgentBadge, Message};
use serde_json::Value;
use std::collections::HashSet;
use std::io::{self, BufRead, Read};
use std::path::Path;

mod claude;
mod codebuddy;
mod codex;
mod codex_import;
mod dsh;
mod export;
mod fold;
mod grok;
mod images;
mod kimi;
mod minimax;
mod normalize;
pub(crate) use normalize::{
    agent_prompt_hash, normalize_text_line_endings, strip_recorded_agent_prompt,
};
mod opencode;
mod pi;
mod qoder;
mod summary;

use claude::extract_claude_line;
use codebuddy::extract_codebuddy_line;
use codex::extract_codex_line;
use dsh::extract_dsh_line;
pub(super) use export::export_line_messages;
#[cfg(test)]
use fold::collect_session;
use fold::{fold_rows, try_collect_session};
use grok::extract_grok_line;
pub(super) use images::split_image_trailer;
use images::{image_field, RowImages};
use kimi::extract_kimi_line;
use minimax::extract_minimax_line;
use normalize::normalize_extracted_row;
pub use normalize::{internal_frame_hash, recordable_internal_frame_hash};
pub(super) use normalize::{
    strip_internal_prompt_tail, strip_recorded_agent_prompt_with_badge,
    strip_recorded_internal_frames,
};
pub(super) use opencode::export_opencode_session;
use opencode::{parse_opencode_session, parse_opencode_session_strict, scan_opencode_summary};
use pi::extract_pi_family_line;
use qoder::extract_qoder_line;
use summary::ScanAcc;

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
    parse_with_images(
        engine,
        path,
        accepted_internal_frames,
        text_only_mode(engine),
    )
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
        return Ok(super::agy::parse_agy_session(
            path,
            accepted_internal_frames,
        ));
    }
    if engine == "opencode" {
        return parse_opencode_session(path, accepted_internal_frames);
    }
    let _guard = (engine == "codex")
        .then(|| super::codex_image_budget::read_guard(path))
        .transpose()?;
    let reader = open_line_reader(engine, path)?;
    try_collect_session(
        reader,
        &extractor_for(engine, mode),
        accepted_internal_frames,
    )
    .map_err(|e| format!("read {}: {e}", path.display()))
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
    parse_session_file_for_export_with_session(engine, path, None, accepted_internal_frames)
}

pub(super) fn parse_session_file_for_export_with_session(
    engine: &str,
    path: &Path,
    session_id: Option<&str>,
    accepted_internal_frames: &HashSet<String>,
) -> Result<ParsedSession, String> {
    if engine == "agy" {
        return super::agy::parse_agy_session_for_export(path, accepted_internal_frames);
    }
    if engine == "opencode" {
        return parse_opencode_session_strict(path, accepted_internal_frames);
    }
    let _guard = (engine == "codex")
        .then(|| super::codex_image_budget::read_guard(path))
        .transpose()?;
    let file = std::fs::File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let source = path.display().to_string();
    let label = export_engine_label(engine);
    let inspect_error = |e| format!("incomplete {label} transcript {source}: inspect source: {e}");
    let before = file.metadata().map_err(inspect_error)?;
    let mut raw = (&file).take(before.len());
    let parsed = parse_export_stream(
        engine,
        Some(path),
        &mut raw,
        session_id,
        accepted_internal_frames,
    );
    // A parse error can stop early even on a stable file. Preserve that line
    // error unless the source itself changed while we were reading it.
    let unchanged = match export_source_unchanged(&file, &before, path) {
        Ok(same) => same,
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(inspect_error(e)),
    };
    if !unchanged || (parsed.is_ok() && raw.limit() != 0) {
        return Err(format!(
            "incomplete {label} transcript {source}: source changed during read; retry export"
        ));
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
        Ok(before.dev() == current.dev()
            && before.ino() == current.ino()
            && before.ctime() == current.ctime()
            && before.ctime_nsec() == current.ctime_nsec())
    }
    #[cfg(windows)]
    {
        use super::edit::windows_file_identity;
        use std::os::windows::fs::OpenOptionsExt;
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
    parse_session_bytes_for_export_with_session(engine, bytes, None, accepted_internal_frames)
}

pub(super) fn parse_session_bytes_for_export_with_session(
    engine: &str,
    bytes: &[u8],
    session_id: Option<&str>,
    accepted_internal_frames: &HashSet<String>,
) -> Result<ParsedSession, String> {
    if matches!(engine, "agy" | "opencode") {
        return Err(format!("{engine} export requires a local session path"));
    }
    parse_export_stream(engine, None, bytes, session_id, accepted_internal_frames)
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
    session_id: Option<&str>,
    accepted_internal_frames: &HashSet<String>,
) -> Result<ParsedSession, String> {
    let label = export_engine_label(engine);
    let source = path.map_or_else(|| "remote".to_string(), |path| path.display().to_string());
    let reader = line_reader(engine, path, raw).map_err(|e| format!("zstd {source}: {e}"))?;
    let extract = extractor_for(engine, ImageMode::CountOnly);
    let mut rows = Vec::new();
    let mut emit = |value: &Value| -> Result<(), String> {
        for row in export::extract_export_rows(engine, value, &extract)? {
            if let Some(row) = export::normalize_export_row(row, accepted_internal_frames) {
                rows.push(row);
            }
        }
        Ok(())
    };
    for (line, text) in reader.lines().enumerate() {
        let text = text.map_err(|error| {
            format!(
                "incomplete {label} transcript {source} line {}: {error}",
                line + 1
            )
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
            format!(
                "incomplete {label} transcript {source} line {}: {error}",
                line + 1
            )
        })?;
        validate_export_session_identity(engine, session_id, &value).map_err(|error| {
            format!(
                "incomplete {label} transcript {source} line {}: {error}",
                line + 1
            )
        })?;
        export::validate_record(engine, &value)
            .and_then(|()| emit(&value))
            .map_err(|error| {
                format!(
                    "incomplete {label} transcript {source} line {}: {error}",
                    line + 1
                )
            })?;
    }
    // Flush any deferred extractor state (e.g. Codex's pending assistant row).
    emit(&Value::Null)?;
    Ok(fold_rows(rows))
}

fn validate_export_session_identity(
    engine: &str,
    session_id: Option<&str>,
    value: &Value,
) -> Result<(), String> {
    let Some(expected) = session_id.filter(|id| !id.trim().is_empty()) else {
        return Ok(());
    };
    let id = match (engine, type_str(value)) {
        ("codex", "session_meta") => {
            // Older Codex records did not persist a session id.
            let Some(id) = value["payload"].get("id") else { return Ok(()) };
            id
        }
        ("pi" | "omp" | "dsh", "session") => &value["id"],
        _ => return export::validate_owner(engine, expected, value),
    };
    let Some(actual) = id.as_str().map(str::trim).filter(|id| !id.is_empty()) else {
        return Err("export_source_mismatch".into());
    };
    (actual == expected.trim())
        .then_some(())
        .ok_or_else(|| "export_source_mismatch".into())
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
    let _guard = (engine == "codex")
        .then(|| super::codex_image_budget::read_guard(path))
        .transpose()?;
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
    walk_lines(reader, &observing, accepted_internal_frames, |_, row| {
        acc.accept(row)
    })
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

fn line_reader<'a>(
    engine: &str,
    path: Option<&Path>,
    raw: impl Read + 'a,
) -> io::Result<Box<dyn BufRead + 'a>> {
    if engine == "dsh"
        || (engine == "codex" && path.is_some_and(crate::engine::codex_usage::compressed_rollout))
    {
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
    // Preserve tool receipts for the configurable export without loading pixels.
    CountOnly,
    SkipDataUrls,
}

type LineExtractor<'a> = Box<dyn Fn(&Value) -> LineRows + 'a>;

fn extractor_for(engine: &str, images: ImageMode) -> LineExtractor<'_> {
    match engine {
        "dsh" => Box::new(extract_dsh_line),
        "codex" => codex_import::extractor(images),
        "claude" => claude::extractor(images),
        "codebuddy" => Box::new(move |value| extract_codebuddy_line(value, images)),
        "kimi" => Box::new(extract_kimi_line),
        "grok" => Box::new(extract_grok_line),
        "pi" | "omp" => Box::new(move |value| extract_pi_family_line(engine, value, images)),
        "qoder" | "qoder-cn" => Box::new(move |value| extract_qoder_line(value, images)),
        "minimax" => Box::new(extract_minimax_line),
        _ => Box::new(|_| Vec::new()),
    }
}

/// Shared role tag for compaction summaries. The timeline draws it as one grey
/// line ("Conversation compacted") instead of the user bubble it used to render
/// as; the frontend mirrors this constant in `internal-rows.ts`, so the two
/// strings must stay identical. Claude Code tags the row in the transcript
/// itself (`isCompactSummary`); Codex writes the summary as an ordinary
/// assistant turn and `codex_import::Compaction` folds it onto its `compacted`.
const COMPACT_SUMMARY_ROLE: &str = "__compact_summary__";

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

/// Line-loop skeleton shared by the full parse and the scan summary: decode
/// one NDJSON line, extract rows, normalize, hand each to `consume`.
/// Returns `true` when an incomplete/truncated Codex `response_item` line was
/// skipped. Browsing may ignore the signal; export callers must fail closed.
///
/// `line` 是该行在文件里的行号（0 起），随每条 row 一起交给 `consume`：会话
/// 分叉要按"锚点轮结束在第几行"复制前缀，行号只有在这一层拿得到（row 一旦
/// 折进 `Message` 就与源码位置脱钩了）。
fn walk_lines(
    mut reader: impl BufRead,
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
    // Reuse the line buffer without holding onto an oversized image record.
    let mut bytes = Vec::new();
    for line in 0.. {
        bytes.clear();
        if bytes.capacity() > 1024 * 1024 {
            bytes = Vec::new();
        }
        if reader.read_until(b'\n', &mut bytes)? == 0 {
            break;
        }
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };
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
            .err()
            .expect("a changing source must not produce a snapshot");
        assert_eq!(
            error,
            format!(
                "incomplete Codex transcript {}: source changed during read; retry export",
                path.display()
            )
        );
    }

    #[test]
    fn codex_export_snapshot_rejects_truncation_at_a_complete_8192_byte_record() {
        let first = format!("{CODEX_USER_RECORD:<8191}\n");
        assert_eq!(first.len(), 8192);
        let input = format!("{first}{CODEX_COMPLETE_ASSISTANT_RECORD}\n");
        assert_export_detects_change("truncated.jsonl", input.as_bytes(), |path| {
            std::fs::OpenOptions::new()
                .write(true)
                .open(path)
                .unwrap()
                .set_len(8192)
                .unwrap();
        });
    }

    #[test]
    fn codex_export_snapshot_rejects_replacement_even_with_same_extent_and_mtime() {
        assert_export_detects_change("replaced.jsonl", CODEX_USER_RECORD.as_bytes(), |path| {
            let modified = std::fs::metadata(path).unwrap().modified().unwrap();
            let replacement = path.with_extension("new");
            std::fs::write(&replacement, CODEX_USER_RECORD.replace("hello", "other")).unwrap();
            std::fs::OpenOptions::new()
                .write(true)
                .open(&replacement)
                .unwrap()
                .set_modified(modified)
                .unwrap();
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
        let mut frames =
            zstd::stream::encode_all(format!("{CODEX_USER_RECORD}\n").as_bytes(), 1).unwrap();
        let first_len = frames.len() as u64;
        frames.extend(
            zstd::stream::encode_all(CODEX_COMPLETE_ASSISTANT_RECORD.as_bytes(), 1).unwrap(),
        );
        let scratch = crate::plugins::test_support::Scratch::new();
        let path = scratch.path("stable.jsonl.zst");
        std::fs::write(&path, &frames).unwrap();
        let parsed = parse_session_file_for_export("codex", &path, &HashSet::new()).unwrap();
        assert_eq!(parsed.messages.len(), 2);
        assert_eq!(parsed.messages[1].text, "complete");
        assert_export_detects_change("short.jsonl.zst", &frames, move |path| {
            std::fs::OpenOptions::new()
                .write(true)
                .open(path)
                .unwrap()
                .set_len(first_len)
                .unwrap();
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
    )
    .is_err()
    {
        // An unreadable transcript cannot establish a safe fork boundary.
        return Vec::new();
    }
    // 末尾哨兵：锚点轮是最后一轮时，切点取它（= 整份文件），分支仍**包含**该轮。
    lines.push(usize::MAX);
    lines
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

/// One extracted row from a native session line.
#[derive(Default)]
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
    agent_badge: Option<AgentBadge>,
    image_count: Option<u32>,
}

impl LineRow {
    fn has_content(&self) -> bool {
        user_row_is_visible(
            &self.text,
            self.images_omitted || self.image_count.unwrap_or(0) > 0 || !self.images.is_empty(),
        )
    }

    /// A plain row without usage/model metadata.
    fn new(role: &str, text: String, ts: Option<String>) -> Self {
        Self {
            role: role.to_string(),
            text,
            ts,
            ..Self::default()
        }
    }

    /// These transcript formats derive path and todos from the raw arguments.
    /// Codex and CodeBuddy instead inspect the decoded object in their adapters.
    fn tool(name: String, input: Option<&Value>, id: Option<&str>, ts: Option<String>) -> Self {
        Self {
            path: input.and_then(crate::engine::tool_path_arg),
            args: input.and_then(crate::engine::parse_tool_args_value),
            todos: input.and_then(crate::engine::parse_todo_args),
            tool_call_id: id.map(str::to_owned),
            ..Self::new("tool", name, ts)
        }
    }
}

type LineRows = Vec<LineRow>;

/// Grok tool messages and Kimi result parts both name a specific call.
/// An anonymous receipt must never resolve an unrelated pending tool.
fn identified_tool_result(value: &Value, ts: Option<String>) -> LineRows {
    let Some(id) = crate::engine::tool_call_identity(value["tool_call_id"].as_str()) else {
        return Vec::new();
    };
    let Some(content) = value.get("content").filter(|v| !v.is_null()) else {
        return Vec::new();
    };
    vec![LineRow {
        tool_call_id: Some(id),
        result: Some(content.clone()),
        ..LineRow::new("__tool_result__", String::new(), ts)
    }]
}

#[cfg(test)]
fn extract_line_messages(engine: &str, value: &Value, images: ImageMode) -> LineRows {
    extractor_for(engine, images)(value)
}

/// Flush buffered assistant text ahead of a toolCall/thinking part so the
/// timeline keeps calls where they actually happened.
fn flush_text(out: &mut LineRows, text: &mut String, ts: &Option<String>, role: &str) {
    if !text.trim().is_empty() {
        out.push(LineRow::new(role, std::mem::take(text), ts.clone()));
    }
}

#[cfg(test)]
mod tests;
