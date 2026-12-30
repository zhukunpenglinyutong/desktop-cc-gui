use super::super::stream::scan_streamed_line;
use super::*;

#[test]
fn one_summary_line_with_many_images_stays_byte_stable() {
    let dir = scratch("single-line-summary");
    let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-one-line.jsonl");
    let summary = compaction_with_images(
        &(0..24)
            .map(|seed| jpeg_photo(seed, 896, 800, 100))
            .collect::<Vec<_>>(),
    );
    std::fs::write(&path, &summary).unwrap();
    let before_len = summary.len();
    assert!(image_urls(&summary).iter().map(String::len).sum::<usize>() > DEFAULT_BUDGET.max_chars);

    shrink_file(&path, DEFAULT_BUDGET).unwrap();

    let rewritten = std::fs::read_to_string(&path).unwrap();
    assert_eq!(rewritten.len(), before_len);
    assert_eq!(line_ends(&rewritten).len(), 1);
    assert!(
        image_urls(&rewritten)
            .iter()
            .map(String::len)
            .sum::<usize>()
            <= DEFAULT_BUDGET.max_chars
    );
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn one_summary_line_with_many_images_is_rewritten_through_the_streaming_path() {
    let dir = scratch("single-line-streaming");
    let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-stream.jsonl");
    let summary = compaction_with_images(
        &(0..24)
            .map(|seed| jpeg_photo(seed, 896, 800, 100))
            .collect::<Vec<_>>(),
    );
    assert!(summary.len() > LARGE_LINE_THRESHOLD);
    std::fs::write(&path, &summary).unwrap();
    let original_urls = image_urls(&summary);
    let before_chars = original_urls.iter().map(String::len).sum::<usize>();

    shrink_file(&path, DEFAULT_BUDGET).unwrap();

    let rewritten = std::fs::read_to_string(&path).unwrap();
    let rewritten_urls = image_urls(&rewritten);
    let after_chars = rewritten_urls.iter().map(String::len).sum::<usize>();
    eprintln!(
        "[codex-image-budget-test] single-line payload: {:.2} MiB -> {:.2} MiB",
        before_chars as f64 / (1024.0 * 1024.0),
        after_chars as f64 / (1024.0 * 1024.0),
    );
    assert!(after_chars <= DEFAULT_BUDGET.max_chars);
    assert_ne!(rewritten, summary);
    assert_eq!(rewritten.len(), summary.len());
    assert_eq!(line_ends(&rewritten), line_ends(&summary));
    assert_eq!(&rewritten_urls[22..], &original_urls[22..]);
    assert!(serde_json::from_str::<Value>(&rewritten).is_ok());
    let saved = backup_text(&path);
    let changed = original_urls
        .iter()
        .zip(&rewritten_urls)
        .filter(|(before, after)| before != after)
        .collect::<Vec<_>>();
    assert!(!changed.is_empty());
    assert_eq!(saved.lines().count(), changed.len());
    for line in saved.lines() {
        let entry = serde_json::from_str::<Value>(line).unwrap();
        let index = entry["image"].as_u64().unwrap() as usize;
        assert_eq!(entry["line"], 1);
        assert_eq!(entry["url"], original_urls[index]);
        assert_ne!(entry["url"], rewritten_urls[index]);
    }
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn escaped_text_and_image_url_preserve_utf8_length_and_absolute_byte_spans() {
    let dir = scratch("escaped-spans");
    let path = dir.join("line.jsonl");
    let header = "{}\r\n";
    let escaped = r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"\u003cenvironment_context>\u4e2d\ud83d\ude42\n"},{"image_url":"data:image\/png;base64,AA\u003d\u003d","type":"input_image"}]}}"#;
    let text = format!("{header}{escaped}\r\n");
    std::fs::write(&path, &text).unwrap();
    let info = scan_streamed_line(&path, header.len() as u64, escaped.len() as u64).unwrap();
    assert!(!info.user_turn);
    assert_eq!(info.images.len(), 1);
    let image = &info.images[0];
    let raw = &text[image.start as usize..image.end as usize];
    let decoded = serde_json::from_str::<String>(raw).unwrap();
    assert_eq!(decoded, "data:image/png;base64,AA==");
    assert_eq!(image.chars, decoded.len());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn malformed_surrogates_and_truncated_json_are_rejected_before_rewrite() {
    let dir = scratch("invalid-escape");
    let path = dir.join("line.jsonl");
    for body in [
        r#"{"type":"\ud800x"}"#,
        r#"{"type":"\ud800\u0041"}"#,
        r#"{"type":"\udc00"}"#,
        r#"{"type":"\u123"#,
        r#"{"type":"message"]"#,
    ] {
        std::fs::write(&path, body).unwrap();
        assert!(
            scan_streamed_line(&path, 0, body.len() as u64).is_err(),
            "{body}"
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn mixed_rewrite_preserves_text_and_corrupt_lines_and_the_newest_image() {
    let dir = scratch("mixed-rewrite");
    let path = dir.join("mixed.jsonl");
    let small = user_rollout(&[noise_png(1, 96, 96)]).replace('\n', "\r\n");
    let large = user_rollout(&[noise_png(2, 400, 400)]);
    let newest = user_rollout(&[noise_png(3, 96, 96)]);
    assert!(small.len() < LARGE_LINE_THRESHOLD);
    assert!(large.len() > LARGE_LINE_THRESHOLD);
    let between = "  {\"type\":\"event_msg\", \"note\": \"你好🙂\"}\r\n";
    let tail = "{\"type\":";
    let original = format!("{small}{between}{large}{newest}{tail}");
    std::fs::write(&path, &original).unwrap();
    shrink_file(
        &path,
        ImageBudget {
            max_chars: 100,
            ..ONE_RETAINED
        },
    )
    .unwrap();
    let rewritten = std::fs::read_to_string(&path).unwrap();
    assert_eq!(line_ends(&rewritten), line_ends(&original));
    assert_eq!(&rewritten[small.len() - 2..small.len()], "\r\n");
    assert_eq!(
        &rewritten[small.len()..small.len() + between.len()],
        between
    );
    assert!(rewritten.ends_with(&format!("{newest}{tail}")));
    let old_urls = image_urls(&original);
    let new_urls = image_urls(&rewritten);
    assert!(new_urls[0].len() < old_urls[0].len());
    assert!(new_urls[1].len() < old_urls[1].len());
    let backup = backup_text(&path);
    let rows: Vec<Value> = backup
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 2);
    for (index, line) in [1, 3].into_iter().enumerate() {
        assert_eq!(rows[index]["line"], line);
        assert_eq!(rows[index]["url"], old_urls[index]);
    }
    std::fs::remove_dir_all(dir).unwrap();
}
