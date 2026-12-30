use super::{
    walk_lines, BufRead, HashSet, LineExtractor, LineRow, Message, ParsedSession, Value,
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
            if matches!(row.role.as_str(), "__tool_result__" | "__claude_tool_result__") {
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

fn merge_usage(last: &mut Message, mut usage: Option<Value>) {
    let previous_window = last
        .usage
        .as_ref()
        .and_then(|prev| prev.get("model_context_window"));
    if let (Some(window), Some(next)) = (
        previous_window,
        usage.as_mut().and_then(Value::as_object_mut),
    ) {
        next.entry("model_context_window")
            .or_insert_with(|| window.clone());
    }
    last.usage = usage;
}

// Tool result marker: fold onto its named call when the transcript
// carries toolCallId, else retain the legacy latest-unresolved
// fallback used by Claude transcripts.
fn pair_tool_result(seq: i64, row: LineRow, calls: &HashMap<String, usize>, messages: &mut [Message]) {
    let Some(mut res) = row.result else { return };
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
        if row.role == "__claude_tool_result__" && res["isError"] == true {
            res["receiptOrder"] = Value::from(seq + 1);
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

/// Shared fold over extracted rows (usage markers, tool-result pairing,
/// durations, seq numbering) — opencode feeds it from its storage-tree walk
/// instead of an NDJSON line reader.
pub(super) fn fold_rows(rows: Vec<LineRow>) -> ParsedSession {
    let mut messages = Vec::<Message>::new();
    let mut seq = 0i64;
    let mut last_user_ts: Option<i64> = None;
    let mut usage_target: Option<(usize, usize)> = None; // (request scope, message index)
    let mut compact_command = None;
    // tool call id -> index in `messages`. Results arrive in completion order,
    // so pairing them back up by the latest row still missing one mislabels
    // parallel calls; the id is what actually names the call.
    let mut call_rows: HashMap<String, usize> = HashMap::new();
    for row in rows {
        // A request with no output can still report usage. An older turn's
        // reply must never receive that report, even after filtering a row.
        if row.role == "__usage__" {
            if let Some((_, index)) = usage_target.filter(|(scope, _)| *scope == row.request_scope)
            {
                merge_usage(&mut messages[index], row.usage);
            }
            continue;
        }
        if matches!(row.role.as_str(), "__tool_result__" | "__claude_tool_result__") {
            pair_tool_result(seq, row, &call_rows, &mut messages);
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
            last_user_ts = row.ts.as_deref().and_then(crate::history::parse_ts_ms_str);
        }
        let duration_ms = row
            .duration_ms
            .or_else(|| inferred_duration(&row, last_user_ts));
        seq += 1;
        if matches!(row.role.as_str(), "assistant" | COMPACT_SUMMARY_ROLE) {
            usage_target = Some((row.request_scope, messages.len()));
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
        // A Claude status references the original tool too. It must never
        // become the destination of that tool's subsequent result.
        if row.role == "tool" && row.codex_tool.is_none() {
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
    ParsedSession { messages }
}
