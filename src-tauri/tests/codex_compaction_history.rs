use ccgui_next_lib::history::{parse_session_file, scan_summary_file, Message, ScanSummary};
use serde_json::{json, Value};
use std::collections::HashSet;

fn user(text: &str) -> Value {
    json!({"type": "response_item", "payload": {"type": "message", "role": "user",
        "content": [{"type": "input_text", "text": text}]}})
}

fn answer(text: &str) -> Value {
    json!({"type": "response_item", "payload": {"type": "message", "role": "assistant",
        "phase": "final_answer", "content": [{"type": "output_text", "text": text}]}})
}

fn usage(response_id: &str, output: i64) -> Value {
    json!({"type": "token_usage_record", "payload": {"response_id": response_id,
        "usage": {"input_tokens": 40, "output_tokens": output}}})
}

fn token_count(output: i64) -> Value {
    json!({"type": "event_msg", "payload": {"type": "token_count",
        "info": {"last_token_usage": {"input_tokens": 40, "output_tokens": output}}}})
}

fn compacted(response_id: &str, message: &str) -> Value {
    json!({"type": "compacted", "payload": {"compaction_response_id": response_id,
        "message": message}})
}

fn history(records: &[Value]) -> (Vec<Message>, ScanSummary) {
    let path =
        std::env::temp_dir().join(format!("ccgui-compaction-{}.jsonl", uuid::Uuid::new_v4()));
    let lines: Vec<_> = records.iter().map(Value::to_string).collect();
    std::fs::write(&path, lines.join("\n")).unwrap();
    let frames = HashSet::new();
    let session = parse_session_file("codex", &path, &frames).unwrap();
    let sidebar = scan_summary_file("codex", &path, &frames).unwrap();
    std::fs::remove_file(path).unwrap();
    (session.messages, sidebar)
}

#[test]
fn identified_compaction_keeps_citations_and_command_identity_on_one_marker() {
    let mut command = user("/compact");
    let original = "进度说明\n\n<oai-mem-citation>\n<citation_entries>\nMEMORY.md:2-4|note=[来源]\n</citation_entries>\n</oai-mem-citation>";
    let mut summary = answer(original);
    for row in [&mut command, &mut summary] {
        row["payload"]["internal_chat_message_metadata_passthrough"] = json!({"turn_id":"task-b"});
    }
    let mut record = usage("resp-b", 12);
    record["payload"]["turn_id"] = json!("task-b");
    let (messages, sidebar) = history(&[
        answer("上一轮答复"),
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"task-b"}}),
        command,
        summary,
        record,
        token_count(12),
        compacted("resp-b", "恢复提示\n进度说明"),
    ]);
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[2].role, "__compact_summary__");
    assert_eq!(messages[2].text, original);
    assert_eq!(messages[2].compact_command_seq, Some(messages[1].seq));
    assert_eq!(messages[2].assistant_phase, None);
    assert_eq!(messages[2].usage.as_ref().unwrap()["output_tokens"], 12);
    assert_eq!(messages[0].usage, None);
    assert_eq!(sidebar.preview, "上一轮答复");
}

#[test]
fn matched_compaction_preserves_the_original_summary_and_its_source() {
    let citation = concat!(
        "<oai-mem-citation>\n<citation_entries>\nMEMORY.md:4-6|note=[earlier result]\n",
        "</citation_entries>\n<rollout_ids>\n</rollout_ids>\n</oai-mem-citation>"
    );
    for (intro, body, has_phase, citation_indent) in [
        (
            concat!(
                "Another language model started to solve this problem. ",
                "Here is the summary produced by the other language model:\n"
            ),
            "The report is ready.",
            true,
            "  ",
        ),
        (
            "以下内容供下一轮处理使用。\n\n",
            "图表已经整理完成。",
            false,
            "",
        ),
    ] {
        let original = format!("{body}\n\n{citation_indent}{citation}");
        let mut summary = answer(&original);
        if !has_phase {
            summary["payload"].as_object_mut().unwrap().remove("phase");
        }
        let mut records = vec![
            user("Prepare a report"),
            summary,
            usage("resp-compact", 12),
            token_count(12),
            compacted("resp-compact", &format!("{intro}{body}")),
        ];
        let (_, before_answer) = history(&records);

        records.push(
            json!({"type": "response_item", "payload": {"type": "reasoning",
            "summary": [{"type": "summary_text", "text": "Checking the figures"}]}}),
        );
        records.push(answer("The final figures have been checked."));
        let (messages, sidebar) = history(&records);
        let content: Vec<_> = messages
            .iter()
            .map(|m| (m.role.as_str(), m.text.as_str()))
            .collect();
        assert_eq!(
            content,
            [
                ("user", "Prepare a report"),
                ("context_summary", original.as_str()),
                ("thinking", "Checking the figures"),
                ("assistant", "The final figures have been checked."),
            ]
        );
        assert!(
            !before_answer.preview.contains(body),
            "preview: {}",
            before_answer.preview
        );
        assert_eq!(sidebar.preview, "The final figures have been checked.");
    }
}

#[test]
fn ordinary_final_answers_survive_missing_mismatched_and_cross_turn_compactions() {
    let body = "Here is the summary produced by the other language model.";
    let mut cases = vec![
        ("consecutive answers", vec![]),
        ("no usage record", vec![compacted("resp-b", body)]),
        (
            "empty response IDs",
            vec![usage("", 12), compacted("", body)],
        ),
        (
            "different response IDs",
            vec![usage("resp-a", 12), compacted("resp-b", body)],
        ),
        (
            "different summary",
            vec![
                usage("resp-a", 12),
                compacted("resp-a", "A different response."),
            ],
        ),
    ];
    for (name, boundary) in [
        ("new user request", user("New request")),
        (
            "tool call",
            json!({"type": "response_item", "payload": {"type": "function_call",
            "name": "read", "arguments": "{}", "call_id": "call-1"}}),
        ),
        (
            "new turn",
            json!({"type": "event_msg", "payload": {"type": "task_started", "turn_id": "turn-2"}}),
        ),
        (
            "completed turn",
            json!({"type": "event_msg", "payload": {"type": "task_complete", "turn_id": "turn-1"}}),
        ),
    ] {
        cases.push((
            name,
            vec![usage("resp-a", 12), boundary, compacted("resp-a", body)],
        ));
    }
    for (name, intermediate) in cases {
        let mut records = vec![user("First request"), answer(body)];
        records.extend(intermediate);
        records.push(answer("第二份答复。"));
        let (messages, _) = history(&records);
        let answers: Vec<_> = messages
            .iter()
            .filter(|m| m.role == "assistant")
            .map(|m| (m.assistant_phase.as_deref(), m.text.as_str()))
            .collect();
        assert_eq!(
            answers,
            [
                (Some("final_answer"), body),
                (Some("final_answer"), "第二份答复。")
            ],
            "{name}"
        );
    }
}

#[test]
fn a_final_answer_at_end_of_file_remains_the_sidebar_preview() {
    let text = "The report is ready.";
    let (messages, sidebar) = history(&[answer(text)]);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].role, "assistant");
    assert_eq!(messages[0].assistant_phase.as_deref(), Some("final_answer"));
    assert_eq!(messages[0].text, text);
    assert_eq!(sidebar.preview, text);
}

#[test]
fn compaction_token_counts_stay_with_the_summary_and_preserve_the_previous_answer() {
    let (messages, sidebar) = history(&[
        answer("Earlier answer"),
        usage("resp-regular", 35),
        token_count(35),
        answer("Current progress"),
        usage("resp-compact", 12),
        token_count(12),
        compacted(
            "resp-compact",
            "Resume using the following text.\n\nCurrent progress",
        ),
    ]);
    let rows: Vec<_> = messages
        .iter()
        .map(|message| {
            let output = message
                .usage
                .as_ref()
                .and_then(|usage| usage["output_tokens"].as_i64());
            (message.role.as_str(), message.text.as_str(), output)
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("assistant", "Earlier answer", Some(35)),
            ("context_summary", "Current progress", Some(12)),
        ]
    );
    assert_eq!(sidebar.preview, "Earlier answer");
}
