use super::*;

#[test]
fn message_end_extracts_nested_error_shapes_as_warn() {
    for line in [
        serde_json::json!({"type":"message_end","message":{"errorMessage":"upstream 429"}}),
        serde_json::json!({"type":"message_end","errorMessage":"top-level 429"}),
        serde_json::json!({"type":"message_end","error":{"message":"nested 429"}}),
        serde_json::json!({"type":"message_end","message":{"error":"message.error 429"}}),
    ] {
        let mut out = Vec::new();
        parse_pi_family_line(&line.to_string(), &mut out);
        match out.last() {
            Some(EngineEvent::Warn(text)) => assert!(text.contains("429"), "{line}"),
            other => panic!("expected Warn for {line}, got {other:?}"),
        }
    }
}

#[test]
fn turn_end_preserves_provisional_errors_from_all_shapes() {
    for line in [
        serde_json::json!({"type":"turn_end","errorMessage":"boom"}),
        serde_json::json!({"type":"turn_end","error":{"message":"nested boom"}}),
        // Real omp 401 shape: the failure nests in `message.errorMessage`
        // with stopReason=error on the enclosing message.
        serde_json::json!({"type":"turn_end","message":{"role":"assistant","stopReason":"error","errorStatus":401,"errorMessage":"401 Invalid token"}}),
    ] {
        let mut out = Vec::new();
        parse_pi_family_line(&line.to_string(), &mut out);
        match out.first() {
            Some(EngineEvent::AttemptEnd { error: Some(text) }) => {
                assert!(text.contains("boom") || text.contains("401"), "{line}")
            }
            other => panic!("expected provisional error for {line}, got {other:?}"),
        }
    }
}

#[test]
fn agent_end_after_error_does_not_emit_done() {
    // A terminal agent_end must preserve failure rather than emit Done.
    let line = serde_json::json!({
        "type":"agent_end",
        "message":{"stopReason":"error","errorMessage":"401 Invalid token"},
        "isTerminal":true
    })
    .to_string();
    let mut out = Vec::new();
    parse_pi_family_line(&line, &mut out);
    assert!(matches!(out[0], EngineEvent::Error(_)), "got {out:?}");
    assert!(
        !out.iter().any(|e| matches!(e, EngineEvent::Done { .. })),
        "Done leaked after Error: {out:?}"
    );

    // Healthy turn: agent_end without an error still settles with Done.
    let ok_line = serde_json::json!({"type":"agent_end","isTerminal":true}).to_string();
    let mut ok_out = Vec::new();
    parse_pi_family_line(&ok_line, &mut ok_out);
    assert!(
        matches!(ok_out[0], EngineEvent::Done { .. }),
        "got {ok_out:?}"
    );
}

#[test]
fn failed_attempt_can_retry_before_the_agent_finishes() {
    // turn_end describes one model call, before the session decides
    // whether to retry. It must not cause the runner to kill the CLI.
    let lines = [
        serde_json::json!({"type":"message_end","message":{"role":"assistant","stopReason":"error","errorMessage":"socket closed unexpectedly"}}),
        serde_json::json!({"type":"turn_end","message":{"role":"assistant","stopReason":"error","errorMessage":"socket closed unexpectedly"}}),
        serde_json::json!({"type":"auto_retry_start","attempt":1,"maxAttempts":50,"errorMessage":"socket closed unexpectedly"}),
        serde_json::json!({"type":"agent_end","isTerminal":false,"messages":[{"role":"assistant","stopReason":"error","errorMessage":"socket closed unexpectedly"}]}),
        serde_json::json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"recovered"}}),
        serde_json::json!({"type":"auto_retry_end","success":true,"attempt":1}),
    ];
    let mut out = Vec::new();
    for line in lines {
        parse_pi_family_line(&line.to_string(), &mut out);
    }
    assert!(
        !out.iter()
            .any(|event| matches!(event, EngineEvent::Error(_) | EngineEvent::Done { .. })),
        "retry was terminated: {out:?}"
    );
    assert!(out
        .iter()
        .any(|event| matches!(event, EngineEvent::Delta(text) if text == "recovered")));
}

#[test]
fn terminal_agent_end_uses_the_last_assistant_result() {
    let mut out = Vec::new();
    parse_pi_family_line(
        &serde_json::json!({
            "type":"agent_end", "isTerminal":true,
            "messages":[
                {"role":"assistant","stopReason":"stop","content":[]},
                {"role":"assistant","stopReason":"error","errorMessage":"HTTP 502"},
                {"role":"toolResult","content":[]}
            ]
        })
        .to_string(),
        &mut out,
    );
    assert!(
        matches!(out.as_slice(), [EngineEvent::Error(text)] if text == "HTTP 502"),
        "final error was lost: {out:?}"
    );

    out.clear();
    parse_pi_family_line(
        &serde_json::json!({
            "type":"agent_end", "isTerminal":true,
            "messages":[
                {"role":"assistant","stopReason":"error","errorMessage":"HTTP 502"},
                {"role":"assistant","stopReason":"stop","content":[]}
            ]
        })
        .to_string(),
        &mut out,
    );
    assert!(
        matches!(out.as_slice(), [EngineEvent::Done { .. }]),
        "recovered error leaked: {out:?}"
    );
}

#[test]
fn exhausted_retry_settles_when_the_agent_finishes() {
    let mut out = Vec::new();
    for line in [
        serde_json::json!({"type":"auto_retry_end", "success":false,
                "attempt":50, "finalError":"socket closed unexpectedly"}),
        serde_json::json!({"type":"agent_end", "isTerminal":true,
                "messages":[{"role":"assistant", "stopReason":"error",
                    "errorMessage":"socket closed unexpectedly"}]}),
    ] {
        parse_pi_family_line(&line.to_string(), &mut out);
    }
    assert!(
        matches!(out.last(), Some(EngineEvent::Error(text)) if text == "socket closed unexpectedly"),
        "final failure was lost: {out:?}"
    );
    assert!(!out
        .iter()
        .any(|event| matches!(event, EngineEvent::Done { .. })));
}
