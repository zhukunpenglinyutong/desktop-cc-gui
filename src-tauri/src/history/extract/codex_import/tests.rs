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

const IMPORT_CALL: &str = "[external_agent_tool_call: Bash]\ndescription: 测试\ncommand: echo $X\n# 二行\n[/external_agent_tool_call]";
const IMPORT_RESULT: &str =
    "[external_agent_tool_result]\n# 标题\n---\n  输出🙂\n\n[/external_agent_tool_result]";
const IMPORT_NOTICE: &str = "<task-notification>\n<task-id>bg1</task-id>\n<tool-use-id>call1</tool-use-id>\n<output-file>/tmp/bg1</output-file>\n<status>completed</status>\n<summary>完成</summary>\n</task-notification>";

mod compaction;
mod notifications;
mod receipts;
mod summaries;
mod usage;
