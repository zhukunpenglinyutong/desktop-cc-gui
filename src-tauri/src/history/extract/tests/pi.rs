use super::*;

#[test]
fn metrics_pi_response_revisions_and_missing_tool_usage_survive_reload() {
    use serde_json::json;
    let log = [
        json!({"type":"message","message":{"role":"user","content":"prompt"}}),
        json!({"type":"message","message":{"role":"assistant","responseId":"tool",
            "content":[{"type":"toolCall","name":"read","id":"call"}]}}),
        json!({"type":"message","id":"a","message":{"role":"assistant","responseId":"same",
            "content":"first","usage":{"input":5,"output":4,"cacheRead":10}}}),
        json!({"type":"message","id":"b","message":{"role":"assistant","responseId":"same",
            "content":"final","usage":{"input":6,"output":7,"cacheRead":10}}}),
    ].iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
    for engine in ["pi", "omp"] {
        let rows = collect_session(log.as_bytes(), &extractor_for(engine, ImageMode::Collect),
            &HashSet::new()).messages;
        let usage = rows.last().unwrap().usage.as_ref().unwrap();
        assert_eq!(usage["output_tokens"], 7);
        assert_eq!(usage["total_tokens"], 23);
        assert!(usage.get("cache_read_input_tokens").is_none());
        assert_eq!(usage["context_usage"]["cache_read_input_tokens"], 10);
    }
}

#[test]
fn pi_and_omp_count_interleaved_blocks_and_repeated_source_ids_only_once() {
    use serde_json::json;
    let a = json!({"input":10,"cacheRead":90,"output":10,"totalTokens":110});
    let b = json!({"input":90,"cacheRead":10,"output":20,"totalTokens":120});
    let log = [
        json!({"type":"message","message":{"role":"user","content":"question"}}),
        json!({"type":"message","id":"A","message":{"role":"assistant","usage":a,"content":[
            {"type":"toolCall","name":"read","id":"x"},
            {"type":"toolCall","name":"read","id":"y"}]}}),
        json!({"type":"message","message":{"role":"toolResult","toolCallId":"y","content":"second"}}),
        json!({"type":"message","message":{"role":"toolResult","toolCallId":"x","content":"first"}}),
        json!({"type":"message","id":"B","message":{"role":"assistant","usage":b,"content":[
            {"type":"text","text":"working"},{"type":"toolCall","name":"list","id":"z"},
            {"type":"text","text":"almost"}]}}),
        json!({"type":"message","id":"B","message":{"role":"assistant","usage":b,"content":"done"}}),
        json!({"type":"message","message":{"role":"user","content":[]}}),
        json!({"type":"message","id":"C","message":{"role":"assistant","usage":a,"content":[
            {"type":"toolCall","name":"read","id":"another"}]}}),
    ].iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
    for engine in ["pi", "omp"] {
        let rows = collect_session(
            log.as_bytes(),
            &extractor_for(engine, ImageMode::Collect),
            &HashSet::new(),
        )
        .messages;
        assert_eq!(
            user_row_lines(engine, log.as_bytes(), &HashSet::new()),
            [0, usize::MAX]
        );
        assert_eq!(rows[1].result, Some(json!("first")));
        assert_eq!(rows[2].result, Some(json!("second")));
        assert_eq!(rows[6].text, "done");
        assert!(rows
            .iter()
            .filter(|row| row.text != "done")
            .all(|row| row.usage.is_none()));
        let usage = rows[6].usage.as_ref().unwrap();
        assert_eq!(usage["input_tokens"], 100, "{engine}");
        assert_eq!(usage["cache_read_input_tokens"], 100);
        assert_eq!(usage["output_tokens"], 30);
        assert_eq!(usage["total_tokens"], 230);
        assert_eq!(usage["context_usage"]["total_tokens"], 120);
        assert_eq!(usage["context_usage"]["cache_read_input_tokens"], 10);
    }
}

#[test]
fn pi_family_line_extracts_thinking_in_order() {
    let line: Value = serde_json::json!({
        "type": "message",
        "timestamp": "2026-09-05T11:12:16.469Z",
        "message": {
            "role": "assistant",
            "content": [
                {"type": "thinking", "thinking": "first thought", "thinkingSignature": "sig"},
                {"type": "text", "text": "answer one"},
                {"type": "toolCall", "name": "read", "intent": "Listing root", "arguments": {"path": "src/main.rs"}},
                {"type": "text", "text": "answer two"}
            ]
        }
    });
    let rows = extract_pi_family_line("omp", &line, ImageMode::Collect);
    let roles: Vec<&str> = rows.iter().map(|r| r.role.as_str()).collect();
    assert_eq!(roles, ["thinking", "assistant", "tool", "assistant"]);
    assert_eq!(rows[0].text, "first thought");
    assert_eq!(rows[1].text, "answer one");
    assert_eq!(rows[2].text, "read · Listing root");
    assert_eq!(rows[2].path.as_deref(), Some("src/main.rs"));
    assert_eq!(
        rows[2].args,
        Some(serde_json::json!({"path": "src/main.rs"}))
    );
    assert_eq!(rows[3].text, "answer two");
    assert_eq!(rows[3].path, None);
}

/// Issue #1618: pi records a compaction as its own entry type
/// (`type:"compaction"` with `summary`), not as a message. The timeline
/// draws that point as the same grey curtain Claude's reloaded summary
/// gets (#1603), so it must survive as a `__compact_summary__` row.
#[test]
fn pi_compaction_line_becomes_the_compact_summary_row() {
    // Shape copied from a real pi compaction (pi 1.8.0, session
    // 01a262dc-8837-77b0-87d1-a8737ce2d44e).
    let line = serde_json::json!({
        "type": "compaction",
        "id": "c1",
        "parentId": "a1",
        "timestamp": "2026-12-11T02:09:31.484Z",
        "summary": "## Goal\nThe user asked for one character.",
        "firstKeptEntryId": "c839d9f0",
        "tokensBefore": 6310,
        "details": {"readFiles": [], "modifiedFiles": []},
        "usage": {"input": 536, "output": 459, "totalTokens": 995},
        "fromHook": false
    });
    let rows = extract_pi_family_line("pi", &line, ImageMode::Collect);
    // Sidebar identity: the row counts, but title and preview keep coming
    // from user/assistant rows only, so the summary's file paths never leak
    // into a session title.
    let mut acc = ScanAcc::default();
    for row in extract_pi_family_line("pi", &line, ImageMode::Collect) {
        acc.accept(row);
    }
    let scan = acc.finish();
    assert_eq!(scan.message_count, 1);
    assert_eq!(scan.title, "");
    assert_eq!(scan.preview, "");
    let parsed = fold_rows(rows);
    assert_eq!(
        parsed.messages.len(),
        1,
        "the compaction must keep its place"
    );
    assert_eq!(parsed.messages[0].role, COMPACT_SUMMARY_ROLE);
    // The body is the CLI's own summary, kept for search but never rendered:
    // the row shows the grey i18n line instead.
    assert!(
        parsed.messages[0].text.contains("## Goal"),
        "the summary body rides along: {}",
        parsed.messages[0].text
    );
    assert_eq!(
        parsed.messages[0].ts.as_deref(),
        Some("2026-12-11T02:09:31.484Z")
    );
}

/// A compaction entry with no summary body (`fromHook` compactions can be
/// empty) is still a finished compaction: the grey marker must not vanish
/// with the text. Both the extractor and `fold_rows` dropped empty rows.
#[test]
fn pi_empty_summary_compaction_keeps_the_marker() {
    let line = serde_json::json!({
        "type": "compaction",
        "id": "c2",
        "parentId": "a1",
        "timestamp": "2026-12-11T02:20:00.000Z",
        "summary": "",
        "firstKeptEntryId": "c839d9f0",
        "tokensBefore": 6310,
        "fromHook": true
    });
    let parsed = fold_rows(extract_pi_family_line("pi", &line, ImageMode::Collect));
    assert_eq!(
        parsed.messages.len(),
        1,
        "the marker survives an empty body"
    );
    assert_eq!(parsed.messages[0].role, COMPACT_SUMMARY_ROLE);
    assert!(parsed.messages[0].text.is_empty());
    assert_eq!(
        parsed.messages[0].ts.as_deref(),
        Some("2026-12-11T02:20:00.000Z")
    );
}

/// The same file's ordinary rows keep the roles they had.
#[test]
fn pi_messages_next_to_a_compaction_keep_their_roles() {
    let user = serde_json::json!({
        "type": "message",
        "timestamp": "2026-12-11T02:09:09.900Z",
        "message": {"role": "user", "content": [{"type": "text", "text": "hi"}]}
    });
    let assistant = serde_json::json!({
        "type": "message",
        "timestamp": "2026-12-11T02:09:10.900Z",
        "message": {"role": "assistant", "content": [{"type": "text", "text": "hello"}]}
    });
    let parsed = fold_rows(
        [user, assistant]
            .iter()
            .flat_map(|line| extract_pi_family_line("pi", line, ImageMode::Collect))
            .collect(),
    );
    let roles: Vec<&str> = parsed.messages.iter().map(|m| m.role.as_str()).collect();
    assert_eq!(roles, ["user", "assistant"]);
    let texts: Vec<&str> = parsed.messages.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(texts, ["hi", "hello"]);
}

#[test]
fn pi_family_history_serializes_pending_call_identity_and_failed_edit_details() {
    for engine in ["pi", "omp"] {
        let call = serde_json::json!({
            "type":"message", "message":{"role":"assistant","content":[
                {"type":"toolCall","id":" call-1 ","name":"edit","arguments":{"path":"a.md"}},
                {"type":"toolCall","id":"call-2","name":"edit","arguments":{"path":"b.md"}},
                {"type":"toolCall","id":"call-3","name":"edit","arguments":{"path":"c.md"}}
            ]}
        });
        let failure = |id: &str, details: Value| {
            serde_json::json!({
                "type":"message","message":{"role":"toolResult","toolCallId":id,
                "content":[{"type":"text","text":"Validation failed"}],"isError":true,"details":details}
            })
        };
        let details = serde_json::json!({"diff":"-1 old\n+1 new"});
        let input = format!(
            "{call}\n{}\n{}",
            failure("call-2", details.clone()),
            failure("call-1", Value::Null)
        );
        let parsed = collect_session(
            std::io::Cursor::new(input),
            &extractor_for(engine, ImageMode::Collect),
            &HashSet::new(),
        );
        let rows = serde_json::to_value(&parsed.messages).unwrap();
        assert_eq!(rows[0]["toolCallId"], "call-1");
        assert_eq!(
            rows[0]["result"],
            serde_json::json!({"text":"Validation failed","isError":true})
        );
        assert_eq!(rows[1]["result"]["isError"], true);
        assert_eq!(rows[1]["result"]["details"], details);
        assert_eq!(rows[2]["toolCallId"], "call-3");
        assert!(rows[2].get("result").is_none());
    }
}

/// Results pair with their call by id, not by arrival order: parallel tool
/// calls finish in whatever order they finish, and the fallback (attach to
/// the latest row still without a result) mislabels them when they do.
/// The `details` payload is what the subagent panel reads for job status.
#[test]
fn pi_tool_results_pair_with_their_call_ids() {
    let call = |id: &str| {
        serde_json::json!({
            "type": "message",
            "message": {"role": "assistant", "content": [{
                "type": "toolCall",
                "id": id,
                "name": "hub",
                "intent": "Waiting for workers",
                "arguments": {"op": "wait"}
            }]}
        })
    };
    let result = |id: &str, text: &str, status: &str| {
        serde_json::json!({
            "type": "message",
            "message": {
                "role": "toolResult",
                "toolCallId": id,
                "content": [{"type": "text", "text": text}],
                "details": {"jobs": [{"id": id, "status": status}]}
            }
        })
    };
    let lines = vec![
        call("call_a"),
        call("call_b"),
        // Out of order: `a` answers first even though `b` was called later.
        result("call_a", "## Still Running (1)", "running"),
        // Replayed or unmatched results must not consume another call.
        result("call_a", "duplicate", "failed"),
        result("unknown_call", "unmatched", "failed"),
        result("call_b", "done", "completed"),
    ];
    let input = lines
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    let extractor: LineExtractor<'_> =
        Box::new(|value: &Value| extract_pi_family_line("omp", value, ImageMode::Collect));
    let parsed = collect_session(std::io::Cursor::new(input), &extractor, &HashSet::new());

    let (first, second) = (&parsed.messages[0], &parsed.messages[1]);
    assert_eq!(
        first.result.as_ref().unwrap()["details"]["jobs"][0]["status"],
        "running"
    );
    assert_eq!(
        second.result.as_ref().unwrap()["details"]["jobs"][0]["status"],
        "completed"
    );
}

#[test]
fn pi_tool_results_populate_todos_from_details_phases() {
    let call = serde_json::json!({
        "type": "message",
        "message": {"role": "assistant", "content": [{
            "type": "toolCall",
            "id": "todo_call_1",
            "name": "todo",
            "intent": "Initialize todos",
            "arguments": {"op": "init", "list": [{"phase": "P1", "items": ["Task 1"]}]}
        }]}
    });
    let result = serde_json::json!({
        "type": "message",
        "message": {
            "role": "toolResult",
            "toolCallId": "todo_call_1",
            "content": [{"type": "text", "text": "Done"}],
            "details": {
                "phases": [
                    {
                        "name": "P1",
                        "tasks": [{"content": "Task 1", "status": "completed"}]
                    }
                ]
            }
        }
    });
    let input = format!("{}\n{}", call, result);
    let extractor: LineExtractor<'_> =
        Box::new(|value: &Value| extract_pi_family_line("omp", value, ImageMode::Collect));
    let parsed = collect_session(std::io::Cursor::new(input), &extractor, &HashSet::new());
    assert_eq!(parsed.messages.len(), 1);
    let todos = parsed.messages[0]
        .todos
        .as_ref()
        .expect("todos must be populated");
    assert_eq!(todos.items.len(), 1);
    assert_eq!(todos.items[0].content, "Task 1");
    assert_eq!(todos.items[0].status, "complete");
}

#[test]
fn pi_toolcall_row_carries_todo_patch() {
    let line: Value = serde_json::json!({
        "type": "message",
        "timestamp": "2026-09-05T11:12:16.469Z",
        "message": {
            "role": "assistant",
            "content": [
                {"type": "toolCall", "name": "todo", "arguments": {"op": "done", "task": "scan files"}}
            ]
        }
    });
    let rows = extract_pi_family_line("omp", &line, ImageMode::Collect);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].role, "tool");
    let todos = rows[0].todos.as_ref().expect("todos payload");
    assert!(!todos.replace);
    assert_eq!(todos.items.len(), 1);
    assert_eq!(todos.items[0].content, "scan files");
    assert_eq!(todos.items[0].status, "complete");
}
