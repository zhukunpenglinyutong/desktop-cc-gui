use super::super::{minimax::minimax_usage, opencode::opencode_usage};
use super::*;

#[test]
fn transcript_timestamps_use_milliseconds_without_integer_overflow() {
    use crate::history::parse_ts_ms_str;
    for raw in [i64::MIN, -10_000_000_000, 10_000_000_000, i64::MAX] {
        assert_eq!(parse_ts_ms_str(&raw.to_string()), Some(raw));
    }
    for raw in [-9_999_999_999i64, 0, 9_999_999_999] {
        assert_eq!(parse_ts_ms_str(&raw.to_string()), Some(raw * 1_000));
    }
    assert_eq!(parse_ts_ms_str("1970-01-01T08:00:01+08:00"), Some(1_000));
    assert_eq!(parse_ts_ms_str("9223372036854775807-12-01T00:00:00Z"), None);
    assert_eq!(
        parse_ts_ms_str("1970-01-01T00:00:00+9223372036854775807:00"),
        None
    );
}

#[test]
fn minimax_history_usage_stays_with_its_source_reply_across_tools_and_users() {
    for next_user in [false, true] {
        let mut lines = vec![
            serde_json::json!({"type":"message","message":{"role":"user","content":[{"type":"text","text":"first"}]}}),
            serde_json::json!({"type":"message","message":{"role":"assistant","content":[{"type":"text","text":"first reply"}],"usage":{"input":80,"output":20,"cacheRead":20,"totalTokens":120}}}),
        ];
        if next_user {
            lines.push(serde_json::json!({"type":"message","message":{"role":"user","content":[{"type":"text","text":"next"}]}}));
        }
        lines.push(serde_json::json!({"type":"message","message":{"role":"assistant","content":[{"type":"thinking","thinking":"searching"},{"type":"toolCall","id":"call","name":"search","arguments":{}}],"usage":{"input":10,"output":5,"cacheRead":90,"totalTokens":105}}}));
        lines.push(serde_json::json!({"type":"message","message":{"role":"assistant","content":[{"type":"text","text":"second reply"}],"usage":{"input":30,"output":10,"cacheRead":70,"totalTokens":110}}}));
        let source = lines.iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
        let parsed = collect_session(
            std::io::Cursor::new(source),
            &extractor_for("minimax", ImageMode::Collect),
            &HashSet::new(),
        );
        let replies = parsed.messages.iter().filter(|message| message.role == "assistant").collect::<Vec<_>>();
        assert_eq!(replies.len(), 2);
        let first = replies[0].usage.as_ref().unwrap();
        assert_eq!(first["input_tokens"], 80);
        assert_eq!(first["cache_read"], 20);
        let second = replies[1].usage.as_ref().unwrap();
        assert_eq!(second["input_tokens"], 30);
        assert_eq!(second["cache_read"], 70);
        assert!(parsed.messages.iter().filter(|message| message.role != "assistant").all(|message| message.usage.is_none()));
    }
}

#[test]
fn minimax_hidden_source_reply_does_not_move_its_usage_to_visible_history() {
    let frame = "<CCGUI_INTERNAL_hidden>{\"ok\":true}</CCGUI_INTERNAL_hidden>";
    let lines = [
        serde_json::json!({"type":"message","message":{"role":"assistant","content":[{"type":"text","text":"visible"}],"usage":{"input":80,"output":20,"cacheRead":20,"totalTokens":120}}}),
        serde_json::json!({"type":"message","message":{"role":"assistant","content":[{"type":"text","text":frame},{"type":"toolCall","id":"call","name":"search","arguments":{}}],"usage":{"input":10,"output":5,"cacheRead":90,"totalTokens":105}}}),
    ];
    let source = lines.iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
    let parsed = collect_session(
        std::io::Cursor::new(source),
        &extractor_for("minimax", ImageMode::Collect),
        &HashSet::from([internal_frame_hash(frame)]),
    );
    assert_eq!(parsed.messages.len(), 2);
    assert_eq!(parsed.messages[0].text, "visible");
    assert_eq!(parsed.messages[0].usage.as_ref().unwrap()["cache_read"], 20);
    assert_eq!(parsed.messages[1].role, "tool");
    assert!(parsed.messages[1].usage.is_none());
}

#[test]
fn opencode_history_normalizes_nested_cache_for_a_fifty_percent_badge() {
    let usage = opencode_usage(&serde_json::json!({
        "tokens": {"input":40,"output":20,"cache":{"read":50,"write":10}}
    })).unwrap();
    assert_eq!(usage["input_tokens"], 40);
    assert_eq!(usage["cache_read_input_tokens"], 50);
    assert_eq!(usage["cache_creation_input_tokens"], 10);
    assert_eq!(usage["total_tokens"], 120);
    let prompt = usage["input_tokens"].as_u64().unwrap()
        + usage["cache_read_input_tokens"].as_u64().unwrap()
        + usage["cache_creation_input_tokens"].as_u64().unwrap();
    assert_eq!(usage["cache_read_input_tokens"].as_u64().unwrap() * 100 / prompt, 50);
}

#[test]
fn minimax_partial_history_preserves_read_write_and_output_without_a_total() {
    let usage = minimax_usage(Some(&serde_json::json!({
        "inputTokens":40,"outputTokens":20,"cacheReadTokens":50,"cacheWriteTokens":10,"reasoningTokens":5
    }))).unwrap();
    assert_eq!(usage["input_tokens"], 40);
    assert_eq!(usage["output_tokens"], 20);
    assert_eq!(usage["cache_read"], 50);
    assert_eq!(usage["cache_creation_input_tokens"], 10);
    assert_eq!(usage["reasoning_tokens"], 5);
    assert!(usage.get("total_tokens").is_none());
}

#[test]
fn historical_cache_normalizers_preserve_missing_and_explicit_zero() {
    let minimax_missing = minimax_usage(Some(&serde_json::json!(
        { "input": 10, "output": 5, "totalTokens": 15 }
    ))).unwrap();
    assert!(minimax_missing.get("cache_read").is_none());
    let minimax_zero = minimax_usage(Some(&serde_json::json!(
        { "input": 10, "output": 5, "totalTokens": 15, "cacheRead": 0 }
    ))).unwrap();
    assert_eq!(minimax_zero["cache_read"], 0);

    let opencode_missing = opencode_usage(&serde_json::json!({
        "tokens": { "input": 10, "output": 5 }
    })).unwrap();
    assert!(opencode_missing.get("cache_read_input_tokens").is_none());
    let opencode_incomplete = opencode_usage(&serde_json::json!({
        "tokens": { "cache": { "read": 50 } }
    })).unwrap();
    assert!(opencode_incomplete.get("input_tokens").is_none());
    assert!(opencode_incomplete.get("output_tokens").is_none());
    let opencode_zero = opencode_usage(&serde_json::json!({
        "tokens": { "input": 10, "output": 5, "cache": { "read": 0, "write": 0 } }
    })).unwrap();
    assert_eq!(opencode_zero["cache_read_input_tokens"], 0);
    assert_eq!(opencode_zero["cache_creation_input_tokens"], 0);
}

#[test]
fn historical_usage_stays_with_its_question_and_combines_tool_steps() {
    let usage = |input, cache| LineRow {
        usage: Some(serde_json::json!({
            "input_tokens": input, "cache_read_input_tokens": cache
        })),
        ..LineRow::new("__usage__", String::new(), None)
    };
    let parsed = fold_rows(vec![
        LineRow::new("user", "first question".into(), None),
        LineRow {
            usage: Some(serde_json::json!({"input_tokens":100,"cache_read_input_tokens":20})),
            ..LineRow::new("assistant", "first answer".into(), None)
        },
        LineRow::new("user", "second question".into(), None),
        usage(100, 90),
        LineRow::new("tool", "search".into(), None),
        usage(100, 10),
        LineRow::new("assistant", "second answer".into(), None),
    ]);
    let replies: Vec<_> = parsed
        .messages
        .iter()
        .filter(|m| m.role == "assistant")
        .collect();
    assert_eq!(
        replies[0].usage.as_ref().unwrap()["cache_read_input_tokens"],
        20
    );
    let second = replies[1].usage.as_ref().unwrap();
    let fresh = second["input_tokens"].as_u64().unwrap();
    let read = second["cache_read_input_tokens"].as_u64().unwrap();
    let prompt = fresh + read + second["cache_creation_input_tokens"].as_u64().unwrap_or(0);
    assert_eq!((fresh, read, prompt), (200, 100, 300));
    assert_eq!(
        format!("{:.1}%", 100.0 * read as f64 / prompt as f64),
        "33.3%"
    );
}

#[test]
fn normalization_hides_internal_prompt_contributions_from_user_history() {
    let row = LineRow::new(
            "user",
            "visible request\n\n[CCGUI internal request-tail]\nsecret handoff\n\n[CCGUI internal request-tail]\nsemantic protocol".into(),
            None,
        );

    let normalized = normalize_extracted_row(row, &HashSet::new()).expect("visible user row");
    assert_eq!(normalized.text, "visible request");
}

#[test]
fn summaries_keep_the_marker_but_not_recorded_frames_or_previous_reply_usage() {
    let frame = "<CCGUI_INTERNAL_n-1>{\"ok\":true}</CCGUI_INTERNAL_n-1>";
    let accepted = HashSet::from([internal_frame_hash(frame)]);
    let summary = |body: &str| {
        normalize_extracted_row(
            LineRow::new(COMPACT_SUMMARY_ROLE, body.into(), None),
            &accepted,
        )
        .expect("the marker survives even when the entire body was internal")
    };
    let other = frame.replace("n-1", "n-2");
    assert_eq!(
        summary(&format!("前{frame}文🙂 {other}")).text,
        format!("前文🙂 {other}")
    );
    assert_eq!(summary(frame).text, "");
    let mut acc = ScanAcc::default();
    acc.accept(summary(frame));
    assert_eq!(acc.finish().message_count, 1);

    let usage = |n| LineRow {
        usage: Some(serde_json::json!({"total_tokens": n})),
        ..LineRow::new("__usage__", String::new(), None)
    };
    let parsed = fold_rows(vec![
        LineRow::new("assistant", "真实回复".into(), None),
        usage(124),
        summary(frame),
        usage(12),
    ]);
    assert_eq!(
        parsed.messages[0].usage.as_ref().unwrap()["total_tokens"],
        124
    );
    assert_eq!(
        parsed.messages[1].usage.as_ref().unwrap()["total_tokens"],
        12
    );
}

#[test]
fn normalization_hides_only_recorded_internal_frames_from_assistant_history() {
    let accepted = "<CCGUI_INTERNAL_n-1>{\"ok\":true}</CCGUI_INTERNAL_n-1>";
    let unrecorded = "<CCGUI_INTERNAL_n-2>{\"ok\":true}</CCGUI_INTERNAL_n-2>";
    let row = LineRow::new(
        "assistant",
        format!("visible {accepted} keep {unrecorded}"),
        None,
    );
    let accepted_frames = HashSet::from([internal_frame_hash(accepted)]);

    assert_eq!(
        normalize_extracted_row(row, &accepted_frames)
            .expect("visible assistant row")
            .text,
        format!("visible  keep {unrecorded}")
    );

    let malformed = LineRow::new(
        "assistant",
        "keep <CCGUI_INTERNAL_n-1>{bad}</CCGUI_INTERNAL_n-1>".into(),
        None,
    );
    assert_eq!(
        normalize_extracted_row(malformed, &accepted_frames)
            .expect("unrecorded malformed frame remains visible")
            .text,
        "keep <CCGUI_INTERNAL_n-1>{bad}</CCGUI_INTERNAL_n-1>"
    );
}

/// The overwhelmingly common case: nothing recorded. The frame filter must
/// then be invisible — an assistant row keeps its own bytes, spacing
/// included, and is never dropped for looking empty. Both are observable
/// as sidebar message counts and rendered text, and both regressed when
/// the filter trimmed and dropped rows unconditionally.
#[test]
fn assistant_rows_are_untouched_when_no_frame_identity_is_recorded() {
    let padded = LineRow::new("assistant", "  spaced reply\n".into(), None);
    assert_eq!(
        normalize_extracted_row(padded, &HashSet::new())
            .expect("assistant row survives")
            .text,
        "  spaced reply\n"
    );

    // A frame present but unrecorded is still ordinary text: keeping it is
    // what leaves the row non-empty.
    let only_frame = LineRow::new(
        "assistant",
        "<CCGUI_INTERNAL_n-1>{\"ok\":true}</CCGUI_INTERNAL_n-1>".into(),
        None,
    );
    assert_eq!(
        normalize_extracted_row(only_frame, &HashSet::new())
            .expect("unrecorded frame keeps the row")
            .text,
        "<CCGUI_INTERNAL_n-1>{\"ok\":true}</CCGUI_INTERNAL_n-1>"
    );
}

#[test]
fn inferred_reply_duration_rejects_backwards_day_long_and_overflowing_intervals() {
    let start = 1_700_000_000_000i64;
    for (user, reply, expected) in [
        (start, start - 1, None),
        (start, start, Some(0)),
        (start, start + 86_399_999, Some(86_399_999)),
        (start, start + 86_400_000, None),
        (i64::MIN + 1, i64::MAX, None),
    ] {
        let session = fold_rows(vec![
            LineRow::new("user", "你好".into(), Some(user.to_string())),
            LineRow::new("assistant", "结果".into(), Some(reply.to_string())),
        ]);
        assert_eq!(session.messages[1].duration_ms, expected);
    }
}
