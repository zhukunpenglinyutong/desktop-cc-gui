use super::{HashSet, LineRow, Value, COMPACT_SUMMARY_ROLE};
use sha2::{Digest, Sha256};

const INTERNAL_PROMPT_MARKERS: [&str; 2] = [
    "\n\n[CCGUI internal system-tail]\n",
    "\n\n[CCGUI internal request-tail]\n",
];

/// agy records the full effective prompt (internal tail included) in its own
/// history, so its user turns strip through the same helper every other
/// engine's user rows already pass through.
pub(in crate::history) fn strip_internal_prompt_tail(text: &str) -> &str {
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
    serde_json::from_str::<Value>(payload).ok()?;
    Some(internal_frame_hash(frame))
}

/// Hide only those internal frames whose exact identities a live capture
/// validator accepted. `text` comes back untouched, without allocating, when
/// no identity is recorded or the row carries no frame marker at all — the
/// case for every ordinary assistant row the scanner walks.
pub(in crate::history) fn strip_recorded_internal_frames(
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
/// Remove host-only prompt tails and only those internal frames whose exact
/// identities were accepted by a live capture validator.
pub(super) fn normalize_extracted_row(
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
    let visible = strip_internal_prompt_tail(&row.text);
    let text = crate::history::clean_user_turn(visible);
    if crate::history::is_injected_user_context(&text) {
        return None;
    }
    row.text = text;
    row.has_content().then_some(row)
}
