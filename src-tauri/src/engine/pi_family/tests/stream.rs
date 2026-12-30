use super::*;

#[test]
fn metrics_pi_only_times_assistant_responses_and_marks_missing_usage() {
    use serde_json::json;
    let mut out = Vec::new();
    for role in ["user", "toolResult"] {
        for kind in ["message_start", "message_end"] {
            let frame = json!({"type":kind,"message":{"role":role,"usage":{"output":99}}});
            parse_pi_family_line(&frame.to_string(), &mut out);
        }
    }
    assert!(out.is_empty(), "{out:?}");
    for report in [Value::Null, json!({"output":5})] {
        let frame = json!({"type":"message_end","message":{
            "role":"assistant","responseId":"step-a","usage":report
        }});
        parse_pi_family_line(&frame.to_string(), &mut out);
        let [EngineEvent::Usage(data)] = out.as_slice() else { panic!("{out:?}") };
        assert_eq!(data["usage_step_id"], "step-a");
        assert_eq!(data.get("output"), report.get("output"));
        out.clear();
    }
}

#[test]
fn message_start_opens_the_generation_window() {
    let mut out = Vec::new();
    let line = r#"{"type":"message_start","message":{"role":"assistant","content":[]}}"#;
    parse_pi_family_line(line, &mut out);
    match &out[..] {
        [EngineEvent::Generation { active: true }] => {}
        other => panic!("expected generation start, got {other:?}"),
    }
}

#[test]
fn tool_run_after_a_response_reads_as_a_tool_in_run_activity() {
    // pi / omp mark only the response start; message_end's usage report
    // has to close it, or a long tool reads as "model writing" and a
    // silent command trips the run-activity panel's stall warning.
    let id = "pi-family-tool-run-activity";
    for line in [
        r#"{"type":"message_start","message":{"role":"assistant","content":[]}}"#,
        r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"Running build"}}"#,
        r#"{"type":"message_end","message":{"role":"assistant","content":[],"usage":{"input":10,"output":5}}}"#,
        r#"{"type":"tool_execution_start","toolName":"bash","toolCallId":"c1","args":{"command":"sleep 300"}}"#,
    ] {
        let mut out = Vec::new();
        parse_pi_family_line(line, &mut out);
        for event in &out {
            crate::engine::activity::observe(id, "omp", event);
        }
    }
    let snapshot = crate::engine::activity::snapshot(&[id.to_string()]);
    crate::engine::activity::end(id);
    assert_eq!(
        snapshot[0].response_since_ms, None,
        "the response ended at message_end"
    );
    assert_eq!(snapshot[0].tools.len(), 1);
    assert_eq!(snapshot[0].tools[0].detail.as_deref(), Some("sleep 300"));
}

#[test]
fn stream_updates_skip_snapshots_and_preserve_delta_order() {
    let mut out = Vec::new();
    for (kind, text) in [("thinking_delta", "思考\n"), ("text_delta", "答案\"你好\"")] {
        let snapshot =
            serde_json::json!({"content": [{"type": "text", "text": "长文本".repeat(20000)}]});
        let line = serde_json::json!({
            "type": "message_update", "message": snapshot,
            "assistantMessageEvent": {"type": kind, "delta": text, "partial": snapshot}
        })
        .to_string();
        parse_pi_family_line(&line, &mut out);
    }
    assert_eq!(out.len(), 2);
    assert!(matches!(&out[0], EngineEvent::Thinking(t) if t == "思考\n"));
    assert!(matches!(&out[1], EngineEvent::Delta(t) if t == "答案\"你好\""));
    for line in [
        r#"{"type":"message_update"}"#,
        r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":""}}"#,
        r#"{"type":"message_update","assistantMessageEvent":{"type":"toolcall_delta","delta":"ignored"}}"#,
        "{incomplete",
    ] {
        parse_pi_family_line(line, &mut out);
    }
    assert_eq!(out.len(), 2);
}

#[test]
fn rpc_get_state_response_announces_the_session_id() {
    let line = serde_json::json!({
        "id": "ccgui-state",
        "type": "response",
        "command": "get_state",
        "success": true,
        "data": { "sessionId": "01JABC", "isStreaming": false },
    })
    .to_string();
    let mut out = Vec::new();
    parse_pi_family_line(&line, &mut out);
    assert!(
        matches!(&out[..], [EngineEvent::SessionId(id)] if id == "01JABC"),
        "got {out:?}"
    );
}

#[test]
fn rpc_prompt_and_compact_results_set_terminal_state() {
    let mut out = Vec::new();
    omp().parse_line(
        &serde_json::json!({
            "id": "ccgui-prompt", "type": "response", "command": "prompt",
            "success": false, "error": "rate limited",
        })
        .to_string(),
        &mut out,
    );
    assert!(matches!(&out[..], [EngineEvent::Error(_)]), "got {out:?}");

    let compact_success = serde_json::json!({
        "id": "ccgui-compact", "type": "response", "command": "compact",
        "success": true, "data": { "tokensBefore": 100, "tokensAfter": 20 },
    })
    .to_string();
    let mut out = Vec::new();
    omp().parse_line(&compact_success, &mut out);
    assert!(
        matches!(
            &out[..],
            [EngineEvent::Done {
                session_id: None,
                usage: None
            }]
        ),
        "got {out:?}"
    );

    let mut out = Vec::new();
    omp().parse_line(
        &serde_json::json!({
            "id": "ccgui-compact", "type": "response", "command": "compact",
            "success": false, "error": "busy",
        })
        .to_string(),
        &mut out,
    );
    assert!(matches!(&out[..], [EngineEvent::Error(_)]), "got {out:?}");

    // The shared Pi-family parser must not make Pi treat an OMP-only
    // response as a terminal event.
    let mut out = Vec::new();
    pi().parse_line(&compact_success, &mut out);
    assert!(out.is_empty(), "got {out:?}");

    // Unrelated command failures remain non-terminal warnings.
    let mut out = Vec::new();
    omp().parse_line(
        &serde_json::json!({
            "id": "x", "type": "response", "command": "set_thinking_level",
            "success": false, "error": "unsupported",
        })
        .to_string(),
        &mut out,
    );
    assert!(matches!(&out[..], [EngineEvent::Warn(_)]), "got {out:?}");

    // negotiate_protocol 失败 = v1 降级,不告警不致命。
    let mut out = Vec::new();
    omp().parse_line(
        &serde_json::json!({
            "id": "ccgui-negotiate", "type": "response", "command": "negotiate_protocol",
            "success": false, "error": "unsupported",
        })
        .to_string(),
        &mut out,
    );
    assert!(out.is_empty(), "got {out:?}");
}

#[test]
fn auto_compaction_events_map_to_compaction_progress() {
    let mut out = Vec::new();
    parse_pi_family_line(
        &serde_json::json!({
            "type": "auto_compaction_start", "reason": "threshold", "action": "compact",
        })
        .to_string(),
        &mut out,
    );
    assert!(
        matches!(&out[..], [EngineEvent::Compaction { active: true, reason }] if reason.as_deref() == Some("threshold")),
        "got {out:?}"
    );

    let mut out = Vec::new();
    parse_pi_family_line(
        &serde_json::json!({ "type": "auto_compaction_end" }).to_string(),
        &mut out,
    );
    assert!(
        matches!(&out[..], [EngineEvent::Compaction { active: false, .. }]),
        "got {out:?}"
    );
}

#[test]
fn rpc_chunks_reassemble_into_a_full_frame() {
    use base64::Engine as _;
    let engine = omp();
    let frame = serde_json::json!({
        "type": "extension_ui_request",
        "id": "chunked-1",
        "method": "input",
        "title": "大帧标题",
    })
    .to_string();
    let bytes = frame.as_bytes();
    let half = bytes.len() / 2;
    for (index, slice) in [(0, &bytes[..half]), (1, &bytes[half..])].into_iter() {
        let chunk = serde_json::json!({
            "type": "rpc_chunk",
            "chunkId": "c1",
            "index": index,
            "count": 2,
            "byteLength": slice.len(),
            "data": base64::engine::general_purpose::STANDARD.encode(slice),
        })
        .to_string();
        let mut out = Vec::new();
        engine.parse_line(&chunk, &mut out);
        if index == 0 {
            assert!(out.is_empty(), "mid-sequence events: {out:?}");
        } else {
            assert!(
                matches!(&out[..], [EngineEvent::Question { request_id, .. }] if request_id == "chunked-1"),
                "got {out:?}"
            );
        }
    }
}

#[test]
#[ignore = "manual parser throughput benchmark"]
fn benchmark_snapshot_updates() {
    let snapshot = serde_json::json!({"content": (0..200).map(|_| serde_json::json!({"type":"text", "text":"x".repeat(320)})).collect::<Vec<_>>()});
    let line = serde_json::json!({"type":"message_update", "message":snapshot, "assistantMessageEvent":{"type":"text_delta", "delta":"token", "partial":snapshot}}).to_string();
    let start = std::time::Instant::now();
    for _ in 0..1000 {
        std::hint::black_box(serde_json::from_str::<Value>(&line).unwrap());
    }
    let full = start.elapsed();
    let start = std::time::Instant::now();
    let mut out = Vec::new();
    for _ in 0..1000 {
        out.clear();
        parse_pi_family_line(&line, &mut out);
        std::hint::black_box(&out);
    }
    eprintln!(
        "1000 snapshot updates ({} bytes): full JSON {:?}, delta parser {:?}",
        line.len(),
        full,
        start.elapsed()
    );
}

#[test]
fn parse_thinking_level_changed_event() {
    let mut out = Vec::new();
    let line = serde_json::json!({
        "type": "thinking_level_changed",
        "thinkingLevel": "high"
    })
    .to_string();
    parse_pi_family_line(&line, &mut out);
    assert!(out
        .iter()
        .any(|e| matches!(e, EngineEvent::Effort(l) if l == "high")));
    // The effective level is also evidence for the response check:
    // auto-thinking can move it away from the request.
    assert!(out.iter().any(|e| matches!(
        e,
        EngineEvent::Served { model: None, effort: Some(l) } if l == "high"
    )));
}

#[test]
fn both_engines_keep_literal_chunk_markers_as_text() {
    for engine in [pi(), omp()] {
        let mut events = Vec::new();
        for delta in ["中文🧑‍💻", "rpc_chunk", "!", "🚀"] {
            let line = serde_json::json!({
                "type":"message_update",
                "assistantMessageEvent":{"type":"text_delta","delta":delta}
            })
            .to_string();
            engine.parse_line(&line, &mut events);
        }
        let text = events
            .iter()
            .map(|ev| match ev {
                EngineEvent::Delta(delta) => delta.as_str(),
                other => panic!("unexpected event: {other:?}"),
            })
            .collect::<String>();
        assert_eq!(text, "中文🧑‍💻rpc_chunk!🚀", "{}", engine.id());
    }
}

fn chunk(id: &str, index: u64, count: u64, data: &[u8]) -> String {
    use base64::Engine as _;
    serde_json::json!({
        "type":"rpc_chunk",
        "chunkId":id,
        "index":index,
        "count":count,
        "data":base64::engine::general_purpose::STANDARD.encode(data)
    })
    .to_string()
}

#[test]
fn absurd_chunk_count_cannot_preallocate_or_block_another_frame() {
    let engine = omp();
    let mut events = Vec::new();
    engine.parse_line(&chunk("invalid", 0, u64::MAX, b"x"), &mut events);
    assert!(events.is_empty());
    let frame = serde_json::json!({"type":"session","id":"new"}).to_string();
    engine.parse_line(&chunk("valid", 0, 1, frame.as_bytes()), &mut events);
    assert!(matches!(events.as_slice(), [EngineEvent::SessionId(id)] if id == "new"));
}

#[test]
fn out_of_order_duplicate_chunks_join_emoji_bytes_exactly_once() {
    let engine = omp();
    let frame = serde_json::json!({
        "type":"message_update",
        "assistantMessageEvent":{"type":"text_delta","delta":"新🚀"}
    })
    .to_string();
    let split = frame.find('🚀').unwrap() + 1;
    let (a, b) = frame.as_bytes().split_at(split);
    let mut events = Vec::new();
    for _ in 0..2 {
        engine.parse_line(&chunk("out-of-order", 1, 2, b), &mut events);
        assert!(events.is_empty());
    }
    engine.parse_line(&chunk("out-of-order", 0, 2, a), &mut events);
    assert!(matches!(events.as_slice(), [EngineEvent::Delta(text)] if text=="新🚀"));
}
