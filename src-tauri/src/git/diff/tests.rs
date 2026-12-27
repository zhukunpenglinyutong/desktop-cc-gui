use super::super::git_stage_blocking;
use super::super::tests::{commit_file, Scratch};
use super::*;

#[test]
fn diff_includes_untracked_file_content() {
    let scratch = Scratch::new();
    Repository::init(&scratch.0).unwrap();
    std::fs::write(scratch.0.join("new.txt"), "hello\n").unwrap();
    // Regression: worktree diffs used to return empty for untracked files.
    let unstaged = git_diff_blocking(scratch.0.to_str().unwrap(), "new.txt", false).unwrap();
    assert!(unstaged.contains("+hello"), "unstaged patch: {unstaged}");
    let staged = git_diff_blocking(scratch.0.to_str().unwrap(), "new.txt", true).unwrap();
    assert!(
        !staged.contains("+hello"),
        "staged must not leak untracked: {staged}"
    );
}

#[test]
fn binary_untracked_file_shows_marker_not_content() {
    let scratch = Scratch::new();
    Repository::init(&scratch.0).unwrap();
    let mut data = vec![0x89, 0x50, 0x4e, 0x47, 0x00, 0x01, 0xff, 0xfe];
    data.extend(std::iter::repeat(0u8).take(64));
    std::fs::write(scratch.0.join("bin.dat"), &data).unwrap();
    let text = git_diff_blocking(scratch.0.to_str().unwrap(), "bin.dat", false).unwrap();
    assert!(
        text.contains("Binary files /dev/null and b/bin.dat differ"),
        "binary patch shows libgit2 marker: {text}"
    );
}

#[test]
fn image_diff_returns_both_sides_for_worktree_changes() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    commit_file(&repo, "logo.png", "v1");
    std::fs::write(scratch.0.join("logo.png"), "v2").unwrap();
    let diff = git_diff_images_blocking(scratch.0.to_str().unwrap(), "logo.png", false)
        .expect("both sides load");
    assert_eq!(diff.old.as_deref(), Some("data:image/png;base64,djE="));
    assert_eq!(diff.new.as_deref(), Some("data:image/png;base64,djI="));
}

#[test]
fn image_diff_marks_added_and_deleted_sides() {
    let scratch = Scratch::new();
    let path = scratch.0.to_str().unwrap();
    let repo = Repository::init(&scratch.0).unwrap();
    commit_file(&repo, "keep.txt", "keep\n");
    std::fs::write(scratch.0.join("added.webp"), "webp").unwrap();

    // Untracked: the index has no entry, the worktree does.
    let untracked = git_diff_images_blocking(path, "added.webp", false).unwrap();
    assert!(untracked.old.is_none());
    assert!(untracked.new.is_some());

    git_stage_blocking(path, &["added.webp".to_string()]).unwrap();
    let added = git_diff_images_blocking(path, "added.webp", true).unwrap();
    assert!(added.old.is_none(), "added image has no HEAD side");
    assert!(added
        .new
        .as_deref()
        .unwrap()
        .starts_with("data:image/webp;base64,"));

    // Commit it first so the staged deletion has a HEAD side to show.
    commit_file(&repo, "added.webp", "webp");
    std::fs::remove_file(scratch.0.join("added.webp")).unwrap();
    git_stage_blocking(path, &["added.webp".to_string()]).unwrap();
    let deleted = git_diff_images_blocking(path, "added.webp", true).unwrap();
    assert!(deleted.old.is_some(), "staged deletion keeps HEAD side");
    assert!(deleted.new.is_none(), "staged deletion drops index side");
}

#[test]
fn image_diff_rejects_oversized_assets_and_non_images() {
    let scratch = Scratch::new();
    let path = scratch.0.to_str().unwrap();
    let repo = Repository::init(&scratch.0).unwrap();
    commit_file(&repo, "keep.txt", "keep\n");
    std::fs::write(
        scratch.0.join("big.png"),
        vec![0u8; crate::files::MAX_IMAGE_BYTES + 1],
    )
    .unwrap();
    let error = git_diff_images_blocking(path, "big.png", false).unwrap_err();
    assert!(error.contains("5MB"), "size cap reported: {error}");
    assert!(git_diff_images_blocking(path, "keep.txt", false).is_err());
}

#[test]
fn diff_is_capped_with_explicit_truncation_marker() {
    let scratch = Scratch::new();
    Repository::init(&scratch.0).unwrap();
    let line = "x".repeat(1024);
    let mut content = String::new();
    while content.len() <= MAX_DIFF_PATCH_BYTES {
        content.push_str(&line);
        content.push('\n');
    }
    std::fs::write(scratch.0.join("big.log"), &content).unwrap();
    let text = git_diff_blocking(scratch.0.to_str().unwrap(), "big.log", false).unwrap();
    assert!(
        text.contains(DIFF_TRUNCATED_MARKER),
        "marker in: {} bytes",
        text.len()
    );
    assert!(
        text.len() <= MAX_DIFF_PATCH_BYTES + DIFF_TRUNCATED_MARKER.len() + 1,
        "output bounded: {} bytes",
        text.len()
    );
}
