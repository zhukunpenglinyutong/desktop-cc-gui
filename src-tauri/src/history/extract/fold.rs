use super::{
    combine_turn_usage, walk_lines, BufRead, CodexUsageKey, TurnUsage, HashSet, LineExtractor, LineRow, Message, ParsedSession, Value,
    COMPACT_SUMMARY_ROLE,
};
use std::collections::HashMap;

#[derive(Default)]
struct CodexCall {
    row: Option<usize>,
    ambiguous: bool,
    output: Option<Value>,
    file_change: Option<Value>,
    conflicting_changes: bool,
}

pub(super) fn try_collect_session(
    reader: impl BufRead,
    extract: &LineExtractor<'_>,
    accepted_internal_frames: &HashSet<String>,
) -> std::io::Result<ParsedSession> {
    collect_rows(|emit| {
        walk_lines(reader, extract, accepted_internal_frames, |_, row| {
            emit(row)
        })
    })
}

/// Both the tolerant timeline reader and strict export must resolve Codex tool
/// receipts against exactly the same calls before folding messages.
pub(super) fn collect_rows<E>(
    walk: impl FnOnce(&mut dyn FnMut(LineRow)) -> Result<(), E>,
) -> Result<ParsedSession, E> {
    let mut rows = Vec::new();
    let mut calls = HashMap::new();
    walk(&mut |mut row| {
        // Native Codex receipts never use the legacy nearest-unresolved fallback.
        // Resolve after reading so an early receipt and duplicate IDs are safe.
        if let (Some(kind), Some(id)) = (row.codex_tool, &row.tool_call_id) {
            let key = (row.request_scope, kind, id.clone());
            let call = calls.entry(key).or_insert_with(CodexCall::default);
            if row.role == "__codex_file_change__" {
                if call.file_change.is_some() && call.file_change != row.result {
                    call.conflicting_changes = true;
                }
                call.file_change = row.result.take();
                return;
            }
            if row.role == "__tool_result__" {
                if call.output.is_none() {
                    call.output = row.result.take();
                }
                return;
            }
            if call.row.replace(rows.len()).is_some() {
                call.ambiguous = true;
            }
        }
        rows.push(row);
    })?;
    for call in calls.into_values() {
        let (false, Some(index)) = (call.ambiguous, call.row) else {
            continue;
        };
        let row = &mut rows[index];
        if row.text == "exec_command" && !call.conflicting_changes {
            if let Some(mut change) = call.file_change {
                // The CLI can execute a patch through exec_command. Only the
                // matching structured receipt proves this was a file change.
                row.text = "apply_patch".into();
                if let Some(output) = call.output {
                    change["output"] = output;
                }
                row.result = Some(change);
                continue;
            }
        }
        if let Some(result) = call.output {
            row.todos = crate::engine::parse_todo_result(&row.text, &result);
            row.result = Some(result);
        }
    }
    Ok(fold_rows(rows))
}

#[cfg(test)]
pub(super) fn collect_session(
    reader: impl BufRead,
    extract: &LineExtractor<'_>,
    accepted_internal_frames: &HashSet<String>,
) -> ParsedSession {
    try_collect_session(reader, extract, accepted_internal_frames).unwrap()
}

// Tool result marker: fold onto its named call when the transcript
// carries toolCallId, else retain the legacy latest-unresolved
// fallback used by Claude transcripts.
fn pair_tool_result(row: LineRow, calls: &HashMap<String, usize>, messages: &mut [Message]) {
    let Some(res) = row.result else { return };
    let id = crate::engine::tool_call_identity(row.tool_call_id.as_deref());
    let index = match id.as_deref() {
        Some(id) => calls
            .get(id)
            .copied()
            .filter(|index| messages[*index].result.is_none()),
        None => messages
            .iter()
            .rposition(|m| m.role == "tool" && m.result.is_none()),
    };
    if let Some(index) = index {
        if let Some(todos) = crate::engine::parse_todo_result(&messages[index].text, &res) {
            messages[index].todos = Some(todos);
        }
        messages[index].result = Some(res);
    }
}

fn inferred_duration(row: &LineRow, user_ts: Option<i64>) -> Option<i64> {
    if row.role != "assistant" {
        return None;
    }
    let user_ts = user_ts?;
    let reply_ts = crate::history::parse_ts_ms_str(row.ts.as_deref()?)?;
    let duration = reply_ts.checked_sub(user_ts)?;
    (0..24 * 3600 * 1000)
        .contains(&duration)
        .then_some(duration)
}

/// Match the live reply predicate. Keep punctuation-only rows for sequence
/// numbers and command pairing without making them the owner of turn spend.
pub(super) fn visible_reply(text: &str) -> bool {
    static VISIBLE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"[\p{L}\p{N}\p{Extended_Pictographic}]").unwrap()
    });
    VISIBLE.is_match(text)
}

/// Shared fold over extracted rows (usage markers, tool-result pairing,
/// durations, seq numbering) — opencode feeds it from its storage-tree walk
/// instead of an NDJSON line reader.
pub(super) fn fold_rows(rows: Vec<LineRow>) -> ParsedSession {
    let mut messages = Vec::<Message>::new();
    let mut seq = 0i64;
    let mut last_user_ts: Option<i64> = None;
    let mut request_scope = 0;
    let mut request_row = None;
    let mut usage_target: Option<usize> = None;
    let mut turn_usage = TurnUsage::default();
    let mut pending_usage = None;
    let mut compact_command = None;
    // tool call id -> index in `messages`. Results arrive in completion order,
    // so pairing them back up by the latest row still missing one mislabels
    // parallel calls; the id is what actually names the call.
    let mut call_rows: HashMap<String, usize> = HashMap::new();
    for mut row in rows {
        // A compaction owns its own readings, even within a native task. With
        // no prior answer, pre-marker readings belong to the marker itself.
        let is_reply = row.role == COMPACT_SUMMARY_ROLE
            || (row.role == "assistant" && visible_reply(&row.text));
        let separate_compaction = is_reply
            && usage_target.is_some_and(|index| {
                row.role == COMPACT_SUMMARY_ROLE || messages[index].role == COMPACT_SUMMARY_ROLE
            });
        if row.request_scope != request_scope
            || (row.role == "user" && row.has_content())
            || separate_compaction
        {
            turn_usage.finish(&mut messages, usage_target.take(), request_row.take());
            if request_scope != row.request_scope {
                last_user_ts = None;
            }
            pending_usage = None;
            request_scope = row.request_scope;
        }
        // A Claude post-compaction reading is occupancy, never another
        // prompt. It cannot be added to the last or the following reply.
        if row.occupancy_only {
            if !turn_usage.steps.is_empty() {
                // The turn aggregate is written at finish, after this row.
                turn_usage.occupancy = row.usage;
            } else if let (Some(index), Some(snapshot)) = (usage_target.or(request_row), row.usage)
            {
                let usage = messages[index]
                    .usage
                    .get_or_insert_with(|| serde_json::json!({}));
                usage["context_usage"] = snapshot;
            }
            continue;
        }
        if row.role == "__window__" {
            turn_usage.window = row.usage.as_ref().and_then(super::valid_context_window);
            continue;
        }
        if row.missing_response_usage {
            turn_usage.source_step(row.response_id.take(), None);
        }
        if row.role == "__response_step__" {
            turn_usage.keep_request_occupancy = true;
            turn_usage.source_step(row.response_id, row.usage);
            continue;
        }
        // A confirmed local summary carries its own usage, detached from the
        // response it replaced. A later post-compaction snapshot supersedes it.
        let usage_key = if row.confirmed_compact && row.role == COMPACT_SUMMARY_ROLE {
            Some(CodexUsageKey::Snapshot)
        } else {
            row.codex_usage_key.take()
        };
        if let Some(key) = usage_key {
            turn_usage.codex_reading(key, row.usage.take());
        } else if row.role == "__usage__" {
            // Other engines' standalone markers still belong to the nearest
            // reply, not to the last assistant message in the whole turn.
            if let Some(index) = usage_target {
                let last = &mut messages[index];
                last.usage = combine_turn_usage(last.usage.take(), row.usage.take());
            } else {
                pending_usage = combine_turn_usage(pending_usage, row.usage.take());
            }
        }
        if row.role == "__usage__" {
            continue;
        }
        // Tool result marker: fold onto its named call when the transcript
        // carries toolCallId, else retain the legacy latest-unresolved
        // fallback used by Claude transcripts.
        if row.role == "__tool_result__" {
            pair_tool_result(row, &call_rows, &mut messages);
            continue;
        }
        // Same predicate as the fork cut's `user_row_lines`: a row dropped here
        // must be dropped there, or "the n-th user message" drifts by a turn.
        // Hidden rows are intentionally textless and must survive: the
        // agent-status delivery, and a compaction whose body was empty (the
        // marker is the information — issues #1618, #1628).
        if row.role != "__agent_status__" && row.role != COMPACT_SUMMARY_ROLE && !row.has_content()
        {
            continue;
        }
        if row.role == "user" {
            request_row = Some(messages.len());
            last_user_ts = row.ts.as_deref().and_then(crate::history::parse_ts_ms_str);
        }
        let duration_ms = row
            .duration_ms
            .or_else(|| inferred_duration(&row, last_user_ts));
        seq += 1;
        if is_reply {
            usage_target = Some(messages.len());
            if pending_usage.is_some() {
                row.usage = combine_turn_usage(pending_usage.take(), row.usage);
            }
        }
        // Keep both records for forks and pagination. Only the immediately
        // preceding, identified command can own this marker.
        let compact_command_seq = compact_command
            .filter(|(scope, _)| {
                *scope == row.request_scope
                    && row.confirmed_compact
                    && row.role == COMPACT_SUMMARY_ROLE
            })
            .map(|(_, seq)| seq);
        compact_command =
            (row.confirmed_compact && row.role == "user").then_some((row.request_scope, seq));
        let call_id = crate::engine::tool_call_identity(row.tool_call_id.as_deref());
        if row.codex_tool.is_none() {
            if let Some(id) = &call_id {
                call_rows.insert(id.clone(), messages.len());
            }
        }
        messages.push(Message {
            seq,
            compact_command_seq,
            role: row.role,
            text: row.text,
            ts: row.ts,
            path: row.path,
            tool_call_id: call_id,
            args: row.args,
            result: row.result,
            todos: row.todos,
            usage: row.usage,
            model: row.model,
            effort: row.effort,
            duration_ms,
            images: row.images,
        });
    }
    turn_usage.finish(&mut messages, usage_target, request_row);
    ParsedSession { messages }
}
