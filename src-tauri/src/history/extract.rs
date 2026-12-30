use super::{content_text, Message};
use serde_json::Value;
use std::collections::HashSet;
use std::io::BufRead;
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
pub(crate) use images::embedded_image_paths;
use images::{image_field, RowImages};
use kimi::extract_kimi_line;
use minimax::extract_minimax_line;
use normalize::normalize_extracted_row;
pub use normalize::{internal_frame_hash, recordable_internal_frame_hash};
pub(super) use normalize::{strip_internal_prompt_tail, strip_recorded_internal_frames};
pub(super) use opencode::export_opencode_session;
use opencode::{parse_opencode_session, scan_opencode_summary};
use pi::extract_pi_family_line;
use qoder::extract_qoder_line;
use summary::ScanAcc;
use opencode::opencode_rows;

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
        return Ok(parse_opencode_session(path, accepted_internal_frames));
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
        return Ok(scan_opencode_summary(path, accepted_internal_frames));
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
    if engine == "dsh"
        || (engine == "codex" && crate::engine::codex_usage::compressed_rollout(path))
    {
        let decoder = zstd::stream::read::Decoder::new(file)
            .map_err(|e| format!("zstd {}: {e}", path.display()))?;
        Ok(Box::new(std::io::BufReader::new(decoder)))
    } else {
        Ok(Box::new(std::io::BufReader::new(file)))
    }
}

/// Image payloads: the reader renders them, the scanner must not build them.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum ImageMode {
    Collect,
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
///
/// `line` 是该行在文件里的行号（0 起），随每条 row 一起交给 `consume`：会话
/// 分叉要按"锚点轮结束在第几行"复制前缀，行号只有在这一层拿得到（row 一旦
/// 折进 `Message` 就与源码位置脱钩了）。
fn walk_lines(
    mut reader: impl BufRead,
    extract: &LineExtractor<'_>,
    accepted_internal_frames: &HashSet<String>,
    mut consume: impl FnMut(usize, LineRow),
) -> std::io::Result<()> {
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
            continue;
        };
        emit(line, &value);
    }
    // A null value cannot be a typed transcript record. At EOF it flushes
    // the Codex extractor's one pending assistant message, including when
    // reading a still-open rollout. Fork anchors are never deferred.
    emit(usize::MAX, &Value::Null);
    Ok(())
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
}

impl LineRow {
    fn has_content(&self) -> bool {
        user_row_is_visible(&self.text, self.images_omitted || !self.images.is_empty())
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

pub(crate) struct TranscriptTurn {
    pub timestamp: Option<String>,
    pub prompt_hash: String,
    pub observed: bool,
    /// Ordered native turn and tool identities. A rewritten transcript may
    /// preserve the prompt and timestamp while replacing its tool history.
    pub evidence: Option<String>,
}

/// Use the visible user rows that the history reader serves. A live tool call
/// ID (or Codex's native turn ID) can attest which of those rows produced it.
pub(crate) fn transcript_turns(
    engine: &str,
    path: &Path,
    accepted_frames: &HashSet<String>,
    codex_turn_id: Option<&str>,
    tool_call_ids: &HashSet<String>,
) -> Result<Vec<TranscriptTurn>, String> {
    use crate::engine::fork::text_sha256_hex;
    let native_id = std::cell::RefCell::new(None::<String>);
    let mut turns = Vec::<TranscriptTurn>::new();
    let mut accept = |row: LineRow| {
        if row.role == "user" && row.has_content() {
            turns.push(TranscriptTurn {
                timestamp: row.ts,
                prompt_hash: text_sha256_hex(&row.text),
                observed: codex_turn_id.is_some() && native_id.borrow().as_deref() == codex_turn_id,
                evidence: native_id.borrow().as_ref().map(|id| text_sha256_hex(&format!("turn:{id}"))),
            });
        } else if row.role == "tool" {
            let Some(turn) = turns.last_mut() else { return };
            let Some(id) = row.tool_call_id.as_deref().map(str::trim).filter(|id| !id.is_empty()) else { return };
            // Never let an incidental call id override a different Codex turn.
            turn.observed |= codex_turn_id.is_none() && tool_call_ids.contains(id);
            let previous = turn.evidence.as_deref().unwrap_or_default();
            turn.evidence = Some(text_sha256_hex(&format!("{previous}call:{id}")));
        }
    };
    if engine == "opencode" {
        opencode_rows(path, opencode::OpenCodeReadMode::PARSE, accepted_frames)?
            .into_iter().for_each(accept);
    } else {
        let _guard = (engine == "codex")
            .then(|| super::codex_image_budget::read_guard(path))
            .transpose()?;
        let reader = open_line_reader(engine, path)?;
        let extract = extractor_for(engine, text_only_mode(engine));
        let observe: LineExtractor<'_> = Box::new(|record| {
            if engine == "codex" && record["type"] == "event_msg" {
                let event = &record["payload"];
                match event["type"].as_str() {
                    Some("task_started" | "turn_started") => {
                        native_id.replace(event["turn_id"].as_str().map(str::to_owned));
                    }
                    Some("task_complete" | "turn_complete" | "turn_aborted") => {
                        native_id.replace(None);
                    }
                    _ => {}
                }
            }
            extract(record)
        });
        walk_lines(reader, &observe, accepted_frames, |_, row| accept(row))
            .map_err(|e| format!("read {}: {e}", path.display()))?;
    }
    Ok(turns)
}

#[cfg(test)]
mod tests;
