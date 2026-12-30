use super::*;

fn parse_usage_log(lines: &[Value]) -> Vec<crate::history::Message> {
    collect_session(
        codex_log(lines).as_bytes(),
        &extractor_for("codex", ImageMode::Collect),
        &HashSet::new(),
    )
    .messages
}

fn cumulative_count(output: i64, cached: i64, cumulative: i64) -> Value {
    let mut count = response_count(output, cached, 1000);
    count["payload"]["info"]["total_token_usage"] = json!({"total_tokens": cumulative});
    count
}

fn assert_billing(reading: &Value, input: i64, output: i64, cached: i64, occupancy: i64) {
    assert_eq!(reading["input_tokens"], input, "{reading}");
    assert_eq!(reading["output_tokens"], output, "{reading}");
    assert_eq!(reading["cached_input_tokens"], cached, "{reading}");
    assert_eq!(reading["total_tokens"], input + output, "{reading}");
    assert_eq!(
        reading["context_usage"]["total_tokens"], occupancy,
        "{reading}"
    );
}

#[test]
fn metrics_codex_reasoning_aliases_share_a_bucket_without_inflating_totals() {
    let mut first = cumulative_count(10, 90, 110);
    let mut second = cumulative_count(20, 10, 230);
    first["payload"]["info"]["last_token_usage"]["reasoning_tokens"] = json!(3);
    second["payload"]["info"]["last_token_usage"]["reasoning_output_tokens"] = json!(7);
    let rows = parse_usage_log(&[
        codex_event("task_started", "t"),
        codex_message("user", "question"),
        codex_turn_message("assistant", "done", "t"),
        first,
        second,
    ]);
    let reading = rows[1].usage.as_ref().unwrap();
    assert_billing(reading, 200, 30, 100, 120);
    assert_eq!(reading["reasoning_output_tokens"], 10);
    assert_eq!(reading["context_usage"]["reasoning_output_tokens"], 7);
}

#[test]
fn codex_named_steps_ignore_anonymous_rollback_and_legacy_steps_use_cumulative_progress() {
    let a = cumulative_count(10, 90, 110);
    let b = cumulative_count(20, 10, 230);
    for records in [
        vec![
            response_record("t", "A"),
            a.clone(),
            response_record("t", "B"),
            b.clone(),
            a.clone(),
        ],
        vec![a.clone(), a.clone(), b.clone()],
        vec![
            a.clone(),
            codex_event("agent_message", "t"),
            a.clone(),
            b.clone(),
            a.clone(),
        ],
    ] {
        let mut lines = vec![
            codex_event("task_started", "t"),
            codex_message("user", "question"),
            codex_turn_message("assistant", "done", "t"),
        ];
        lines.extend(records);
        let rows = parse_usage_log(&lines);
        assert_billing(rows[1].usage.as_ref().unwrap(), 200, 30, 100, 120);
    }
}

#[test]
fn codex_occupancy_reestimate_between_steps_does_not_replace_billing() {
    let a = cumulative_count(10, 90, 110);
    let estimate = json!({"type":"event_msg","payload":{"type":"token_count","info":{
        "last_token_usage":{"input_tokens":40,"total_tokens":40},
        "total_token_usage":{"total_tokens":110}
    }}});
    for gap in [false, true] {
        let mut lines = vec![
            codex_event("task_started", "t"),
            codex_message("user", "question"),
            codex_turn_message("assistant", "done", "t"),
            a.clone(),
        ];
        if gap {
            lines.push(codex_event("agent_message", "t"));
        }
        lines.extend([estimate.clone(), estimate.clone()]);
        let rows = parse_usage_log(&lines);
        assert_billing(rows[1].usage.as_ref().unwrap(), 100, 10, 90, 40);
        lines.push(a.clone());
        let rows = parse_usage_log(&lines);
        assert_billing(rows[1].usage.as_ref().unwrap(), 100, 10, 90, 40);
        lines.push(cumulative_count(20, 10, 230));
        let rows = parse_usage_log(&lines);
        assert_billing(rows[1].usage.as_ref().unwrap(), 200, 30, 100, 120);
    }
}

#[test]
fn codex_partial_echo_preserves_known_fields_and_replay_alone_cannot_bill_a_new_request() {
    let original = cumulative_count(33, 20, 133);
    for gap in [false, true] {
        let mut lines = vec![
            codex_event("task_started", "a"),
            codex_message("user", "one"),
            codex_message("assistant", "first"),
            original.clone(),
        ];
        if gap {
            lines.push(codex_event("agent_message", "a"));
        }
        lines.push(
            json!({"type":"event_msg","payload":{"type":"token_count","info":{
                "last_token_usage":{"total_tokens":133},"total_token_usage":{"total_tokens":133}
            }}}),
        );
        let rows = parse_usage_log(&lines);
        assert_billing(rows[1].usage.as_ref().unwrap(), 100, 33, 20, 133);
        lines.extend([
            codex_event("task_complete", "a"),
            codex_event("task_started", "b"),
            codex_message("user", "two"),
            codex_message("assistant", "second"),
            original.clone(),
        ]);
        let rows = parse_usage_log(&lines);
        assert_billing(rows[1].usage.as_ref().unwrap(), 100, 33, 20, 133);
        assert!(rows[3].usage.is_none(), "{:?}", rows[3].usage);
        lines.push(cumulative_count(20, 10, 253));
        let rows = parse_usage_log(&lines);
        assert_billing(rows[3].usage.as_ref().unwrap(), 100, 20, 10, 120);
    }
}

#[test]
fn codex_equal_steps_are_independent_with_progress_or_distinct_response_ids() {
    for named in [false, true] {
        let mut a = cumulative_count(10, 90, 110);
        let mut b = cumulative_count(10, 90, if named { 110 } else { 220 });
        if named {
            a["payload"]["response_id"] = json!("A");
            b["payload"]["response_id"] = json!("B");
        }
        let rows = parse_usage_log(&[
            codex_event("task_started", "t"),
            codex_message("assistant", "done"),
            a,
            b,
        ]);
        assert_billing(rows[0].usage.as_ref().unwrap(), 200, 20, 180, 110);
    }
}

#[test]
fn codex_response_id_can_arrive_after_its_anonymous_snapshot() {
    let a = cumulative_count(10, 90, 110);
    let rows = parse_usage_log(&[
        codex_event("task_started", "t"),
        codex_message("assistant", "done"),
        a.clone(),
        response_record("t", "A"),
        a,
        response_record("t", "B"),
        cumulative_count(20, 10, 230),
    ]);
    assert_billing(rows[0].usage.as_ref().unwrap(), 200, 30, 100, 120);
}

#[test]
fn codex_reset_needs_current_evidence_and_keeps_the_previous_turn_intact() {
    for confirmed in [false, true] {
        let mut reset = cumulative_count(20, 10, 120);
        if confirmed {
            reset["payload"]["turn_id"] = json!("b");
        }
        let rows = parse_usage_log(&[
            codex_event("task_started", "a"),
            codex_message("assistant", "first"),
            cumulative_count(33, 20, 933),
            codex_event("task_started", "b"),
            codex_message("assistant", "second"),
            reset,
        ]);
        assert_billing(rows[0].usage.as_ref().unwrap(), 100, 33, 20, 133);
        if confirmed {
            assert_billing(rows[1].usage.as_ref().unwrap(), 100, 20, 10, 120);
        } else {
            assert!(rows[1].usage.is_none());
        }
    }
}

#[test]
fn codex_unpaired_compaction_does_not_overwrite_the_previous_answer() {
    for named in [true, false] {
        let mut lines = vec![
            codex_event("task_started", "t"),
            codex_message("assistant", "first"),
            response_record("t", "A"),
            cumulative_count(10, 90, 110),
        ];
        if named {
            lines.push(response_record("t", "compact"));
        }
        lines.extend([
            codex_turn_usage(5000, 300),
            json!({"type":"compacted","payload":{"message":"summary"}}),
        ]);
        let rows = parse_usage_log(&lines);
        assert_billing(rows[0].usage.as_ref().unwrap(), 100, 10, 90, 110);
        assert_eq!(rows[1].role, COMPACT_SUMMARY_ROLE);
        assert_eq!(
            rows[1].usage.as_ref().unwrap()["context_usage"]["total_tokens"],
            5300
        );
    }
}

#[test]
fn codex_contradictory_cache_cannot_be_hidden_by_a_later_step() {
    let rows = parse_usage_log(&[
        codex_event("task_started", "t"),
        codex_message("assistant", "done"),
        cumulative_count(10, 110, 110),
        cumulative_count(20, 10, 230),
    ]);
    let usage = rows[0].usage.as_ref().unwrap();
    assert!(usage.get("cached_input_tokens").is_none());
    assert_eq!(usage["input_tokens"], 200);
    assert_eq!(usage["output_tokens"], 30);
    assert_eq!(usage["total_tokens"], 230);
    assert_eq!(usage["context_usage"]["cached_input_tokens"], 10);
    assert_eq!(usage["context_usage"]["total_tokens"], 120);
}

#[test]
fn codex_identified_reset_starts_a_new_baseline_for_anonymous_steps() {
    let rows = parse_usage_log(&[
        codex_event("task_started", "a"),
        codex_message("assistant", "first"),
        cumulative_count(33, 20, 933),
        codex_event("task_started", "b"),
        codex_message("assistant", "next"),
        response_record("b", "A"),
        cumulative_count(10, 90, 110),
        cumulative_count(20, 10, 230),
    ]);
    assert_billing(rows[0].usage.as_ref().unwrap(), 100, 33, 20, 133);
    assert_billing(rows[1].usage.as_ref().unwrap(), 200, 30, 100, 120);
}

#[test]
fn codex_capacity_only_update_survives_intervening_event() {
    let rows = parse_usage_log(&[
        codex_event("task_started", "t"),
        codex_message("assistant", "done"),
        cumulative_count(20, 10, 120),
        codex_event("agent_message", "t"),
        json!({"type":"event_msg","payload":{"type":"token_count","info":{"model_context_window":2000}}}),
    ]);
    let usage = rows[0].usage.as_ref().unwrap();
    assert_billing(usage, 100, 20, 10, 120);
    assert_eq!(usage["model_context_window"], 2000);
    assert_eq!(usage["context_usage"]["model_context_window"], 2000);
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
