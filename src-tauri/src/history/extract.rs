use super::{content_text, Message};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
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

/// Source reports can precede or follow the visible reply. Keep each step
/// until the request ends so an updated Codex reading can replace its own
/// counters and cache evidence without moving it past a later response.
#[derive(Default)]
struct TurnUsage {
    steps: Vec<Option<Value>>,
    responses: HashMap<String, usize>,
    incomplete: bool,
    occupancy: Option<Value>,
    window: Option<Value>,
    keep_request_occupancy: bool,
}

impl TurnUsage {
    fn source_step(&mut self, id: Option<String>, usage: Option<Value>) {
        let next = self.steps.len();
        let index = id.map_or(next, |id| *self.responses.entry(id).or_insert(next));
        self.update_step(index, usage);
    }

    fn codex_reading(&mut self, key: CodexUsageKey, usage: Option<Value>) {
        match key {
            CodexUsageKey::Response(id) => self.source_step(Some(id), usage),
            CodexUsageKey::NamedSnapshot(id) => {
                // The same cumulative baseline can acquire an ID later.
                // Never coalesce two explicitly distinct response IDs.
                if self.steps.len() > self.responses.len() {
                    let latest = self.steps.len() - 1;
                    if !self.responses.values().any(|index| *index == latest) {
                        self.responses.entry(id.clone()).or_insert(latest);
                    }
                }
                self.source_step(Some(id), usage);
            }
            CodexUsageKey::NewStep => self.source_step(None, usage),
            CodexUsageKey::Snapshot | CodexUsageKey::Ambiguous => {
                self.incomplete |= key == CodexUsageKey::Ambiguous;
                self.update_step(self.steps.len().saturating_sub(1), usage);
            }
        }
    }

    fn update_step(&mut self, index: usize, usage: Option<Value>) {
        if index + 1 >= self.steps.len() && usage.is_some() {
            self.occupancy = None;
            if usage.as_ref().and_then(valid_context_window).is_some() {
                self.window = None;
            }
        }
        if index == self.steps.len() {
            self.steps.push(usage);
        } else if let Some(mut reading) = usage {
            let previous = &mut self.steps[index];
            if let Some(previous) = previous {
                merge_reading(previous, &mut reading);
            }
            *previous = Some(reading);
        }
    }

    fn finish(&mut self, messages: &mut [Message], target: Option<usize>, request: Option<usize>) {
        let mut turn = std::mem::take(self);
        let Some(index) = target.or(request) else {
            return;
        };
        if target.is_none() {
            if turn.keep_request_occupancy && turn.occupancy.is_none() {
                turn.occupancy = latest_occupancy(None, turn.steps.iter().rev().flatten().next());
            }
            turn.steps.clear();
        }
        let mut incomplete = turn.incomplete;
        let mut aggregate = None;
        for step in turn.steps {
            let Some(step) = step else {
                incomplete = true;
                continue;
            };
            incomplete |= !step["input_tokens"].is_u64()
                || !(step["cache_read_input_tokens"].is_u64()
                    || step["cached_input_tokens"].is_u64());
            if let (Some(input), Some(cached)) = (
                step["input_tokens"].as_u64(),
                step["cached_input_tokens"].as_u64(),
            ) {
                incomplete |=
                    cached + step["cache_write_input_tokens"].as_u64().unwrap_or(0) > input;
            }
            aggregate = combine_turn_usage(aggregate, Some(step));
        }
        if let Some(mut usage) = aggregate {
            if let Some(object) = usage.as_object_mut() {
                object.retain(|_, value| !value.is_number() || usage_counter(value).is_some());
            }
            // Keep the actual last step intact for the context meter. Only
            // the whole-turn percentage requires evidence from every step.
            if let Some(object) = usage.as_object_mut().filter(|_| incomplete) {
                // OpenCode reads are outside fresh input. Keep their known
                // contribution to the prompt even when the rate is unknown.
                if let Some(read) = object.remove("cache_read_input_tokens").and_then(|v| v.as_u64()) {
                    let fresh = object.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                    object.insert("input_tokens".into(), Value::from(fresh.saturating_add(read)));
                }
                object.remove("cached_input_tokens");
            }
            messages[index].usage = Some(usage);
        }
        // A request may have only a post-compaction snapshot. Keep this
        // evidence off the billed counters, including when no reply exists.
        if turn.occupancy.is_some() || turn.window.is_some() {
            let usage = messages[index]
                .usage
                .get_or_insert_with(|| serde_json::json!({}));
            if let Some(occupancy) = turn.occupancy {
                usage["context_usage"] = occupancy;
            }
            if let Some(window) = turn.window {
                usage["model_context_window"] = window.clone();
                if usage["context_usage"].is_object() {
                    usage["context_usage"]["model_context_window"] = window;
                }
            }
        }
    }
}

const MAX_SAFE_COUNTER: u64 = 9_007_199_254_740_991;

fn usage_counter(value: &Value) -> Option<u64> {
    let n = value.as_f64()?;
    (n.fract() == 0.0 && (0.0..=MAX_SAFE_COUNTER as f64).contains(&n)).then_some(n as u64)
}

/// Revisions can report just a total. Retain previously measured fields
/// when both samples describe the same total, never across distinct steps.
fn merge_reading(previous: &Value, next: &mut Value) {
    let compatible = previous["total_tokens"]
        .as_u64()
        .zip(next["total_tokens"].as_u64())
        .is_none_or(|(old, new)| old == new);
    if let (Some(old), Some(new)) = (previous.as_object(), next.as_object_mut()) {
        for (name, value) in old {
            if compatible || name == "model_context_window" {
                new.entry(name).or_insert_with(|| value.clone());
            }
        }
    }
}

/// Claude and Pi/OMP use exclusive prompt buckets. Emit one contribution
/// for the source message, regardless of how many text/tool rows it makes.
fn append_response_usage(rows: &mut LineRows, id: Option<&str>, message: &Value) {
    let raw = &message["usage"];
    let mut usage = serde_json::json!({});
    for (name, aliases) in [
        ("input_tokens", &["input", "inputTokens"][..]),
        ("output_tokens", &["output", "outputTokens"][..]),
        (
            "cache_read_input_tokens",
            &["cacheRead", "cacheReadTokens", "cachedReadTokens", "cache_read"][..],
        ),
        (
            "cache_creation_input_tokens",
            &["cacheWrite", "cacheWriteTokens", "cachedWriteTokens", "cache_write"][..],
        ),
        ("total_tokens", &["totalTokens"][..]),
        ("reasoning_tokens", &["reasoningTokens", "reasoningOutputTokens", "reasoning_output_tokens"][..]),
    ] {
        if let Some(n) = usage_counter(&raw[name])
            .or_else(|| aliases.iter().find_map(|key| usage_counter(&raw[*key])))
        {
            usage[name] = Value::from(n);
        }
    }
    if usage["total_tokens"].is_null() {
        if let (Some(input), Some(output)) = (
            usage["input_tokens"].as_u64(),
            usage["output_tokens"].as_u64(),
        ) {
            let total = input
                + output
                + usage["cache_read_input_tokens"].as_u64().unwrap_or(0)
                + usage["cache_creation_input_tokens"].as_u64().unwrap_or(0);
            if total <= MAX_SAFE_COUNTER {
                usage["total_tokens"] = Value::from(total);
            }
        }
    }
    let billed = usage.as_object().is_some_and(|fields| !fields.is_empty());
    if !billed {
        // An independent response without counters makes the turn's
        // cache ratio unknown. A later reading for the same id repairs it.
        if !raw["context_usage"].is_object() && valid_context_window(raw).is_none() {
            if let Some(row) = rows.iter_mut().rev().find(|row| {
                row.role == "tool" || (row.role == "assistant" && fold::visible_reply(&row.text))
            }) {
                row.missing_response_usage = true;
                row.response_id = id.filter(|id| !id.trim().is_empty()).map(str::to_owned);
            }
        }
        if let Some(context) = raw.get("context_usage").filter(|value| value.is_object()) {
            rows.push(LineRow {
                occupancy_only: true,
                usage: Some(context.clone()),
                ..LineRow::new("__usage__", String::new(), None)
            });
        }
        if let Some(window) = valid_context_window(raw) {
            rows.push(LineRow {
                usage: Some(serde_json::json!({"model_context_window":window})),
                ..LineRow::new("__window__", String::new(), None)
            });
        }
        return;
    }
    if let Some(window) = valid_context_window(raw) {
        usage["model_context_window"] = window;
    }
    if raw["context_usage"].is_object() {
        usage["context_usage"] = raw["context_usage"].clone();
    }
    rows.push(LineRow {
        response_id: id.filter(|id| !id.trim().is_empty()).map(str::to_owned),
        usage: Some(usage),
        ..LineRow::new("__response_step__", String::new(), None)
    });
}

const USAGE_METADATA_KEYS: [&str; 2] = ["context_usage", "model_context_window"];

/// Combine counters from separate source steps in one user turn. Only additive
/// token counts are summed; the context window and latest occupancy snapshot
/// are metadata and must never be summed.
fn add_historical_usage(previous: Option<Value>, next: Option<Value>) -> Option<Value> {
    let (previous, next) = match (previous, next) {
        (Some(previous), Some(next)) => (previous, next),
        (previous, next) => return previous.or(next),
    };
    let (Some(mut previous), Some(next)) = (previous.as_object().cloned(), next.as_object()) else {
        return Some(next.clone());
    };
    for (key, value) in next {
        if USAGE_METADATA_KEYS.contains(&key.as_str()) {
            continue;
        }
        let Some(count) = value.as_i64() else {
            previous.insert(key.clone(), value.clone());
            continue;
        };
        match previous.get(key).and_then(Value::as_i64) {
            Some(total) => {
                previous.insert(key.clone(), Value::from(total.saturating_add(count)));
            }
            None => {
                previous.insert(key.clone(), value.clone());
            }
        }
    }
    Some(Value::Object(previous))
}

/// Combine one step with the whole-turn aggregate. The top-level counters stay
/// additive for the message row, while `context_usage` keeps the latest valid
/// single-step snapshot for the context meter. The window is retained from the
/// latest report that actually supplied one.
fn combine_turn_usage(previous: Option<Value>, next: Option<Value>) -> Option<Value> {
    let occupancy = latest_occupancy(previous.as_ref(), next.as_ref());
    let window = next
        .as_ref()
        .and_then(valid_context_window)
        .or_else(|| occupancy.as_ref().and_then(valid_context_window))
        .or_else(|| previous.as_ref().and_then(valid_context_window));
    let mut combined = add_historical_usage(previous, next);
    let Some(object) = combined.as_mut().and_then(Value::as_object_mut) else {
        return combined;
    };
    if let Some(window) = window {
        object.insert("model_context_window".to_string(), window);
    }
    if let Some(occupancy) = occupancy {
        object.insert("context_usage".to_string(), occupancy);
    }
    combined
}

/// Latest non-empty single-step snapshot, ignoring an aggregate that already
/// carries its own nested occupancy.
fn latest_occupancy(previous: Option<&Value>, next: Option<&Value>) -> Option<Value> {
    next.filter(|value| value.is_object())
        .map(|value| {
            value
                .get("context_usage")
                .filter(|nested| nested.is_object())
                .unwrap_or(value)
                .clone()
        })
        .or_else(|| {
            previous.filter(|value| value.is_object()).map(|value| {
                value
                    .get("context_usage")
                    .filter(|nested| nested.is_object())
                    .unwrap_or(value)
                    .clone()
            })
        })
}

pub(super) fn valid_context_window(value: &Value) -> Option<Value> {
    let window = value.get("model_context_window")?;
    if let Some(number) = usage_counter(window) {
        return (number > 0).then(|| Value::from(number));
    }
    let text = window.as_str()?.trim();
    let digits = text.strip_suffix(['k', 'K']).or_else(|| text.strip_suffix(['m', 'M']));
    let (number, multiplier) = match digits {
        Some(number) => (number.trim().parse::<i64>().ok()?, text.ends_with(['k', 'K']).then_some(1000).unwrap_or(1_000_000)),
        None => (text.parse::<i64>().ok()?, 1),
    };
    let capacity = number.checked_mul(multiplier)?;
    (1..=MAX_SAFE_COUNTER as i64)
        .contains(&capacity)
        .then(|| Value::from(capacity))
}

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
#[cfg(test)]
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
        "pi" | "omp" => pi::extractor(engine, images),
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
#[derive(Clone, Debug, PartialEq, Eq)]
enum CodexUsageKey {
    Response(String),
    NamedSnapshot(String),
    NewStep,
    Snapshot,
    Ambiguous,
}

#[derive(Default)]
struct LineRow {
    role: String,
    /// Assigned before normalization can hide a prompt or split a response.
    request_scope: usize,
    response_id: Option<String>,
    missing_response_usage: bool,
    codex_usage_key: Option<CodexUsageKey>,
    occupancy_only: bool,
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
            codex_usage_key: None,
            occupancy_only: false,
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

#[cfg(test)]
mod tests;
