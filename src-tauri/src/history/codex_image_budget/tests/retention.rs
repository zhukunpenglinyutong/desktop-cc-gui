use super::*;

#[test]
fn old_images_are_downscaled_and_newest_stay_exact() {
    let dir = scratch("shrink");
    let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-thread.jsonl");
    let original_images = (0..8)
        .map(|seed| noise_png(seed, 640, 480))
        .collect::<Vec<_>>();
    let original = rollout(&original_images);
    std::fs::write(&path, &original).unwrap();
    let original_urls = image_urls(&original);
    assert!(original_urls.iter().map(String::len).sum::<usize>() > 4 * 1024 * 1024);

    let budget = ImageBudget {
        max_chars: 4 * 1024 * 1024,
        retained_chars: 3_000_000,
        retained_count: 2,
        max_edge: 640,
        quality: 78,
    };
    shrink_file(&path, budget).unwrap();

    let rewritten = std::fs::read_to_string(&path).unwrap();
    let rewritten_urls = image_urls(&rewritten);
    assert_eq!(rewritten.len(), original.len());
    assert_eq!(line_ends(&rewritten), line_ends(&original));
    assert_eq!(rewritten_urls.len(), original_urls.len());
    assert!(rewritten_urls.iter().map(String::len).sum::<usize>() < 4 * 1024 * 1024);
    assert!(rewritten_urls[6..]
        .iter()
        .zip(&original_urls[6..])
        .all(|(rewritten, original)| rewritten == original));
    assert!(rewritten_urls[..6]
        .iter()
        .all(|url| url.starts_with("data:image/jpeg;base64,")));
    for url in &rewritten_urls {
        let (_, payload) = url.split_once(',').unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(payload)
            .unwrap();
        assert!(image::load_from_memory(&bytes).is_ok());
    }
    let saved = backup_text(&path);
    for url in &original_urls[..6] {
        assert!(saved.contains(url), "compressed original was not backed up");
    }
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn under_budget_rollouts_are_not_modified() {
    let dir = scratch("small");
    let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-small.jsonl");
    let original = rollout(&[noise_png(1, 8, 8), noise_png(2, 8, 8)]);
    std::fs::write(&path, &original).unwrap();

    shrink_file(&path, DEFAULT_BUDGET).unwrap();

    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    assert!(original_backup_files(&path).is_empty());
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn retained_count_never_keeps_more_than_the_byte_budget() {
    let sizes = vec![1_000_000; 10];
    let budget = ImageBudget {
        retained_chars: 2_500_000,
        retained_count: 6,
        ..DEFAULT_BUDGET
    };
    assert_eq!(retained_images(&sizes, budget), 2);
    assert_eq!(retained_images(&sizes[..1], budget), 1);
}

#[test]
fn unchanged_rollouts_are_skipped_until_their_metadata_changes() {
    let dir = scratch("scan-cache");
    let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-cache.jsonl");
    std::fs::write(&path, b"one").unwrap();
    let metadata = std::fs::metadata(&path).unwrap();
    let stamp = scan_stamp(&metadata);
    assert!(!already_scanned(&path, stamp, 0));

    remember_scan(&path, &metadata, 0);
    assert!(already_scanned(&path, stamp, 0));
    assert!(!already_scanned(&path, stamp, 1));

    std::fs::write(&path, b"two-longer").unwrap();
    let changed = std::fs::metadata(&path).unwrap();
    assert!(!already_scanned(&path, scan_stamp(&changed), 0));
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn emergency_pass_keeps_the_newest_two_images() {
    let dir = scratch("emergency");
    let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-emergency.jsonl");
    let original = rollout(
        &(0..8)
            .map(|seed| noise_png(seed, 640, 480))
            .collect::<Vec<_>>(),
    );
    std::fs::write(&path, &original).unwrap();
    let original_urls = image_urls(&original);
    let budget = ImageBudget {
        max_chars: 2 * 1024 * 1024,
        retained_chars: 8 * 1024 * 1024,
        retained_count: 6,
        max_edge: 640,
        quality: 78,
    };
    shrink_file(&path, budget).unwrap();

    let rewritten = std::fs::read_to_string(&path).unwrap();
    let rewritten_urls = image_urls(&rewritten);
    assert!(
        rewritten_urls.iter().map(String::len).sum::<usize>()
            < original_urls.iter().map(String::len).sum::<usize>()
    );
    assert_eq!(&rewritten_urls[6..], &original_urls[6..]);
    // The last two images alone exceed this target. A cold retry
    // must neither degrade already compressed images nor back them up again.
    assert!(rewritten_urls[6..].iter().map(String::len).sum::<usize>() > budget.max_chars);
    let backups = original_backup_files(&path);
    shrink_file(&path, budget).unwrap();
    assert!(std::fs::read(&path).unwrap() == rewritten.as_bytes());
    assert_eq!(original_backup_files(&path), backups);
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn transparent_pixels_do_not_turn_black() {
    let cutout = image::RgbaImage::from_fn(1000, 700, |x, y| {
        if (300..700).contains(&x) && (200..500).contains(&y) {
            image::Rgba([
                (x * 37 + y * 91) as u8,
                (x * 53 + y * 17) as u8,
                (x * 11 + y * 73) as u8,
                255,
            ])
        } else {
            image::Rgba([0, 0, 0, 0])
        }
    });
    let url = png_data_url(cutout.into());

    let out = compress_data_url(&url, DEFAULT_BUDGET).unwrap_or(url);

    let corner = decode_url(&out).to_rgba8().get_pixel(5, 5).0;
    assert!(
        corner[3] == 0 || corner[0] > 200,
        "transparent corner became {corner:?}"
    );
}

#[test]
fn small_images_are_never_upscaled() {
    let noise = image::RgbImage::from_fn(400, 300, |x, y| {
        let n =
            (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503)).wrapping_mul(2_246_822_519);
        Rgb([(n >> 24) as u8, (n >> 16) as u8, (n >> 8) as u8])
    });
    let url = png_data_url(noise.into());

    let out = compress_data_url(&url, DEFAULT_BUDGET).unwrap_or(url);

    let image = decode_url(&out);
    assert!(
        image.width() <= 400 && image.height() <= 300,
        "400x300 became {}x{}",
        image.width(),
        image.height()
    );
}

#[test]
fn default_budget_recompresses_896px_jpegs_and_stays_idempotent() {
    let dir = scratch("jpeg-896");
    let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-jpeg.jsonl");
    let original = jpeg_rollout(
        &(0..24)
            .map(|seed| jpeg_noise(seed, 896, 800, 95))
            .collect::<Vec<_>>(),
    );
    std::fs::write(&path, &original).unwrap();
    let original_urls = image_urls(&original);
    let before_chars = original_urls.iter().map(String::len).sum::<usize>();
    assert!(before_chars > DEFAULT_BUDGET.max_chars);

    shrink_file(&path, DEFAULT_BUDGET).unwrap();

    let rewritten = std::fs::read_to_string(&path).unwrap();
    let rewritten_urls = image_urls(&rewritten);
    let after_chars = rewritten_urls.iter().map(String::len).sum::<usize>();
    eprintln!(
        "[codex-image-budget-test] 896px JPEG payload: {:.2} MiB -> {:.2} MiB",
        before_chars as f64 / (1024.0 * 1024.0),
        after_chars as f64 / (1024.0 * 1024.0),
    );
    assert!(after_chars <= DEFAULT_BUDGET.max_chars);
    assert!(after_chars < before_chars);
    assert_eq!(&rewritten_urls[22..], &original_urls[22..]);
    assert_eq!(rewritten.len(), original.len());
    assert_eq!(line_ends(&rewritten), line_ends(&original));

    let first = std::fs::read(&path).unwrap();
    let backups = original_backup_files(&path);
    shrink_file(&path, DEFAULT_BUDGET).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), first);
    assert_eq!(original_backup_files(&path), backups);
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn emergency_pass_handles_512px_jpegs_below_the_normal_skip_threshold() {
    let dir = scratch("jpeg-512");
    let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-jpeg512.jsonl");
    let original = jpeg_rollout(
        &(0..95)
            .map(|seed| jpeg_photo(seed, 512, 512, 96))
            .collect::<Vec<_>>(),
    );
    std::fs::write(&path, &original).unwrap();
    let original_urls = image_urls(&original);
    let before = original_urls.iter().map(String::len).sum::<usize>();
    eprintln!(
        "[codex-image-budget-test] 512px payload: {:.2} MiB (avg {:.1} KiB/image)",
        before as f64 / (1024.0 * 1024.0),
        before as f64 / original_urls.len() as f64 / 1024.0,
    );
    assert!(before > DEFAULT_BUDGET.max_chars);

    shrink_file(&path, DEFAULT_BUDGET).unwrap();

    let rewritten = std::fs::read_to_string(&path).unwrap();
    let rewritten_urls = image_urls(&rewritten);
    let after = rewritten_urls.iter().map(String::len).sum::<usize>();
    assert!(after <= DEFAULT_BUDGET.max_chars, "{before} -> {after}");
    assert_eq!(&rewritten_urls[93..], &original_urls[93..]);
    assert_eq!(rewritten.len(), original.len());
    let first = std::fs::read(&path).unwrap();
    shrink_file(&path, DEFAULT_BUDGET).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), first);
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn current_attachments_reduce_the_history_budget() {
    let dir = scratch("mixed-attachments");
    let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-mixed.jsonl");
    let images = (0..14)
        .map(|seed| noise_png(seed, 640, 480))
        .collect::<Vec<_>>();
    let original = rollout(&images);
    std::fs::write(&path, &original).unwrap();
    let original_urls = image_urls(&original);
    let reserved = 10 * 1024 * 1024;

    shrink_rollout(&dir, &path, DEFAULT_BUDGET, reserved).unwrap();

    let rewritten = std::fs::read_to_string(&path).unwrap();
    let rewritten_urls = image_urls(&rewritten);
    assert!(
        rewritten_urls.iter().map(String::len).sum::<usize>()
            <= DEFAULT_BUDGET.max_chars.saturating_sub(reserved)
    );
    assert_eq!(&rewritten_urls[12..], &original_urls[12..]);
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn many_sub_96_kib_jpegs_shrink_once_with_locatable_originals() {
    let dir = scratch("tiny-jpeg");
    let path = dir.join("images.jsonl");
    let small = jpeg_small_noise(1, 320, 320, 85);
    assert!(small.len() < 96 * 1024);
    let images = vec![small; 220];
    let original = jpeg_rollout(&images);
    let urls = image_urls(&original);
    assert!(urls.iter().map(String::len).sum::<usize>() > DEFAULT_BUDGET.max_chars);
    std::fs::write(&path, original).unwrap();
    shrink_file(&path, DEFAULT_BUDGET).unwrap();
    let after = std::fs::read_to_string(&path).unwrap();
    let shrunk = image_urls(&after);
    assert!(shrunk.iter().map(String::len).sum::<usize>() <= DEFAULT_BUDGET.max_chars);
    assert_eq!(&shrunk[218..], &urls[218..]);
    let saved = backup_text(&path);
    let changed = shrunk.iter().zip(&urls).filter(|(a, b)| a != b).count();
    assert_eq!(saved.lines().count(), changed);
    assert!(saved
        .lines()
        .all(|line| serde_json::from_str::<Value>(line).unwrap()["image"] == 0));
    shrink_file(&path, DEFAULT_BUDGET).unwrap();
    assert!(std::fs::read(&path).unwrap() == after.as_bytes());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn attachment_budget_change_bypasses_the_scan_cache() {
    let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
    let home = scratch("cache-attachments");
    let day = home.join("sessions/2026/11/24");
    let path = day.join(format!("rollout-2026-11-24T13-21-15-{thread}.jsonl"));
    let original = format!(
        "{}{}",
        session_meta(thread),
        rollout(
            &(0..14)
                .map(|seed| noise_png(seed, 640, 480))
                .collect::<Vec<_>>()
        )
    );
    std::fs::write(&path, &original).unwrap();

    limit_rollout_blocking(&home, Some(thread), 0).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

    limit_rollout_blocking(&home, Some(thread), 10 * 1024 * 1024).unwrap();
    assert_ne!(std::fs::read_to_string(&path).unwrap(), original);
    std::fs::remove_dir_all(home).ok();
}

#[test]
fn adaptive_pass_handles_many_small_jpegs_and_stays_idempotent() {
    let dir = scratch("jpeg-384");
    let path = dir.join("sessions/2026/11/24/rollout-2026-11-24T13-21-15-jpeg384.jsonl");
    let images = (0..150)
        .map(|seed| jpeg_small_noise(seed, 384, 384, 87))
        .collect::<Vec<_>>();
    let min = images.iter().map(Vec::len).min().unwrap();
    let max = images.iter().map(Vec::len).max().unwrap();
    let avg = images.iter().map(Vec::len).sum::<usize>() / images.len();
    eprintln!(
        "[codex-image-budget-test] 384px JPEG fixture: min {:.1} KiB, max {:.1} KiB, avg {:.1} KiB",
        min as f64 / 1024.0,
        max as f64 / 1024.0,
        avg as f64 / 1024.0,
    );
    assert!(
        images
            .iter()
            .all(|image| image.len() <= SMALL_JPEG_RECOMPRESS_FLOOR),
        "fixture must stay below the ordinary small-JPEG floor"
    );
    let original = jpeg_rollout(&images);
    std::fs::write(&path, &original).unwrap();
    let original_urls = image_urls(&original);
    let before = original_urls.iter().map(String::len).sum::<usize>();
    eprintln!(
        "[codex-image-budget-test] 384px JPEG payload: {:.2} MiB (avg {:.1} KiB/image)",
        before as f64 / (1024.0 * 1024.0),
        before as f64 / original_urls.len() as f64 / 1024.0,
    );
    assert!(before > DEFAULT_BUDGET.max_chars);

    shrink_file(&path, DEFAULT_BUDGET).unwrap();

    let rewritten = std::fs::read_to_string(&path).unwrap();
    let rewritten_urls = image_urls(&rewritten);
    let after = rewritten_urls.iter().map(String::len).sum::<usize>();
    eprintln!(
        "[codex-image-budget-test] 384px JPEG payload after: {:.2} MiB",
        after as f64 / (1024.0 * 1024.0),
    );
    assert!(after <= DEFAULT_BUDGET.max_chars, "{before} -> {after}");
    assert_eq!(rewritten.len(), original.len());
    assert_eq!(line_ends(&rewritten), line_ends(&original));
    assert_eq!(&rewritten_urls[148..], &original_urls[148..]);
    let changed = rewritten_urls[..148]
        .iter()
        .zip(&original_urls[..148])
        .filter(|(after, before)| after != before)
        .count();
    assert!(changed > 0, "small JPEGs were skipped");
    assert!(
        changed < 148,
        "adaptive pass rewrote more than the excess required"
    );
    let first = std::fs::read(&path).unwrap();
    let backups = original_backup_files(&path);
    shrink_file(&path, DEFAULT_BUDGET).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), first);
    assert_eq!(original_backup_files(&path), backups);
    std::fs::remove_dir_all(dir).ok();
}

#[test]
#[ignore = "manual real-session image payload check"]
fn real_rollout_copy_stays_under_budget() {
    let path = std::env::var_os("CCGUI_CODEX_IMAGE_FIXTURE")
        .map(PathBuf::from)
        .expect("set CCGUI_CODEX_IMAGE_FIXTURE to a copied rollout");
    let before_len = std::fs::metadata(&path).unwrap().len();
    let before_chars = scan_total(&scan_rollout(&path).unwrap());
    assert!(before_chars > DEFAULT_BUDGET.max_chars);

    shrink_file(&path, DEFAULT_BUDGET).unwrap();

    let after_chars = scan_total(&scan_rollout(&path).unwrap());
    assert!(
        after_chars <= DEFAULT_BUDGET.max_chars,
        "{after_chars} chars remained after shrinking"
    );
    assert_eq!(std::fs::metadata(&path).unwrap().len(), before_len);
}
