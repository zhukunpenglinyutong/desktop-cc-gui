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

use base64::Engine as _;
use serde_json::Value;
use sha2::{Digest, Sha256};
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
    /// Count images even in shared lines so global newest-image positions stay stable.
    active_offsets: HashMap<u64, usize>,
    shared_end: u64,
    sizes: Vec<usize>,
}

struct ReplayLine {
    segment: usize,
    offset: u64,
    user_turn: bool,
    compaction: bool,
    image_sizes: Vec<usize>,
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

fn read_line_classified<R: BufRead>(
    reader: &mut R,
    remaining: u64,
) -> std::io::Result<Option<ClassifiedLine>> {
    let mut small = Vec::new();
    let mut consumed = 0u64;
    let mut large = false;
    while consumed < remaining {
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            break;
        }
        let available = buf.len().min((remaining - consumed) as usize);
        let slice = &buf[..available];
        if let Some(newline) = slice.iter().position(|&byte| byte == b'\n') {
            let take = newline + 1;
            if !large {
                if small.len().saturating_add(take) <= LARGE_LINE_THRESHOLD {
                    small.extend_from_slice(&slice[..take]);
                    reader.consume(take);
                    return Ok(Some(ClassifiedLine::Small(small)));
                }
            }
            let body_len = consumed.saturating_add(newline as u64);
            reader.consume(take);
            return Ok(Some(ClassifiedLine::Large {
                body_len,
                total_len: consumed.saturating_add(take as u64),
            }));
        }
        let take = slice.len();
        if !large {
            if small.len().saturating_add(take) <= LARGE_LINE_THRESHOLD {
                small.extend_from_slice(slice);
            } else {
                large = true;
                small = Vec::new();
            }
        }
        reader.consume(take);
        consumed = consumed.saturating_add(take as u64);
    }
    if consumed == 0 {
        return Ok(None);
    }
    Ok(Some(if large {
        ClassifiedLine::Large {
            body_len: consumed,
            total_len: consumed,
        }
    } else {
        ClassifiedLine::Small(small)
    }))
}

struct ByteCursor<R: Read> {
    reader: R,
    buffer: [u8; STREAM_CHUNK_BYTES],
    start: usize,
    end: usize,
    position: u64,
}

impl<R: Read> ByteCursor<R> {
    fn new(reader: R) -> Self {
        Self {
            reader,
            buffer: [0; STREAM_CHUNK_BYTES],
            start: 0,
            end: 0,
            position: 0,
        }
    }

    fn position(&self) -> u64 {
        self.position
    }

    fn fill(&mut self) -> Result<bool, String> {
        if self.start < self.end {
            return Ok(true);
        }
        self.start = 0;
        self.end = self
            .reader
            .read(&mut self.buffer)
            .map_err(|error| format!("read Codex rollout stream: {error}"))?;
        Ok(self.end > 0)
    }

    fn peek(&mut self) -> Result<Option<u8>, String> {
        Ok(self.fill()?.then(|| self.buffer[self.start]))
    }

    fn bump(&mut self) -> Result<Option<u8>, String> {
        if !self.fill()? {
            return Ok(None);
        }
        let byte = self.buffer[self.start];
        self.start += 1;
        self.position += 1;
        Ok(Some(byte))
    }
}

struct StreamString {
    len: usize,
    prefix: [u8; STRING_PREFIX_CAP],
    prefix_len: usize,
    small: Option<Vec<u8>>,
}

impl StreamString {
    fn new() -> Self {
        Self {
            len: 0,
            prefix: [0; STRING_PREFIX_CAP],
            prefix_len: 0,
            small: Some(Vec::new()),
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        self.len = self.len.saturating_add(bytes.len());
        let prefix_take = bytes.len().min(STRING_PREFIX_CAP - self.prefix_len);
        if prefix_take > 0 {
            self.prefix[self.prefix_len..self.prefix_len + prefix_take]
                .copy_from_slice(&bytes[..prefix_take]);
            self.prefix_len += prefix_take;
        }
        if let Some(small) = self.small.as_mut() {
            if small.len().saturating_add(bytes.len()) <= SMALL_STRING_CAP {
                small.extend_from_slice(bytes);
            } else {
                self.small = None;
            }
        }
    }
}

enum LineToken {
    ObjectStart,
    ObjectEnd,
    ArrayStart,
    ArrayEnd,
    Colon,
    Comma,
    String {
        start: u64,
        end: u64,
        chars: usize,
        prefix: [u8; STRING_PREFIX_CAP],
        prefix_len: usize,
        small: Option<String>,
    },
    Number(Option<u64>),
    Other,
}

struct LineLexer<R: Read> {
    cursor: ByteCursor<R>,
    base: u64,
}

impl<R: Read> LineLexer<R> {
    fn new(reader: R, base: u64) -> Self {
        Self {
            cursor: ByteCursor::new(reader),
            base,
        }
    }

    fn read_hex4(&mut self) -> Result<u16, String> {
        let mut value = 0u16;
        for _ in 0..4 {
            let byte = self
                .cursor
                .bump()?
                .ok_or_else(|| "truncated unicode escape".to_string())?;
            let digit = match byte {
                b'0'..=b'9' => (byte - b'0') as u16,
                b'a'..=b'f' => (byte - b'a' + 10) as u16,
                b'A'..=b'F' => (byte - b'A' + 10) as u16,
                _ => return Err("invalid unicode escape".to_string()),
            };
            value = (value << 4) | digit;
        }
        Ok(value)
    }

    fn next_token(&mut self) -> Result<Option<LineToken>, String> {
        loop {
            let Some(byte) = self.cursor.peek()? else {
                return Ok(None);
            };
            if matches!(byte, b' ' | b'\t' | b'\r' | b'\n') {
                self.cursor.bump()?;
                continue;
            }
            break;
        }
        let Some(byte) = self.cursor.peek()? else {
            return Ok(None);
        };
        match byte {
            b'{' => {
                self.cursor.bump()?;
                Ok(Some(LineToken::ObjectStart))
            }
            b'}' => {
                self.cursor.bump()?;
                Ok(Some(LineToken::ObjectEnd))
            }
            b'[' => {
                self.cursor.bump()?;
                Ok(Some(LineToken::ArrayStart))
            }
            b']' => {
                self.cursor.bump()?;
                Ok(Some(LineToken::ArrayEnd))
            }
            b':' => {
                self.cursor.bump()?;
                Ok(Some(LineToken::Colon))
            }
            b',' => {
                self.cursor.bump()?;
                Ok(Some(LineToken::Comma))
            }
            b'"' => self.next_string(),
            b'-' | b'0'..=b'9' => self.next_number(),
            b't' | b'f' | b'n' => self.next_literal(),
            _ => Err(format!("unexpected JSON byte {byte:#x}")),
        }
    }

    fn next_string(&mut self) -> Result<Option<LineToken>, String> {
        let relative_start = self.cursor.position();
        self.cursor.bump()?;
        let mut collected = StreamString::new();
        loop {
            let Some(byte) = self.cursor.bump()? else {
                return Err("unterminated JSON string".to_string());
            };
            match byte {
                b'"' => break,
                b'\\' => {
                    let escape = self
                        .cursor
                        .bump()?
                        .ok_or_else(|| "truncated JSON escape".to_string())?;
                    match escape {
                        b'"' => collected.push(b"\""),
                        b'\\' => collected.push(b"\\"),
                        b'/' => collected.push(b"/"),
                        b'b' => collected.push(&[0x08]),
                        b'f' => collected.push(&[0x0c]),
                        b'n' => collected.push(b"\n"),
                        b'r' => collected.push(b"\r"),
                        b't' => collected.push(b"\t"),
                        b'u' => {
                            let first = self.read_hex4()?;
                            let scalar = if (0xd800..=0xdbff).contains(&first) {
                                let slash = self
                                    .cursor
                                    .bump()?
                                    .ok_or_else(|| "truncated surrogate pair".to_string())?;
                                let kind = self
                                    .cursor
                                    .bump()?
                                    .ok_or_else(|| "truncated surrogate pair".to_string())?;
                                if slash != b'\\' || kind != b'u' {
                                    return Err("invalid surrogate pair".to_string());
                                }
                                let second = self.read_hex4()?;
                                if !(0xdc00..=0xdfff).contains(&second) {
                                    return Err("invalid low surrogate".to_string());
                                }
                                0x10000
                                    + (((first - 0xd800) as u32) << 10)
                                    + (second - 0xdc00) as u32
                            } else if (0xdc00..=0xdfff).contains(&first) {
                                return Err("unexpected low surrogate".to_string());
                            } else {
                                first as u32
                            };
                            let ch = char::from_u32(scalar)
                                .ok_or_else(|| "invalid unicode scalar".to_string())?;
                            let mut encoded = [0u8; 4];
                            collected.push(ch.encode_utf8(&mut encoded).as_bytes());
                        }
                        _ => return Err("invalid JSON escape".to_string()),
                    }
                }
                byte if byte < 0x20 => return Err("control byte in JSON string".to_string()),
                byte => collected.push(&[byte]),
            }
        }
        let relative_end = self.cursor.position();
        Ok(Some(LineToken::String {
            start: self.base.saturating_add(relative_start),
            end: self.base.saturating_add(relative_end),
            chars: collected.len,
            prefix: collected.prefix,
            prefix_len: collected.prefix_len,
            small: collected
                .small
                .and_then(|bytes| String::from_utf8(bytes).ok()),
        }))
    }

    fn next_number(&mut self) -> Result<Option<LineToken>, String> {
        let mut digits = [0u8; 32];
        let mut len = 0usize;
        let mut negative = false;
        let mut integral = true;
        while let Some(byte) = self.cursor.peek()? {
            let part = byte.is_ascii_digit() || matches!(byte, b'-' | b'+' | b'.' | b'e' | b'E');
            if !part {
                break;
            }
            self.cursor.bump()?;
            if byte == b'-' && len == 0 {
                negative = true;
                continue;
            }
            if !byte.is_ascii_digit() {
                integral = false;
            }
            if len < digits.len() {
                digits[len] = byte;
                len += 1;
            } else {
                integral = false;
            }
        }
        let value = (integral && !negative)
            .then(|| {
                std::str::from_utf8(&digits[..len])
                    .ok()?
                    .parse::<u64>()
                    .ok()
            })
            .flatten();
        Ok(Some(LineToken::Number(value)))
    }

    fn next_literal(&mut self) -> Result<Option<LineToken>, String> {
        let byte = self
            .cursor
            .bump()?
            .ok_or_else(|| "truncated JSON literal".to_string())?;
        let rest: &[u8] = match byte {
            b't' => b"rue",
            b'f' => b"alse",
            b'n' => b"ull",
            _ => return Err("invalid JSON literal".to_string()),
        };
        for expected in rest {
            if self.cursor.bump()? != Some(*expected) {
                return Err("invalid JSON literal".to_string());
            }
        }
        Ok(Some(LineToken::Other))
    }
}

struct ObjectFrame {
    is_root: bool,
    is_payload: bool,
    is_content_item: bool,
    type_value: Option<String>,
    image_url: Option<ImageSpan>,
    expecting_key: bool,
    pending_key: Option<String>,
}

impl ObjectFrame {
    fn new(is_root: bool, is_payload: bool, is_content_item: bool) -> Self {
        Self {
            is_root,
            is_payload,
            is_content_item,
            type_value: None,
            image_url: None,
            expecting_key: true,
            pending_key: None,
        }
    }
}

enum Frame {
    Object(ObjectFrame),
    Array { is_payload_content: bool },
}

#[derive(Default)]
struct StreamLineParser {
    frames: Vec<Frame>,
    root_type: Option<String>,
    payload_type: Option<String>,
    payload_role: Option<String>,
    payload_num_turns: Option<usize>,
    contextual_content: bool,
    info: StreamedLineInfo,
}

impl StreamLineParser {
    fn fail(message: &str) -> String {
        message.to_string()
    }

    fn take_pending_key(&mut self) -> (bool, bool, bool, Option<String>) {
        match self.frames.last_mut() {
            Some(Frame::Object(frame)) if !frame.expecting_key => {
                let key = frame.pending_key.take();
                frame.expecting_key = true;
                (frame.is_root, frame.is_payload, frame.is_content_item, key)
            }
            _ => (false, false, false, None),
        }
    }

    fn feed(&mut self, token: LineToken) -> Result<(), String> {
        match token {
            LineToken::ObjectStart => {
                let mut is_payload = false;
                if let Some(Frame::Object(parent)) = self.frames.last_mut() {
                    let key = parent.pending_key.take();
                    parent.expecting_key = true;
                    is_payload = parent.is_root && key.as_deref() == Some("payload");
                }
                let is_root = self.frames.is_empty();
                let is_content_item = matches!(
                    self.frames.last(),
                    Some(Frame::Array {
                        is_payload_content: true
                    })
                );
                self.frames.push(Frame::Object(ObjectFrame::new(
                    is_root,
                    is_payload,
                    is_content_item,
                )));
            }
            LineToken::ObjectEnd => {
                let Some(Frame::Object(frame)) = self.frames.pop() else {
                    return Err(Self::fail("mismatched JSON object end"));
                };
                if frame.type_value.as_deref() == Some("input_image") {
                    if let Some(span) = frame.image_url {
                        self.info.images.push(span);
                    }
                }
                if self.frames.is_empty() {
                    self.finish_root();
                }
            }
            LineToken::ArrayStart => {
                let mut is_payload_content = false;
                if let Some(Frame::Object(parent)) = self.frames.last_mut() {
                    let key = parent.pending_key.take();
                    parent.expecting_key = true;
                    is_payload_content = parent.is_payload && key.as_deref() == Some("content");
                }
                self.frames.push(Frame::Array { is_payload_content });
            }
            LineToken::ArrayEnd => {
                if !matches!(self.frames.pop(), Some(Frame::Array { .. })) {
                    return Err(Self::fail("mismatched JSON array end"));
                }
            }
            LineToken::Colon | LineToken::Comma => {}
            LineToken::String {
                start,
                end,
                chars,
                prefix,
                prefix_len,
                small,
            } => {
                let is_key = matches!(
                    self.frames.last(),
                    Some(Frame::Object(frame)) if frame.expecting_key
                );
                if is_key {
                    if let Some(Frame::Object(frame)) = self.frames.last_mut() {
                        frame.pending_key = small;
                        frame.expecting_key = false;
                    }
                    return Ok(());
                }
                let (_, is_payload, is_content_item, key) = self.take_pending_key();
                let key = key.unwrap_or_default();
                if let Some(Frame::Object(frame)) = self.frames.last_mut() {
                    if key == "type" {
                        frame.type_value = small.clone();
                    }
                    if key == "image_url" && prefix_len >= 5 && &prefix[..5] == b"data:" {
                        frame.image_url = Some(ImageSpan { start, end, chars });
                    }
                }
                if key == "type" {
                    if matches!(self.frames.last(), Some(Frame::Object(frame)) if frame.is_root) {
                        self.root_type = small.clone();
                    }
                    if is_payload {
                        self.payload_type = small;
                    }
                } else if key == "id" && is_payload {
                    self.info.owner = small;
                } else if key == "role" && is_payload {
                    self.payload_role = small;
                } else if is_content_item && matches!(key.as_str(), "text" | "input_text") {
                    if prefix_is_contextual(&prefix[..prefix_len]) {
                        self.contextual_content = true;
                    }
                }
            }
            LineToken::Number(value) => {
                let (_, is_payload, _, key) = self.take_pending_key();
                if is_payload && key.as_deref() == Some("num_turns") {
                    self.payload_num_turns = value.and_then(|value| usize::try_from(value).ok());
                }
            }
            LineToken::Other => {
                self.take_pending_key();
            }
        }
        Ok(())
    }

    fn finish_root(&mut self) {
        self.info.compaction = self.root_type.as_deref() == Some("compacted")
            || self.payload_type.as_deref() == Some("compacted");
        if self.root_type.as_deref() == Some("event_msg")
            && self.payload_type.as_deref() == Some("thread_rolled_back")
        {
            self.info.rollback_turns = self.payload_num_turns;
        }
        self.info.user_turn = self.root_type.as_deref() == Some("response_item")
            && self.payload_type.as_deref() == Some("message")
            && self.payload_role.as_deref() == Some("user")
            && !self.contextual_content;
    }

    fn finish(mut self) -> Result<StreamedLineInfo, String> {
        if !self.frames.is_empty() {
            return Err(Self::fail("unbalanced JSON line"));
        }
        if self.info.images.is_empty()
            && self.root_type.is_none()
            && self.payload_type.is_none()
            && self.info.owner.is_none()
        {
            return Err(Self::fail("empty JSON line"));
        }
        if self.root_type.is_some() {
            self.finish_root();
        }
        Ok(self.info)
    }
}

fn prefix_is_contextual(prefix: &[u8]) -> bool {
    let start = prefix
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(prefix.len());
    let prefix = &prefix[start..];
    CONTEXTUAL_PREFIXES.iter().any(|candidate| {
        prefix.len() >= candidate.len()
            && prefix[..candidate.len()].eq_ignore_ascii_case(candidate.as_bytes())
    })
}

fn scan_streamed_line(path: &Path, start: u64, body_len: u64) -> Result<StreamedLineInfo, String> {
    let mut file = File::open(path)
        .map_err(|error| format!("open Codex rollout {}: {error}", path.display()))?;
    file.seek(SeekFrom::Start(start))
        .map_err(|error| format!("seek Codex rollout {}: {error}", path.display()))?;
    let mut lexer = LineLexer::new(file.take(body_len), start);
    let mut parser = StreamLineParser::default();
    while let Some(token) = lexer.next_token()? {
        parser.feed(token)?;
    }
    parser.finish()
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
        let _guard = read_guard(&segment.path)?;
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
        while offset < len {
            let line_start = offset;
            let Some(classified) =
                read_line_classified(&mut reader, len - offset).map_err(|error| {
                    format!("read Codex rollout {}: {error}", segment.path.display())
                })?
            else {
                break;
            };
            match classified {
                ClassifiedLine::Small(line) => {
                    offset = offset.saturating_add(line.len() as u64);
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
                ClassifiedLine::Large {
                    body_len,
                    total_len,
                } => {
                    offset = offset.saturating_add(total_len);
                    let Ok(info) = scan_streamed_line(&segment.path, line_start, body_len) else {
                        continue;
                    };
                    if owner.is_none() {
                        owner = info.owner;
                    }
                    if info
                        .rollback_turns
                        .is_some_and(|turns| apply_turn_rollback(&mut lines, turns))
                    {
                        continue;
                    }
                    lines.push(ReplayLine {
                        segment: index,
                        offset: line_start,
                        user_turn: info.user_turn,
                        compaction: info.compaction,
                        image_sizes: info.images.iter().map(|span| span.chars).collect(),
                    });
                }
            }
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
                active_offsets: HashMap::new(),
                shared_end: 0,
                sizes: Vec::new(),
            }
        })
        .collect::<Vec<_>>();
    for line in lines.into_iter().skip(active_start) {
        if let Some(scan) = scans.get_mut(line.segment) {
            if !line.image_sizes.is_empty() {
                scan.active_offsets
                    .insert(line.offset, line.image_sizes.len());
            }
            scan.sizes.extend(line.image_sizes);
        }
    }
    Ok(scans)
}

/// A fork can point at a revert, which itself borrows another prefix. Seed
/// protection from other threads, then propagate through *all* our versions
/// (even abandoned ones). Own reverts without external readers stay writable.
fn shared_history_ends(home: &Path, owner: &str) -> Result<HashMap<String, u64>, String> {
    use crate::engine::codex_usage::{rollout_header, visit_rollouts};
    let mut parents = HashMap::new();
    let mut pending = Vec::new();
    let mut ends = HashMap::<String, u64>::new();
    visit_rollouts(home, true, |path, thread, version| {
        let header = rollout_header(&path)
            .filter(|header| header.id == thread)
            .ok_or("unverified Codex history header")?;
        if thread == owner {
            if parents.insert(version, header.history_base).is_some() {
                return Err("ambiguous Codex rollout version".into());
            }
        } else if let Some(base) = header.history_base {
            pending.push(base);
        }
        Ok(())
    })?;
    while let Some(base) = pending.pop() {
        if base.end_byte_offset == 0 {
            continue;
        }
        let end = ends.entry(base.thread_id.clone()).or_default();
        *end = (*end).max(base.end_byte_offset);
        if let Some(Some(ancestor)) = parents.remove(&base.thread_id) {
            pending.push(ancestor);
        }
    }
    Ok(ends)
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
    Some(crate::engine::codex_usage::rollout_header(path)?.id)
}

fn is_user_turn_boundary(value: &Value) -> bool {
    if value.get("type").and_then(Value::as_str) != Some("response_item")
        || value.pointer("/payload/type").and_then(Value::as_str) != Some("message")
        || value.pointer("/payload/role").and_then(Value::as_str) != Some("user")
    {
        return false;
    }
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
fn replay_segments(home: &Path, selected: &Path) -> Result<Vec<ReplaySegment>, String> {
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
            return Err("cycle in Codex history".into());
        }
        let Some((base_id, end_byte_offset)) = history_base(&current) else {
            break;
        };
        let base =
            find_rollout_by_id(home, &base_id).ok_or("missing or ambiguous Codex history base")?;
        if end_byte_offset == 0
            || end_byte_offset > base.metadata().map_err(|e| e.to_string())?.len()
        {
            return Err("invalid Codex history cutoff".into());
        }
        current = base;
        limit = Some(end_byte_offset);
    }
    chain.reverse();
    Ok(chain)
}

fn history_base(path: &Path) -> Option<(String, u64)> {
    let base = crate::engine::codex_usage::rollout_header(path)?.history_base?;
    Some((base.thread_id, base.end_byte_offset))
}

fn find_rollout_by_id(home: &Path, rollout_id: &str) -> Option<PathBuf> {
    let mut found = None;
    crate::engine::codex_usage::visit_rollouts(home, true, |path, thread, version| {
        if version == rollout_id {
            if found.is_some() || session_meta_id(&path).as_deref() != Some(&thread) {
                return Err("unverified or ambiguous Codex history base".into());
            }
            found = Some(path);
        }
        Ok(())
    })
    .ok()?;
    found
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
    compress_to_target(raw, budget, STALE_JPEG_TARGET_BYTES)
}

fn compress_to_target(raw: &str, budget: ImageBudget, target_bytes: usize) -> Option<String> {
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
    // A small original is still worth considering if many such images add
    // up. Mark our output with a JPEG comment, not a guessed byte threshold.
    // Even a cold retry with an impossible budget must not degrade it again.
    const MARK: &[u8] = b"\xff\xfe\x00\x0aCCGUI-v1";
    if decoded.get(2..).is_some_and(|rest| rest.starts_with(MARK)) {
        return None;
    }
    let image = image::load_from_memory(&decoded).ok()?;
    let mut best: Option<Vec<u8>> = None;
    let mut last = None;
    let first = if mime.eq_ignore_ascii_case("image/jpeg")
        && decoded.len() <= SMALL_JPEG_RECOMPRESS_FLOOR
    {
        (384, 60)
    } else if target_bytes < 128 * 1024 {
        (512, 68)
    } else {
        (budget.max_edge, budget.quality)
    };
    // Encode each candidate from the original. Only the final choice is ever
    // written or backed up, regardless of how many sizes we try in memory.
    for (edge, quality) in [
        first,
        (640, 72),
        (512, 68),
        (384, 60),
        (320, 56),
        (256, 52),
        (192, 48),
        (128, 42),
        (96, 36),
    ] {
        let candidate = (edge.min(budget.max_edge), quality.min(budget.quality));
        if edge > first.0 || last == Some(candidate) {
            continue;
        }
        last = Some(candidate);
        let Some(encoded) = encode_jpeg(&image, candidate.0, candidate.1) else {
            continue;
        };
        if encoded.len() + MARK.len() >= decoded.len()
            || best.as_ref().is_some_and(|b| b.len() <= encoded.len())
        {
            continue;
        }
        let fits = encoded.len() + MARK.len() <= target_bytes;
        best = Some(encoded);
        if fits {
            break;
        }
    }
    let mut best = best?;
    best.splice(2..2, MARK.iter().copied());
    let replacement = format!(
        "data:image/jpeg;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(best)
    );
    (replacement.len() < raw.len()).then_some(replacement)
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
    keep_originals: bool,
    source: PathBuf,
    file: Option<File>,
    path: Option<PathBuf>,
}

#[derive(serde::Serialize)]
struct OriginalBackupEntry<'a> {
    source: &'a str,
    line: u64,
    image: usize,
    url: &'a str,
}

impl OriginalBackupWriter {
    fn new(source: &Path, keep_originals: bool) -> Self {
        Self {
            keep_originals,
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

    fn write_one(&mut self, line: u64, image: usize, url: &str) -> Result<(), String> {
        if !self.keep_originals {
            return Ok(());
        }
        let source = self
            .source
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_default()
            .into_owned();
        let file = self.ensure_file()?;
        serde_json::to_writer(
            &mut *file,
            &OriginalBackupEntry {
                source: &source,
                line,
                image,
                url,
            },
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
    // 备份归属写进名字：附属文件没有 `session_meta`，只凭“这个名字现在是谁的”判
    // 归属，路径一旦被复用（B 压缩后 A 占了 B 的旧明文名）就会把 B 的原图当成 A 的
    // 删掉（评审实测）。读不出稳定会话 id 时退回纯随机后缀，读方按副本集合保守判定。
    let owner = crate::history::codex_rollout_identity(source)
        .map(|(id, _)| id)
        .filter(|id| {
            !id.is_empty()
                && id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        });
    let suffix = match owner {
        Some(id) => format!("{}.sid-{id}", uuid::Uuid::new_v4().simple()),
        None => uuid::Uuid::new_v4().simple().to_string(),
    };
    Ok(source.with_file_name(format!("{name}.ccgui-originals-{suffix}")))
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
        STALE_JPEG_TARGET_BYTES,
        true,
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
    let mut image_index = image_start;
    let mut compressed = 0usize;
    let mut pending_compressed = 0usize;
    let mut modifications = Vec::new();
    let mut pending_bytes = 0usize;
    let mut writer = OriginalBackupWriter::new(path, keep_originals);

    while offset < scan.snapshot_len
        && image_index < compress_before
        && *saved_chars < target_savings
    {
        let line_start = offset;
        let Some(classified) = read_line_classified(&mut reader, scan.snapshot_len - offset)
            .map_err(|error| format!("read Codex rollout {}: {error}", path.display()))?
        else {
            break;
        };
        match classified {
            ClassifiedLine::Large {
                body_len,
                total_len,
            } => {
                offset = offset.saturating_add(total_len);
                line_number += 1;
                if line_start < scan.shared_end || !scan.active_offsets.contains_key(&line_start) {
                    if let Some(count) = scan.active_offsets.get(&line_start) {
                        image_index = image_index.saturating_add(*count);
                    }
                    continue;
                }
                compressed += rewrite_large_line(
                    path,
                    line_start,
                    body_len,
                    total_len,
                    line_number,
                    budget,
                    &mut image_index,
                    compress_before,
                    saved_chars,
                    target_savings,
                    target_bytes,
                    &mut writer,
                )?;
            }
            ClassifiedLine::Small(line) => {
                offset = offset.saturating_add(line.len() as u64);
                line_number += 1;
                if line_start < scan.shared_end || !scan.active_offsets.contains_key(&line_start) {
                    if let Some(count) = scan.active_offsets.get(&line_start) {
                        image_index = image_index.saturating_add(*count);
                    }
                    continue;
                }
                let Ok(text) = std::str::from_utf8(&line) else {
                    continue;
                };
                let Ok(mut value) = serde_json::from_str::<Value>(text) else {
                    // Codex can leave a truncated final line after a hard kill. Keep
                    // it byte-for-byte and shrink the lines that are still readable.
                    continue;
                };
                let mut line_saved = 0usize;
                let mut line_compressed = 0usize;
                let mut backup_error = None;
                let first_image = image_index;
                visit_image_urls(&mut value, &mut |url| {
                    let current = image_index;
                    image_index += 1;
                    if current >= compress_before
                        || saved_chars.saturating_add(line_saved) >= target_savings
                    {
                        return;
                    }
                    let Some(smaller) = compress_to_target(url, budget, target_bytes) else {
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
                    original: line,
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
    let len = span.end.checked_sub(span.start).ok_or("invalid image URL span")?;
    if url.len() as u64 + 2 > len {
        return Err("compressed image URL grew past its source span".into());
    }
    let bytes = b"\"".as_slice()
        .chain(url.as_bytes())
        .chain(b"\"".as_slice())
        .chain(std::io::repeat(b' '));
    patch.replace(span.start, len, bytes).map_err(|e| e.to_string())
}

#[allow(clippy::too_many_arguments)]
fn rewrite_large_line(
    path: &Path,
    line_start: u64,
    body_len: u64,
    total_len: u64,
    line_number: u64,
    budget: ImageBudget,
    image_index: &mut usize,
    compress_before: usize,
    saved_chars: &mut usize,
    target_savings: usize,
    target_bytes: usize,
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
        let current = *image_index;
        *image_index += 1;
        if current >= compress_before || saved_chars.saturating_add(line_saved) >= target_savings {
            continue;
        }
        let url = read_image_url(&mut read_file, span)?;
        let Some(smaller) = compress_to_target(&url, budget, target_bytes) else {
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
                    compress_to_target(&url, budget, target_bytes)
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
    *saved_chars = saved_chars.saturating_add(actual_saved);
    Ok(compressed)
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
    journal::rewrite(path, |patch| {
        for change in changes {
            patch.replace_checked(change.offset, &change.original, &change.replacement)?;
        }
        Ok(())
    })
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
    for (segment, scan) in segments.iter().zip(&mut scans) {
        if scan.writable {
            validate_rewrite_target(&segment.path)?;
            if let Some(owner) = current_owner {
                let id = crate::engine::codex_usage::rollout_id_from_path(&segment.path, owner)
                    .ok_or("unverified rollout version")?;
                scan.shared_end = shared.get(&id).copied().unwrap_or(0);
            }
        }
    }
    let target_savings = before_chars - budget.max_chars;
    let mut saved_chars = 0;
    let mut compressed = 0;
    let mut image_start = 0;
    let compress_before = sizes.len() - minimum;
    let mut protected = 0;
    for scan in &scans {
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
    let preferred = sizes.len() - retained_images(&sizes, budget);
    let desired = if preferred > protected
        && sizes[preferred..].iter().sum::<usize>() < budget.max_chars / 2
    {
        preferred
    } else {
        compress_before
    };
    let target_bytes = image_target(&sizes, protected, desired, target_savings);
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
        .and_then(|home| replay_segments(home, source).ok())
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
        let pending = journal::pending_path(path);
        if pending.is_file() {
            found.insert(pending);
        }
        if let Some(parent) = path.parent() {
            collect_original_backups(parent, prefix, &mut found);
        }
    }
    // Codex's native archive moves only the rollout. Search both trees by the
    // stable rollout filename so sidecars for any replays remain discoverable.
    if let Some(home) = &home {
        for root in [home.join("sessions"), home.join("archived_sessions")] {
            for (_, prefix) in &prefixes {
                collect_original_backups(&root, prefix, &mut found);
            }
        }
    }
    // A detached prefix is owned by this thread, but another fork may
    // still reference it. If discovery is incomplete, keep the copy.
    if let (Some(home), Some(owner)) = (&home, &owner) {
        let dir = home
            .join("sessions")
            .join(crate::engine::codex_usage::REPLAY_DIR);
        if prefixes.iter().any(|(p, _)| p.parent() == Some(&dir)) {
            if let Ok(shared) = shared_history_ends(home, owner) {
                for (path, _) in &prefixes {
                    if path.parent() == Some(&dir)
                        && crate::engine::codex_usage::rollout_id_from_path(path, owner)
                            .is_some_and(|id| !shared.contains_key(&id))
                    {
                        found.insert(path.clone());
                    }
                }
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

    pub(super) fn scratch(tag: &str) -> PathBuf {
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

    fn jpeg_small_noise(seed: u32, width: u32, height: u32, quality: u8) -> Vec<u8> {
        let image = RgbImage::from_fn(width, height, |x, y| {
            let n = (x.wrapping_mul(2_654_435_761)
                ^ y.wrapping_mul(40_503)
                ^ seed.wrapping_mul(2_246_822_519))
            .wrapping_mul(2_246_822_519);
            let scale =
                |raw: u8| -> u8 { (128 + ((i32::from(raw) - 128) * 60) / 255).clamp(0, 255) as u8 };
            Rgb([
                scale((n >> 24) as u8),
                scale((n >> 16) as u8),
                scale((n >> 8) as u8),
            ])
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
        // The last two images alone exceed this target. A cold retry
        // must neither degrade already compressed images nor back them up again.
        assert!(rewritten_urls[6..].iter().map(String::len).sum::<usize>() > budget.max_chars);
        let backups = original_backup_files(&path);
        shrink_file(&path, budget).unwrap();
        assert!(std::fs::read(&path).unwrap() == rewritten.as_bytes());
        assert_eq!(original_backup_files(&path), backups);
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

    /// 第 7 轮 · 问题 3：新写的原图备份把**稳定的会话 ID** 写进名字。
    ///
    /// 附属文件没有 `session_meta`，归属只能靠文件名。路径一旦被复用（B 压缩后 A
    /// 占了 B 的旧明文名），只凭“这个名字现在是谁的”会把 B 的原图判给 A 删掉。
    #[test]
    fn original_backup_name_records_the_session_id() {
        let dir = scratch("originals-owner");
        let path = dir.join("rollout-2026-11-24T13-21-15-owner.jsonl");
        let head = serde_json::json!({"type":"session_meta","payload":{"id":"owner","cwd":"/ws"}});
        std::fs::write(&path, format!("{head}\n{}", four_images(0))).unwrap();
        let name = originals_backup_path(&path).unwrap();
        let name = name.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.contains(".ccgui-originals-"), "{name}");
        assert!(
            name.ends_with(".sid-owner"),
            "the backup must record the session id: {name}"
        );

        // 读不出身份时退回纯随机后缀：读方按副本集合保守判定。
        let unknown = dir.join("rollout-2026-11-24T13-21-15-unknown.jsonl");
        std::fs::write(&unknown, four_images(1)).unwrap();
        let name = originals_backup_path(&unknown).unwrap();
        let name = name.file_name().unwrap().to_string_lossy().into_owned();
        assert!(!name.contains(".sid-"), "{name}");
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
    fn interrupted_image_patch_recovers_before_read_or_resume_without_losing_tail() {
        // Exit the child from inside the actual writer, without unwinding.
        // The parent retains an append handle exactly like a loaded Codex CLI.
        const CHILD: &str = "CCGUI_TEST_IMAGE_PATCH_CHILD";
        let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
        let relative = format!("sessions/2026/11/24/rollout-2026-11-24T13-21-15-{thread}.jsonl");
        if let Some(dir) = std::env::var_os(CHILD) {
            let path = PathBuf::from(dir).join(&relative);
            journal::exit_during_next_write();
            shrink_file(&path, ImageBudget { max_chars: 100, ..ONE_RETAINED }).unwrap();
            panic!("the child never wrote a patch");
        }
        for (edge, recovery) in [(96, "read"), (400, "resume"), (400, "startup"), (96, "busy")] {
            let home = scratch(recovery);
            let path = home.join(&relative);
            let images = (0..4).map(|seed| noise_png(seed, edge, edge)).collect::<Vec<_>>();
            let body = user_rollout(&images);
            assert_eq!(body.len() > LARGE_LINE_THRESHOLD, edge == 400);
            let original = format!("{}{}{body}", session_meta(thread), user_turn("before🙂"));
            std::fs::write(&path, &original).unwrap();
            let mut other = OpenOptions::new().append(true).open(&path).unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap()])
                .env(CHILD, &home)
                .status().unwrap();
            assert_eq!(status.code(), Some(77));
            assert_ne!(std::fs::read(&path).unwrap(), original.as_bytes());
            let tail = user_turn("after");
            other.write_all(tail.as_bytes()).unwrap();
            drop(other);
            match recovery {
                "read" => {
                    let parsed = super::super::parse_session_file("codex", &path, &HashSet::new()).unwrap();
                    assert_eq!(parsed.messages.iter().map(|m| m.images.len()).sum::<usize>(), 4);
                }
                "startup" => journal::recover_home(&home, None).unwrap(),
                "busy" => {
                    select_rollout(&home, thread, &path);
                    let db = rusqlite::Connection::open(home.join("state_7.sqlite")).unwrap();
                    db.execute_batch("BEGIN EXCLUSIVE;").unwrap();
                    assert!(crate::engine::codex_usage::rollout_path_for_rewrite(&home, thread).is_none());
                    limit_rollout_blocking(&home, Some(thread), 0).unwrap();
                }
                _ => limit_rollout_blocking(&home, Some(thread), 0).unwrap(),
            }
            assert_eq!(std::fs::read_to_string(&path).unwrap(), original + &tail);
            // Recovery is idempotent and consumed the pending journal.
            drop(read_guard(&path).unwrap());
            assert!(!journal::pending_path(&path).exists());
            std::fs::remove_dir_all(home).unwrap();
        }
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
            let original = format!(
                "{}{}",
                session_meta(thread),
                four_images(if tag == "home-a" { 0 } else { 10 })
            );
            std::fs::write(&path, &original).unwrap();
            contents.push(original);
            homes.push(home);
        }
        let reserved = DEFAULT_BUDGET
            .max_chars
            .saturating_sub(ONE_RETAINED.max_chars);
        limit_rollout_blocking(&homes[0], Some(thread), reserved).unwrap();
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

    fn child_replayed_image_urls(child: &Path) -> Vec<String> {
        let (base_id, cutoff) = history_base(child).expect("child history_base");
        let home = codex_home_for_rollout(child).expect("child codex home");
        let base = find_rollout_by_id(&home, &base_id).expect("history_base rollout");
        let bytes = std::fs::read(base).unwrap();
        let prefix = std::str::from_utf8(&bytes[..cutoff as usize]).unwrap();
        image_urls(prefix)
    }

    fn url_digests(urls: &[String]) -> Vec<[u8; 32]> {
        use sha2::{Digest, Sha256};
        urls.iter()
            .map(|url| {
                let (_, payload) = url.split_once(',').unwrap();
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(payload)
                    .unwrap();
                Sha256::digest(&bytes).into()
            })
            .collect()
    }

    #[test]
    fn protect_ancestry_through_revert_and_long_archived_fork_headers() {
        let parent_id = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
        let child_id = "01a20d5d-1111-7000-8000-000000000011";
        let version = "01a20d5d-9999-7000-8000-000000000010";
        let images = four_images(0);
        for nested in [true, false] {
            let home = scratch("shared-ancestry");
            let day = home.join("sessions/2026/11/24");
            let original = day.join(format!("rollout-2026-11-24T13-21-15-{parent_id}.jsonl"));
            let prefix = session_meta(parent_id) + &images;
            std::fs::write(&original, &prefix).unwrap();
            let (selected, base) = if nested {
                let (revert, _) = fork_child(parent_id, parent_id, &original, prefix.len(), "");
                (revert, version)
            } else {
                (original.clone(), parent_id)
            };
            let cutoff = selected.metadata().unwrap().len();
            let archive = home.join("archived_sessions");
            std::fs::create_dir(&archive).unwrap();
            let child = archive.join(format!("rollout-2026-11-24T13-24-00-{child_id}.jsonl"));
            let header = serde_json::json!({"type":"session_meta","payload":{
                "id":child_id, "base_instructions":{"text":"a".repeat(if nested {8} else {280_000})},
                "history_base":{"thread_id":base,"end_byte_offset":cutoff}
            }}).to_string() + "\n";
            std::fs::write(&child, &header).unwrap();
            OpenOptions::new()
                .append(true)
                .open(&selected)
                .unwrap()
                .write_all(images.as_bytes())
                .unwrap();
            let before = std::fs::read(&selected).unwrap();
            select_rollout(&home, parent_id, &selected);
            shrink_file(&selected, ONE_RETAINED).unwrap();
            let after = std::fs::read(&selected).unwrap();
            assert!(
                std::fs::read(&original)
                    .unwrap()
                    .starts_with(prefix.as_bytes()),
                "nested={nested}"
            );
            assert_eq!(&after[..cutoff as usize], &before[..cutoff as usize]);
            assert!(after != before, "the unshared tail should still shrink");
            assert_eq!(std::fs::read_to_string(child).unwrap(), header);
            std::fs::remove_dir_all(home).unwrap();
        }
    }

    #[test]
    fn busy_current_state_never_selects_a_stale_database_or_filename() {
        let home = scratch("busy-state");
        let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
        let path = home.join(format!(
            "sessions/rollout-2026-11-24T13-21-15-{thread}.jsonl"
        ));
        let original = session_meta(thread) + &four_images(0);
        std::fs::write(&path, &original).unwrap();
        select_rollout(&home, thread, &path);
        let current = rusqlite::Connection::open(home.join("state_8.sqlite")).unwrap();
        current
            .execute_batch(
                "CREATE TABLE threads(id TEXT PRIMARY KEY, rollout_path TEXT);
            BEGIN EXCLUSIVE;",
            )
            .unwrap();
        limit_rollout_blocking(
            &home,
            Some(thread),
            MAX_REQUEST_IMAGE_CHARS - ONE_RETAINED.max_chars,
        )
        .unwrap();
        assert!(std::fs::read(&path).unwrap() == original.as_bytes());
        assert!(original_backup_files(&path).is_empty());
        current
            .execute_batch("ROLLBACK; DROP TABLE threads;")
            .unwrap();
        assert!(crate::engine::codex_usage::rollout_path_for_rewrite(&home, thread).is_none());
        drop(current);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn many_sub_96_kib_jpegs_shrink_once_with_locatable_originals() {
        let dir = scratch("tiny-jpeg");
        let path = dir.join("images.jsonl");
        let small = jpeg_small_noise(1, 320, 320, 85);
        assert!(small.len() < 96 * 1024);
        let images = vec![small; 220];
        let original = jpeg_rollout(&images);
        let urls = image_urls(&original);
        assert!(urls.iter().map(String::len).sum::<usize>() > DEFAULT_BUDGET.max_chars);
        std::fs::write(&path, original).unwrap();
        shrink_file(&path, DEFAULT_BUDGET).unwrap();
        let after = std::fs::read_to_string(&path).unwrap();
        let shrunk = image_urls(&after);
        assert!(shrunk.iter().map(String::len).sum::<usize>() <= DEFAULT_BUDGET.max_chars);
        assert_eq!(&shrunk[218..], &urls[218..]);
        let saved = backup_text(&path);
        let changed = shrunk.iter().zip(&urls).filter(|(a, b)| a != b).count();
        assert_eq!(saved.lines().count(), changed);
        assert!(saved
            .lines()
            .all(|line| serde_json::from_str::<Value>(line).unwrap()["image"] == 0));
        shrink_file(&path, DEFAULT_BUDGET).unwrap();
        assert!(std::fs::read(&path).unwrap() == after.as_bytes());
        std::fs::remove_dir_all(dir).unwrap();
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
        let (child, child_text) = fork_child(parent_id, child_id, &parent, parent_text.len(), "");

        shrink_rollout(&home, &child, ONE_RETAINED, 0).unwrap();

        assert_eq!(std::fs::read_to_string(&parent).unwrap(), parent_text);
        assert!(original_backup_files(&parent).is_empty());
        let replay = child_replayed_image_urls(&child);
        assert!(replay.iter().map(String::len).sum::<usize>() <= ONE_RETAINED.max_chars);
        assert_eq!(replay.last(), image_urls(&parent_text).last());
        let first = std::fs::read(&child).unwrap();
        assert_eq!(first.len(), child_text.len());
        assert_eq!(
            crate::engine::codex_usage::rollout_path_for_rewrite(&home, child_id),
            Some(child.clone())
        );
        shrink_rollout(&home, &child, ONE_RETAINED, 0).unwrap();
        assert_eq!(std::fs::read(&child).unwrap(), first);
        let copies = original_backup_files(&child);
        assert_eq!(copies.len(), 1);
        assert!(copies[0].exists());
        select_rollout(&home, child_id, &copies[0]);
        assert!(crate::engine::codex_usage::rollout_path_for_rewrite(&home, child_id).is_none());
        std::fs::remove_dir_all(home).ok();
    }

    #[test]
    fn shared_or_unusable_fork_keeps_its_link_and_publishes_no_copy() {
        let parent_id = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
        let child_id = "01a20d5d-1111-7000-8000-000000000011";
        let grandchild_id = "01a20d5d-1111-7000-8000-000000000012";
        let home = scratch("fork-abort");
        let day = home.join("sessions/2026/11/24");
        let parent = day.join(format!("rollout-2026-11-24T13-21-15-{parent_id}.jsonl"));
        let original = session_meta(parent_id) + &four_images(1);
        std::fs::write(&parent, &original).unwrap();
        let (child, link) = fork_child(parent_id, child_id, &parent, original.len(), "");
        let child_version =
            crate::engine::codex_usage::rollout_id_from_path(&child, child_id).unwrap();
        let grandchild = day.join(format!("rollout-2026-11-24T13-24-00-{grandchild_id}.jsonl"));
        let header = serde_json::json!({"type":"session_meta","payload":{
            "id": grandchild_id,
            "history_base":{"thread_id":child_version,"end_byte_offset":link.len()}
        }})
        .to_string()
            + "\n";
        std::fs::write(&grandchild, header).unwrap();
        shrink_rollout(&home, &child, ONE_RETAINED, 0).unwrap();
        assert_eq!(std::fs::read_to_string(&child).unwrap(), link);
        let dir = home
            .join("sessions")
            .join(crate::engine::codex_usage::REPLAY_DIR);
        assert!(!dir.exists());

        // Replacing the borrowed images cannot get under this target. Even
        // after staging the prefix the original link must remain usable.
        std::fs::remove_file(grandchild).unwrap();
        let floor = image_urls(&original).last().unwrap().len();
        let budget = ImageBudget {
            max_chars: floor + 1,
            ..ONE_RETAINED
        };
        shrink_rollout(&home, &child, budget, 0).unwrap();
        assert!(std::fs::read_dir(&dir).unwrap().next().is_none());
        assert_eq!(std::fs::read_to_string(&child).unwrap(), link);
        assert!(std::fs::read(&parent).unwrap() == original.as_bytes());
        std::fs::remove_dir_all(home).unwrap();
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
    fn parent_trim_preserves_prefix_replayed_by_a_forked_child() {
        let parent_id = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
        let child_id = "01a20d5d-1111-7000-8000-000000000011";
        let home = scratch("parent-shared-prefix");
        let day = home.join("sessions/2026/11/24");
        let parent = day.join(format!("rollout-2026-11-24T13-21-15-{parent_id}.jsonl"));
        let prefix_images = rollout(
            &(0..2)
                .map(|seed| noise_png(seed, 640, 480))
                .collect::<Vec<_>>(),
        );
        let parent_head = format!("{}{}", session_meta(parent_id), prefix_images);
        std::fs::write(&parent, &parent_head).unwrap();
        let (child, child_before) = fork_child(parent_id, child_id, &parent, parent_head.len(), "");
        let later = rollout(
            &(10..32)
                .map(|seed| noise_png(seed, 640, 480))
                .collect::<Vec<_>>(),
        );
        std::fs::OpenOptions::new()
            .append(true)
            .open(&parent)
            .unwrap()
            .write_all(later.as_bytes())
            .unwrap();
        let parent_before = std::fs::read_to_string(&parent).unwrap();
        let before_urls = image_urls(&parent_before);
        assert_eq!(before_urls.len(), 24);
        let replay_before = child_replayed_image_urls(&child);
        assert_eq!(replay_before, before_urls[..2]);
        let replay_hashes = url_digests(&replay_before);

        shrink_file(&parent, ONE_RETAINED).unwrap();

        let parent_after = std::fs::read_to_string(&parent).unwrap();
        let after_urls = image_urls(&parent_after);
        assert_eq!(parent_after.len(), parent_before.len());
        assert_eq!(after_urls.len(), before_urls.len());
        assert_eq!(
            &after_urls[..2],
            &before_urls[..2],
            "images shared with the forked child were rewritten"
        );
        assert!(after_urls[2..23]
            .iter()
            .all(|url| url.starts_with("data:image/jpeg;base64,")));
        assert_eq!(after_urls[23], before_urls[23]);
        assert_eq!(std::fs::read_to_string(&child).unwrap(), child_before);
        let replay_after = child_replayed_image_urls(&child);
        assert_eq!(replay_after, replay_before);
        assert_eq!(url_digests(&replay_after), replay_hashes);
        assert!(!original_backup_files(&parent).is_empty());
        assert!(original_backup_files(&child).is_empty());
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

        limit_rollout_blocking(&home_b, Some(thread), reserved).unwrap();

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

        limit_rollout_blocking(&home, Some(thread), reserved).unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        assert!(original_backup_files(&path).is_empty());
        std::fs::remove_dir_all(home).ok();
    }

    #[test]
    fn wrong_same_home_pointer_with_unidentified_header_is_left_untouched() {
        let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
        let other = "01a20d5d-9999-7000-8000-000000000099";
        for (tag, first_line) in [
            ("blank", "\n".to_string()),
            ("object", "{}\n".to_string()),
            (
                "missing-id",
                "{\"type\":\"session_meta\",\"payload\":{}}\n".to_string(),
            ),
        ] {
            let home = scratch(&format!("wrong-identity-{tag}"));
            let day = home.join("sessions/2026/11/24");
            let path = day.join(format!("rollout-2026-11-24T13-21-15-{thread}.jsonl"));
            let original = format!("{first_line}{}{}", session_meta(other), four_images(0));
            std::fs::write(&path, &original).unwrap();
            select_rollout(&home, thread, &path);
            let reserved = DEFAULT_BUDGET
                .max_chars
                .saturating_sub(ONE_RETAINED.max_chars);

            limit_rollout_blocking(&home, Some(thread), reserved).unwrap();

            assert_eq!(std::fs::read_to_string(&path).unwrap(), original, "{tag}");
            assert!(original_backup_files(&path).is_empty(), "{tag}");
            std::fs::remove_dir_all(home).ok();
        }
    }

    #[test]
    fn copied_home_stale_revert_pointer_does_not_rewrite_the_older_rollout() {
        let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
        let rollout_id = "01a20d5d-9999-7000-8000-000000000001";
        let home_a = scratch("copied-revert-a");
        let home_b = scratch("copied-revert-b");
        let day_a = home_a.join("sessions/2026/11/24");
        let day_b = home_b.join("sessions/2026/11/24");
        std::fs::create_dir_all(&day_b).unwrap();
        let name = format!("rollout-2026-11-24T13-21-15-{thread}.jsonl");
        let revert_name = format!("rollout-2026-11-24T13-22-00-{thread}_{rollout_id}.jsonl");
        let ordinary = format!(
            "{}{}",
            session_meta(thread),
            rollout(
                &(0..24)
                    .map(|seed| noise_png(seed, 640, 480))
                    .collect::<Vec<_>>()
            )
        );
        let meta_len = session_meta(thread).len() as u64;
        let reverted = serde_json::json!({
            "type": "session_meta",
            "payload": {
                "id": thread,
                "history_base": {
                    "thread_id": thread,
                    "end_ordinal_exclusive": 1,
                    "end_byte_offset": meta_len,
                }
            }
        })
        .to_string()
            + "\n";
        let reverted = format!("{reverted}{}", user_turn("continue"));
        for day in [&day_a, &day_b] {
            std::fs::write(day.join(&name), &ordinary).unwrap();
            std::fs::write(day.join(&revert_name), &reverted).unwrap();
        }
        let old_revert = day_a.join(&revert_name);
        let new_ordinary = day_b.join(&name);
        let new_revert = day_b.join(&revert_name);
        select_rollout(&home_b, thread, &old_revert);
        let reserved = DEFAULT_BUDGET
            .max_chars
            .saturating_sub(ONE_RETAINED.max_chars);

        limit_rollout_blocking(&home_b, Some(thread), reserved).unwrap();

        assert_eq!(
            std::fs::read_to_string(day_a.join(&name)).unwrap(),
            ordinary
        );
        assert_eq!(std::fs::read_to_string(&old_revert).unwrap(), reverted);
        assert_eq!(std::fs::read_to_string(&new_ordinary).unwrap(), ordinary);
        assert_eq!(std::fs::read_to_string(&new_revert).unwrap(), reverted);
        for path in [&old_revert, &new_ordinary, &new_revert] {
            assert!(original_backup_files(path).is_empty(), "{}", path.display());
        }
        std::fs::remove_dir_all(home_a).ok();
        std::fs::remove_dir_all(home_b).ok();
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

        limit_rollout_blocking(&home, Some(thread), 0).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

        limit_rollout_blocking(&home, Some(thread), 10 * 1024 * 1024).unwrap();
        assert_ne!(std::fs::read_to_string(&path).unwrap(), original);
        std::fs::remove_dir_all(home).ok();
    }

    #[test]
    fn adaptive_pass_handles_many_small_jpegs_and_stays_idempotent() {
        let dir = scratch("jpeg-384");
        let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-jpeg384.jsonl");
        let images = (0..150)
            .map(|seed| jpeg_small_noise(seed, 384, 384, 87))
            .collect::<Vec<_>>();
        let min = images.iter().map(Vec::len).min().unwrap();
        let max = images.iter().map(Vec::len).max().unwrap();
        let avg = images.iter().map(Vec::len).sum::<usize>() / images.len();
        eprintln!(
            "[codex-image-budget-test] 384px JPEG fixture: min {:.1} KiB, max {:.1} KiB, avg {:.1} KiB",
            min as f64 / 1024.0,
            max as f64 / 1024.0,
            avg as f64 / 1024.0,
        );
        assert!(
            images
                .iter()
                .all(|image| image.len() <= SMALL_JPEG_RECOMPRESS_FLOOR),
            "fixture must stay below the ordinary small-JPEG floor"
        );
        let original = jpeg_rollout(&images);
        std::fs::write(&path, &original).unwrap();
        let original_urls = image_urls(&original);
        let before = original_urls.iter().map(String::len).sum::<usize>();
        eprintln!(
            "[codex-image-budget-test] 384px JPEG payload: {:.2} MiB (avg {:.1} KiB/image)",
            before as f64 / (1024.0 * 1024.0),
            before as f64 / original_urls.len() as f64 / 1024.0,
        );
        assert!(before > DEFAULT_BUDGET.max_chars);

        shrink_file(&path, DEFAULT_BUDGET).unwrap();

        let rewritten = std::fs::read_to_string(&path).unwrap();
        let rewritten_urls = image_urls(&rewritten);
        let after = rewritten_urls.iter().map(String::len).sum::<usize>();
        eprintln!(
            "[codex-image-budget-test] 384px JPEG payload after: {:.2} MiB",
            after as f64 / (1024.0 * 1024.0),
        );
        assert!(after <= DEFAULT_BUDGET.max_chars, "{before} -> {after}");
        assert_eq!(rewritten.len(), original.len());
        assert_eq!(line_ends(&rewritten), line_ends(&original));
        assert_eq!(&rewritten_urls[148..], &original_urls[148..]);
        let changed = rewritten_urls[..148]
            .iter()
            .zip(&original_urls[..148])
            .filter(|(after, before)| after != before)
            .count();
        assert!(changed > 0, "small JPEGs were skipped");
        assert!(
            changed < 148,
            "adaptive pass rewrote more than the excess required"
        );
        let first = std::fs::read(&path).unwrap();
        let backups = original_backup_files(&path);
        shrink_file(&path, DEFAULT_BUDGET).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), first);
        assert_eq!(original_backup_files(&path), backups);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn one_summary_line_with_many_images_is_rewritten_through_the_streaming_path() {
        let dir = scratch("single-line-streaming");
        let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-stream.jsonl");
        let summary = compaction_with_images(
            &(0..24)
                .map(|seed| jpeg_photo(seed, 896, 800, 100))
                .collect::<Vec<_>>(),
        );
        assert!(summary.len() > LARGE_LINE_THRESHOLD);
        std::fs::write(&path, &summary).unwrap();
        let original_urls = image_urls(&summary);
        let before_chars = original_urls.iter().map(String::len).sum::<usize>();

        shrink_file(&path, DEFAULT_BUDGET).unwrap();

        let rewritten = std::fs::read_to_string(&path).unwrap();
        let rewritten_urls = image_urls(&rewritten);
        let after_chars = rewritten_urls.iter().map(String::len).sum::<usize>();
        eprintln!(
            "[codex-image-budget-test] single-line payload: {:.2} MiB -> {:.2} MiB",
            before_chars as f64 / (1024.0 * 1024.0),
            after_chars as f64 / (1024.0 * 1024.0),
        );
        assert!(after_chars <= DEFAULT_BUDGET.max_chars);
        assert_ne!(rewritten, summary);
        assert_eq!(rewritten.len(), summary.len());
        assert_eq!(line_ends(&rewritten), line_ends(&summary));
        assert_eq!(&rewritten_urls[22..], &original_urls[22..]);
        assert!(serde_json::from_str::<Value>(&rewritten).is_ok());
        let saved = backup_text(&path);
        let changed = original_urls
            .iter()
            .zip(&rewritten_urls)
            .filter(|(before, after)| before != after)
            .collect::<Vec<_>>();
        assert!(!changed.is_empty());
        assert_eq!(saved.lines().count(), changed.len());
        for line in saved.lines() {
            let entry = serde_json::from_str::<Value>(line).unwrap();
            let index = entry["image"].as_u64().unwrap() as usize;
            assert_eq!(entry["line"], 1);
            assert_eq!(entry["url"], original_urls[index]);
            assert_ne!(entry["url"], rewritten_urls[index]);
        }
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
