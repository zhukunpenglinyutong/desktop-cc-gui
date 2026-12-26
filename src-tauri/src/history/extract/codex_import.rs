//! Codex Desktop serializes imported tool activity as ordinary messages.
//! The same rollout can continue with native turns where those strings are
//! literal user/model text. Never infer an import from the message body.

use super::{
    extract_codex_line, type_str, valid_context_window, wrapped_tag_only, CodexUsageKey, ImageMode,
    LineExtractor, LineRow, LineRows, COMPACT_SUMMARY_ROLE,
};
use crate::history::tagged_body;
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};

const NOTIFICATION: &str = "task_notification";

pub(super) fn is_notification(row: &LineRow) -> bool {
    row.role == "tool" && row.text == NOTIFICATION && row.result.is_some()
}

#[derive(Clone, Copy, PartialEq)]
enum Turn {
    Native,
    Imported,
    PendingCall,
    Ambiguous,
}

pub(super) fn extractor(images: ImageMode) -> LineExtractor<'static> {
    let turn = Cell::new(Turn::Native);
    let compact = RefCell::new(Compaction::default());
    Box::new(move |value| {
        let payload = &value["payload"];
        match type_str(value) {
            "event_msg" => match type_str(payload) {
                "task_started" => {
                    let imported = payload["turn_id"]
                        .as_str()
                        .is_some_and(|id| id.starts_with("external-import-turn-"));
                    turn.set(if imported {
                        Turn::Imported
                    } else {
                        Turn::Native
                    });
                }
                "task_complete" | "turn_aborted" => turn.set(Turn::Native),
                _ => {} // agent_message / user_message mirror response items.
            },
            "session_meta" | "turn_context" => turn.set(Turn::Native),
            "response_item" if turn.get() != Turn::Native => {
                if let Some(row) = imported_row(payload, value["timestamp"].as_str(), &turn) {
                    return vec![row];
                }
            }
            _ => {}
        }
        compact
            .borrow_mut()
            .observe(value, extract_codex_line(value, images), turn.get())
    })
}

/// A record and its adjacent token_count snapshots describe one response.
/// Keep the record even without counters: some rollouts supply those only in
/// last_token_usage. A foreign record also identifies its untagged snapshots.
enum UsageRecord {
    Foreign,
    Current {
        key: CodexUsageKey,
        usage: Option<Value>,
    },
}

/// A local summarizer writes an ordinary assistant response immediately
/// before its usage record and the structural `compacted` entry. Hold at most
/// one possible summary. A different record, abort or EOF releases it intact.
#[derive(Default)]
struct Compaction {
    turn_id: Option<String>,
    // A task can start without a prompt (native compaction), and a prompt
    // can start a request in a legacy rollout without task events.
    request_scope: usize,
    public_message: bool,
    pending: Option<LineRow>,
    summary_response_id: Option<String>,
    record: Option<UsageRecord>,
}

impl Compaction {
    fn observe(&mut self, value: &Value, mut rows: LineRows, turn: Turn) -> LineRows {
        let payload = &value["payload"];
        let kind = type_str(value);
        let event = if kind == "event_msg" {
            type_str(payload)
        } else {
            ""
        };
        if event == "token_count" {
            self.observe_count(payload, rows.pop().and_then(|row| row.usage));
            return Vec::new();
        }

        // Finish the preceding response before advancing the task, emitting a
        // marker or flushing a deferred assistant (including the EOF sentinel).
        let previous_usage = self.finish_record();
        if kind == "compacted" && payload.is_object() {
            return self.marker(value, previous_usage);
        }
        if kind == "token_usage_record" {
            let id = record_id(&payload["response_id"]);
            self.record = Some(if self.foreign_turn(payload) {
                UsageRecord::Foreign
            } else {
                UsageRecord::Current {
                    key: id.as_ref().map_or(CodexUsageKey::Ambiguous, |id| {
                        CodexUsageKey::Response(id.clone())
                    }),
                    usage: payload.get("usage")
                        .filter(|u| crate::engine::codex_usage::has_response_counters(u))
                        .cloned(),
                }
            });
            // Only an adjacent, same-turn record can confirm a local summary.
            // A second record must first release the earlier response intact.
            if self.pending.as_ref().is_some_and(|row| row.usage.is_none())
                && self.summary_response_id.is_none()
                && payload["turn_id"].as_str() == self.turn_id.as_deref()
            {
                self.summary_response_id = id;
                return rows;
            }
        }

        // A deferred answer retains its original scope even if the current
        // record opens the next request.
        let previous = self.pending.take();
        self.summary_response_id = None;
        self.advance_request(kind, event, payload);
        for row in &mut rows {
            row.request_scope = self.request_scope;
        }
        if kind == "response_item" && turn == Turn::Native {
            self.observe_message(payload, &mut rows);
        }
        if let Some(row) = previous.or(previous_usage) {
            rows.insert(0, row);
        }
        rows
    }

    fn foreign_turn(&self, payload: &Value) -> bool {
        self.turn_id
            .as_deref()
            .zip(payload["turn_id"].as_str())
            .is_some_and(|(a, b)| a != b)
    }

    fn observe_count(&mut self, payload: &Value, last: Option<Value>) {
        if self.foreign_turn(payload) {
            return;
        }
        if matches!(self.record, Some(UsageRecord::Foreign)) && payload["turn_id"].is_string() {
            // An explicitly current count cannot be the foreign record's echo.
            self.record = None;
        }
        let record = self.record.get_or_insert(UsageRecord::Current {
            key: CodexUsageKey::Snapshot,
            usage: None,
        });
        let UsageRecord::Current { usage, .. } = record else {
            return;
        };
        // The extracted row contains only last_token_usage. A cumulative-only
        // report can still tell us the window for the preceding response.
        let window = valid_context_window(&payload["info"])
            .or_else(|| usage.as_ref().and_then(valid_context_window));
        if last.is_some() {
            *usage = last;
        }
        if let (Some(window), Some(reading)) = (window, usage) {
            reading["model_context_window"] = window;
        }
    }

    fn finish_record(&mut self) -> Option<LineRow> {
        let UsageRecord::Current { key, usage } = self.record.take()?
        else {
            return None;
        };
        // An identified but unmeasured response still has a place in the
        // turn. An unkeyed, window-only token_count is not a new response.
        if usage.is_none() && key == CodexUsageKey::Snapshot {
            return None;
        }
        if let Some(pending) = &mut self.pending {
            pending.usage = usage;
            pending.codex_usage_key = Some(key);
            return None;
        }
        Some(LineRow {
            request_scope: self.request_scope,
            codex_usage_key: Some(key),
            usage,
            ..LineRow::new("__usage__", String::new(), None)
        })
    }

    fn advance_request(&mut self, kind: &str, event: &str, payload: &Value) {
        let changed_context = kind == "turn_context"
            && payload["turn_id"]
                .as_str()
                .is_some_and(|id| Some(id) != self.turn_id.as_deref());
        if event == "task_started" || changed_context {
            self.request_scope += 1;
            self.turn_id = record_id(&payload["turn_id"]);
            self.public_message = false;
        } else if kind == "session_meta" || matches!(event, "task_complete" | "turn_aborted") {
            self.request_scope += 1;
            self.turn_id = None;
            self.public_message = false;
        } else if kind == "response_item" && payload["role"] == "user" {
            self.request_scope += 1;
        } else if event == "item_completed" && type_str(&payload["item"]) == "AgentMessage" {
            // An explicit public reply must survive even when quoted verbatim.
            self.public_message = true;
        }
    }

    fn observe_message(&mut self, payload: &Value, rows: &mut LineRows) {
        let public = std::mem::take(&mut self.public_message);
        let [row] = rows.as_mut_slice() else { return };
        let metadata = &payload["internal_chat_message_metadata_passthrough"];
        if self.turn_id.is_none() || metadata["turn_id"].as_str() != self.turn_id.as_deref() {
            return;
        }
        if row.role == "user"
            && row.text.trim() == "/compact"
            && row.images.is_empty()
            && !row.images_omitted
        {
            row.confirmed_compact = true;
        } else if !public && row.role == "assistant" && row.images.is_empty() && !row.images_omitted
        {
            self.pending = rows.pop();
        }
    }

    /// Only collapse a response positively paired by the CLI. The CLI's
    /// wrapper text can change, but the summary itself must match exactly.
    /// Missing or contradictory evidence leaves the original answer intact.
    fn marker(&mut self, value: &Value, report: Option<LineRow>) -> LineRows {
        let payload = &value["payload"];
        let message = payload["message"].as_str().unwrap_or_default();
        let ts = value["timestamp"].as_str().map(str::to_owned);
        let response_id = self.summary_response_id.take();
        let compact_id = payload["compaction_response_id"].as_str();
        let latest = &payload["latest_token_usage_record"];
        let turns = [payload["turn_id"].as_str(), latest["turn_id"].as_str()];
        let consistent = turns
            .iter()
            .flatten()
            .all(|id| Some(*id) == self.turn_id.as_deref())
            && latest["response_id"]
                .as_str()
                .zip(compact_id)
                .is_none_or(|(a, b)| a == b);
        let mut rows = Vec::new();
        if let Some(mut row) = self.pending.take() {
            if consistent
                && response_id.is_some()
                && response_id.as_deref() == compact_id
                && message
                    .strip_suffix(&row.text)
                    .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('\n'))
            {
                row.role = COMPACT_SUMMARY_ROLE.into();
                row.confirmed_compact = true;
                row.codex_usage_key = row.usage.as_ref().map(|_| CodexUsageKey::Snapshot);
                row.ts = ts.or(row.ts);
                return vec![row];
            }
            rows.push(row);
        }
        let mut marker = LineRow::new(COMPACT_SUMMARY_ROLE, message.to_owned(), ts);
        marker.request_scope = self.request_scope;
        // Remote or textless compaction has no response row to pair. Require
        // explicit turn evidence before linking it to a command.
        marker.confirmed_compact = consistent && turns.iter().any(Option::is_some);
        if let Some(reading) = report {
            // A remote compaction can follow a real answer in the same task.
            // Its own identified reading belongs on the marker, not the answer.
            if marker.confirmed_compact
                && matches!(
                    &reading.codex_usage_key,
                    Some(CodexUsageKey::Response(id)) if Some(id.as_str()) == compact_id
                )
            {
                marker.usage = reading.usage;
                marker.codex_usage_key = Some(CodexUsageKey::Snapshot);
            } else {
                rows.push(reading);
            }
        }
        rows.push(marker);
        rows
    }
}

fn record_id(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|id| !id.trim().is_empty())
        .map(str::to_owned)
}

fn imported_row(payload: &Value, ts: Option<&str>, turn: &Cell<Turn>) -> Option<LineRow> {
    let previous = turn.replace(Turn::Imported);
    if type_str(payload) != "message" {
        return None;
    }
    // Mixed text/images and quoted or incomplete envelopes stay verbatim.
    let [part] = payload["content"].as_array()?.as_slice() else {
        return None;
    };
    let text = part["text"].as_str()?.trim();
    match (payload["role"].as_str()?, type_str(part)) {
        ("user", "input_text") => {
            let result = notification(text)?;
            Some(LineRow {
                result: Some(result),
                ..LineRow::new("tool", NOTIFICATION.into(), ts.map(str::to_owned))
            })
        }
        ("assistant", "output_text") => {
            let (header, rest) = text.split_once('\n')?;
            let header = header.trim_end();
            if let Some(name) = header.strip_prefix("[external_agent_tool_call: ") {
                let name = name.strip_suffix(']')?.trim();
                if name.is_empty() || name.contains(['[', ']']) {
                    return None;
                }
                let body = body_before(rest, "[/external_agent_tool_call]")?;
                // Imports have no call IDs. Only an adjacent, unambiguous pair
                // can use fold_rows' latest-unresolved fallback.
                turn.set(if previous == Turn::Imported {
                    Turn::PendingCall
                } else {
                    Turn::Ambiguous
                });
                let args = tool_args(body);
                return Some(LineRow {
                    path: args.as_ref().and_then(crate::engine::tool_path_arg),
                    args,
                    ..LineRow::new("tool", name.into(), ts.map(str::to_owned))
                });
            }
            let failed = match header {
                "[external_agent_tool_result]" => false,
                "[external_agent_tool_result: error]" => true,
                _ => return None,
            };
            let body = body_before(rest, "[/external_agent_tool_result]")?;
            let result = if failed {
                json!({"is_error": true, "stderr": body})
            } else {
                Value::String(body.into())
            };
            let row = if previous == Turn::PendingCall {
                LineRow::new("__tool_result__", String::new(), None)
            } else {
                // Keep orphaned output inspectable without assigning it to
                // an earlier call (possibly in another turn).
                LineRow::new("tool", "tool_result".into(), ts.map(str::to_owned))
            };
            Some(LineRow {
                result: Some(result),
                ..row
            })
        }
        _ => None,
    }
}

/// Remove only the framing newline. Indentation and trailing blank lines
/// inside command output belong to the tool.
fn body_before<'a>(rest: &'a str, close: &str) -> Option<&'a str> {
    let body = rest.strip_suffix(close)?;
    if body.is_empty() {
        return Some("");
    }
    if body.contains(close) {
        return None;
    }
    body.strip_suffix("\r\n")
        .or_else(|| body.strip_suffix('\n'))
}

fn tool_args(body: &str) -> Option<Value> {
    if let Some(command) = body.strip_prefix("command: ") {
        return Some(json!({"command": command}));
    }
    if let Some((description, command)) = body
        .strip_prefix("description: ")
        .and_then(|s| s.split_once("\ncommand: "))
    {
        return Some(
            json!({"description": description.trim_end_matches('\r'), "command": command}),
        );
    }
    if let Some(path) = body
        .strip_prefix("file_path: ")
        .filter(|s| !s.contains('\n'))
    {
        return Some(json!({"file_path": path}));
    }
    // Other tools may have free-form multiline fields. Keep them intact.
    (!body.is_empty()).then(|| Value::String(body.into()))
}

fn notification(text: &str) -> Option<Value> {
    if !text.starts_with("<task-notification>") || !wrapped_tag_only(text, "task-notification") {
        return None;
    }
    let field = |name| tagged_body(text, name).filter(|s| !s.is_empty());
    let mut result = json!({
        "task_id": field("task-id")?,
        "status": field("status")?,
        "summary": field("summary")?,
    });
    for key in ["tool-use-id", "output-file", "result"] {
        if let Some(value) = field(key) {
            result[key.replace('-', "_")] = Value::String(value.into());
        }
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::super::{
        collect_session, extractor_for, user_row_lines, walk_lines, ImageMode, ScanAcc,
        ScanSummary, COMPACT_SUMMARY_ROLE,
    };
    use serde_json::{json, Value};
    use std::collections::HashSet;

    fn codex_message(role: &str, text: &str) -> Value {
        let kind = if role == "user" {
            "input_text"
        } else {
            "output_text"
        };
        serde_json::json!({"type":"response_item","payload":{
            "type":"message","role":role,"content":[{"type":kind,"text":text}]
        }})
    }

    fn codex_event(kind: &str, turn: &str) -> Value {
        serde_json::json!({"type":"event_msg","payload":{"type":kind,"turn_id":turn}})
    }

    fn codex_log(lines: &[Value]) -> String {
        lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    }

    // codex-cli 0.177.1 with a local Responses provider writes the summary as
    // a message *and* a compacted record. There is no /compact user prompt.
    fn compact_turn() -> Vec<Value> {
        let mut summary = codex_message("assistant", "摘要🙂");
        summary["payload"]["id"] = json!("m2");
        summary["payload"]["internal_chat_message_metadata_passthrough"] = json!({"turn_id":"b"});
        vec![
            codex_event("task_started", "b"),
            summary,
            json!({"type":"token_usage_record","payload":{"turn_id":"b","response_id":"r2"}}),
            json!({"type":"event_msg","payload":{"type":"token_count",
                "info":{"last_token_usage":{"total_tokens":4200}}}}),
            json!({"type":"compacted","timestamp":"2026-12-15T10:20:00Z","payload":{
                "compaction_response_id":"r2","message":"CLI prefix\n摘要🙂",
                "latest_token_usage_record":{"turn_id":"b","response_id":"r2"}}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"b",
                "item":{"type":"ContextCompaction","id":"compact-1"}}}),
            codex_event("task_complete", "b"),
        ]
    }

    #[test]
    fn codex_compaction_is_one_marker_and_never_the_previous_answer_or_preview() {
        let mut lines = vec![
            codex_event("task_started", "a"),
            codex_message("user", "问题"),
            codex_message("assistant", "真正的回复"),
            codex_event("task_complete", "a"),
        ];
        lines.extend(compact_turn());
        let next_line = lines.len();
        lines.push(codex_message("user", "继续"));
        let input = codex_log(&lines);
        let frames = HashSet::new();
        let rows = collect_session(
            input.as_bytes(),
            &extractor_for("codex", ImageMode::Collect),
            &frames,
        )
        .messages;
        assert_eq!(
            rows.iter()
                .map(|r| (r.role.as_str(), r.text.as_str()))
                .collect::<Vec<_>>(),
            [
                ("user", "问题"),
                ("assistant", "真正的回复"),
                (COMPACT_SUMMARY_ROLE, "摘要🙂"),
                ("user", "继续"),
            ]
        );
        assert_eq!(rows[2].ts.as_deref(), Some("2026-12-15T10:20:00Z"));
        assert_eq!(rows[2].usage.as_ref().unwrap()["total_tokens"], 4200);
        assert!(rows[1].usage.is_none());
        assert_eq!(
            user_row_lines("codex", input.as_bytes(), &frames),
            [1, next_line, usize::MAX]
        );
        let mut acc = ScanAcc::default();
        walk_lines(
            input.as_bytes(),
            &extractor_for("codex", ImageMode::SkipDataUrls),
            &frames,
            |_, row| acc.accept(row),
        )
        .unwrap();
        let scan = acc.finish();
        assert_eq!(scan.preview, "真正的回复");
        assert_eq!(scan.message_count, 4);
    }

    #[test]
    fn codex_compaction_preserves_a_real_answer_even_with_identical_text() {
        for case in [
            "visible",
            "wrong_response",
            "wrong_turn",
            "conflict",
            "new_task",
            "no_summary",
            "missing_usage",
            "reordered",
        ] {
            let mut lines = compact_turn();
            match case {
                "visible" => lines.insert(1, json!({"type":"event_msg","payload":{
                    "type":"item_completed","turn_id":"b","item":{"type":"AgentMessage","id":"m2"}}})),
                "wrong_response" => lines[2]["payload"]["response_id"] = json!("other"),
                "wrong_turn" => lines[2]["payload"]["turn_id"] = json!("other"),
                "conflict" => lines[4]["payload"]["latest_token_usage_record"]["response_id"] = json!("other"),
                "new_task" => lines.insert(4, codex_event("task_started", "c")),
                "no_summary" => lines[4]["payload"]["message"] = json!(""),
                "missing_usage" => { lines.remove(2); },
                "reordered" => lines.swap(2, 4),
                _ => unreachable!(),
            }
            let rows = collect_session(
                codex_log(&lines).as_bytes(),
                &extractor_for("codex", ImageMode::Collect),
                &HashSet::new(),
            )
            .messages;
            assert_eq!(rows.len(), 2, "{case}");
            assert_eq!(rows[0].role, "assistant", "{case}");
            assert_eq!(rows[0].text, "摘要🙂");
            assert_eq!(rows[1].role, COMPACT_SUMMARY_ROLE);
            assert_eq!(
                rows[1].text,
                if case == "no_summary" {
                    ""
                } else {
                    "CLI prefix\n摘要🙂"
                }
            );
        }
    }

    #[test]
    fn codex_compaction_without_a_summary_response_still_has_a_marker() {
        for text in ["", "summary without an assistant row"] {
            let input = codex_log(&[
                codex_message("assistant", "answer"),
                json!({"type":"compacted","payload":{"message":text}}),
                codex_message("assistant", "continued"),
            ]);
            let rows = collect_session(
                input.as_bytes(),
                &extractor_for("codex", ImageMode::Collect),
                &HashSet::new(),
            )
            .messages;
            assert_eq!(rows.len(), 3);
            assert_eq!(rows[0].text, "answer");
            assert_eq!(rows[1].role, COMPACT_SUMMARY_ROLE);
            assert_eq!(rows[1].text, text);
            assert_eq!(rows[2].text, "continued");
        }
    }

    fn codex_scan(input: &str) -> ScanSummary {
        let mut acc = ScanAcc::default();
        walk_lines(
            input.as_bytes(),
            &extractor_for("codex", ImageMode::SkipDataUrls),
            &HashSet::new(),
            |_, row| acc.accept(row),
        )
        .unwrap();
        acc.finish()
    }

    #[test]
    fn codex_title_uses_only_the_first_clean_prompt_across_parts_and_rows() {
        let mut context = codex_message(
            "user",
            "# AGENTS.md instructions for /tmp/ws\n\n<INSTRUCTIONS><INSTRUCTIONS>规则</INSTRUCTIONS></INSTRUCTIONS>",
        );
        context["payload"]["content"].as_array_mut().unwrap().push(json!({
            "type": "input_text", "text": "<environment_context><cwd>/tmp/ws</cwd></environment_context>"
        }));
        let mut lines = vec![context, codex_message("user", " \u{feff}\n")];
        let summary = codex_scan(&codex_log(&lines));
        assert_eq!(summary.title, "");
        assert_eq!(summary.message_count, 0);
        lines.push(codex_message("user", "修复标题🙂"));
        lines.push(codex_message("user", "下一条"));
        let input = codex_log(&lines);
        let summary = codex_scan(&input);
        assert_eq!(summary.title, "修复标题🙂");
        assert_eq!(summary.message_count, 2);
        assert_eq!(
            user_row_lines("codex", input.as_bytes(), &HashSet::new()),
            [2, 3, usize::MAX]
        );
    }

    #[test]
    fn codex_title_never_falls_back_to_raw_attachment_or_context_text() {
        for text in [
            "<file name=\"README.md\">private</file>",
            "[Image #1, 800x600]",
            "<environment_context>\n  <cwd>/tmp/ws</cwd>",
        ] {
            let mut lines = vec![codex_message("user", text)];
            let summary = codex_scan(&codex_log(&lines));
            assert_eq!(summary.message_count, 1);
            assert_eq!(summary.title, "");
            lines.push(codex_message("user", "第一条问题"));
            assert_eq!(codex_scan(&codex_log(&lines)).title, "第一条问题");
        }
    }

    fn codex_turn_usage(input: i64, output: i64) -> Value {
        json!({"type":"event_msg","payload":{"type":"token_count","info":{
            "last_token_usage":{"input_tokens":input,"output_tokens":output,
                "total_tokens":input + output}}}})
    }

    /// A model row the CLI stamped with its turn id — the shape that makes a
    /// row eligible for the summary fold at all.
    fn codex_turn_message(role: &str, text: &str, turn: &str) -> Value {
        let mut line = codex_message(role, text);
        line["payload"]["internal_chat_message_metadata_passthrough"] = json!({"turn_id": turn});
        line
    }

    fn response_record(turn: &str, response: &str) -> Value {
        json!({"type":"token_usage_record","payload":{"turn_id":turn,"response_id":response}})
    }

    fn response_count(output: i64, cached: i64, window: i64) -> Value {
        let mut count = codex_turn_usage(100, output);
        let info = &mut count["payload"]["info"];
        info["last_token_usage"]["cached_input_tokens"] = json!(cached);
        info["model_context_window"] = json!(window);
        info["total_token_usage"] = json!({"input_tokens":9000,"output_tokens":8000});
        count
    }

    fn assert_two_responses(lines: &[Value]) {
        let parsed = collect_session(
            codex_log(lines).as_bytes(),
            &extractor_for("codex", ImageMode::Collect),
            &HashSet::new(),
        );
        let answer = parsed.messages.last().unwrap();
        assert_eq!(answer.role, "assistant");
        let usage = answer.usage.as_ref().unwrap();
        assert_eq!(usage["output_tokens"], 30, "{usage}");
        assert_eq!(usage["input_tokens"], 200);
        assert_eq!(usage["total_tokens"], 230);
        let cached = usage["cached_input_tokens"].as_u64().unwrap();
        assert_eq!(100 * cached / usage["input_tokens"].as_u64().unwrap(), 50);
        assert_eq!(usage["context_usage"]["output_tokens"], 20);
        assert_eq!(usage["model_context_window"], 128_000);
    }

    #[test]
    fn codex_empty_snapshot_does_not_erase_billing_or_rewind_occupancy() {
        let mut record = response_record("t", "B");
        record["payload"]["usage"] = json!({
            "input_tokens": 100, "output_tokens": 20, "cached_input_tokens": 10, "total_tokens": 120
        });
        let empty = json!({"type":"event_msg","payload":{
            "type":"token_count","info":{"model_context_window":128_000,"last_token_usage":{}}
        }});
        assert_two_responses(&[
            codex_event("task_started", "t"), codex_message("user", "question"),
            response_record("t", "A"), response_count(10, 90, 64_000),
            codex_message("assistant", "done"), record, empty,
        ]);
    }

    #[test]
    fn codex_combines_mixed_explicit_and_implicit_totals() {
        let mut a = response_count(10, 90, 64_000);
        a["payload"]["info"]["last_token_usage"].as_object_mut().unwrap().remove("total_tokens");
        assert_two_responses(&[
            codex_event("task_started", "t"), codex_message("user", "question"),
            response_record("t", "A"), a, codex_message("assistant", "done"),
            response_record("t", "B"), response_count(20, 10, 128_000),
        ]);
    }

    #[test]
    fn codex_missing_response_counters_invalidate_the_rate_until_repaired() {
        let mut lines = vec![
            codex_event("task_started", "t"),
            codex_message("user", "question"),
            json!({"type":"response_item","payload":{"type":"function_call","name":"read","call_id":"c"}}),
            response_record("t", "A"),
            json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"c","output":"ok"}}),
            codex_turn_message("assistant", "done", "t"),
            response_record("t", "B"),
            response_count(20, 10, 128_000),
        ];
        let parsed = collect_session(
            codex_log(&lines).as_bytes(),
            &extractor_for("codex", ImageMode::Collect),
            &HashSet::new(),
        );
        let usage = parsed.messages.last().unwrap().usage.as_ref().unwrap();
        assert!(usage.get("cached_input_tokens").is_none(), "{usage}");
        assert_eq!(usage["output_tokens"], 20);
        lines.extend([response_record("t", "A"), response_count(10, 90, 64_000)]);
        assert_two_responses(&lines);
        lines.insert(4, response_count(10, 90, 64_000));
        lines.push(codex_event("task_complete", "t"));
        assert_two_responses(&lines);
    }

    #[test]
    fn codex_distinct_responses_survive_plain_and_deferred_replies() {
        for reply in [
            codex_message("assistant", "done"),
            codex_turn_message("assistant", "done", "t"),
        ] {
            for before_reply in [true, false] {
                let mut lines = vec![
                    codex_event("task_started", "t"),
                    codex_message("user", "question"),
                    response_record("t", "A"),
                    response_count(10, 90, 64_000),
                    response_record("t", "B"),
                    response_count(20, 10, 128_000),
                ];
                // A tool-only response can precede the visible reply. Both
                // readings can also follow it, including at a live EOF.
                lines.insert(if before_reply { 4 } else { 2 }, reply.clone());
                assert_two_responses(&lines);
                if before_reply {
                    lines.insert(2, codex_turn_message("assistant", "working", "t"));
                    assert_two_responses(&lines);
                }
            }
        }
    }

    #[test]
    fn codex_response_records_and_replayed_snapshots_bill_each_response_once() {
        let a = response_count(10, 90, 64_000);
        let b = response_count(20, 10, 128_000);
        let mut first = response_record("t", "A");
        let mut second = response_record("t", "B");
        first["payload"]["usage"] = a["payload"]["info"]["last_token_usage"].clone();
        second["payload"]["usage"] = b["payload"]["info"]["last_token_usage"].clone();
        let mut lines = vec![
            codex_event("task_started", "t"),
            codex_message("user", "question"),
            codex_turn_message("assistant", "done", "t"),
            first.clone(),
            response_count(9, 88, 64_000),
            a.clone(),
            second,
            b.clone(),
            b,
        ];
        assert_two_responses(&lines);
        // A replay of A must not displace B as the latest context reading.
        lines.extend([first, a, codex_event("task_complete", "t")]);
        assert_two_responses(&lines);
    }

    #[test]
    fn codex_record_only_usage_survives_eof_and_cumulative_reports() {
        let mut lines = vec![
            codex_event("task_started", "t"),
            codex_message("user", "question"),
            codex_turn_message("assistant", "done", "t"),
        ];
        for (id, output, cached) in [("A", 10, 90), ("B", 20, 10)] {
            let mut record = response_record("t", id);
            let count = response_count(output, cached, 128_000);
            record["payload"]["usage"] = count["payload"]["info"]["last_token_usage"].clone();
            lines.push(record);
        }
        lines.push(
            json!({"type":"event_msg","payload":{"type":"token_count","info":{
                "total_token_usage":{"input_tokens":9000,"output_tokens":8000},
                "model_context_window":128_000
            }}}),
        );
        assert_two_responses(&lines);
    }

    #[test]
    fn codex_identified_usage_cannot_cross_background_abort_or_user_boundaries() {
        for boundary in [
            codex_event("task_started", "background"),
            codex_event("turn_aborted", "t"),
            codex_event("task_complete", "t"),
            codex_message("user", "next"),
            json!({"type":"turn_context","payload":{"turn_id":"background"}}),
        ] {
            let source = if boundary["type"] == "response_item" {
                "t"
            } else {
                "background"
            };
            let lines = [
                codex_event("task_started", "t"),
                codex_message("user", "question"),
                codex_turn_message("assistant", "first", "t"),
                response_record("t", "A"),
                response_count(10, 90, 64_000),
                boundary.clone(),
                response_record(source, "B"),
                response_count(99, 99, 256_000),
                codex_event("task_started", "new"),
                codex_message("assistant", "second"),
                response_record("new", "A"),
                response_count(20, 10, 128_000),
            ];
            let parsed = collect_session(
                codex_log(&lines).as_bytes(),
                &extractor_for("codex", ImageMode::Collect),
                &HashSet::new(),
            );
            let outputs: Vec<_> = parsed
                .messages
                .iter()
                .filter_map(|row| row.usage.as_ref())
                .map(|usage| usage["output_tokens"].as_i64().unwrap())
                .collect();
            assert_eq!(outputs, [10, 20], "{boundary}");
        }
    }

    #[test]
    fn codex_foreign_records_and_their_unlabelled_counts_do_not_replace_a_reply() {
        let mut stale = response_count(99, 99, 256_000);
        stale["payload"]["turn_id"] = json!("older");
        assert_two_responses(&[
            codex_event("task_started", "t"),
            codex_message("user", "question"),
            response_record("t", "A"),
            response_count(10, 90, 64_000),
            codex_turn_message("assistant", "done", "t"),
            response_record("t", "B"),
            stale,
            response_count(20, 10, 128_000),
            response_record("older", "C"),
            response_count(99, 99, 256_000),
        ]);
    }

    #[test]
    fn codex_identified_compaction_does_not_bill_adjacent_answers() {
        for with_summary in [true, false] {
            let mut lines = vec![
                codex_event("task_started", "b"),
                codex_message("user", "question"),
                codex_message("assistant", "before"),
                response_record("b", "r1"),
                response_count(10, 90, 64_000),
            ];
            let compact = compact_turn();
            lines.extend_from_slice(&compact[if with_summary { 1 } else { 2 }..=4]);
            lines.extend([
                codex_turn_message("assistant", "after", "b"),
                response_record("b", "r3"),
                response_count(20, 10, 128_000),
            ]);
            let parsed = collect_session(
                codex_log(&lines).as_bytes(),
                &extractor_for("codex", ImageMode::Collect),
                &HashSet::new(),
            );
            let rows = parsed.messages;
            assert_eq!(rows.len(), 4);
            assert_eq!(rows[1].usage.as_ref().unwrap()["total_tokens"], 110);
            assert_eq!(rows[2].role, COMPACT_SUMMARY_ROLE);
            assert_eq!(rows[2].usage.as_ref().unwrap()["total_tokens"], 4200);
            assert_eq!(rows[3].usage.as_ref().unwrap()["total_tokens"], 120);
        }
    }

    /// 维护者复核 #1631 给出的记录顺序：压缩发生在上一轮 `task_complete` 之后，
    /// 新一轮没有新的 assistant 正文，CLI 把上一轮的「已完成」写进了
    /// `compacted.payload.message`。轮次边界必须保住那条回答，压缩后的上下文
    /// 占用也只能挂在灰线上，不能回头改写已经完成的回答。
    #[test]
    fn codex_compaction_keeps_the_previous_turns_answer_and_its_usage() {
        let input = codex_log(&[
            codex_event("task_started", "a"),
            codex_message("user", "举例"),
            codex_turn_message("assistant", "已完成", "a"),
            codex_turn_usage(30_000, 20_100),
            codex_event("task_complete", "a"),
            codex_event("task_started", "b"),
            codex_turn_usage(30_000, 20_100),
            // CLI 0.177.1 can report a new request even when it emitted no
            // summary message. A repeated snapshot alone masks the overwrite.
            json!({"type":"token_usage_record","payload":{"turn_id":"b","response_id":"r2"}}),
            codex_turn_usage(1_250, 17),
            json!({"type":"compacted","timestamp":"2026-12-15T10:20:00Z",
                "payload":{"message":"CLI prefix\n已完成","compaction_response_id":"r2",
                    "latest_token_usage_record":{"turn_id":"b","response_id":"r2"}}}),
            codex_turn_usage(5_000, 699),
            codex_event("task_complete", "b"),
        ]);
        let rows = collect_session(
            input.as_bytes(),
            &extractor_for("codex", ImageMode::Collect),
            &HashSet::new(),
        )
        .messages;

        assert_eq!(
            rows.iter()
                .map(|r| (r.role.as_str(), r.text.as_str()))
                .collect::<Vec<_>>(),
            [
                ("user", "举例"),
                ("assistant", "已完成"),
                (COMPACT_SUMMARY_ROLE, "CLI prefix\n已完成"),
            ]
        );
        // The finished answer keeps its own input/output breakdown...
        let answer = rows[1].usage.as_ref().expect("the answer keeps its usage");
        assert_eq!(answer["input_tokens"], 30_000);
        assert_eq!(answer["output_tokens"], 20_100);
        assert_eq!(answer["total_tokens"], 50_100);
        // ...and the post-compaction reading lands on the marker.
        assert_eq!(rows[2].usage.as_ref().unwrap()["total_tokens"], 5_699);
    }

    #[test]
    fn codex_usage_never_reaches_back_across_a_turn_or_an_abort() {
        for boundary in [
            codex_event("task_started", "b"),
            codex_event("turn_aborted", "a"),
            codex_event("task_complete", "a"),
            codex_message("user", "继续"),
            json!({"type":"session_meta","payload":{}}),
        ] {
            let input = codex_log(&[
                codex_event("task_started", "a"),
                codex_message("assistant", "第一轮"),
                codex_turn_usage(100, 11),
                boundary.clone(),
                codex_turn_usage(900, 22),
                codex_event("task_started", "c"),
                codex_message("assistant", "第三轮"),
                codex_turn_usage(200, 33),
            ]);
            let rows = collect_session(
                input.as_bytes(),
                &extractor_for("codex", ImageMode::Collect),
                &HashSet::new(),
            )
            .messages;
            assert_eq!(
                rows[0].usage.as_ref().unwrap()["total_tokens"],
                111,
                "{boundary}"
            );
            assert_eq!(
                rows.last().unwrap().usage.as_ref().unwrap()["total_tokens"],
                233
            );
        }
    }

    #[test]
    fn codex_pairs_only_a_command_from_the_same_confirmed_task() {
        for (between, paired) in [
            (vec![], true),
            (vec![codex_event("task_complete", "b")], false),
            (vec![codex_event("turn_aborted", "b")], false),
            (vec![codex_event("task_started", "c")], false),
            (vec![codex_event("task_started", "b")], false),
            (
                vec![json!({"type":"turn_context","payload":{"turn_id":"c"}})],
                false,
            ),
            (vec![codex_message("user", "继续")], false),
            (vec![codex_message("assistant", "·")], false),
            (vec![codex_message("assistant", "普通回答")], false),
        ] {
            let mut lines = compact_turn();
            lines.insert(1, codex_turn_message("user", "/compact", "b"));
            lines.splice(2..2, between.clone());
            let input = codex_log(&lines);
            let rows = collect_session(
                input.as_bytes(),
                &extractor_for("codex", ImageMode::Collect),
                &HashSet::new(),
            )
            .messages;
            assert_eq!(rows[0].role, "user");
            assert_eq!(rows[0].text, "/compact");
            let marker = rows.last().unwrap();
            assert_eq!(marker.role, COMPACT_SUMMARY_ROLE);
            let wire = serde_json::to_value(marker).unwrap();
            assert_eq!(
                wire["compactCommandSeq"].as_i64(),
                paired.then_some(1),
                "{between:?}"
            );
            assert_eq!(codex_scan(&input).message_count, rows.len() as i64);
        }
    }

    #[test]
    fn codex_compaction_requires_consistent_ids_and_keeps_fork_ordinals() {
        for case in [
            "identified",
            "missing_latest",
            "missing_command_id",
            "wrong_marker_id",
            "wrong_response",
        ] {
            let mut lines = compact_turn();
            let mut command = codex_turn_message("user", "/compact", "b");
            let payload = &mut lines[4]["payload"];
            match case {
                "missing_latest" => payload["latest_token_usage_record"] = Value::Null,
                "missing_command_id" => command = codex_message("user", "/compact"),
                "wrong_marker_id" => payload["turn_id"] = json!("other"),
                "wrong_response" => {
                    payload["latest_token_usage_record"]["response_id"] = json!("other")
                }
                _ => {}
            }
            lines.insert(1, command);
            let next = lines.len();
            lines.push(codex_message("user", "下一轮"));
            let input = codex_log(&lines);
            let frames = HashSet::new();
            let rows = collect_session(
                input.as_bytes(),
                &extractor_for("codex", ImageMode::Collect),
                &frames,
            )
            .messages;
            let marker = rows
                .iter()
                .find(|r| r.role == COMPACT_SUMMARY_ROLE)
                .unwrap();
            let paired = matches!(case, "identified" | "missing_latest");
            assert_eq!(marker.compact_command_seq, paired.then_some(1), "{case}");
            assert_eq!(
                user_row_lines("codex", input.as_bytes(), &frames),
                [1, next, usize::MAX]
            );
            if matches!(case, "wrong_marker_id" | "wrong_response") {
                assert_eq!(rows[1].role, "assistant", "{case}");
            }
        }
    }

    #[test]
    fn codex_late_usage_does_not_change_a_new_reply_or_marker() {
        let mut late = codex_turn_usage(1_250, 17);
        late["payload"]["turn_id"] = json!("older");
        let mut lines = compact_turn();
        lines.insert(4, late.clone());
        lines.insert(6, codex_turn_usage(5_000, 699));
        lines.insert(7, late);
        let parsed = collect_session(
            codex_log(&lines).as_bytes(),
            &extractor_for("codex", ImageMode::Collect),
            &HashSet::new(),
        );
        assert_eq!(parsed.messages.len(), 1);
        assert_eq!(
            parsed.messages[0].usage.as_ref().unwrap()["total_tokens"],
            5_699
        );
    }

    /// 摘要正文里可以**引用**本轮那条普通回答，但被引用的那段不是摘要本身。
    /// CLI 记的 response id 配对上了也不行：只有正文逐字落在
    /// `compacted.payload.message` 尾部才是本次压缩的摘要，否则回答原样留下。
    #[test]
    fn codex_compaction_keeps_an_answer_the_summary_only_quotes() {
        let input = codex_log(&[
            codex_event("task_started", "a"),
            codex_message("user", "举例"),
            codex_turn_message("assistant", "已完成", "a"),
            json!({"type":"token_usage_record","payload":{"turn_id":"a","response_id":"r1"}}),
            codex_turn_usage(10, 5),
            json!({"type":"compacted","payload":{
                "compaction_response_id":"r1",
                "message":"已完成之后我们继续讨论了别的事情",
                "latest_token_usage_record":{"turn_id":"a","response_id":"r1"}}}),
        ]);
        let rows = collect_session(
            input.as_bytes(),
            &extractor_for("codex", ImageMode::Collect),
            &HashSet::new(),
        )
        .messages;

        assert_eq!(
            rows.iter()
                .map(|r| (r.role.as_str(), r.text.as_str()))
                .collect::<Vec<_>>(),
            [
                ("user", "举例"),
                ("assistant", "已完成"),
                (COMPACT_SUMMARY_ROLE, "已完成之后我们继续讨论了别的事情"),
            ]
        );
    }

    /// 侧栏扫描与历史解析共用同一份相邻性判断：老的 `/compact` 命令行（#1623
    /// 之前把它当普通消息发出去）、它对这次命令的回复、随后单独那次压缩，
    /// 历史 3 条，扫描也必须 3 条，预览留在最后一条真实回答上。会话以压缩结束
    /// 时同理，预览不能被清空。
    #[test]
    fn codex_scan_matches_history_around_a_compaction_command() {
        let input = codex_log(&[
            codex_event("task_started", "a"),
            codex_message("user", "/compact"),
            codex_message("assistant", "先压缩，再继续。"),
            codex_event("task_complete", "a"),
            codex_event("task_started", "b"),
            json!({"type":"compacted","payload":{"message":"CLI prefix\nsummary"}}),
            codex_event("task_complete", "b"),
        ]);
        let rows = collect_session(
            input.as_bytes(),
            &extractor_for("codex", ImageMode::Collect),
            &HashSet::new(),
        )
        .messages;
        // The `/compact` row stays: a fork cut counts it.
        assert_eq!(
            rows.iter()
                .map(|r| (r.role.as_str(), r.text.as_str()))
                .collect::<Vec<_>>(),
            [
                ("user", "/compact"),
                ("assistant", "先压缩，再继续。"),
                (COMPACT_SUMMARY_ROLE, "CLI prefix\nsummary"),
            ]
        );
        let scan = codex_scan(&input);
        assert_eq!(scan.message_count, rows.len() as i64);
        assert_eq!(scan.preview, "先压缩，再继续。");

        // A plain conversation that ends on the compaction keeps the last real
        // answer as its preview instead of clearing it.
        let plain = codex_log(&[
            codex_event("task_started", "a"),
            codex_message("user", "问题"),
            codex_message("assistant", "真正的回复"),
            codex_event("task_complete", "a"),
            codex_event("task_started", "b"),
            json!({"type":"compacted","payload":{"message":"CLI prefix\n摘要"}}),
        ]);
        let plain_rows = collect_session(
            plain.as_bytes(),
            &extractor_for("codex", ImageMode::Collect),
            &HashSet::new(),
        )
        .messages;
        let scan = codex_scan(&plain);
        assert_eq!(scan.message_count, plain_rows.len() as i64);
        assert_eq!(scan.preview, "真正的回复");
    }

    /// 空会话压缩时没有 assistant 可以挂载最新用量，灰线自己就是那次快照的
    /// 落点；正文为空也一样——标记本身就是信息。
    #[test]
    fn codex_compaction_of_an_empty_session_hangs_usage_on_the_marker() {
        for summary in ["", "摘要"] {
            let input = codex_log(&[
                codex_event("task_started", "a"),
                json!({"type":"compacted","payload":{"message":summary}}),
                codex_turn_usage(5_000, 699),
                codex_event("task_complete", "a"),
            ]);
            let rows = collect_session(
                input.as_bytes(),
                &extractor_for("codex", ImageMode::Collect),
                &HashSet::new(),
            )
            .messages;
            assert_eq!(rows.len(), 1, "{summary:?}");
            assert_eq!(rows[0].role, COMPACT_SUMMARY_ROLE);
            assert_eq!(rows[0].text, summary);
            assert_eq!(rows[0].usage.as_ref().unwrap()["total_tokens"], 5_699);
        }
    }

    #[test]
    fn codex_compaction_preserves_unconfirmed_output_on_abort_failure_or_eof() {
        for end in [None, Some("turn_aborted"), Some("task_complete")] {
            let mut lines = compact_turn();
            lines.truncate(4);
            if let Some(kind) = end {
                let mut terminal = codex_event(kind, "b");
                terminal["payload"]["error"] = json!({"message":"failed"});
                lines.push(terminal);
            }
            let rows = collect_session(
                codex_log(&lines).as_bytes(),
                &extractor_for("codex", ImageMode::Collect),
                &HashSet::new(),
            )
            .messages;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].role, "assistant");
            assert_eq!(rows[0].text, "摘要🙂");
            assert_eq!(rows[0].usage.as_ref().unwrap()["total_tokens"], 4200);
        }
    }

    const IMPORT_CALL: &str = "[external_agent_tool_call: Bash]\ndescription: 测试\ncommand: echo $X\n# 二行\n[/external_agent_tool_call]";
    const IMPORT_RESULT: &str =
        "[external_agent_tool_result]\n# 标题\n---\n  输出🙂\n\n[/external_agent_tool_result]";
    const IMPORT_NOTICE: &str = "<task-notification>\n<task-id>bg1</task-id>\n<tool-use-id>call1</tool-use-id>\n<output-file>/tmp/bg1</output-file>\n<status>completed</status>\n<summary>完成</summary>\n</task-notification>";

    #[test]
    fn codex_import_restores_process_rows_and_real_user_boundaries() {
        let input = codex_log(&[
            codex_event("task_started", "external-import-turn-1"),
            codex_message("user", "请构建"),
            codex_message("assistant", IMPORT_CALL),
            codex_event("agent_message", ""),
            codex_message("assistant", IMPORT_RESULT),
            codex_message("assistant", "构建中"),
            codex_event("task_complete", "external-import-turn-1"),
            codex_event("task_started", "external-import-turn-2"),
            codex_message("user", IMPORT_NOTICE),
            codex_message("assistant", IMPORT_CALL),
            codex_message(
                "assistant",
                "[external_agent_tool_result: error]\nexit 1\n[/external_agent_tool_result]",
            ),
            codex_message("assistant", "检查完毕"),
            codex_event("task_complete", "external-import-turn-2"),
            codex_event("task_started", "native"),
            codex_message("user", "继续"),
        ]);
        let frames = HashSet::new();
        let rows = collect_session(
            input.as_bytes(),
            &extractor_for("codex", ImageMode::Collect),
            &frames,
        )
        .messages;
        assert_eq!(
            rows.iter()
                .map(|m| (m.role.as_str(), m.text.as_str()))
                .collect::<Vec<_>>(),
            [
                ("user", "请构建"),
                ("tool", "Bash"),
                ("assistant", "构建中"),
                ("tool", "task_notification"),
                ("tool", "Bash"),
                ("assistant", "检查完毕"),
                ("user", "继续")
            ]
        );
        assert_eq!(rows[1].args.as_ref().unwrap()["description"], "测试");
        assert_eq!(rows[1].args.as_ref().unwrap()["command"], "echo $X\n# 二行");
        assert_eq!(rows[1].result.as_ref().unwrap(), "# 标题\n---\n  输出🙂\n");
        assert_eq!(rows[3].result.as_ref().unwrap()["summary"], "完成");
        assert_eq!(rows[3].result.as_ref().unwrap()["status"], "completed");
        assert_eq!(rows[4].result.as_ref().unwrap()["is_error"], true);
        assert_eq!(rows[4].result.as_ref().unwrap()["stderr"], "exit 1");
        assert_eq!(
            user_row_lines("codex", input.as_bytes(), &frames),
            [1, 14, usize::MAX]
        );
        let mut acc = ScanAcc::default();
        walk_lines(
            input.as_bytes(),
            &extractor_for("codex", ImageMode::SkipDataUrls),
            &frames,
            |_, row| acc.accept(row),
        )
        .unwrap();
        let summary = acc.finish();
        assert_eq!(summary.message_count, rows.len() as i64);
        assert_eq!(summary.title, "请构建");
        assert_eq!(summary.preview, "检查完毕");
    }

    #[test]
    fn codex_import_keeps_literal_examples_incomplete_records_and_attachments() {
        let mut image = codex_message("user", IMPORT_NOTICE);
        image["payload"]["content"].as_array_mut().unwrap().push(
            serde_json::json!({"type":"input_image","image_url":"data:image/png;base64,aGk="}),
        );
        let input = codex_log(&[
            codex_event("task_started", "external-import-turn-1"),
            codex_message("assistant", &format!("例子\n{IMPORT_CALL}")),
            codex_message("assistant", "[external_agent_tool_result]\n未结束"),
            codex_message("user", &format!("{IMPORT_NOTICE}\n解释一下")),
            codex_message("user", "<task-notification>示例</task-notification>"),
            image,
            codex_event("turn_aborted", "external-import-turn-1"),
            codex_message("assistant", IMPORT_CALL),
            codex_event("task_started", "external-import-turn-2"),
            codex_event("task_started", "native"),
            codex_message("user", IMPORT_NOTICE),
            codex_message("assistant", IMPORT_RESULT),
        ]);
        let rows = collect_session(
            input.as_bytes(),
            &extractor_for("codex", ImageMode::Collect),
            &HashSet::new(),
        )
        .messages;
        assert_eq!(rows.len(), 8);
        assert_eq!(rows[0].text, format!("例子\n{IMPORT_CALL}"));
        assert_eq!(rows[1].text, "[external_agent_tool_result]\n未结束");
        assert_eq!(rows[2].text, format!("{IMPORT_NOTICE}\n解释一下"));
        assert_eq!(rows[3].role, "user");
        assert_eq!(rows[4].images, ["data:image/png;base64,aGk="]);
        assert_eq!(rows[5].text, IMPORT_CALL);
        assert_eq!(rows[6].text, IMPORT_NOTICE);
        assert_eq!(rows[7].text, IMPORT_RESULT);
    }

    #[test]
    fn codex_import_does_not_guess_when_multiple_calls_have_no_ids() {
        for count in 2..=5 {
            let mut lines = vec![codex_event("task_started", "external-import-turn-1")];
            lines.extend((0..count).map(|_| codex_message("assistant", IMPORT_CALL)));
            lines.extend((0..count).map(|_| codex_message("assistant", IMPORT_RESULT)));
            let rows = collect_session(
                codex_log(&lines).as_bytes(),
                &extractor_for("codex", ImageMode::Collect),
                &HashSet::new(),
            )
            .messages;
            assert_eq!(rows.len(), 2 * count);
            assert!(rows[..count].iter().all(|m| m.result.is_none()));
            assert!(rows[count..]
                .iter()
                .all(|m| m.role == "tool" && m.result.is_some()));
        }
    }

    #[test]
    fn codex_import_never_pairs_a_late_or_duplicate_result_to_an_unrelated_call() {
        let input = codex_log(&[
            codex_event("task_started", "external-import-turn-1"),
            codex_message("assistant", IMPORT_CALL),
            codex_event("turn_aborted", "external-import-turn-1"),
            codex_event("task_started", "external-import-turn-2"),
            codex_message("assistant", IMPORT_RESULT),
            codex_message(
                "assistant",
                "[external_agent_tool_call: Read]\nfile_path: a.txt\n[/external_agent_tool_call]",
            ),
            codex_message("assistant", IMPORT_RESULT),
            codex_message("assistant", IMPORT_RESULT),
        ]);
        let rows = collect_session(
            input.as_bytes(),
            &extractor_for("codex", ImageMode::Collect),
            &HashSet::new(),
        )
        .messages;
        assert_eq!(rows.len(), 4);
        assert!(rows.iter().all(|m| m.role == "tool"));
        assert!(rows[0].result.is_none());
        assert_eq!(rows[2].text, "Read");
        assert!(rows[1..].iter().all(|m| m.result.is_some()));
    }
}
