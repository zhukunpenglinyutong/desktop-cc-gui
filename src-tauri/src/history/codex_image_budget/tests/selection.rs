use super::*;

#[test]
fn rollout_lookup_uses_the_explicit_home() {
    let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
    let mut homes = Vec::new();
    let mut contents = Vec::new();
    for tag in ["home-a", "home-b"] {
        let home = scratch(tag);
        let day = home.join("sessions/2026/11/24");
        let path = day.join(format!("rollout-2026-11-24T13-21-15-{thread}.jsonl"));
        let original = format!(
            "{}{}",
            session_meta(thread),
            four_images(if tag == "home-a" { 0 } else { 10 })
        );
        std::fs::write(&path, &original).unwrap();
        contents.push(original);
        homes.push(home);
    }
    let reserved = DEFAULT_BUDGET
        .max_chars
        .saturating_sub(ONE_RETAINED.max_chars);
    limit_rollout_blocking(&homes[0], Some(thread), reserved).unwrap();
    assert_ne!(
        std::fs::read_to_string(
            homes[0]
                .join("sessions/2026/11/24")
                .join(format!("rollout-2026-11-24T13-21-15-{thread}.jsonl"))
        )
        .unwrap(),
        contents[0]
    );
    assert_eq!(
        std::fs::read_to_string(
            homes[1]
                .join("sessions/2026/11/24")
                .join(format!("rollout-2026-11-24T13-21-15-{thread}.jsonl"))
        )
        .unwrap(),
        contents[1]
    );
    for home in homes {
        std::fs::remove_dir_all(home).ok();
    }
}

#[test]
fn busy_current_state_never_selects_a_stale_database_or_filename() {
    let home = scratch("busy-state");
    let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
    let path = home.join(format!(
        "sessions/rollout-2026-11-24T13-21-15-{thread}.jsonl"
    ));
    let original = session_meta(thread) + &four_images(0);
    std::fs::write(&path, &original).unwrap();
    select_rollout(&home, thread, &path);
    let current = rusqlite::Connection::open(home.join("state_8.sqlite")).unwrap();
    current
        .execute_batch(
            "CREATE TABLE threads(id TEXT PRIMARY KEY, rollout_path TEXT);
            BEGIN EXCLUSIVE;",
        )
        .unwrap();
    limit_rollout_blocking(
        &home,
        Some(thread),
        MAX_REQUEST_IMAGE_CHARS - ONE_RETAINED.max_chars,
    )
    .unwrap();
    assert!(std::fs::read(&path).unwrap() == original.as_bytes());
    assert!(original_backup_files(&path).is_empty());
    current
        .execute_batch("ROLLBACK; DROP TABLE threads;")
        .unwrap();
    assert!(crate::engine::codex_usage::rollout_path_for_rewrite(&home, thread).is_none());
    drop(current);
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn stale_cross_home_pointer_never_rewrites_the_other_home() {
    let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
    let home_a = scratch("stale-home-a");
    let home_b = scratch("stale-home-b");
    let day_a = home_a.join("sessions/2026/11/24");
    let day_b = home_b.join("sessions/2026/11/24");
    let file_a = day_a.join(format!("rollout-2026-11-24T13-21-15-{thread}.jsonl"));
    let file_b = day_b.join(format!("rollout-2026-11-24T13-21-15-{thread}.jsonl"));
    let original_a = format!("{}{}", session_meta(thread), four_images(0));
    let original_b = format!("{}{}", session_meta(thread), four_images(10));
    std::fs::write(&file_a, &original_a).unwrap();
    std::fs::write(&file_b, &original_b).unwrap();
    select_rollout(&home_b, thread, &file_a);
    let reserved = DEFAULT_BUDGET
        .max_chars
        .saturating_sub(ONE_RETAINED.max_chars);

    limit_rollout_blocking(&home_b, Some(thread), reserved).unwrap();

    assert_eq!(std::fs::read_to_string(&file_a).unwrap(), original_a);
    assert_ne!(std::fs::read_to_string(&file_b).unwrap(), original_b);
    std::fs::remove_dir_all(home_a).ok();
    std::fs::remove_dir_all(home_b).ok();
}

#[test]
fn mismatched_rollout_header_is_left_untouched() {
    let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
    let other = "01a20d5d-9999-7000-8000-000000000099";
    let home = scratch("wrong-header");
    let day = home.join("sessions/2026/11/24");
    let path = day.join(format!("rollout-2026-11-24T13-21-15-{thread}.jsonl"));
    let original = format!("{}{}", session_meta(other), four_images(0));
    std::fs::write(&path, &original).unwrap();
    select_rollout(&home, thread, &path);
    let reserved = DEFAULT_BUDGET
        .max_chars
        .saturating_sub(ONE_RETAINED.max_chars);

    limit_rollout_blocking(&home, Some(thread), reserved).unwrap();

    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    assert!(original_backup_files(&path).is_empty());
    std::fs::remove_dir_all(home).ok();
}

#[test]
fn wrong_same_home_pointer_with_unidentified_header_is_left_untouched() {
    let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
    let other = "01a20d5d-9999-7000-8000-000000000099";
    for (tag, first_line) in [
        ("blank", "\n".to_string()),
        ("object", "{}\n".to_string()),
        (
            "missing-id",
            "{\"type\":\"session_meta\",\"payload\":{}}\n".to_string(),
        ),
    ] {
        let home = scratch(&format!("wrong-identity-{tag}"));
        let day = home.join("sessions/2026/11/24");
        let path = day.join(format!("rollout-2026-11-24T13-21-15-{thread}.jsonl"));
        let original = format!("{first_line}{}{}", session_meta(other), four_images(0));
        std::fs::write(&path, &original).unwrap();
        select_rollout(&home, thread, &path);
        let reserved = DEFAULT_BUDGET
            .max_chars
            .saturating_sub(ONE_RETAINED.max_chars);

        limit_rollout_blocking(&home, Some(thread), reserved).unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), original, "{tag}");
        assert!(original_backup_files(&path).is_empty(), "{tag}");
        std::fs::remove_dir_all(home).ok();
    }
}

#[test]
fn copied_home_stale_revert_pointer_does_not_rewrite_the_older_rollout() {
    let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
    let rollout_id = "01a20d5d-9999-7000-8000-000000000001";
    let home_a = scratch("copied-revert-a");
    let home_b = scratch("copied-revert-b");
    let day_a = home_a.join("sessions/2026/11/24");
    let day_b = home_b.join("sessions/2026/11/24");
    std::fs::create_dir_all(&day_b).unwrap();
    let name = format!("rollout-2026-11-24T13-21-15-{thread}.jsonl");
    let revert_name = format!("rollout-2026-11-24T13-22-00-{thread}_{rollout_id}.jsonl");
    let ordinary = format!(
        "{}{}",
        session_meta(thread),
        rollout(
            &(0..24)
                .map(|seed| noise_png(seed, 640, 480))
                .collect::<Vec<_>>()
        )
    );
    let meta_len = session_meta(thread).len() as u64;
    let reverted = serde_json::json!({
        "type": "session_meta",
        "payload": {
            "id": thread,
            "history_base": {
                "thread_id": thread,
                "end_ordinal_exclusive": 1,
                "end_byte_offset": meta_len,
            }
        }
    })
    .to_string()
        + "\n";
    let reverted = format!("{reverted}{}", user_turn("continue"));
    for day in [&day_a, &day_b] {
        std::fs::write(day.join(&name), &ordinary).unwrap();
        std::fs::write(day.join(&revert_name), &reverted).unwrap();
    }
    let old_revert = day_a.join(&revert_name);
    let new_ordinary = day_b.join(&name);
    let new_revert = day_b.join(&revert_name);
    select_rollout(&home_b, thread, &old_revert);
    let reserved = DEFAULT_BUDGET
        .max_chars
        .saturating_sub(ONE_RETAINED.max_chars);

    limit_rollout_blocking(&home_b, Some(thread), reserved).unwrap();

    assert_eq!(
        std::fs::read_to_string(day_a.join(&name)).unwrap(),
        ordinary
    );
    assert_eq!(std::fs::read_to_string(&old_revert).unwrap(), reverted);
    assert_eq!(std::fs::read_to_string(&new_ordinary).unwrap(), ordinary);
    assert_eq!(std::fs::read_to_string(&new_revert).unwrap(), reverted);
    for path in [&old_revert, &new_ordinary, &new_revert] {
        assert!(original_backup_files(path).is_empty(), "{}", path.display());
    }
    std::fs::remove_dir_all(home_a).ok();
    std::fs::remove_dir_all(home_b).ok();
}
