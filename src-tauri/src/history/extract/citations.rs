use regex::Regex;
use std::sync::LazyLock;

const OPEN: &str = "<oai-mem-citation>";
const CLOSE: &str = "</oai-mem-citation>";

static FENCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^ {0,3}(?:(?:[-+*]|[0-9]{1,9}[.)])[ \t]+)?(`{3,}|~{3,})(.*)$").unwrap()
});
static RANGE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*[0-9]+\s*-\s*[0-9]+\s*$").unwrap());

fn valid_entries(entries: &str) -> bool {
    for line in entries.lines() {
        let mut rest = line.trim();
        while !rest.is_empty() {
            let Some((location, note)) = rest.split_once("|note=[") else {
                return false;
            };
            let Some((path, range)) = location.rsplit_once(':') else {
                return false;
            };
            let Some((_, tail)) = note.split_once(']') else {
                return false;
            };
            if path.is_empty()
                || !RANGE.is_match(range)
                || (!tail.is_empty() && !tail.starts_with(char::is_whitespace))
            {
                return false;
            }
            rest = tail.trim_start();
        }
    }
    true
}

fn valid_citation(block: &str) -> bool {
    let Some(body) = block
        .strip_prefix(OPEN)
        .and_then(|s| s.trim_end().strip_suffix(CLOSE))
    else {
        return false;
    };
    let mut body = body.trim();
    let mut entries = None;
    if let Some(inner) = body.strip_prefix("<citation_entries>") {
        let Some((sources, tail)) = inner.split_once("</citation_entries>") else {
            return false;
        };
        if !valid_entries(sources) {
            return false;
        }
        entries = Some(sources.trim());
        body = tail.trim();
    }
    for (open, close) in [
        ("<thread_ids>", "</thread_ids>"),
        ("<rollout_ids>", "</rollout_ids>"),
    ] {
        if let Some(ids) = body.strip_prefix(open).and_then(|s| s.strip_suffix(close)) {
            return !ids.contains(['<', '>']) && (entries.is_some() || !ids.trim().is_empty());
        }
    }
    body.is_empty() && entries.is_some_and(|sources| !sources.is_empty())
}

// The chat view uses the same cases in tests/fixtures/codex-citations.json.
// Locate possible footers in one pass so repeated sources never rescan the answer.
fn citation_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![];
    let mut fence: Option<(u8, usize)> = None;
    let mut ticks = 0;
    let mut offset = 0;
    for line in text.split('\n') {
        let start = offset;
        offset += line.len() + 1;
        let line = line.trim_end_matches('\r');
        if let Some(caps) = FENCE.captures(line) {
            let marker = caps[1].as_bytes();
            let kind = marker[0];
            match fence {
                Some((open, len))
                    if kind == open && marker.len() >= len && caps[2].trim().is_empty() =>
                {
                    fence = None;
                    continue;
                }
                None if kind != b'`' || !caps[2].contains('`') => {
                    fence = Some((kind, marker.len()));
                    ticks = 0;
                    continue;
                }
                _ => {}
            }
        }
        if fence.is_some() {
            continue;
        }
        let plain = line.trim_start_matches(' ');
        let indent = line.len() - plain.len();
        if ticks == 0 && indent <= 3 && plain.starts_with(OPEN) {
            starts.push(start + indent);
        }
        if line.trim().is_empty() {
            ticks = 0;
        }
        if !line.contains('`') {
            continue;
        }
        let mut bytes = line.bytes().peekable();
        while let Some(byte) = bytes.next() {
            if byte == b'\\' {
                bytes.next();
            } else if byte == b'`' {
                let mut len = 1;
                while bytes.next_if_eq(&b'`').is_some() {
                    len += 1;
                }
                if ticks == 0 {
                    ticks = len;
                } else if ticks == len {
                    ticks = 0;
                }
            }
        }
    }
    starts
}

pub(in crate::history) fn visible_codex_answer(text: &str) -> &str {
    if !text.trim_end().ends_with(CLOSE) {
        return text;
    }
    let mut end = text.len();
    for start in citation_starts(text).into_iter().rev() {
        if !valid_citation(&text[start..end]) {
            break;
        }
        end = start;
    }
    if end == text.len() {
        text
    } else {
        text[..end].trim_end()
    }
}
