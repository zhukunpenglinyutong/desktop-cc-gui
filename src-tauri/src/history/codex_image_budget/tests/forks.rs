use super::*;

fn fork_child(
    parent_id: &str,
    child_id: &str,
    parent: &Path,
    parent_len: usize,
    suffix: &str,
) -> (PathBuf, String) {
    let child = parent.parent().unwrap().join(format!(
        "rollout-2026-11-24T13-22-00-{child_id}_01a20d5d-9999-7000-8000-000000000010.jsonl"
    ));
    let meta = serde_json::json!({
        "type": "session_meta",
        "payload": {
            "id": child_id,
            "history_base": {
                "thread_id": parent_id,
                "end_ordinal_exclusive": 4,
                "end_byte_offset": parent_len,
            }
        }
    })
    .to_string()
        + "\n";
    let text = format!("{meta}{suffix}");
    std::fs::write(&child, &text).unwrap();
    (child, text)
}

fn child_replayed_image_urls(child: &Path) -> Vec<String> {
    let (base_id, cutoff) = history_base(child).expect("child history_base");
    let home = codex_home_for_rollout(child).expect("child codex home");
    let base = find_rollout_by_id(&home, &base_id).expect("history_base rollout");
    let bytes = std::fs::read(base).unwrap();
    let prefix = std::str::from_utf8(&bytes[..cutoff as usize]).unwrap();
    image_urls(prefix)
}

fn url_digests(urls: &[String]) -> Vec<[u8; 32]> {
    use sha2::{Digest, Sha256};
    urls.iter()
        .map(|url| {
            let (_, payload) = url.split_once(',').unwrap();
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(payload)
                .unwrap();
            Sha256::digest(&bytes).into()
        })
        .collect()
}

#[test]
fn protect_ancestry_through_revert_and_long_archived_fork_headers() {
    let parent_id = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
    let child_id = "01a20d5d-1111-7000-8000-000000000011";
    let version = "01a20d5d-9999-7000-8000-000000000010";
    let images = four_images(0);
    for nested in [true, false] {
        let home = scratch("shared-ancestry");
        let day = home.join("sessions/2026/11/24");
        let original = day.join(format!("rollout-2026-11-24T13-21-15-{parent_id}.jsonl"));
        let prefix = session_meta(parent_id) + &images;
        std::fs::write(&original, &prefix).unwrap();
        let (selected, base) = if nested {
            let (revert, _) = fork_child(parent_id, parent_id, &original, prefix.len(), "");
            (revert, version)
        } else {
            (original.clone(), parent_id)
        };
        let cutoff = selected.metadata().unwrap().len();
        let archive = home.join("archived_sessions");
        std::fs::create_dir(&archive).unwrap();
        let child = archive.join(format!("rollout-2026-11-24T13-24-00-{child_id}.jsonl"));
        let header = serde_json::json!({"type":"session_meta","payload":{
            "id":child_id, "base_instructions":{"text":"a".repeat(if nested {8} else {280_000})},
            "history_base":{"thread_id":base,"end_byte_offset":cutoff}
        }})
        .to_string()
            + "\n";
        std::fs::write(&child, &header).unwrap();
        OpenOptions::new()
            .append(true)
            .open(&selected)
            .unwrap()
            .write_all(images.as_bytes())
            .unwrap();
        let before = std::fs::read(&selected).unwrap();
        select_rollout(&home, parent_id, &selected);
        shrink_file(&selected, ONE_RETAINED).unwrap();
        let after = std::fs::read(&selected).unwrap();
        assert!(
            std::fs::read(&original)
                .unwrap()
                .starts_with(prefix.as_bytes()),
            "nested={nested}"
        );
        assert_eq!(&after[..cutoff as usize], &before[..cutoff as usize]);
        assert!(after != before, "the unshared tail should still shrink");
        assert_eq!(std::fs::read_to_string(child).unwrap(), header);
        std::fs::remove_dir_all(home).unwrap();
    }
}

#[test]
fn fork_parent_is_read_only_without_a_child_summary() {
    let parent_id = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
    let child_id = "01a20d5d-1111-7000-8000-000000000011";
    let home = scratch("fork-parent");
    let day = home.join("sessions/2026/11/24");
    let parent = day.join(format!("rollout-2026-11-24T13-21-15-{parent_id}.jsonl"));
    let parent_text = format!("{}{}", session_meta(parent_id), four_images(0));
    std::fs::write(&parent, &parent_text).unwrap();
    let (child, child_text) = fork_child(parent_id, child_id, &parent, parent_text.len(), "");

    shrink_rollout(&home, &child, ONE_RETAINED, 0).unwrap();

    assert_eq!(std::fs::read_to_string(&parent).unwrap(), parent_text);
    assert!(original_backup_files(&parent).is_empty());
    let replay = child_replayed_image_urls(&child);
    assert!(replay.iter().map(String::len).sum::<usize>() <= ONE_RETAINED.max_chars);
    assert_eq!(replay.last(), image_urls(&parent_text).last());
    let first = std::fs::read(&child).unwrap();
    assert_eq!(first.len(), child_text.len());
    assert_eq!(
        crate::engine::codex_usage::rollout_path_for_rewrite(&home, child_id),
        Some(child.clone())
    );
    shrink_rollout(&home, &child, ONE_RETAINED, 0).unwrap();
    assert_eq!(std::fs::read(&child).unwrap(), first);
    let copies = original_backup_files(&child);
    assert_eq!(copies.len(), 1);
    assert!(copies[0].exists());
    select_rollout(&home, child_id, &copies[0]);
    assert!(crate::engine::codex_usage::rollout_path_for_rewrite(&home, child_id).is_none());
    std::fs::remove_dir_all(home).ok();
}

#[test]
fn shared_or_unusable_fork_keeps_its_link_and_publishes_no_copy() {
    let parent_id = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
    let child_id = "01a20d5d-1111-7000-8000-000000000011";
    let grandchild_id = "01a20d5d-1111-7000-8000-000000000012";
    let home = scratch("fork-abort");
    let day = home.join("sessions/2026/11/24");
    let parent = day.join(format!("rollout-2026-11-24T13-21-15-{parent_id}.jsonl"));
    let original = session_meta(parent_id) + &four_images(1);
    std::fs::write(&parent, &original).unwrap();
    let (child, link) = fork_child(parent_id, child_id, &parent, original.len(), "");
    let child_version = crate::engine::codex_usage::rollout_id_from_path(&child, child_id).unwrap();
    let grandchild = day.join(format!("rollout-2026-11-24T13-24-00-{grandchild_id}.jsonl"));
    let header = serde_json::json!({"type":"session_meta","payload":{
        "id": grandchild_id,
        "history_base":{"thread_id":child_version,"end_byte_offset":link.len()}
    }})
    .to_string()
        + "\n";
    std::fs::write(&grandchild, header).unwrap();
    shrink_rollout(&home, &child, ONE_RETAINED, 0).unwrap();
    assert_eq!(std::fs::read_to_string(&child).unwrap(), link);
    let dir = home
        .join("sessions")
        .join(crate::engine::codex_usage::REPLAY_DIR);
    assert!(!dir.exists());

    // Replacing the borrowed images cannot get under this target. Even
    // after staging the prefix the original link must remain usable.
    std::fs::remove_file(grandchild).unwrap();
    let floor = image_urls(&original).last().unwrap().len();
    let budget = ImageBudget {
        max_chars: floor + 1,
        ..ONE_RETAINED
    };
    shrink_rollout(&home, &child, budget, 0).unwrap();
    assert!(std::fs::read_dir(&dir).unwrap().next().is_none());
    assert_eq!(std::fs::read_to_string(&child).unwrap(), link);
    assert!(std::fs::read(&parent).unwrap() == original.as_bytes());
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn child_summary_replaces_parent_images_without_rewriting_parent() {
    let parent_id = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
    let child_id = "01a20d5d-1111-7000-8000-000000000011";
    let home = scratch("fork-summary");
    let day = home.join("sessions/2026/11/24");
    let parent = day.join(format!("rollout-2026-11-24T13-21-15-{parent_id}.jsonl"));
    let parent_text = format!("{}{}", session_meta(parent_id), four_images(0));
    std::fs::write(&parent, &parent_text).unwrap();
    let summary = compaction_with_images(
        &(10..14)
            .map(|seed| noise_png(seed, 640, 480))
            .collect::<Vec<_>>(),
    );
    let (child, child_before) =
        fork_child(parent_id, child_id, &parent, parent_text.len(), &summary);

    shrink_rollout(&home, &child, ONE_RETAINED, 0).unwrap();

    assert_eq!(std::fs::read_to_string(&parent).unwrap(), parent_text);
    assert!(original_backup_files(&parent).is_empty());
    assert_ne!(std::fs::read_to_string(&child).unwrap(), child_before);
    assert!(!original_backup_files(&child).is_empty());
    std::fs::remove_dir_all(home).ok();
}

#[test]
fn parent_trim_preserves_prefix_replayed_by_a_forked_child() {
    let parent_id = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
    let child_id = "01a20d5d-1111-7000-8000-000000000011";
    let home = scratch("parent-shared-prefix");
    let day = home.join("sessions/2026/11/24");
    let parent = day.join(format!("rollout-2026-11-24T13-21-15-{parent_id}.jsonl"));
    let prefix_images = rollout(
        &(0..2)
            .map(|seed| noise_png(seed, 640, 480))
            .collect::<Vec<_>>(),
    );
    let parent_head = format!("{}{}", session_meta(parent_id), prefix_images);
    std::fs::write(&parent, &parent_head).unwrap();
    let (child, child_before) = fork_child(parent_id, child_id, &parent, parent_head.len(), "");
    let later = rollout(
        &(10..32)
            .map(|seed| noise_png(seed, 640, 480))
            .collect::<Vec<_>>(),
    );
    std::fs::OpenOptions::new()
        .append(true)
        .open(&parent)
        .unwrap()
        .write_all(later.as_bytes())
        .unwrap();
    let parent_before = std::fs::read_to_string(&parent).unwrap();
    let before_urls = image_urls(&parent_before);
    assert_eq!(before_urls.len(), 24);
    let replay_before = child_replayed_image_urls(&child);
    assert_eq!(replay_before, before_urls[..2]);
    let replay_hashes = url_digests(&replay_before);

    shrink_file(&parent, ONE_RETAINED).unwrap();

    let parent_after = std::fs::read_to_string(&parent).unwrap();
    let after_urls = image_urls(&parent_after);
    assert_eq!(parent_after.len(), parent_before.len());
    assert_eq!(after_urls.len(), before_urls.len());
    assert_eq!(
        &after_urls[..2],
        &before_urls[..2],
        "images shared with the forked child were rewritten"
    );
    assert!(after_urls[2..23]
        .iter()
        .all(|url| url.starts_with("data:image/jpeg;base64,")));
    assert_eq!(after_urls[23], before_urls[23]);
    assert_eq!(std::fs::read_to_string(&child).unwrap(), child_before);
    let replay_after = child_replayed_image_urls(&child);
    assert_eq!(replay_after, replay_before);
    assert_eq!(url_digests(&replay_after), replay_hashes);
    assert!(!original_backup_files(&parent).is_empty());
    assert!(original_backup_files(&child).is_empty());
    std::fs::remove_dir_all(home).ok();
}
