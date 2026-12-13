//! Codex Desktop serializes imported tool activity as ordinary messages.
//! The same rollout can continue with native turns where those strings are
//! literal user/model text. Never infer an import from the message body.

use super::{
    extract_codex_line, type_str, wrapped_tag_only, ImageMode, LineExtractor, LineRow, LineRows,
    COMPACT_SUMMARY_ROLE,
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

/// A local summarizer writes an ordinary assistant response immediately
/// before its usage record and the structural `compacted` entry. Hold at most
/// one possible summary. A different record, abort or EOF releases it intact.
#[derive(Default)]
struct Compaction {
    turn_id: Option<String>,
    public_message: bool,
    pending: Option<LineRow>,
    response_id: Option<String>,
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
        if self.pending.is_some()
            && kind == "token_usage_record"
            && self.response_id.is_none()
            && payload["turn_id"].as_str() == self.turn_id.as_deref()
        {
            self.response_id = record_id(&payload["response_id"]);
            return rows;
        }
        if let (Some(row), "token_count") = (self.pending.as_mut(), event) {
            if let Some(usage) = rows.pop().and_then(|r| r.usage) {
                row.usage = Some(usage);
            }
            return rows;
        }
        if kind == "compacted" && payload.is_object() {
            return self.marker(value);
        }

        let previous = self.pending.take();
        self.response_id = None;
        if event == "task_started" {
            self.turn_id = record_id(&payload["turn_id"]);
            self.public_message = false;
        } else if value.is_null()
            || kind == "session_meta"
            || matches!(event, "task_complete" | "turn_aborted")
        {
            *self = Self::default();
        } else if event == "item_completed" && type_str(&payload["item"]) == "AgentMessage" {
            // Explicitly visible replies must survive even if quoted verbatim
            // by the summary or followed by a compaction without its own text.
            self.public_message = true;
        } else if kind == "response_item" && turn == Turn::Native {
            let public = std::mem::take(&mut self.public_message);
            let metadata = &payload["internal_chat_message_metadata_passthrough"];
            if !public
                && self.turn_id.is_some()
                && metadata["turn_id"].as_str() == self.turn_id.as_deref()
                && matches!(rows.as_slice(), [r] if r.role == "assistant" && r.images.is_empty() && !r.images_omitted)
            {
                self.pending = rows.pop();
            }
        }
        if let Some(row) = previous {
            rows.insert(0, row);
        }
        rows
    }

    /// Only collapse a response positively paired by the CLI. The CLI's
    /// wrapper text can change, but the summary itself must match exactly.
    /// Missing or contradictory evidence leaves the original answer intact.
    fn marker(&mut self, value: &Value) -> LineRows {
        let payload = &value["payload"];
        let message = payload["message"].as_str().unwrap_or_default();
        let ts = value["timestamp"].as_str().map(str::to_owned);
        let response_id = self.response_id.take();
        let mut rows = Vec::new();
        if let Some(mut row) = self.pending.take() {
            let latest = &payload["latest_token_usage_record"];
            if response_id.is_some()
                && response_id.as_deref() == payload["compaction_response_id"].as_str()
                && latest["turn_id"]
                    .as_str()
                    .is_none_or(|id| Some(id) == self.turn_id.as_deref())
                && latest["response_id"]
                    .as_str()
                    .is_none_or(|id| Some(id) == response_id.as_deref())
                && message
                    .strip_suffix(&row.text)
                    .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('\n'))
            {
                row.role = COMPACT_SUMMARY_ROLE.into();
                row.ts = ts.or(row.ts);
                return vec![row];
            }
            rows.push(row);
        }
        rows.push(LineRow::new(COMPACT_SUMMARY_ROLE, message.to_owned(), ts));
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
        collect_session, extractor_for, user_row_lines, walk_lines, ImageMode, ScanAcc, ScanSummary,
        COMPACT_SUMMARY_ROLE,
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
        );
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
        );
        acc.finish()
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
            json!({"type":"compacted","timestamp":"2026-12-15T10:20:00Z",
                "payload":{"message":"CLI prefix\n已完成"}}),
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
                (
                    COMPACT_SUMMARY_ROLE,
                    "已完成之后我们继续讨论了别的事情"
                ),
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
        );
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
