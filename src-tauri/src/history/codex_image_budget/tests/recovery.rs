use super::*;

#[test]
fn malformed_lines_are_preserved_without_blocking_the_shrink() {
    let dir = scratch("broken-line");
    let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-broken.jsonl");
    let images = (0..4)
        .map(|seed| noise_png(seed, 640, 480))
        .collect::<Vec<_>>();
    let mut original = rollout(&images);
    let broken = "{not json data:image/png;base64,AAAA";
    original.push_str(broken);
    original.push('\n');
    std::fs::write(&path, &original).unwrap();
    let budget = ImageBudget {
        max_chars: 2 * 1024 * 1024,
        retained_chars: 100,
        retained_count: 1,
        max_edge: 640,
        quality: 78,
    };
    shrink_file(&path, budget).unwrap();

    let rewritten = std::fs::read_to_string(&path).unwrap();
    assert!(rewritten.ends_with(&format!("{broken}\n")));
    assert_eq!(rewritten.len(), original.len());
    assert_eq!(line_ends(&rewritten), line_ends(&original));
    assert!(
        image_urls(&rewritten)
            .iter()
            .map(String::len)
            .sum::<usize>()
            <= budget.max_chars
    );
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn second_pass_does_not_reencode_or_replace_originals() {
    let dir = scratch("idempotent");
    let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-idempotent.jsonl");
    let images = (0..4)
        .map(|seed| noise_png(seed, 640, 480))
        .collect::<Vec<_>>();
    let original = rollout(&images);
    std::fs::write(&path, &original).unwrap();
    let budget = ImageBudget {
        max_chars: 3 * 1024 * 1024,
        retained_chars: 8 * 1024 * 1024,
        retained_count: 2,
        max_edge: 640,
        quality: 78,
    };

    shrink_file(&path, budget).unwrap();
    let first = std::fs::read(&path).unwrap();
    let backups = original_backup_files(&path);
    assert!(!backups.is_empty());
    let saved = std::fs::read_to_string(&backups[0]).unwrap();
    for url in &image_urls(&original)[..2] {
        assert!(saved.contains(url), "compressed original was not backed up");
    }

    shrink_file(&path, budget).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), first);
    assert_eq!(original_backup_files(&path), backups);
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn rewrite_keeps_every_line_at_its_byte_offset() {
    // Codex paginated history stores byte offsets into the rollout.
    let dir = scratch("offsets");
    let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-offsets.jsonl");
    let original = four_images(0);
    std::fs::write(&path, &original).unwrap();

    shrink_file(&path, ONE_RETAINED).unwrap();

    let rewritten = std::fs::read_to_string(&path).unwrap();
    assert!(image_urls(&rewritten)[0].len() < image_urls(&original)[0].len());
    assert_eq!(line_ends(&rewritten), line_ends(&original));
    assert_eq!(rewritten.len(), original.len());
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn interrupted_image_patch_recovers_before_read_or_resume_without_losing_tail() {
    // Exit the child from inside the actual writer, without unwinding.
    // The parent retains an append handle exactly like a loaded Codex CLI.
    const CHILD: &str = "CCGUI_TEST_IMAGE_PATCH_CHILD";
    let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
    let relative = format!("sessions/2026/11/24/rollout-2026-11-24T13-21-15-{thread}.jsonl");
    if let Some(dir) = std::env::var_os(CHILD) {
        let path = PathBuf::from(dir).join(&relative);
        journal::exit_during_next_write();
        shrink_file(
            &path,
            ImageBudget {
                max_chars: 100,
                ..ONE_RETAINED
            },
        )
        .unwrap();
        panic!("the child never wrote a patch");
    }
    for (edge, recovery) in [
        (96, "read"),
        (400, "resume"),
        (400, "startup"),
        (96, "busy"),
    ] {
        let home = scratch(recovery);
        let path = home.join(&relative);
        let images = (0..4)
            .map(|seed| noise_png(seed, edge, edge))
            .collect::<Vec<_>>();
        let body = user_rollout(&images);
        assert_eq!(body.len() > LARGE_LINE_THRESHOLD, edge == 400);
        let original = format!("{}{}{body}", session_meta(thread), user_turn("before🙂"));
        std::fs::write(&path, &original).unwrap();
        let mut other = OpenOptions::new().append(true).open(&path).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env(CHILD, &home)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(77));
        assert_ne!(std::fs::read(&path).unwrap(), original.as_bytes());
        let tail = user_turn("after");
        other.write_all(tail.as_bytes()).unwrap();
        drop(other);
        match recovery {
            "read" => {
                let parsed =
                    crate::history::parse_session_file("codex", &path, &HashSet::new()).unwrap();
                assert_eq!(
                    parsed
                        .messages
                        .iter()
                        .map(|m| m.images.len())
                        .sum::<usize>(),
                    4
                );
            }
            "startup" => journal::recover_home(&home, None).unwrap(),
            "busy" => {
                select_rollout(&home, thread, &path);
                let db = rusqlite::Connection::open(home.join("state_7.sqlite")).unwrap();
                db.execute_batch("BEGIN EXCLUSIVE;").unwrap();
                assert!(
                    crate::engine::codex_usage::rollout_path_for_rewrite(&home, thread).is_none()
                );
                limit_rollout_blocking(&home, Some(thread), 0).unwrap();
            }
            _ => limit_rollout_blocking(&home, Some(thread), 0).unwrap(),
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original + &tail);
        // Recovery is idempotent and consumed the pending journal.
        drop(read_guard(&path).unwrap());
        assert!(!journal::pending_path(&path).exists());
        std::fs::remove_dir_all(home).unwrap();
    }
}

#[test]
fn lines_written_through_an_open_handle_survive_the_rewrite() {
    // A loaded codex app-server keeps the rollout open and appends to it.
    let dir = scratch("open-handle");
    let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-handle.jsonl");
    std::fs::write(&path, four_images(0)).unwrap();
    let mut other = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();

    shrink_file(&path, ONE_RETAINED).unwrap();
    other
        .write_all(b"{\"type\":\"written-by-the-other-client\"}\n")
        .unwrap();
    drop(other);

    assert!(std::fs::read_to_string(&path)
        .unwrap()
        .contains("written-by-the-other-client"));
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn originals_added_after_the_first_trim_stay_recoverable() {
    let dir = scratch("later-originals");
    let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-later.jsonl");
    std::fs::write(&path, four_images(0)).unwrap();
    shrink_file(&path, ONE_RETAINED).unwrap();

    let later = four_images(10);
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(later.as_bytes())
        .unwrap();
    shrink_file(&path, ONE_RETAINED).unwrap();

    let on_disk = sibling_text(&path);
    for url in image_urls(&later) {
        assert!(
            on_disk.contains(&url),
            "an original image is gone from disk"
        );
    }
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn original_backup_files_are_registered_for_session_deletion() {
    let dir = scratch("backup-cleanup");
    let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-cleanup.jsonl");
    std::fs::write(&path, four_images(0)).unwrap();
    shrink_file(&path, ONE_RETAINED).unwrap();

    let backups = original_backup_files(&path);
    assert_eq!(backups.len(), 1);
    assert!(backups[0]
        .file_name()
        .unwrap()
        .to_string_lossy()
        .contains(".ccgui-originals-"));
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn tiny_batch_limit_preserves_every_change() {
    let dir = scratch("batched");
    let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-batched.jsonl");
    let original = four_images(0);
    std::fs::write(&path, &original).unwrap();
    let scan = scan_rollout(&path).unwrap();

    let outcome = rewrite_pass_with_limit(&path, &scan, ONE_RETAINED, 1)
        .unwrap()
        .expect("rewrite");
    assert!(outcome.compressed > 1);

    let rewritten = std::fs::read_to_string(&path).unwrap();
    assert_eq!(rewritten.len(), original.len());
    assert_eq!(line_ends(&rewritten), line_ends(&original));
    assert!(outcome.backup_path.is_some());
    let saved = backup_text(&path);
    for url in &image_urls(&original)[..3] {
        assert!(saved.contains(url));
    }
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn archived_rollout_sidecar_is_found_from_the_archive_location() {
    let dir = scratch("archived-lookup");
    let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-archive.jsonl");
    std::fs::write(&path, four_images(0)).unwrap();
    shrink_file(&path, ONE_RETAINED).unwrap();
    let sidecar = original_backup_files(&path).pop().expect("sidecar");

    let archived_dir = dir.join("archived_sessions");
    std::fs::create_dir_all(&archived_dir).unwrap();
    let archived = archived_dir.join(path.file_name().unwrap());
    std::fs::rename(&path, &archived).unwrap();

    let backups = crate::history::edit::session_backup_files("codex", &archived);
    assert!(backups.contains(&sidecar), "{backups:?}");
    std::fs::remove_dir_all(dir).ok();
}

#[cfg(unix)]
#[test]
fn image_original_backup_is_private_in_a_shared_directory() {
    use std::os::unix::fs::PermissionsExt;

    let dir = scratch("private-backup");
    let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-private.jsonl");
    std::fs::write(&path, four_images(0)).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::set_permissions(
        path.parent().unwrap(),
        std::fs::Permissions::from_mode(0o777),
    )
    .unwrap();

    shrink_file(&path, ONE_RETAINED).unwrap();

    let backup = original_backup_files(&path).pop().expect("sidecar");
    let mode = std::fs::metadata(backup).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    std::fs::remove_dir_all(dir).ok();
}
