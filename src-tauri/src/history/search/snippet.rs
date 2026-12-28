use super::SnippetPart;

/// Chars of context kept on each side of the first match in a LIKE-path
/// snippet (agentsview uses the same radius for its content search).
const SNIPPET_RADIUS: usize = 60;

/// snippet() marker bytes: control chars cannot appear in a chat message in
/// practice, so unlike agentsview's literal `<mark>` these can never be
/// forged by message content into a spurious highlight.
const MARK_OPEN: char = '\u{1}';
const MARK_CLOSE: char = '\u{2}';

/// Split a snippet() result on the control-char markers into render-safe
/// segments. Manual scan (not str::split) so marker parity survives empty
/// or forged marker runs.
pub(super) fn split_marks(snippet: &str) -> Vec<SnippetPart> {
    fn flush(parts: &mut Vec<SnippetPart>, buf: &mut String, marked: bool) {
        if !buf.is_empty() {
            parts.push(SnippetPart {
                text: std::mem::take(buf),
                marked,
            });
        }
    }
    let mut parts = Vec::new();
    let mut buf = String::new();
    let mut marked = false;
    for ch in snippet.chars() {
        match ch {
            c if c == MARK_OPEN => {
                flush(&mut parts, &mut buf, marked);
                marked = true;
            }
            c if c == MARK_CLOSE => {
                flush(&mut parts, &mut buf, marked);
                marked = false;
            }
            _ => buf.push(ch),
        }
    }
    flush(&mut parts, &mut buf, marked);
    parts
}

/// Case-insensitive char compare with index alignment preserved: one char
/// in, one char out (multi-char case folds like ẞ→ss compare by their first
/// char — highlight-only approximation, never affects matching itself).
pub(super) fn lower_chars(text: &str) -> Vec<char> {
    text.chars()
        .map(|c| c.to_lowercase().next().unwrap_or(c))
        .collect()
}

fn find_from(haystack: &[char], needle: &[char], from: usize) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    (from..=haystack.len() - needle.len()).find(|&i| haystack[i..i + needle.len()] == *needle)
}

/// Rust-side snippet for the LIKE path: window around the earliest match,
/// every token occurrence marked. Same ±60-char radius as agentsview's
/// Go-side content snippet.
pub(super) fn like_snippet(text: &str, needles: &[Vec<char>]) -> Vec<SnippetPart> {
    let lower = lower_chars(text);
    let first = needles.iter().filter_map(|n| find_from(&lower, n, 0)).min();
    let Some(first) = first else {
        // Row matched in SQL but not here (exotic case fold): show the head.
        let head: String = text.chars().take(SNIPPET_RADIUS * 2).collect();
        return vec![SnippetPart {
            text: head,
            marked: false,
        }];
    };
    let start = first.saturating_sub(SNIPPET_RADIUS);
    let end = (first + SNIPPET_RADIUS * 2).min(lower.len());
    let window: String = text.chars().skip(start).take(end - start).collect();
    let window_lower = lower_chars(&window);

    // Mark every occurrence of every token inside the window; overlaps keep
    // the earliest match (later token starting inside a marked run resumes
    // after it).
    let mut marks: Vec<(usize, usize)> = Vec::new();
    for needle in needles {
        let mut from = 0;
        while let Some(pos) = find_from(&window_lower, needle, from) {
            let to = pos + needle.len();
            marks.push((pos, to));
            from = to;
        }
    }
    marks.sort_unstable();
    let mut parts: Vec<SnippetPart> = Vec::new();
    let mut cursor = 0usize;
    let win_chars: Vec<char> = window.chars().collect();
    let push = |range: std::ops::Range<usize>, marked: bool, parts: &mut Vec<SnippetPart>| {
        if range.start < range.end {
            let text: String = win_chars[range].iter().collect();
            if let Some(last) = parts.last_mut() {
                if last.marked == marked {
                    last.text.push_str(&text);
                    return;
                }
            }
            parts.push(SnippetPart { text, marked });
        }
    };
    for (from, to) in marks {
        if from < cursor {
            continue;
        }
        push(cursor..from, false, &mut parts);
        push(from..to, true, &mut parts);
        cursor = to;
    }
    push(cursor..win_chars.len(), false, &mut parts);
    if start > 0 {
        parts.insert(
            0,
            SnippetPart {
                text: "…".to_string(),
                marked: false,
            },
        );
    }
    if end < lower.len() {
        parts.push(SnippetPart {
            text: "…".to_string(),
            marked: false,
        });
    }
    parts
}

#[cfg(test)]
mod tests;
