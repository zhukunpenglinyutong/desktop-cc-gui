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
