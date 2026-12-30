use super::{AgentBadge, HashSet, LineRow, Value, COMPACT_SUMMARY_ROLE};
use sha2::{Digest, Sha256};

const INTERNAL_PROMPT_MARKERS: [&str; 2] = [
    "\n\n[CCGUI internal system-tail]\n",
    "\n\n[CCGUI internal request-tail]\n",
];
const INTERNAL_PROMPT_MARKERS_CRLF: [&str; 2] = [
    "\r\n\r\n[CCGUI internal system-tail]\r\n",
    "\r\n\r\n[CCGUI internal request-tail]\r\n",
];

/// agy records the full effective prompt (internal tail included) in its own
/// history, so its user turns strip through the same helper every other
/// engine's user rows already pass through.
pub(in crate::history) fn strip_internal_prompt_tail(text: &str) -> &str {
    if !text.contains("[CCGUI internal ") {
        return text;
    }
    // effective_prompt appends two line breaks, a complete marker line and
    // a nonempty contribution. Ignore example lines inside Markdown fences.
    let mut fence: Option<(u8, usize)> = None;
    let mut offset: usize = 0;
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\r', '\n']);
        let trimmed = body.trim_start_matches(' ');
        if let Some(byte @ (b'`' | b'~')) = trimmed.bytes().next() {
            let width = trimmed.bytes().take_while(|b| *b == byte).count();
            if width >= 3 {
                match fence {
                    Some((ch, min))
                        if ch == byte && width >= min && trimmed[width..].trim().is_empty() =>
                    {
                        fence = None
                    }
                    None if byte != b'`' || !trimmed[width..].contains('`') => {
                        fence = Some((byte, width))
                    }
                    _ => {}
                }
            }
        } else if fence.is_none() && body.starts_with("[CCGUI internal ") {
            for marker in INTERNAL_PROMPT_MARKERS
                .iter()
                .chain(&INTERNAL_PROMPT_MARKERS_CRLF)
            {
                let prefix = marker.find('[').unwrap();
                if let Some(index) = offset.checked_sub(prefix) {
                    if text
                        .get(index..)
                        .and_then(|suffix| suffix.strip_prefix(marker))
                        .is_some_and(|rest| !rest.trim().is_empty())
                    {
                        return &text[..index];
                    }
                }
            }
        }
        offset += line.len();
    }
    text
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

/// Prompt identity canonicalizes text line endings only. Never trim or fold
/// whitespace: a changed user body must not authorize a private frame.
pub(crate) fn normalize_text_line_endings(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

pub(crate) fn agent_prompt_hash(prompt: &str) -> String {
    internal_frame_hash(&normalize_text_line_endings(prompt))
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
    let payload = serde_json::from_str::<Value>(payload).ok()?;
    if nonce == "agentpromptv1" {
        let hash = payload.get("ccguiAgentPromptHash")?.as_str()?;
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        return Some(format!("agent:{hash}"));
    }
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
/// Agent provenance is the exact host-sent prompt, not a generated-looking marker.
/// Old transcripts without a recorded identity are preserved, including templates.
pub(crate) fn strip_recorded_agent_prompt(text: &str, accepted: &HashSet<String>) -> String {
    strip_recorded_agent_prompt_with_badge(text, accepted).0
}

pub(in crate::history) fn strip_recorded_agent_prompt_with_badge(
    text: &str,
    accepted: &HashSet<String>,
) -> (String, Option<AgentBadge>) {
    if accepted.is_empty() || !text.contains("<!-- ccgui:agent-end:") {
        return (text.to_owned(), None);
    }
    let normalized = normalize_text_line_endings(text);
    if let Some(stripped) = verified_agent_prompt_prefix(&normalized, accepted) {
        return stripped;
    }
    if let Some(unspaced) = agy_safe_prompt_arg_unwrap(&normalized) {
        if let Some(stripped) = verified_agent_prompt_prefix(unspaced, accepted) {
            return stripped;
        }
    }
    if let Some(inner) = grok_user_query_inner(&normalized) {
        if let Some(stripped) = verified_agent_prompt_prefix(inner, accepted) {
            return stripped;
        }
        if let Some(unspaced) = agy_safe_prompt_arg_unwrap(inner) {
            if let Some(stripped) = verified_agent_prompt_prefix(unspaced, accepted) {
                return stripped;
            }
        }
    }
    (text.to_string(), None)
}

fn verified_agent_prompt_prefix(
    candidate: &str,
    accepted: &HashSet<String>,
) -> Option<(String, Option<AgentBadge>)> {
    // A pasted body or the bot itself can quote an internal marker. Only an
    // actual suffix following the complete frame may be omitted from the hash.
    let candidate = if let Some((_, footer)) = candidate.rsplit_once("\n<!-- ccgui:agent-end:") {
        let end = candidate.len() - footer.len() + footer.find(" -->")? + " -->".len();
        let suffix = &candidate[end..];
        if !suffix.is_empty()
            && !INTERNAL_PROMPT_MARKERS
                .iter()
                .any(|marker| suffix.starts_with(marker))
        {
            return None;
        }
        &candidate[..end]
    } else {
        return None;
    };
    if !accepted.contains(&format!("agent:{}", agent_prompt_hash(candidate))) {
        return None;
    }
    let (body, end) = candidate.rsplit_once("\n<!-- ccgui:agent-end:")?;
    let end = end.strip_suffix(" -->")?;
    let (id, length) = end.split_once(':')?;
    if uuid::Uuid::parse_str(id).is_err() {
        return None;
    }
    let length = length.parse::<usize>().ok()?;
    let prefix = format!("\n\n<!-- ccgui:agent-start:{id} -->\n");
    let start = body.rfind(&prefix)?;
    if body[start..].encode_utf16().count() != length {
        return None;
    }
    let block = &body[start + prefix.len()..];
    let badge = parse_agent_badge(block);
    Some((body[..start].to_string(), badge))
}

fn parse_agent_badge(block: &str) -> Option<AgentBadge> {
    // Read only the header slots emitted by buildBotBlock. Never search
    // the instructions for a line that happens to look like metadata.
    let mut fields = block
        .strip_prefix("## Agent Role and Instructions\n\n")?
        .split("\n\n");
    let field = |line: &str, prefix: &str| {
        line.strip_prefix(prefix)
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.contains('\n'))
            .map(str::to_owned)
    };
    let name = field(fields.next()?, "Agent Name:")?;
    let icon = fields.next().unwrap_or_default();
    let (icon, bot_id) = if icon.starts_with("Agent Icon:") {
        (field(icon, "Agent Icon:"), fields.next())
    } else {
        (None, Some(icon))
    };
    Some(AgentBadge {
        name,
        icon,
        bot_id: bot_id.and_then(|value| field(value, "Bot Id:")),
    })
}

/// agy records `safe_prompt_arg` output verbatim: a single leading space is
/// added only when the prompt starts with `-` or `@`. Strip that artifact only
/// after the exact prompt hash authorizes the candidate.
fn agy_safe_prompt_arg_unwrap(text: &str) -> Option<&str> {
    let rest = text.strip_prefix(' ')?;
    (rest.starts_with('@') || rest.starts_with('-')).then_some(rest)
}

/// Grok wraps the submitted prompt as
/// `<image_files>...</image_files>\n\n<user_query>...</user_query>`. Require
/// the exact whole-text envelope so quoted templates and user whitespace stay.
fn grok_user_query_inner(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("<image_files>")?;
    let (_, query) = rest.split_once("</image_files>\n\n<user_query>")?;
    query.strip_suffix("</user_query>")
}

#[cfg(test)]
mod agent_provenance_tests {
    use super::*;

    fn accepted_prompt(prompt: &str) -> HashSet<String> {
        let record = format!(
            "<CCGUI_INTERNAL_agentpromptv1>{}</CCGUI_INTERNAL_agentpromptv1>",
            serde_json::json!({"ccguiAgentPromptHash": internal_frame_hash(prompt)})
        );
        HashSet::from([recordable_internal_frame_hash(&record).unwrap()])
    }

    #[test]
    fn only_the_exact_recorded_prompt_loses_its_host_tail() {
        let id = "e2bc8148-cdac-4828-a9a5-2f2f1280fd0c";
        let frame = format!("\n\n<!-- ccgui:agent-start:{id} -->\n## Agent Role and Instructions\n\nAgent Name: Bot\n\nprivate");
        let prompt = format!(
            "Question\n```ts\n你好{frame}\n<!-- ccgui:agent-end:{id}:{} -->",
            frame.encode_utf16().count()
        );
        let record = format!(
            "<CCGUI_INTERNAL_agentpromptv1>{}</CCGUI_INTERNAL_agentpromptv1>",
            serde_json::json!({"ccguiAgentPromptHash":internal_frame_hash(&prompt)})
        );
        let accepted = HashSet::from([recordable_internal_frame_hash(&record).unwrap()]);
        assert_eq!(
            strip_recorded_agent_prompt(&prompt, &accepted),
            "Question\n```ts\n你好"
        );
        assert_eq!(
            strip_recorded_agent_prompt(&prompt, &HashSet::new()),
            prompt
        );
        let quoted = format!("Example template:\n{prompt}");
        assert_eq!(strip_recorded_agent_prompt(&quoted, &accepted), quoted);
        assert_eq!(
            strip_recorded_agent_prompt(&prompt.replace("\n", "\r\n"), &accepted),
            "Question\n```ts\n你好"
        );
        let long_prompt = format!("{}{prompt}", "\"\\你好".repeat(100_000));
        let record = format!(
            "<CCGUI_INTERNAL_agentpromptv1>{}</CCGUI_INTERNAL_agentpromptv1>",
            serde_json::json!({"ccguiAgentPromptHash":internal_frame_hash(&long_prompt)})
        );
        assert!(record.len() < 256);
        let long_accepted = HashSet::from([recordable_internal_frame_hash(&record).unwrap()]);
        assert!(strip_recorded_agent_prompt(&long_prompt, &long_accepted)
            .ends_with("Question\n```ts\n你好"));
        assert_eq!(
            strip_recorded_agent_prompt(
                &format!("{prompt}\n\n[CCGUI internal request-tail]\nplugin"),
                &accepted
            ),
            "Question\n```ts\n你好"
        );
        let quoted_marker = prompt.replace(
            "private",
            "private\n\n[CCGUI internal request-tail]\nexample",
        );
        let (body, _) = quoted_marker
            .rsplit_once("\n<!-- ccgui:agent-end:")
            .unwrap();
        let len = body[body.find("\n\n<!-- ccgui:agent-start:").unwrap()..]
            .encode_utf16()
            .count();
        let framed = format!("{body}\n<!-- ccgui:agent-end:{id}:{len} -->");
        let registered = accepted_prompt(&framed);
        let sent = format!("{framed}\n\n[CCGUI internal request-tail]\nplugin");
        assert_eq!(
            strip_recorded_agent_prompt(&sent, &registered),
            "Question\n\x60\x60\x60ts\n你好"
        );
        let after = format!("{prompt}\nReal question");
        assert_eq!(strip_recorded_agent_prompt(&after, &accepted), after);
    }

    #[test]
    fn grok_wrapper_is_unwrapped_only_for_the_exact_recorded_prompt() {
        let id = "2f8e5c6a-3b7d-4a91-9c14-7d2e8f0a1b23";
        let frame = format!("\n\n<!-- ccgui:agent-start:{id} -->\n## Agent Role and Instructions\n\nAgent Name: Bot\n\nprivate");
        let visible = "  Question\t\n```ts\n你好  ";
        let prompt = format!(
            "{visible}{frame}\n<!-- ccgui:agent-end:{id}:{} -->",
            frame.encode_utf16().count()
        );
        let accepted = accepted_prompt(&prompt);
        let wrapped = format!(
            "<image_files>\n1. /tmp/a.png\n</image_files>\n\n<user_query>{prompt}</user_query>"
        );
        assert_eq!(strip_recorded_agent_prompt(&wrapped, &accepted), visible);
        assert_eq!(
            strip_recorded_agent_prompt(&wrapped.replace('\n', "\r\n"), &accepted),
            visible
        );

        let quoted = format!("Example template:\n{wrapped}");
        assert_eq!(strip_recorded_agent_prompt(&quoted, &accepted), quoted);
        let padded = format!("{wrapped}\n");
        assert_eq!(strip_recorded_agent_prompt(&padded, &accepted), padded);

        let literal = format!("Example template:\n{wrapped}");
        let literal_prompt = format!(
            "{literal}{frame}\n<!-- ccgui:agent-end:{id}:{} -->",
            frame.encode_utf16().count()
        );
        let literal_accepted = accepted_prompt(&literal_prompt);
        let outer = format!(
            "<image_files>1. /tmp/b.png</image_files>\n\n<user_query>{literal_prompt}</user_query>"
        );
        assert_eq!(
            strip_recorded_agent_prompt(&outer, &literal_accepted),
            literal
        );
    }

    #[test]
    fn agy_safe_prompt_arg_space_is_unwrapped_without_trimming_user_whitespace() {
        let id = "7d2e8f0a-1b23-4c45-8d67-9e0fa1b2c3d4";
        let frame = format!("\n\n<!-- ccgui:agent-start:{id} -->\n## Agent Role and Instructions\n\nAgent Name: Bot\n\nprivate");
        let visible = "@src/main.rs 请检查";
        let prompt = format!(
            "{visible}{frame}\n<!-- ccgui:agent-end:{id}:{} -->",
            frame.encode_utf16().count()
        );
        let accepted = accepted_prompt(&prompt);
        let spaced = format!(" {prompt}");
        assert_eq!(strip_recorded_agent_prompt(&spaced, &accepted), visible);

        let typed_space = format!(
            " @typed{frame}\n<!-- ccgui:agent-end:{id}:{} -->",
            frame.encode_utf16().count()
        );
        let typed_accepted = accepted_prompt(&typed_space);
        assert_eq!(
            strip_recorded_agent_prompt(&typed_space, &typed_accepted),
            " @typed"
        );

        let own_space = format!(
            "  @src/main.rs 保留缩进{frame}\n<!-- ccgui:agent-end:{id}:{} -->",
            frame.encode_utf16().count()
        );
        let own_accepted = accepted_prompt(&own_space);
        assert_eq!(
            strip_recorded_agent_prompt(&own_space, &own_accepted),
            "  @src/main.rs 保留缩进"
        );

        let two_spaces = format!("  {prompt}");
        assert_eq!(
            strip_recorded_agent_prompt(&two_spaces, &accepted),
            two_spaces
        );
        let quoted = format!("Example:\n {prompt}");
        assert_eq!(strip_recorded_agent_prompt(&quoted, &accepted), quoted);
    }

    #[test]
    fn agy_safe_prompt_arg_dash_prefix_is_unwrapped_without_leaking_bot_instructions() {
        let id = "9c4f2a1b-3d5e-4f6a-8b7c-0d1e2f3a4b5c";
        let frame = format!("\n\n<!-- ccgui:agent-start:{id} -->\n## Agent Role and Instructions\n\nAgent Name: SecretBot\n\nPRIVATE-TEST-MARKER");
        let visible = "- check items";
        let prompt = format!(
            "{visible}{frame}\n<!-- ccgui:agent-end:{id}:{} -->",
            frame.encode_utf16().count()
        );
        let accepted = accepted_prompt(&prompt);
        let recorded = crate::engine::safe_prompt_arg(&prompt);
        assert_eq!(recorded, format!(" {prompt}"));
        let stripped = strip_recorded_agent_prompt(&recorded, &accepted);
        assert_eq!(stripped, visible);
        assert!(!stripped.contains("SecretBot"));
        assert!(!stripped.contains("PRIVATE-TEST-MARKER"));

        // Preserve user-typed leading space before `-`.
        let user_spaced = format!(
            " - check items{frame}\n<!-- ccgui:agent-end:{id}:{} -->",
            frame.encode_utf16().count()
        );
        let user_spaced_accepted = accepted_prompt(&user_spaced);
        assert_eq!(
            strip_recorded_agent_prompt(&user_spaced, &user_spaced_accepted),
            " - check items"
        );

        // Preserve double space and quoted templates verbatim.
        let two_spaces = format!("  {prompt}");
        assert_eq!(
            strip_recorded_agent_prompt(&two_spaces, &accepted),
            two_spaces
        );
        let quoted = format!("Template:\n{recorded}");
        assert_eq!(strip_recorded_agent_prompt(&quoted, &accepted), quoted);
    }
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
    if !accepted_internal_frames.is_empty() && row.text.contains("<!-- ccgui:agent-end:") {
        let (text, badge) =
            strip_recorded_agent_prompt_with_badge(&row.text, accepted_internal_frames);
        row.text = text;
        row.agent_badge = badge;
    }
    let visible = strip_internal_prompt_tail(&row.text);
    let text = crate::history::clean_user_turn(visible);
    if crate::history::is_injected_user_context(&text) {
        return None;
    }
    // The context classifier trims for comparison. Preserve ordinary prose
    // byte-for-byte, including indented code, blank lines and CRLF.
    if visible.trim() == text {
        row.text.truncate(visible.len());
    } else {
        row.text = text;
    }
    row.has_content().then_some(row)
}
