//! Antigravity (`agy`) conversations are sqlite + protobuf, not NDJSON.
//!
//! User text is taken from `~/.gemini/antigravity-cli/history.jsonl` (the
//! CLI's own prompt log), falling back to the STEP_USER payload when that log
//! has no entry. Only the visible text field in a step's protobuf wrapper
//! contributes to history. Tool payloads and thinking stay private.

use super::{Message, ParsedSession, ScanSummary};
use serde::Deserialize;
use std::collections::HashSet;
use std::path::Path;

/// `steps.step_type` values observed on agy 1.2.x.
const STEP_USER: i64 = 14;
const STEP_ASSISTANT: i64 = 15;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HistoryLine {
    display: Option<String>,
    timestamp: Option<i64>,
    conversation_id: Option<String>,
}

struct UserTurn {
    text: String,
    ts_ms: Option<i64>,
}

struct Step {
    kind: i64,
    texts: Vec<String>,
}

pub(super) fn parse_agy_session(
    path: &Path,
    accepted_internal_frames: &HashSet<String>,
) -> ParsedSession {
    let id = conversation_id(path);
    let users = load_user_turns(id.as_deref());
    let steps = load_steps(path);
    build_agy_session(steps, users, accepted_internal_frames)
}

/// Strict Antigravity parsing used by Markdown export. Unlike browsing, any
/// unreadable or malformed database/history record fails closed so an
/// incomplete export never overwrites an existing file.
pub(super) fn parse_agy_session_for_export(
    path: &Path,
    accepted_internal_frames: &HashSet<String>,
) -> Result<ParsedSession, String> {
    let id = conversation_id(path);
    let users = load_user_turns_strict(id.as_deref())?;
    let steps = load_steps_strict(path)?;
    Ok(build_agy_session(Some(steps), users, accepted_internal_frames))
}

fn build_agy_session(
    steps: Option<Vec<Step>>,
    mut users: Vec<UserTurn>,
    accepted_internal_frames: &HashSet<String>,
) -> ParsedSession {
    let mut user_iter = users.drain(..);
    let mut messages = Vec::new();
    let mut seq = 0i64;

    if let Some(steps) = steps {
        for Step { kind, mut texts } in steps {
            match kind {
                STEP_USER => {
                    // Prefer the CLI's own prompt log (history.jsonl); fall
                    // back to the user text recorded in the step payload
                    // itself — newer agy builds may not write history.jsonl
                    // at all, and without this fallback every user row
                    // vanishes from reloaded history (upstream #1388).
                    let turn = user_iter.next().or_else(|| {
                        longest_prose(texts.iter().map(String::as_str))
                            .map(|text| UserTurn { text, ts_ms: None })
                    });
                    if let Some(turn) = turn {
                        seq += 1;
                        messages.push(recorded_user_message(seq, &turn.text, turn.ts_ms, accepted_internal_frames));
                    }
                }
                STEP_ASSISTANT => {
                    // Strip before the prose filter: the frame's JSON would
                    // otherwise discard the surrounding reply.
                    if !accepted_internal_frames.is_empty() {
                        for text in &mut texts {
                            *text = super::extract::strip_recorded_internal_frames(
                                std::mem::take(text),
                                accepted_internal_frames,
                            );
                        }
                    }
                    if let Some(text) = pick_assistant(&texts) {
                        seq += 1;
                        messages.push(plain_message(seq, "assistant", text, None));
                    }
                }
                _ => {}
            }
        }
    }

    // Conversation db unreadable / older than the prompt log: still show users.
    for turn in user_iter {
        seq += 1;
        messages.push(recorded_user_message(seq, &turn.text, turn.ts_ms, accepted_internal_frames));
    }

    ParsedSession { messages }
}

pub(super) fn scan_agy_summary(
    path: &Path,
    accepted_internal_frames: &HashSet<String>,
) -> ScanSummary {
    let parsed = parse_agy_session(path, accepted_internal_frames);
    let mut first_ts = None;
    let mut last_ts = None;
    let mut title = String::new();
    let mut preview = String::new();
    for msg in &parsed.messages {
        let ts = msg.ts.as_deref().and_then(super::parse_ts_ms_str);
        if first_ts.is_none() {
            first_ts = ts;
        }
        if ts.is_some() {
            last_ts = ts;
        }
        if title.is_empty() && msg.role == "user" && !msg.text.trim().is_empty() {
            title = msg.text.chars().take(80).collect();
        }
        if !msg.text.trim().is_empty() && (msg.role == "assistant" || msg.role == "user") {
            preview = msg.text.chars().take(160).collect();
        }
    }

    if title.is_empty() {
        if let Some((stored, stored_preview, _)) = summary_row(path) {
            title = stored;
            if preview.is_empty() {
                preview = stored_preview;
            }
        }
    }
    if title.trim().is_empty() {
        title = "Antigravity".to_string();
    }

    let message_count = parsed
        .messages
        .iter()
        .filter(|m| m.role == "user" || m.role == "assistant")
        .count() as i64;

    ScanSummary {
        native_title: None,
        native_title_error: None,
        title,
        preview,
        first_ts,
        last_ts,
        message_count,
    }
}

fn conversation_id(path: &Path) -> Option<String> {
    path.file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn load_user_turns(conversation_id: Option<&str>) -> Vec<UserTurn> {
    let Some(id) = conversation_id else {
        return Vec::new();
    };
    let path = crate::engine::agy::agy_home().join("history.jsonl");
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in text.lines() {
        let Ok(row) = serde_json::from_str::<HistoryLine>(line) else {
            continue;
        };
        if row.conversation_id.as_deref() != Some(id) {
            continue;
        }
        let Some(display) = row
            .display
            .as_deref()
            .map(crate::history::normalize_text_line_endings)
            .filter(|s| !s.trim().is_empty())
        else {
            continue;
        };
        out.push(UserTurn {
            text: display,
            ts_ms: row.timestamp,
        });
    }
    out
}

fn summary_row(path: &Path) -> Option<(String, String, i64)> {
    let id = conversation_id(path)?;
    let db = crate::engine::agy::agy_home().join("conversation_summaries.db");
    let conn =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .ok()?;
    conn.query_row(
        "SELECT title, preview, step_count FROM conversation_summaries WHERE conversation_id = ?1",
        rusqlite::params![id],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        },
    )
    .ok()
}

fn load_user_turns_strict(conversation_id: Option<&str>) -> Result<Vec<UserTurn>, String> {
    let Some(id) = conversation_id else {
        return Ok(Vec::new());
    };
    let path = crate::engine::agy::agy_home().join("history.jsonl");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("incomplete agy history {}: {error}", path.display())),
    };
    let mut out = Vec::new();
    for (line, raw) in text.lines().enumerate() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let row = serde_json::from_str::<HistoryLine>(trimmed).map_err(|error| {
            format!("incomplete agy history {} line {}: {error}", path.display(), line + 1)
        })?;
        if row.conversation_id.as_deref() != Some(id) {
            continue;
        }
        let Some(display) = row
            .display
            .as_deref()
            .map(crate::history::normalize_text_line_endings)
            .filter(|s| !s.trim().is_empty())
        else {
            continue;
        };
        out.push(UserTurn {
            text: display,
            ts_ms: row.timestamp,
        });
    }
    Ok(out)
}

fn load_steps_strict(path: &Path) -> Result<Vec<Step>, String> {
    let db_error = |error| format!("incomplete agy transcript {}: {error}", path.display());
    let conn =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(db_error)?;
    let mut stmt = conn
        .prepare("SELECT idx, step_type, step_payload FROM steps ORDER BY idx")
        .map_err(db_error)?;
    let mut rows = stmt.query([]).map_err(db_error)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(db_error)? {
        let idx: i64 = row.get(0).map_err(db_error)?;
        let kind = row.get(1).map_err(db_error)?;
        let malformed = || format!(
            "incomplete agy transcript {} step {idx}: malformed protobuf payload",
            path.display()
        );
        let payload = row.get_ref(2).map_err(db_error)?.as_blob().map_err(|_| malformed())?;
        // Validate every step, even when history.jsonl supplies the prompt.
        out.push(decode_step(kind, payload).map_err(|_| malformed())?);
    }
    Ok(out)
}

fn load_steps(path: &Path) -> Option<Vec<Step>> {
    let conn =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .ok()?;
    let mut stmt = conn
        .prepare("SELECT step_type, step_payload FROM steps ORDER BY idx")
        .ok()?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?)))
        .ok()?;
    // Browsing is best effort. Keep the position of a damaged user step so
    // that its prompt log entry cannot shift to the next turn.
    Some(rows.flatten().map(|(kind, payload)| {
        decode_step(kind, &payload).unwrap_or_else(|_| Step { kind, texts: Vec::new() })
    }).collect())
}

fn plain_message(seq: i64, role: &str, text: String, ts_ms: Option<i64>) -> Message {
    Message {
        seq,
        role: role.to_string(),
        text,
        ts: ts_ms.map(|n| n.to_string()),
        path: None,
        compact_command_seq: None,
        tool_call_id: None,
        args: None,
        result: None,
        todos: None,
        usage: None,
        model: None,
        effort: None,
        duration_ms: None,
        images: Vec::new(),
    }
}

#[cfg(test)]
fn user_message(seq: i64, raw_text: &str, ts_ms: Option<i64>) -> Message {
    recorded_user_message(seq, raw_text, ts_ms, &HashSet::new())
}

fn recorded_user_message(seq: i64, raw_text: &str, ts_ms: Option<i64>, accepted: &HashSet<String>) -> Message {
    // Accept older image-only rows whose marker lost its leading blank lines.
    let marker = crate::engine::images::AGY_IMAGE_MARKER.trim_start();
    let (visible_text, images) = match raw_text.find(marker) {
        Some(idx) => (
            raw_text[..idx].trim_end(),
            super::extract::embedded_image_paths(&raw_text[idx..]),
        ),
        None => (raw_text, Vec::new()),
    };
    // The image annotation belongs to the engine, outside the host-sent prompt.
    let visible = super::extract::strip_recorded_agent_prompt(visible_text, accepted);
    let visible = super::extract::strip_internal_prompt_tail(&visible);
    let mut msg = plain_message(seq, "user", visible.to_string(), ts_ms);
    msg.images = images;
    msg
}

fn pick_assistant(texts: &[String]) -> Option<String> {
    let primary = texts
        .iter()
        .map(String::as_str)
        .filter(|t| looks_like_assistant(t));
    longest_prose(primary).map(|s| sanitize_assistant(&s))
}

fn longest_prose<'a>(texts: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut best: Option<&str> = None;
    for text in texts {
        best = Some(match best {
            None => text,
            Some(prev) => {
                let t_cjk = has_cjk(text);
                let p_cjk = has_cjk(prev);
                if t_cjk && !p_cjk {
                    text
                } else if t_cjk == p_cjk && text.len() > prev.len() {
                    text
                } else {
                    prev
                }
            }
        });
    }
    best.map(str::to_string)
}

fn looks_like_assistant(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() || t.starts_with('{') || t.starts_with("bot-") || t.starts_with("file://") {
        return false;
    }
    if looks_like_tool_fragment(t) || looks_like_status_ping(t) {
        return false;
    }
    // The visible field can be a single emoji or punctuation-only reply.
    !looks_like_uuid(t) && is_clean_text(t)
}

fn looks_like_tool_fragment(text: &str) -> bool {
    const MARKERS: &[&str] = &[
        "CommandLine",
        "ommandLine",
        "toolAction",
        "toolSummary",
        "WaitMsBeforeAsync",
        "DirectoryPath",
        "user_information",
        "command(*)",
        "sessionID",
        "\":\"",
        "\",\"",
    ];
    // A pipe-heavy SINGLE line without CJK reads like a tool summary column
    // dump; markdown tables are multi-line and usually contain CJK — those
    // must survive as assistant prose (upstream #1388: a reply whose only
    // table made the whole message vanish from reloaded history).
    let pipe_dump = text.matches('|').count() >= 3
        && !text.contains('\n')
        && !has_cjk(text);
    MARKERS.iter().any(|m| text.contains(m)) || pipe_dump
}

fn looks_like_status_ping(text: &str) -> bool {
    let t = text.trim();
    let lower = t.to_ascii_lowercase();
    if lower.starts_with("waiting for") || lower.starts_with("i will wait") {
        return true;
    }
    t.starts_with("正在") && (t.contains("请稍候") || t.ends_with("...") || t.ends_with('…'))
}

/// WeCom webhook markdown (`<font color="info">`, `<@Name>`) is what agy
/// pastes back after a group push. History should show the words, not the tags.
fn sanitize_assistant(text: &str) -> String {
    normalize_wecom_mentions(&strip_named_tags(text, "font"))
}

fn strip_named_tags(text: &str, name: &str) -> String {
    let open = format!("<{name}");
    let close = format!("</{name}>");
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        if starts_ignore_ascii(rest, &open) {
            match rest.find('>') {
                Some(i) => rest = &rest[i + 1..],
                None => break,
            }
            continue;
        }
        if starts_ignore_ascii(rest, &close) {
            rest = &rest[close.len()..];
            continue;
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    out
}

fn starts_ignore_ascii(text: &str, prefix: &str) -> bool {
    text.as_bytes()
        .get(..prefix.len())
        .is_some_and(|b| b.eq_ignore_ascii_case(prefix.as_bytes()))
}

fn normalize_wecom_mentions(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<@") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find('>') {
            let name = after[..end].trim();
            if !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
            {
                out.push('@');
                out.push_str(name);
                rest = &after[end + 1..];
                continue;
            }
        }
        out.push_str("<@");
        rest = after;
    }
    out.push_str(rest);
    out
}

fn looks_like_uuid(text: &str) -> bool {
    let t = text.trim();
    t.len() == 36
        && t.as_bytes().get(8) == Some(&b'-')
        && t.bytes().filter(|b| *b == b'-').count() == 4
}

fn has_cjk(text: &str) -> bool {
    text.chars().any(has_cjk_char)
}

fn has_cjk_char(c: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&c)
}

fn is_clean_text(text: &str) -> bool {
    text.chars()
        .all(|c| c == '\n' || c == '\r' || c == '\t' || !c.is_control())
}

#[derive(Debug)]
struct MalformedProto;

/// The outer message wraps the turn. Only depth 1 field 1 (assistant) or
/// field 2 (user) is visible. Never interpret a string or an opaque tool
/// payload as another protobuf message. Fields 3 and 8 are thinking and a
/// duplicate reply respectively. A tool-only step can have no text at all.
fn decode_step(kind: i64, mut payload: &[u8]) -> Result<Step, MalformedProto> {
    let mut texts = Vec::new();
    while !payload.is_empty() {
        let (_, body) = read_field(&mut payload)?;
        let Some(mut body) = body else { continue };
        let text_field = match kind {
            STEP_USER => 2,
            STEP_ASSISTANT => 1,
            _ => continue,
        };
        while !body.is_empty() {
            let (field, bytes) = read_field(&mut body)?;
            if field == text_field {
                let text = std::str::from_utf8(bytes.ok_or(MalformedProto)?)
                    .map_err(|_| MalformedProto)?;
                if !is_clean_text(text) {
                    return Err(MalformedProto);
                }
                if !text.trim().is_empty() {
                    texts.push(text.to_owned());
                }
            }
        }
    }
    Ok(Step { kind, texts })
}

/// Consume exactly one field, returning bytes only for length-delimited
/// values. All reads are bounded by the current message, including skips.
fn read_field<'a>(buf: &mut &'a [u8]) -> Result<(u64, Option<&'a [u8]>), MalformedProto> {
    let tag = read_varint(buf)?;
    let field = tag >> 3;
    if field == 0 || field >= 1 << 29 {
        return Err(MalformedProto);
    }
    let wire = tag & 7;
    let len = match wire {
        0 => {
            read_varint(buf)?;
            return Ok((field, None));
        }
        1 => 8,
        2 => usize::try_from(read_varint(buf)?).map_err(|_| MalformedProto)?,
        5 => 4,
        _ => return Err(MalformedProto),
    };
    let (bytes, rest) = buf.split_at_checked(len).ok_or(MalformedProto)?;
    *buf = rest;
    Ok((field, (wire == 2).then_some(bytes)))
}

fn read_varint(buf: &mut &[u8]) -> Result<u64, MalformedProto> {
    let mut value = 0;
    for shift in (0..=63).step_by(7) {
        let (&byte, rest) = buf.split_first().ok_or(MalformedProto)?;
        *buf = rest;
        // A u64 has only one bit left in the tenth byte.
        if shift == 63 && byte > 1 {
            return Err(MalformedProto);
        }
        value |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Ok(value);
        }
    }
    Err(MalformedProto)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_string_field(field: u64, text: &str) -> Vec<u8> {
        encode_bytes_field(field, text.as_bytes())
    }

    fn encode_bytes_field(field: u64, bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let tag = (field << 3) | 2;
        write_varint(&mut out, tag);
        write_varint(&mut out, bytes.len() as u64);
        out.extend_from_slice(bytes);
        out
    }

    fn write_varint(out: &mut Vec<u8>, mut value: u64) {
        loop {
            let mut b = (value & 0x7f) as u8;
            value >>= 7;
            if value != 0 {
                b |= 0x80;
            }
            out.push(b);
            if value == 0 {
                break;
            }
        }
    }

    #[test]
    fn export_keeps_short_replies_and_skips_tool_only_steps() {
        let scratch = crate::plugins::test_support::Scratch::new();
        let _home = crate::history::scanner::tests::HomeGuard::set(&scratch.0);
        let path = scratch.path("short.db");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch("CREATE TABLE steps(idx INTEGER, step_type INTEGER, step_payload BLOB);")
            .unwrap();
        let tool = encode_bytes_field(5, &encode_string_field(1, "工具输出。"));
        let hidden = [
            encode_string_field(3, "内部思考内容，不能导出。"),
            encode_string_field(8, "重复副本，不能导出。"),
            tool,
        ]
        .concat();
        for (idx, body) in [
            hidden.clone(),
            [encode_string_field(1, "完成了。"), hidden].concat(),
            encode_string_field(1, "好"),
            encode_string_field(1, "OK"),
            encode_string_field(1, "✅"),
            encode_string_field(1, "🙂 done"),
        ]
        .into_iter()
        .enumerate()
        {
            conn.execute(
                "INSERT INTO steps VALUES(?1, ?2, ?3)",
                rusqlite::params![idx as i64, STEP_ASSISTANT, encode_bytes_field(20, &body)],
            )
            .unwrap();
        }
        let parsed = parse_agy_session_for_export(&path, &HashSet::new()).unwrap();
        let replies: Vec<_> = parsed.messages.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(replies, ["完成了。", "好", "OK", "✅", "🙂 done"]);
    }

    #[test]
    fn export_rejects_malformed_steps_even_after_valid_text_or_with_a_prompt_log() {
        let scratch = crate::plugins::test_support::Scratch::new();
        let _home = crate::history::scanner::tests::HomeGuard::set(&scratch.0);
        let path = scratch.path("broken.db");
        let home = crate::engine::agy::agy_home();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join("history.jsonl"),
            r#"{"conversationId":"broken","display":"logged prompt"}"#,
        )
        .unwrap();
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch("CREATE TABLE steps(idx INTEGER, step_type INTEGER, step_payload BLOB);")
            .unwrap();
        let valid = encode_string_field(1, "visible");
        conn.execute(
            "INSERT INTO steps VALUES(7, ?1, ?2)",
            rusqlite::params![STEP_ASSISTANT, encode_bytes_field(20, &valid)],
        )
        .unwrap();
        for (kind, payload) in [
            (STEP_ASSISTANT, vec![0xa2, 0x01, 9, 0x0a]),
            (STEP_ASSISTANT, encode_bytes_field(20, &[0x0a, 5, b'x'])),
            (STEP_USER, encode_bytes_field(20, &[0x12, 0x80])),
            (STEP_ASSISTANT, encode_bytes_field(20, &[0x0a, 1, 0xff])),
            (STEP_ASSISTANT, encode_bytes_field(20, &[&valid[..], &[0x1a, 2, b'x']].concat())),
            (STEP_ASSISTANT, vec![0x80]),
            (STEP_ASSISTANT, vec![0x10, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 2]),
            (STEP_ASSISTANT, vec![0x09, 1]),
            (STEP_ASSISTANT, vec![0x0d, 1]),
            (STEP_ASSISTANT, vec![0x00, 0]),
            (STEP_ASSISTANT, vec![0x0f]),
        ] {
            conn.execute(
                "INSERT OR REPLACE INTO steps(rowid,idx,step_type,step_payload) VALUES(2,41,?1,?2)",
                rusqlite::params![kind, payload],
            )
            .unwrap();
            let error = parse_agy_session_for_export(&path, &HashSet::new())
                .err()
                .expect("malformed step must abort export");
            assert_eq!(
                error,
                format!("incomplete agy transcript {} step 41: malformed protobuf payload", path.display())
            );
        }
    }

    #[test]
    fn proto_walk_finds_nested_utf8() {
        // field 20 { field 1 = "你好世界 assistant reply here" }
        let inner = encode_string_field(1, "你好世界 assistant reply here");
        let outer = {
            let mut out = Vec::new();
            write_varint(&mut out, (20 << 3) | 2);
            write_varint(&mut out, inner.len() as u64);
            out.extend(inner);
            out
        };
        let texts = decode_step(STEP_ASSISTANT, &outer).unwrap().texts;
        assert!(
            texts.iter().any(|t| t.contains("你好世界")),
            "{:?}",
            texts
        );
        assert_eq!(
            pick_assistant(&texts).as_deref(),
            Some("你好世界 assistant reply here")
        );
    }

    fn assistant_from_body(body: &[u8]) -> Option<String> {
        let step = decode_step(STEP_ASSISTANT, &encode_bytes_field(20, body)).unwrap();
        pick_assistant(&step.texts)
    }

    #[test]
    fn assistant_prefers_depth1_field1_and_cjk() {
        let body = [
            encode_string_field(3, "The user asked about storage plans in general terms."),
            encode_string_field(1, "An alternative answer that happens to be longer than the Chinese one."),
            encode_string_field(1, "拥有 5TB 空间说明您使用的是高阶方案。"),
            encode_bytes_field(5, &encode_string_field(1, r#"ommandLine":"for f in /tmp/feishu_*.json; do jq"#)),
        ].concat();
        assert_eq!(
            assistant_from_body(&body).as_deref(),
            Some("拥有 5TB 空间说明您使用的是高阶方案。")
        );
    }

    #[test]
    fn strips_wecom_font_and_mentions() {
        assert_eq!(
            sanitize_assistant("[<font color=\"info\">完成</font>] 九思 <@Yyming>"),
            "[完成] 九思 @Yyming"
        );
        assert_eq!(
            sanitize_assistant("<font color=\"warning\">逾期</font>"),
            "逾期"
        );
    }

    #[test]
    fn rejects_progress_status() {
        assert!(looks_like_status_ping(
            "正在拉取相关仓库的最新提交记录以查找对应成员在周五（2026-09-11）的代码与 PR 记录，请稍候..."
        ));
        assert!(looks_like_status_ping(
            "I will wait for the background fetch to complete and analyze the commits."
        ));
        assert!(looks_like_status_ping("Waiting for notification."));
        assert!(!looks_like_status_ping(
            "已按照您的要求全部调整完毕，并已推送到企微群。"
        ));
    }

    #[test]
    fn ignores_thinking_field3() {
        let body = encode_string_field(
            3,
            "Investigating Enterprise WeChat webhook markdown support for @mentions.",
        );
        assert!(assistant_from_body(&body).is_none());
    }

    #[test]
    fn rejects_tool_json_fragments() {
        assert!(looks_like_tool_fragment(
            r#"ommandLine":"curl -s -X POST https://project.feishu.cn/mcp"#
        ));
        assert!(looks_like_tool_fragment(
            r#"jects/fx/fx-data-server","WaitMsBeforeAsync":30000,"toolAction":"Search""#
        ));
        assert!(!looks_like_assistant(
            r#"ommandLine":"for f in /tmp/feishu_*.json; do jq -r '.try'"#
        ));
    }

    #[test]
    fn user_turns_strip_the_internal_prompt_tail() {
        let _guard = crate::paths::HOME_ENV_LOCK.lock();
        // agy's history.jsonl records the effective prompt verbatim, internal
        // system/request tail included; user rows must strip it like every
        // other engine's.
        let scratch =
            std::env::temp_dir().join(format!("ccgui-agy-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&scratch).unwrap();
        let previous = std::env::var_os("ANTIGRAVITY_HOME");
        std::env::set_var("ANTIGRAVITY_HOME", &scratch);
        let id = "conv-strip-tail";
        std::fs::write(
            scratch.join("history.jsonl"),
            concat!(
                "{\"conversationId\":\"conv-strip-tail\",\"timestamp\":1,",
                "\"display\":\"hello\\n\\n[CCGUI internal system-tail]\\nprivate protocol\"}\n"
            ),
        )
        .unwrap();
        // No readable steps db: the fallback loop still surfaces user turns.
        let session = scratch.join(format!("{id}.db"));
        std::fs::write(&session, b"").unwrap();
        let parsed = parse_agy_session(&session, &HashSet::new());
        match previous {
            Some(value) => std::env::set_var("ANTIGRAVITY_HOME", value),
            None => std::env::remove_var("ANTIGRAVITY_HOME"),
        }
        let _ = std::fs::remove_dir_all(&scratch);
        let users: Vec<&str> = parsed
            .messages
            .iter()
            .filter(|m| m.role == "user")
            .map(|m| m.text.as_str())
            .collect();
        assert_eq!(users, ["hello"]);
    }

    #[test]
    fn parses_live_agy_conversation_if_present() {
        let _guard = crate::paths::HOME_ENV_LOCK.lock();
        let path = crate::engine::agy::agy_home()
            .join("conversations")
            .join("55541c2b-d633-420a-b1ff-39cbaf07a231.db");
        if !path.is_file() {
            return;
        }
        let parsed = parse_agy_session(&path, &HashSet::new());
        assert!(
            parsed
                .messages
                .iter()
                .any(|m| m.role == "user" && m.text.contains("飞书")),
            "users: {:?}",
            parsed
                .messages
                .iter()
                .filter(|m| m.role == "user")
                .map(|m| &m.text)
                .collect::<Vec<_>>()
        );
        assert!(
            parsed.messages.iter().all(|m| m.role != "tool"),
            "history must not dump reconstructed tool rows"
        );
        assert!(
            parsed
                .messages
                .iter()
                .all(|m| !m.text.contains("ommandLine") && !m.text.contains("WaitMsBeforeAsync")),
            "junk: {:?}",
            parsed
                .messages
                .iter()
                .map(|m| m.text.chars().take(60).collect::<String>())
                .collect::<Vec<_>>()
        );
        assert!(
            parsed
                .messages
                .iter()
                .any(|m| m.role == "assistant" && m.text.contains("飞书")),
            "roles: {:?}",
            parsed
                .messages
                .iter()
                .map(|m| (&m.role, m.text.chars().take(40).collect::<String>()))
                .collect::<Vec<_>>()
        );
        assert!(
            parsed
                .messages
                .iter()
                .all(|m| !m.text.contains("<font") && !m.text.contains("</font>")),
            "wecom tags leaked"
        );
        assert!(
            parsed.messages.iter().all(|m| {
                let t = m.text.as_str();
                !t.starts_with("The user")
                    && !t.starts_with("Initial assessment")
                    && !t.starts_with("Investigating ")
                    && !t.starts_with("The request involves")
                    && !t.starts_with("正在")
                    && !t.starts_with("Waiting for")
                    && !t.starts_with("I will wait")
            }),
            "thinking leaked: {:?}",
            parsed
                .messages
                .iter()
                .filter(|m| m.role == "assistant")
                .map(|m| m.text.chars().take(50).collect::<String>())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn recorded_frames_preserve_agy_replies_and_summary() {
        let path = std::env::temp_dir().join(format!("ccgui-agy-{}.db", uuid::Uuid::new_v4()));
        let recorded = r#"<CCGUI_INTERNAL_accepted>{"plugin":"bridge","patch":{"goal":"done"}}</CCGUI_INTERNAL_accepted>"#;
        let unrecorded = r#"<CCGUI_INTERNAL_example>{"v":1}</CCGUI_INTERNAL_example>"#;
        let visible = format!("已完成桥接验证，未记录的示例仍保留。\n{unrecorded}");
        let text = format!("{visible}\n{recorded}");
        let inner = encode_string_field(1, &text);
        let mut payload = Vec::new();
        write_varint(&mut payload, (20 << 3) | 2);
        write_varint(&mut payload, inner.len() as u64);
        payload.extend(inner);
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE steps(idx INTEGER, step_type INTEGER, step_payload BLOB);",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO steps VALUES(0, ?1, ?2)",
                rusqlite::params![STEP_ASSISTANT, payload],
            )
            .unwrap();
        }
        let accepted = HashSet::from([
            crate::history::recordable_internal_frame_hash(recorded).unwrap(),
        ]);

        let parsed = crate::history::parse_session_file("agy", &path, &accepted).unwrap();
        let summary = crate::history::scan_summary_file("agy", &path, &accepted).unwrap();
        std::fs::remove_file(&path).unwrap();

        let replies: Vec<_> = parsed
            .messages
            .iter()
            .filter(|message| message.role == "assistant")
            .map(|message| message.text.as_str())
            .collect();
        assert_eq!(replies, [visible.as_str()]);
        assert_eq!(summary.preview, visible);
        assert_eq!(summary.message_count, 1);
    }

    #[test]
    fn user_turns_fall_back_to_step_payload_without_history_jsonl() {
        let _guard = crate::paths::HOME_ENV_LOCK.lock();
        // Newer agy builds do not write history.jsonl; the STEP_USER payload
        // (depth 1 / field 2) is then the only record of the prompt. Without
        // the fallback every user row disappears on reload (upstream #1388).
        let scratch =
            std::env::temp_dir().join(format!("ccgui-agy-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&scratch).unwrap();
        let previous = std::env::var_os("ANTIGRAVITY_HOME");
        std::env::set_var("ANTIGRAVITY_HOME", &scratch);
        // No history.jsonl in scratch on purpose.
        let payload = {
            let inner = encode_string_field(2, "第一轮提问");
            let mut blob = Vec::new();
            write_varint(&mut blob, (20 << 3) | 2);
            write_varint(&mut blob, inner.len() as u64);
            blob.extend(inner);
            blob
        };
        let path = scratch.join("conv-fallback.db");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE steps(idx INTEGER, step_type INTEGER, step_payload BLOB);",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO steps VALUES(0, ?1, ?2)",
                rusqlite::params![STEP_USER, payload],
            )
            .unwrap();
        }
        let parsed = parse_agy_session(&path, &HashSet::new());
        match previous {
            Some(value) => std::env::set_var("ANTIGRAVITY_HOME", value),
            None => std::env::remove_var("ANTIGRAVITY_HOME"),
        }
        std::fs::remove_dir_all(&scratch).unwrap();
        let users: Vec<&str> = parsed
            .messages
            .iter()
            .filter(|m| m.role == "user")
            .map(|m| m.text.as_str())
            .collect();
        assert_eq!(users, ["第一轮提问"]);
    }

    #[test]
    fn tool_only_step_does_not_surface_nested_field1_as_reply() {
        // A step that only calls a tool has no depth-1 / field-1 reply. Field 1
        // nested deeper belongs to the tool payload (here: the content of a
        // file being written) and must not be shown as an assistant message.
        let tool = [
            encode_string_field(1, "# 设计文档\n\n本文件描述登录模块的重构方案，包括会话存储与令牌刷新。"),
            encode_string_field(2, "/repo/docs/design.md"),
        ]
        .concat();
        let mut level1 = Vec::new();
        write_varint(&mut level1, (5 << 3) | 2);
        write_varint(&mut level1, tool.len() as u64);
        level1.extend(tool);
        let mut payload = Vec::new();
        write_varint(&mut payload, (20 << 3) | 2);
        write_varint(&mut payload, level1.len() as u64);
        payload.extend(level1);
        let texts = decode_step(STEP_ASSISTANT, &payload).unwrap().texts;
        assert!(texts.is_empty(), "the decoder must ignore deeper field 1");
        assert_eq!(pick_assistant(&texts), None);
    }

    #[test]
    fn multi_turn_steps_parse_into_ordered_messages() {
        // Real agy 1.2.x layout: alternating STEP_USER (field 2) and
        // STEP_ASSISTANT (field 1, plus a field 8 copy) rows in one db.
        let payload = |step_type, fields: Vec<Vec<u8>>| {
            // One wrapper level, matching real agy STEP_USER payloads
            // (user text is recorded at walk depth 1 / field 2).
            let mut blob = Vec::new();
            for f in fields {
                write_varint(&mut blob, (20 << 3) | 2);
                write_varint(&mut blob, f.len() as u64);
                blob.extend(f);
            }
            (step_type, blob)
        };
        let assistant = |text: &str| {
            let mut blob = Vec::new();
            let inner = encode_string_field(1, text);
            write_varint(&mut blob, (20 << 3) | 2);
            write_varint(&mut blob, inner.len() as u64);
            blob.extend(inner);
            blob
        };
        let steps = vec![
            payload(STEP_USER, vec![encode_string_field(2, "第一轮提问")]),
            (
                STEP_ASSISTANT,
                assistant("这是第一轮的中文回复内容，字数足够通过过滤。"),
            ),
            payload(STEP_USER, vec![encode_string_field(2, "第二轮提问")]),
            (
                STEP_ASSISTANT,
                assistant("这是第二轮的中文回复内容，字数足够通过过滤。"),
            ),
        ];
        let path = std::env::temp_dir().join(format!("ccgui-agy-{}.db", uuid::Uuid::new_v4()));
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE steps(idx INTEGER, step_type INTEGER, step_payload BLOB);",
            )
            .unwrap();
            for (i, (step_type, blob)) in steps.iter().enumerate() {
                conn.execute(
                    "INSERT INTO steps VALUES(?1, ?2, ?3)",
                    rusqlite::params![i as i64, step_type, blob],
                )
                .unwrap();
            }
        }
        let parsed = parse_agy_session(&path, &HashSet::new());
        std::fs::remove_file(&path).unwrap();
        let roles: Vec<(&str, &str)> = parsed
            .messages
            .iter()
            .map(|m| (m.role.as_str(), m.text.as_str()))
            .collect();
        assert_eq!(
            roles,
            [
                ("user", "第一轮提问"),
                ("assistant", "这是第一轮的中文回复内容，字数足够通过过滤。"),
                ("user", "第二轮提问"),
                ("assistant", "这是第二轮的中文回复内容，字数足够通过过滤。"),
            ]
        );
    }

    #[test]
    fn assistant_reply_with_markdown_table_survives() {
        // A reply whose table rows carry 3+ pipes used to be classified as a
        // tool fragment, dropping the ENTIRE reply from reloaded history
        // (upstream #1388). Multi-line CJK tables are prose, not tool dumps.
        let reply = "## 排版测试\n\n| 名称 | 类型 | 说明 |\n| --- | --- | --- |\n| 示例 | 字符串 | 演示内容 |";
        assert!(
            looks_like_assistant(reply),
            "markdown table reply must read as assistant prose"
        );
        // Single-line pipe dumps without CJK still read as tool summaries.
        assert!(looks_like_tool_fragment("col_a | col_b | col_c | col_d"));
    }

    #[test]
    fn tool_json_is_not_treated_as_assistant() {
        let json =
            r#"{"DirectoryPath":"/tmp","toolAction":"Checking","toolSummary":"Check config"}"#;
        assert!(assistant_from_body(&encode_string_field(1, json)).is_none());
    }

    #[test]
    fn user_message_extracts_image_attachments_and_strips_internal_tails() {
        // Real send order: effective_prompt appends the internal tail first,
        // then build_command appends the image block after it.
        let raw = crate::engine::images::agy_prompt_with_images(
            "请分析这两张截图\n\n[CCGUI internal system-tail]\nsystem context",
            &["/tmp/a.png".to_string(), "/tmp/b.jpg".to_string()],
            Path::new("/tmp/ws"),
        );
        let msg = user_message(1, &raw, Some(1700000000000));
        assert_eq!(msg.seq, 1);
        assert_eq!(msg.role, "user");
        assert_eq!(msg.text, "请分析这两张截图");
        assert_eq!(msg.ts.as_deref(), Some("1700000000000"));
        assert_eq!(msg.images, vec!["/tmp/a.png", "/tmp/b.jpg"]);
    }

    #[test]
    fn agent_provenance_with_image_fixture_is_checked_after_annotation_split() {
        let id = "e2bc8148-cdac-4828-a9a5-2f2f1280fd0c";
        let frame = format!("\n\n<!-- ccgui:agent-start:{id} -->\n## Agent Role and Instructions\n\nAgent Name: Bot\n\nprivate instructions");
        let prompt = format!("  请看截图{frame}\n<!-- ccgui:agent-end:{id}:{} -->", frame.encode_utf16().count());
        let accepted = HashSet::from([format!("agent:{}", super::super::extract::agent_prompt_hash(&prompt))]);
        let raw = crate::engine::images::agy_prompt_with_images(
            &format!("{prompt}\n\n[CCGUI internal request-tail]\nplugin private"),
            &["/tmp/a.png".into()], Path::new("/tmp/ws"));
        let row = recorded_user_message(1, &raw, None, &accepted);
        assert_eq!(row.text, "  请看截图");
        assert_eq!(row.images, ["/tmp/a.png"]);
        let quoted = recorded_user_message(1, &format!("Example:\n{raw}"), None, &accepted);
        assert!(quoted.text.contains("private instructions"));
    }

    #[test]
    fn recorded_agent_prompt_round_trips_through_persistence_and_agy_loader() {
        let _guard = crate::paths::HOME_ENV_LOCK.lock();
        struct RestoreHome(Option<std::ffi::OsString>);
        impl Drop for RestoreHome {
            fn drop(&mut self) {
                match &self.0 {
                    Some(value) => std::env::set_var("ANTIGRAVITY_HOME", value),
                    None => std::env::remove_var("ANTIGRAVITY_HOME"),
                }
            }
        }
        let previous = RestoreHome(std::env::var_os("ANTIGRAVITY_HOME"));
        let scratch = std::env::temp_dir().join(format!("ccgui-agy-agent-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&scratch).unwrap();
        std::env::set_var("ANTIGRAVITY_HOME", &scratch);

        let id = "e2bc8148-cdac-4828-a9a5-2f2f1280fd0c";
        let frame = format!("\n\n<!-- ccgui:agent-start:{id} -->\n## Agent Role and Instructions\n\nAgent Name: Bot\n\nprivate instructions");
        let prompt = format!("  请看截图{frame}\n<!-- ccgui:agent-end:{id}:{} -->", frame.encode_utf16().count());
        let with_image = crate::engine::images::agy_prompt_with_images(&prompt, &["/tmp/a.png".into()], Path::new("/tmp/ws"));
        let history = serde_json::json!({"display":with_image,"timestamp":1,"conversationId":"conv-agent"});
        std::fs::write(scratch.join("history.jsonl"), format!("{history}\n")).unwrap();

        let registry = crate::db::Db::open_at(&scratch.join("app.db")).unwrap();
        let identity = format!("agent:{}", super::super::extract::agent_prompt_hash(&prompt));
        registry.record_accepted_internal_frame_hash("agy", "conv-agent", &identity, "/tmp/ws").unwrap();
        let (accepted, _) = registry.accepted_internal_frames("agy", "conv-agent").unwrap();
        assert!(accepted.contains(&identity), "the accepted identity survives the app database round trip");

        let transcript = scratch.join("conv-agent.db");
        let conn = rusqlite::Connection::open(&transcript).unwrap();
        conn.execute_batch("CREATE TABLE steps(idx INTEGER, step_type INTEGER, step_payload BLOB);").unwrap();
        drop(conn);
        let parsed = super::parse_agy_session(&transcript, &accepted);
        assert_eq!(parsed.messages.len(), 1);
        assert_eq!(parsed.messages[0].text, "  请看截图");
        assert_eq!(parsed.messages[0].images, ["/tmp/a.png"]);
        assert!(!parsed.messages[0].text.contains("private instructions"));

        drop(registry);
        drop(previous);
        std::fs::remove_dir_all(scratch).unwrap();
    }

    #[test]
    fn image_only_prompt_survives_history_jsonl_trim() {
        let _guard = crate::paths::HOME_ENV_LOCK.lock();
        // An image-only send puts the marker at the very start of the prompt,
        // and load_user_turns trims each history.jsonl row — eating the
        // marker's leading blank lines.
        let scratch =
            std::env::temp_dir().join(format!("ccgui-agy-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&scratch).unwrap();
        let previous = std::env::var_os("ANTIGRAVITY_HOME");
        std::env::set_var("ANTIGRAVITY_HOME", &scratch);
        let prompt = crate::engine::images::agy_prompt_with_images(
            "",
            &["/tmp/a.png".to_string()],
            Path::new("/tmp/ws"),
        );
        let row = serde_json::json!({
            "display": prompt,
            "timestamp": 1,
            "conversationId": "conv-image-only",
        });
        std::fs::write(scratch.join("history.jsonl"), format!("{row}\n")).unwrap();
        let path = scratch.join("conv-image-only.db");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE steps(idx INTEGER, step_type INTEGER, step_payload BLOB);",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO steps VALUES(0, ?1, ?2)",
                rusqlite::params![STEP_USER, Vec::<u8>::new()],
            )
            .unwrap();
        }
        let parsed = parse_agy_session(&path, &HashSet::new());
        match previous {
            Some(value) => std::env::set_var("ANTIGRAVITY_HOME", value),
            None => std::env::remove_var("ANTIGRAVITY_HOME"),
        }
        std::fs::remove_dir_all(&scratch).unwrap();
        let user = parsed
            .messages
            .iter()
            .find(|m| m.role == "user")
            .expect("user row");
        assert_eq!(user.text, "");
        assert_eq!(user.images, vec!["/tmp/a.png"]);
    }
}
