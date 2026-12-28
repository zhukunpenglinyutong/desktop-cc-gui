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
    if matches!(row.role.as_str(), COMPACT_SUMMARY_ROLE | "context_summary") {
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

// A '<' inside the JSON payload or closing tag still belongs to the open
// frame. Skip complete frames before looking for a partial opening prefix.
fn unfinished_frame(text: &str) -> Option<&str> {
    let mut rest = text;
    while let Some(start) = rest.find(INTERNAL_FRAME_OPEN) {
        let candidate = &rest[start..];
        let Some((nonce, body)) = candidate[INTERNAL_FRAME_OPEN.len()..].split_once('>') else {
            return Some(candidate);
        };
        if !valid_internal_nonce(nonce) {
            rest = body;
            continue;
        }
        let close = format!("</CCGUI_INTERNAL_{nonce}>");
        let Some((_, tail)) = body.split_once(close.as_str()) else {
            return Some(candidate);
        };
        rest = tail;
    }
    let suffix = &rest[rest.rfind('<')?..];
    INTERNAL_FRAME_OPEN.starts_with(suffix).then_some(suffix)
}

/// Buffer only an unfinished marker in contiguous assistant rows of one request.
/// Preserve row boundaries and source line numbers on both sides of the marker.
#[derive(Default)]
pub(super) struct SplitFrame {
    rows: Vec<(usize, LineRow)>,
    text: String,
}

impl SplitFrame {
    pub(super) fn flush(
        &mut self,
        hashes: &HashSet<String>,
        consume: &mut impl FnMut(usize, LineRow),
    ) {
        for (line, row) in self.rows.drain(..) {
            if let Some(row) = normalize_extracted_row(row, hashes) {
                consume(line, row);
            }
        }
        self.text.clear();
    }

    pub(super) fn accept(
        &mut self,
        line: usize,
        mut row: LineRow,
        hashes: &HashSet<String>,
        consume: &mut impl FnMut(usize, LineRow),
    ) {
        if hashes.is_empty()
            || row.role != "assistant"
            || self
                .rows
                .first()
                .is_some_and(|(_, first)| first.request_scope != row.request_scope)
            || self.rows.len() >= 128
            || self.text.len() + row.text.len() > MAX_RECORDED_FRAME_BYTES
        {
            self.flush(hashes, consume);
        }
        if !hashes.is_empty() && row.role == "assistant" && !self.rows.is_empty() {
            let prior = self.text.len();
            self.text.push_str(&row.text);
            if let Some(end) = self.text.find('>') {
                let opening = &self.text[..end];
                if let Some(nonce) = opening
                    .strip_prefix(INTERNAL_FRAME_OPEN)
                    .filter(|s| valid_internal_nonce(s))
                {
                    let close = format!("</CCGUI_INTERNAL_{nonce}>");
                    if let Some(at) = self.text.find(&close) {
                        let limit = at + close.len();
                        if hashes.contains(&internal_frame_hash(&self.text[..limit])) {
                            let (first_line, mut first) = self.rows.remove(0);
                            first.text.truncate(
                                first.text.len()
                                    - (prior
                                        - self
                                            .rows
                                            .iter()
                                            .map(|(_, r)| r.text.len())
                                            .sum::<usize>()),
                            );
                            self.rows.clear();
                            if first.has_content() {
                                self.rows.push((first_line, first));
                            }
                            row.text.drain(..limit - prior);
                        }
                        self.flush(hashes, consume);
                        if !row.has_content() {
                            return;
                        }
                    }
                } else {
                    self.flush(hashes, consume);
                }
            }
            if !self.rows.is_empty() {
                self.rows.push((line, row));
                return;
            }
        }
        if !hashes.is_empty() && row.role == "assistant" {
            if let Some(suffix) =
                unfinished_frame(&row.text).filter(|s| s.len() <= MAX_RECORDED_FRAME_BYTES)
            {
                self.text.push_str(suffix);
                self.rows.push((line, row));
                return;
            }
        }
        if let Some(row) = normalize_extracted_row(row, hashes) {
            consume(line, row);
        }
    }
}

#[test]
fn split_marker_preserves_surrounding_rows_at_every_character_boundary() {
    let frame = r#"<CCGUI_INTERNAL_sample>{"text":"结果 < 3"}</CCGUI_INTERNAL_sample>"#;
    let hashes = HashSet::from([internal_frame_hash(frame)]);
    for (cut, _) in frame.char_indices().skip(1) {
        let (left, right) = frame.split_at(cut);
        let mut split = SplitFrame::default();
        let mut output = Vec::new();
        let mut collect = |line, row: LineRow| output.push((line, row.text));
        for (line, text) in [(7, format!("前{left}")), (8, format!("{right}后"))] {
            split.accept(
                line,
                LineRow::new("assistant", text, None),
                &hashes,
                &mut collect,
            );
        }
        split.flush(&hashes, &mut collect);
        assert_eq!(
            output,
            [(7, "前".to_string()), (8, "后".to_string())],
            "{cut}"
        );
    }
}
