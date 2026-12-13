//! Codex Desktop serializes imported tool activity as ordinary messages.
//! The same rollout can continue with native turns where those strings are
//! literal user/model text. Never infer an import from the message body.

use super::{extract_codex_line, type_str, wrapped_tag_only, ImageMode, LineExtractor, LineRow};
use crate::history::tagged_body;
use serde_json::{json, Value};
use std::cell::Cell;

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
        extract_codex_line(value, images)
    })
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
    };
    use serde_json::Value;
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
