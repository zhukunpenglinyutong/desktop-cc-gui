use super::*;

#[test]
fn images_dropped_by_compaction_do_not_trigger_a_rewrite() {
    let dir = scratch("compacted");
    let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-compacted.jsonl");
    let mut original = four_images(0);
    original.push_str(
            "{\"type\":\"compacted\",\"payload\":{\"message\":\"summary\",\"replacement_history\":[]}}\n",
        );
    std::fs::write(&path, &original).unwrap();

    shrink_file(&path, ONE_RETAINED).unwrap();

    assert!(
        std::fs::read_to_string(&path).unwrap() == original,
        "images before the last compaction were rewritten"
    );
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn user_attached_images_count_toward_the_budget() {
    let dir = scratch("user-images");
    let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-user.jsonl");
    let images = (0..4)
        .map(|seed| noise_png(seed, 640, 480))
        .collect::<Vec<_>>();
    let original = user_rollout(&images);
    std::fs::write(&path, &original).unwrap();

    shrink_file(&path, ONE_RETAINED).unwrap();

    let rewritten = std::fs::read_to_string(&path).unwrap();
    let rewritten_urls = image_urls(&rewritten);
    assert!(rewritten_urls[..3]
        .iter()
        .all(|url| url.starts_with("data:image/jpeg;base64,")));
    assert_eq!(rewritten_urls[3], image_urls(&original)[3]);
    assert_eq!(rewritten.len(), original.len());
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn images_inside_the_last_compaction_are_rewritten() {
    let dir = scratch("compaction-images");
    let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-compaction.jsonl");
    let before = four_images(0);
    let summary_images = (10..14)
        .map(|seed| noise_png(seed, 640, 480))
        .collect::<Vec<_>>();
    let summary = compaction_with_images(&summary_images);
    let original = format!("{before}{summary}");
    std::fs::write(&path, &original).unwrap();
    let original_urls = image_urls(&original);

    shrink_file(&path, ONE_RETAINED).unwrap();

    let rewritten = std::fs::read_to_string(&path).unwrap();
    let rewritten_urls = image_urls(&rewritten);
    eprintln!(
        "[codex-image-budget-test] compaction payload: {:.2} MiB -> {:.2} MiB",
        original_urls[4..].iter().map(String::len).sum::<usize>() as f64 / (1024.0 * 1024.0),
        rewritten_urls[4..].iter().map(String::len).sum::<usize>() as f64 / (1024.0 * 1024.0),
    );
    assert_eq!(&rewritten_urls[..4], &original_urls[..4]);
    assert!(rewritten_urls[4..7]
        .iter()
        .all(|url| url.starts_with("data:image/jpeg;base64,")));
    assert_eq!(rewritten_urls[7], original_urls[7]);
    assert_eq!(rewritten.len(), original.len());
    assert_eq!(line_ends(&rewritten), line_ends(&original));
    let saved = backup_text(&path);
    for url in &original_urls[4..7] {
        assert!(saved.contains(url), "summary original was not backed up");
    }
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn reverted_summary_uses_the_replayed_prefix_not_the_withdrawn_summary() {
    let dir = scratch("revert-summary");
    let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
    let day = dir.join("sessions/2026/11/24");
    let original_path = day.join(format!("rollout-2026-11-24T13-21-15-{thread}.jsonl"));
    let prefix = format!(
        "{}{}",
        session_meta(thread),
        rollout(
            &(0..4)
                .map(|seed| noise_png(seed, 640, 480))
                .collect::<Vec<_>>(),
        )
    );
    let summary = compaction_with_images(
        &(10..14)
            .map(|seed| noise_png(seed, 640, 480))
            .collect::<Vec<_>>(),
    );
    let original = format!("{prefix}{summary}");
    std::fs::write(&original_path, &original).unwrap();
    let cutoff = prefix.len() as u64;
    let reverted_path = day.join(format!(
        "rollout-2026-11-24T13-22-00-{thread}_01a20d5d-9999-7000-8000-000000000002.jsonl"
    ));
    let meta = serde_json::json!({
        "type": "session_meta",
        "payload": {
            "id": thread,
            "history_base": {
                "thread_id": thread,
                "end_ordinal_exclusive": 4,
                "end_byte_offset": cutoff,
            }
        }
    })
    .to_string()
        + "\n";
    std::fs::write(&reverted_path, meta).unwrap();
    select_rollout(&dir, thread, &reverted_path);

    let selected = crate::engine::codex_usage::rollout_path(&dir, thread).unwrap();
    assert_eq!(selected, reverted_path);
    shrink_rollout(&dir, &selected, ONE_RETAINED, 0).unwrap();

    let rewritten = std::fs::read_to_string(&original_path).unwrap();
    assert!(rewritten.ends_with(&summary));
    let rewritten_prefix = &rewritten[..cutoff as usize];
    let urls = image_urls(rewritten_prefix);
    assert!(urls[..3]
        .iter()
        .all(|url| url.starts_with("data:image/jpeg;base64,")));
    assert_eq!(urls[3], image_urls(&prefix)[3]);
    assert!(!original_backup_files(&reverted_path).is_empty());
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn reverted_image_turn_is_not_rewritten() {
    let dir = scratch("revert-images");
    let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
    let day = dir.join("sessions/2026/11/24");
    let original_path = day.join(format!("rollout-2026-11-24T13-21-15-{thread}.jsonl"));
    let prefix = format!(
            "{}{}",
            session_meta(thread),
            "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[]}}\n"
        );
    let reverted_turn = rollout(
        &(0..13)
            .map(|seed| noise_png(seed, 640, 480))
            .collect::<Vec<_>>(),
    );
    let original = format!("{prefix}{reverted_turn}");
    std::fs::write(&original_path, &original).unwrap();
    let reverted_path = day.join(format!(
        "rollout-2026-11-24T13-22-00-{thread}_01a20d5d-9999-7000-8000-000000000003.jsonl"
    ));
    let meta = serde_json::json!({
        "type": "session_meta",
        "payload": {
            "id": thread,
            "history_base": {
                "thread_id": thread,
                "end_ordinal_exclusive": 1,
                "end_byte_offset": prefix.len(),
            }
        }
    })
    .to_string()
        + "\n";
    std::fs::write(&reverted_path, meta).unwrap();
    select_rollout(&dir, thread, &reverted_path);

    let selected = crate::engine::codex_usage::rollout_path(&dir, thread).unwrap();
    shrink_rollout(&dir, &selected, ONE_RETAINED, 0).unwrap();

    assert_eq!(std::fs::read_to_string(&original_path).unwrap(), original);
    assert!(original_backup_files(&reverted_path).is_empty());
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn in_file_rollback_of_a_summary_restores_the_pre_summary_images() {
    let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
    let dir = scratch("in-file-rollback-summary");
    let path = dir.join(format!(
        "sessions/2026/11/24/rollout-2026-11-24T13-21-15-{thread}.jsonl"
    ));
    let old_images = rollout(
        &(0..4)
            .map(|seed| noise_png(seed, 640, 480))
            .collect::<Vec<_>>(),
    );
    let summary = compaction_with_images(
        &(10..14)
            .map(|seed| noise_png(seed, 640, 480))
            .collect::<Vec<_>>(),
    );
    let text = format!(
        "{}{}{}{}{}{}",
        session_meta(thread),
        user_turn("first"),
        old_images,
        user_turn("compact this"),
        summary,
        rollback(1),
    );
    std::fs::write(&path, &text).unwrap();

    shrink_file(&path, ONE_RETAINED).unwrap();

    let rewritten = std::fs::read_to_string(&path).unwrap();
    assert!(rewritten.ends_with(&rollback(1)));
    assert!(rewritten.contains(&summary), "withdrawn summary changed");
    let before_summary = rewritten.split(&summary).next().unwrap();
    let urls = image_urls(before_summary);
    assert!(urls[..3]
        .iter()
        .all(|url| url.starts_with("data:image/jpeg;base64,")));
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn in_file_rollback_of_an_image_turn_leaves_the_file_unchanged() {
    let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
    let dir = scratch("in-file-rollback-images");
    let path = dir.join(format!(
        "sessions/2026/11/24/rollout-2026-11-24T13-21-15-{thread}.jsonl"
    ));
    let images = rollout(
        &(0..13)
            .map(|seed| noise_png(seed, 640, 480))
            .collect::<Vec<_>>(),
    );
    let text = format!(
        "{}{}{}{}",
        session_meta(thread),
        user_turn("first"),
        user_turn("with images"),
        images,
    ) + &rollback(1);
    std::fs::write(&path, &text).unwrap();

    shrink_file(&path, ONE_RETAINED).unwrap();

    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    assert!(original_backup_files(&path).is_empty());
    std::fs::remove_dir_all(dir).ok();
}
