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

pub(super) fn parse_agy_session(path: &Path, accepted: &HashSet<String>) -> ParsedSession {
    read_agy_session(path, accepted, false).expect("tolerant AGY reader")
}

pub(super) fn parse_agy_session_for_export(
    path: &Path,
    accepted: &HashSet<String>,
) -> Result<ParsedSession, String> {
    read_agy_session(path, accepted, true)
}

pub(super) fn read_agy_session(
    path: &Path,
    accepted: &HashSet<String>,
    strict: bool,
) -> Result<ParsedSession, String> {
    let id = conversation_id(path);
    let mut users = if strict {
        load_user_turns_strict(id.as_deref())?
    } else {
        load_user_turns(id.as_deref())
    };
    let steps = if strict {
        Some(load_steps_strict(path)?)
    } else {
        load_steps(path)
    };
    if let Some(ref steps) = steps {
        let count = steps.iter().filter(|step| step.kind == STEP_USER).count();
        if strict && users.len() > count {
            return Err("export_incomplete".into());
        }
        if users.len() < count {
            users.clear();
        }
        if strict
            && users.is_empty()
            && steps
                .iter()
                .any(|step| step.kind == STEP_USER && step.texts.is_empty())
        {
            return Err("export_incomplete".into());
        }
    }
    let mut parsed = build_agy_session(steps, users, accepted);
    if strict {
        for msg in &mut parsed.messages {
            if !msg.images.is_empty() {
                msg.role.image_count = Some(msg.images.len() as u32);
                msg.images.clear();
            }
        }
    }
    Ok(parsed)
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
                        messages.push(recorded_user_message(
                            seq,
                            &turn.text,
                            turn.ts_ms,
                            accepted_internal_frames,
                        ));
                    }
                }
                STEP_ASSISTANT => {
                    // The decoder selected visible field 1. Never classify
                    // literal JSON or code as a tool based on its content.
                    if !accepted_internal_frames.is_empty() {
                        for text in &mut texts {
                            *text = super::extract::strip_recorded_internal_frames(
                                std::mem::take(text),
                                accepted_internal_frames,
                            );
                        }
                    }
                    for text in texts {
                        if !text.trim().is_empty() {
                            seq += 1;
                            messages.push(plain_message(
                                seq,
                                "assistant",
                                sanitize_assistant(&text),
                                None,
                            ));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    // Conversation db unreadable / older than the prompt log: still show users.
    for turn in user_iter {
        seq += 1;
        messages.push(recorded_user_message(
            seq,
            &turn.text,
            turn.ts_ms,
            accepted_internal_frames,
        ));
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
        Err(error) => {
            return Err(format!(
                "incomplete agy history {}: {error}",
                path.display()
            ))
        }
    };
    let mut out = Vec::new();
    for (line, raw) in text.lines().enumerate() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let row = serde_json::from_str::<HistoryLine>(trimmed).map_err(|error| {
            format!(
                "incomplete agy history {} line {}: {error}",
                path.display(),
                line + 1
            )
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
        let malformed = || {
            format!(
                "incomplete agy transcript {} step {idx}: malformed protobuf payload",
                path.display()
            )
        };
        let payload = row
            .get_ref(2)
            .map_err(db_error)?
            .as_blob()
            .map_err(|_| malformed())?;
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
    Some(
        rows.flatten()
            .map(|(kind, payload)| {
                decode_step(kind, &payload).unwrap_or_else(|_| Step {
                    kind,
                    texts: Vec::new(),
                })
            })
            .collect(),
    )
}

fn plain_message(seq: i64, role: &str, text: String, ts_ms: Option<i64>) -> Message {
    Message {
        seq,
        role: role.into(),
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

fn recorded_user_message(
    seq: i64,
    raw_text: &str,
    ts_ms: Option<i64>,
    accepted: &HashSet<String>,
) -> Message {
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
    let (visible, badge) =
        super::extract::strip_recorded_agent_prompt_with_badge(visible_text, accepted);
    let visible = super::extract::strip_internal_prompt_tail(&visible);
    let mut msg = plain_message(seq, "user", visible.to_string(), ts_ms);
    msg.role.agent_badge = badge;
    msg.images = images;
    msg
}

// Legacy unstructured-candidate helpers remain for the protocol unit tests.
// Decoded visible fields do not need that heuristic classification.
#[cfg(test)]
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

#[cfg(test)]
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

#[cfg(test)]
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
    let pipe_dump = text.matches('|').count() >= 3 && !text.contains('\n') && !has_cjk(text);
    MARKERS.iter().any(|m| text.contains(m)) || pipe_dump
}

#[cfg(test)]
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

#[cfg(test)]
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

mod protocol;
use protocol::decode_step;
#[cfg(test)]
use protocol::is_clean_text;
#[cfg(test)]
mod tests;
