use super::*;

use crate::history::extract::pi::pi_async_status;

#[test]
fn pi_async_results_preserve_structured_status_and_scope_tag_fallbacks() {
    let line = serde_json::json!({
        "type": "custom_message",
        "customType": "async-result",
        "timestamp": "2026-10-28T10:00:01Z",
        "content": [{"type": "text", "text": concat!(
            "<task-result id=\"Reviewer\" status=\"failed (exit 1)\">stale</task-result>",
            "<task-result id=\"TagOnly\" agent=\"reviewer\" status=\"failed (exit 1)\" duration=\"9m22s\">",
            "quoted <task-result id=\"OtherJob\" status=\"completed\">unrelated</task-result>",
            "</task-result>"
        )}],
        "details": {"jobs": [
            {"jobId": "bg_2", "type": "bash", "status": "completed", "label": "Build"},
            {"jobId": "Reviewer", "type": "task", "status": "running", "label": "Review"},
            {"jobId": "TagOnly", "type": "task", "label": "Late result"}
        ]}
    });
    for engine in ["pi", "omp"] {
        let parsed = fold_rows(extract_line_messages(engine, &line, ImageMode::Collect));
        assert_eq!(parsed.messages.len(), 1, "{engine}");
        let row = &parsed.messages[0];
        assert_eq!(row.role, "__agent_status__");
        assert!(row.text.is_empty());
        assert_eq!(row.seq, 1);
        assert_eq!(row.ts.as_deref(), Some("2026-10-28T10:00:01Z"));
        let jobs = row.result.as_ref().unwrap()["details"]["jobs"]
            .as_array()
            .unwrap();
        assert_eq!(jobs.len(), 3);
        assert_eq!(jobs[0]["id"], "bg_2");
        assert_eq!(jobs[0]["status"], "completed");
        assert_eq!(jobs[0]["type"], "bash");
        assert_eq!(jobs[1]["id"], "Reviewer");
        assert_eq!(jobs[1]["status"], "running");
        assert_eq!(jobs[1]["label"], "Review");
        assert_eq!(jobs[2]["id"], "TagOnly");
        assert_eq!(jobs[2]["status"], "failed");
        assert!(jobs.iter().all(|job| job["id"] != "OtherJob"));
    }
}

#[test]
fn pi_async_results_match_a_tag_through_the_agent_identity() {
    // omp suffixes the background handle on collision (`Worker-2`) but the
    // agent it belongs to is still `Worker`; a tag names the agent.
    let line = serde_json::json!({
        "type": "custom_message",
        "customType": "async-result",
        "content": [{"type": "text", "text": concat!(
            "<task-result id=\"Worker\" status=\"completed\">done</task-result>"
        )}],
        "details": {"jobs": [
            {"jobId": "Worker-2", "agentId": "Worker", "type": "task"}
        ]}
    });
    let parsed = fold_rows(extract_line_messages("omp", &line, ImageMode::Collect));
    let jobs = parsed.messages[0].result.as_ref().unwrap()["details"]["jobs"]
        .as_array()
        .unwrap();
    assert_eq!(jobs[0]["id"], "Worker");
    assert_eq!(jobs[0]["status"], "completed");
}

#[test]
fn pi_async_results_prefer_agent_identity_when_no_tag_matches() {
    let line = serde_json::json!({
        "type": "custom_message",
        "customType": "async-result",
        "content": [],
        "details": {"jobs": [
            {"jobId": "Worker-2", "agentId": "Worker", "type": "task", "status": "completed"}
        ]}
    });
    let parsed = fold_rows(extract_line_messages("omp", &line, ImageMode::Collect));
    let jobs = parsed.messages[0].result.as_ref().unwrap()["details"]["jobs"]
        .as_array()
        .unwrap();
    assert_eq!(jobs[0]["id"], "Worker");
    assert_eq!(jobs[0]["status"], "completed");
}

#[test]
fn pi_async_results_accept_all_tags_when_job_entries_are_absent() {
    for details in [serde_json::json!({}), serde_json::json!({"jobs": []})] {
        let line = serde_json::json!({
            "type": "custom_message",
            "customType": "async-result",
            "content": concat!(
                "<task-result status='failed (exit 1)' id='First'>failed</task-result>",
                "<task-result id=\"Second\" status=\"completed\">done</task-result>"
            ),
            "details": details
        });
        let parsed = fold_rows(extract_pi_family_line("omp", &line, ImageMode::Collect));
        assert_eq!(parsed.messages.len(), 1);
        let jobs = &parsed.messages[0].result.as_ref().unwrap()["details"]["jobs"];
        assert_eq!(jobs.as_array().unwrap().len(), 2);
        assert_eq!(jobs[0]["id"], "First");
        assert_eq!(jobs[0]["status"], "failed");
        assert_eq!(jobs[1]["id"], "Second");
        assert_eq!(jobs[1]["status"], "completed");
    }
}

#[test]
fn pi_async_results_parse_bare_and_quoted_attributes() {
    let line = serde_json::json!({
        "type": "custom_message",
        "customType": "async-result",
        "content": [{"type": "text", "text": concat!(
            "<task-result id=Bare status=completed>",
            "<task-result id=\"Quoted\" status=\"failed > 1m (exit 2)\">",
            "<task-result id=\"Merged\" status=\"merge failed\">"
        )}],
        "details": {"jobs": []}
    });
    let parsed = fold_rows(extract_pi_family_line("omp", &line, ImageMode::Collect));
    assert_eq!(parsed.messages.len(), 1);
    let jobs = parsed.messages[0].result.as_ref().unwrap()["details"]["jobs"]
        .as_array()
        .unwrap();
    assert_eq!(jobs.len(), 3);
    assert_eq!(jobs[0]["id"], "Bare");
    assert_eq!(jobs[0]["status"], "completed");
    assert_eq!(jobs[1]["id"], "Quoted");
    assert_eq!(jobs[1]["status"], "failed");
    // `merge failed` is a state *phrase*: the leading word is not a state.
    assert_eq!(jobs[2]["id"], "Merged");
    assert_eq!(jobs[2]["status"], "failed");
}

#[test]
fn pi_async_results_resolve_single_job_handle_collisions() {
    for status in [None, Some("running"), Some("unrecognized")] {
        let mut job = serde_json::json!({"jobId": "bg_1-2", "type": "task", "label": "Collision"});
        if let Some(status) = status {
            job["status"] = serde_json::json!(status);
        }
        let line = serde_json::json!({
            "type": "custom_message", "customType": "async-result",
            "content": concat!(
                "Background job bg_1-2 has completed\n\n",
                "<task-result id=\"bg_1\" status=\"completed\"><output>done</output></task-result>"
            ),
            "details": {"jobs": [job]}
        });
        let parsed = fold_rows(extract_pi_family_line("omp", &line, ImageMode::Collect));
        let jobs = parsed.messages[0].result.as_ref().unwrap()["details"]["jobs"]
            .as_array()
            .unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0]["jobId"], "bg_1-2");
        assert_eq!(jobs[0]["id"], "bg_1");
        assert_eq!(jobs[0]["status"], status.unwrap_or("completed"));
        assert_eq!(jobs[0]["label"], "Collision");
    }
}

#[test]
fn pi_async_results_match_batch_headers_not_tag_or_job_order() {
    let line = serde_json::json!({
        "type": "custom_message", "customType": "async-result",
        "content": concat!(
            "── Job Unlisted (not in this delivery) ──\n",
            "<task-result id=\"Waiting\" status=\"completed\">unrelated</task-result>\n",
            "── Job bg_1-2 (Collision) ──\n",
            "<task-result id=\"bg_1\" status=\"completed\"><output>\n",
            "── Job Real-2 (quoted header) ──\n",
            "<task-result id=\"Real-2\" status=\"running\">example</task-result>\n",
            "</output></task-result>\n",
            "── Job Build ──\n",
            "<task-result id=\"NotAnAgent\" status=\"failed\">shell output</task-result>\n",
            "── Job Real-2 ──\n",
            "<task-result id=\"Real-2\" status=\"failed (exit 2)\">failed</task-result>"
        ),
        "details": {"jobs": [
            {"jobId": "Real-2", "type": "task"},
            {"jobId": "Waiting", "type": "task"},
            {"jobId": "Build", "type": "bash", "status": "completed"},
            {"jobId": "bg_1-2", "type": "task"}
        ]}
    });
    let parsed = fold_rows(extract_pi_family_line("omp", &line, ImageMode::Collect));
    let jobs = parsed.messages[0].result.as_ref().unwrap()["details"]["jobs"]
        .as_array()
        .unwrap();
    assert_eq!(jobs.len(), 4);
    assert_eq!(jobs[0]["jobId"], "Real-2");
    assert_eq!(jobs[0]["id"], "Real-2");
    assert_eq!(jobs[0]["status"], "failed");
    assert_eq!(jobs[1]["id"], "Waiting");
    assert!(jobs[1].get("status").is_none());
    assert_eq!(jobs[2]["id"], "Build");
    assert_eq!(jobs[2]["status"], "completed");
    assert_eq!(jobs[2]["type"], "bash");
    assert_eq!(jobs[3]["jobId"], "bg_1-2");
    assert_eq!(jobs[3]["id"], "bg_1");
    assert_eq!(jobs[3]["status"], "completed");
}

#[test]
fn pi_async_results_do_not_take_same_batch_status_from_nested_examples() {
    let balanced = "<task-result id=\"B\" status=\"running\">example</task-result>";
    let bare = "<task-result id=\"B\" status=\"running\">";
    for (wrapper, sample) in [
        ("output", balanced),
        ("preview", balanced),
        ("", balanced),
        ("output", bare),
        ("preview", bare),
    ] {
        for details in [
            None,
            Some(serde_json::json!({"jobs": [
                {"jobId": "A", "type": "task"},
                {"jobId": "B", "type": "task"}
            ]})),
        ] {
            let quoted = if wrapper.is_empty() {
                sample.to_string()
            } else {
                format!("<{wrapper}>{sample}</{wrapper}>")
            };
            let mut line = serde_json::json!({
                "type": "custom_message", "customType": "async-result",
                "content": format!(
                    "<task-result id=\"A\" status=\"completed\">{quoted}</task-result>\n\
                     <task-result id=\"B\" status=\"completed\">done</task-result>"
                )
            });
            if let Some(details) = details {
                line["details"] = details;
            }
            let parsed = fold_rows(extract_pi_family_line("omp", &line, ImageMode::Collect));
            let jobs = parsed.messages[0].result.as_ref().unwrap()["details"]["jobs"]
                .as_array()
                .unwrap();
            assert_eq!(jobs.len(), 2, "{wrapper}");
            assert_eq!(jobs[0]["id"], "A");
            assert_eq!(jobs[0]["status"], "completed");
            assert_eq!(jobs[1]["id"], "B");
            assert_eq!(jobs[1]["status"], "completed");
        }
    }
}

#[test]
fn pi_async_results_normalize_only_known_state_phrases() {
    for state in [
        "active",
        "in_progress",
        "pending",
        "queued",
        "running",
        "aborted",
        "canceled",
        "cancelled",
        "complete",
        "completed",
        "done",
        "error",
        "errored",
        "failed",
        "finished",
        "idle",
        "killed",
        "parked",
        "stopped",
        "succeeded",
        "success",
        "timed_out",
        "timeout",
    ] {
        assert_eq!(pi_async_status(state), Some(state));
    }
    for (phrase, expected) in [
        ("failed > 1m (exit 2)", "failed"),
        ("merge failed", "failed"),
        ("running > 1m", "running"),
        (" COMPLETED (2s) ", "completed"),
    ] {
        let line = serde_json::json!({
            "type": "custom_message", "customType": "async-result",
            "content": format!("<task-result id='Agent' status='{phrase}'>result</task-result>")
        });
        let rows = extract_pi_family_line("omp", &line, ImageMode::Collect);
        assert_eq!(
            rows[0].result.as_ref().unwrap()["details"]["jobs"][0]["status"],
            expected
        );
    }
    for unknown in [
        "",
        "unrecognized",
        "not completed",
        "almost done",
        "merge unknown",
        "1m",
    ] {
        assert_eq!(pi_async_status(unknown), None);
        let line = serde_json::json!({
            "type": "custom_message", "customType": "async-result",
            "content": format!("<task-result id='Agent' status='{unknown}'>result</task-result>")
        });
        assert!(extract_pi_family_line("omp", &line, ImageMode::Collect).is_empty());
    }
}

#[test]
fn pi_async_results_ignore_empty_and_damaged_lines() {
    let damaged = serde_json::json!({
        "type": "custom_message", "customType": "async-result",
        "content": "<task-result id='Broken' status='completed'"
    });
    let valid = serde_json::json!({
        "type": "custom_message", "customType": "async-result",
        "content": "<task-result id='Agent' status='completed'>done</task-result>"
    });
    let input = format!("\nnot json\nnull\n{{}}\n{damaged}\n\n{valid}\n");
    let extractor: LineExtractor<'_> =
        Box::new(|value| extract_pi_family_line("omp", value, ImageMode::Collect));
    let parsed = collect_session(std::io::Cursor::new(input), &extractor, &HashSet::new());
    assert_eq!(parsed.messages.len(), 1);
    assert_eq!(parsed.messages[0].role, "__agent_status__");
    assert_eq!(parsed.messages[0].seq, 1);
    assert_eq!(
        parsed.messages[0].result.as_ref().unwrap()["details"]["jobs"][0]["id"],
        "Agent"
    );
}

#[test]
fn pi_async_results_keep_structured_jobs_without_content() {
    // Some deliveries carry the jobs payload with an empty body. The
    // structured status is the notification; dropping the row would leave
    // the subagent pill running forever.
    let line = serde_json::json!({
        "type": "custom_message", "customType": "async-result", "timestamp": 1_761_000_000_000i64,
        "content": "", "details": {"jobs": [
            {"jobId": "Worker-2", "agentId": "Worker", "type": "task", "status": "completed"}
        ]}
    });
    let rows = extract_pi_family_line("omp", &line, ImageMode::Collect);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].role, "__agent_status__");
    let job = &rows[0].result.as_ref().unwrap()["details"]["jobs"][0];
    assert_eq!(job["id"], "Worker");
    assert_eq!(job["jobId"], "Worker-2");
    assert_eq!(job["status"], "completed");
}

#[test]
fn pi_async_status_does_not_consume_tool_results_or_chat_timestamps() {
    let lines = [
        serde_json::json!({"type": "message", "timestamp": "2026-10-28T10:00:00Z",
                "message": {"role": "user", "content": "Run the task"}}),
        serde_json::json!({"type": "message", "message": {"role": "assistant", "content": [
            {"type": "toolCall", "id": "dispatch", "name": "task", "arguments": {}}
        ]}}),
        serde_json::json!({"type": "custom_message", "customType": "async-result",
        "timestamp": "2026-10-28T10:00:01Z", "details": {"jobs": [
            {"id": "Worker", "status": "completed"}
        ]}}),
        serde_json::json!({"type": "message", "message": {"role": "toolResult",
                "toolCallId": "dispatch", "content": "Spawned"}}),
        serde_json::json!({"type": "message", "timestamp": "2026-10-28T10:00:02Z",
                "message": {"role": "assistant", "content": "Done"}}),
    ];
    let input = lines
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    let extractor: LineExtractor<'_> =
        Box::new(|value| extract_pi_family_line("omp", value, ImageMode::Collect));
    let parsed = collect_session(std::io::Cursor::new(input), &extractor, &HashSet::new());
    assert_eq!(parsed.messages.len(), 4);
    assert_eq!(
        parsed.messages[1].result,
        Some(serde_json::json!("Spawned"))
    );
    assert_eq!(parsed.messages[2].role, "__agent_status__");
    assert_eq!(parsed.messages[3].duration_ms, Some(2000));
    assert_eq!(parsed.messages[3].seq, 4);
    let unrelated = serde_json::json!({"type": "custom_message", "customType": "notice",
            "details": {"jobs": [{"id": "Worker", "status": "completed"}]}});
    assert!(extract_pi_family_line("omp", &unrelated, ImageMode::Collect).is_empty());
}
