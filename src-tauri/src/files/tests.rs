use std::path::{Path, PathBuf};

/// Every trash goes through `move_to_trash`: the trash crate's own
/// `delete` defaults to an osascript → Finder chain on macOS.
#[test]
fn trash_calls_go_through_move_to_trash() {
    let needle = ["trash", "::delete("].concat();
    let mut offenders = Vec::new();
    let mut stack = vec![PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs")
                && std::fs::read_to_string(&path).unwrap().contains(&needle)
            {
                offenders.push(path.display().to_string());
            }
        }
    }
    assert!(offenders.is_empty(), "direct trash deletes: {offenders:?}");
}

pub(super) struct Scratch(pub(super) PathBuf);
impl Scratch {
    pub(super) fn new() -> Self {
        let dir =
            std::env::temp_dir().join(format!("ccgui-next-files-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn rename_never_overwrites_a_file_or_empty_directory() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("test.db")).unwrap();
    db.add_granted_root(&scratch.0.to_string_lossy()).unwrap();
    for dir in [false, true] {
        let from = scratch.0.join(if dir { "old-dir" } else { "old.txt" });
        let to = scratch.0.join(if dir { "new-dir" } else { "new.txt" });
        if dir {
            std::fs::create_dir(&from).unwrap();
            std::fs::create_dir(&to).unwrap();
        } else {
            std::fs::write(&from, b"from").unwrap();
            std::fs::write(&to, b"to").unwrap();
        }
        let result = super::rename_item_in(&db, &from.to_string_lossy(), &to.to_string_lossy());
        assert_eq!(result.unwrap_err(), "RENAME_TARGET_EXISTS");
        if dir {
            assert!(from.is_dir() && to.is_dir());
        } else {
            assert_eq!(std::fs::read(&from).unwrap(), b"from");
            assert_eq!(std::fs::read(&to).unwrap(), b"to");
        }
    }
}

#[test]
fn rename_preserves_requested_case_and_both_grant_checks() {
    let scratch = Scratch::new();
    let other = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("test.db")).unwrap();
    db.add_granted_root(&scratch.0.to_string_lossy()).unwrap();
    let from = scratch.0.join("note.txt");
    let to = scratch.0.join("Note.txt");
    let outside = other.0.join("outside.txt");
    std::fs::write(&from, b"source").unwrap();
    std::fs::write(&outside, b"other").unwrap();
    let rename = |src: &std::path::Path, dst: &std::path::Path| {
        super::rename_item_in(&db, &src.to_string_lossy(), &dst.to_string_lossy())
    };
    for result in [rename(&from, &outside), rename(&outside, &to)] {
        assert!(result.unwrap_err().starts_with("path is outside"));
    }
    assert_eq!(std::fs::read(&outside).unwrap(), b"other");
    rename(&from, &to).unwrap();
    assert!(std::fs::read_dir(&scratch.0)
        .unwrap()
        .flatten()
        .any(|e| e.file_name() == "Note.txt"));
    assert_eq!(std::fs::read(&to).unwrap(), b"source");
}

#[test]
fn markdown_export_atomic_write_preserves_original_permissions_and_symlinks() {
    use std::io::Write;

    let scratch = Scratch::new();
    // 1. Overwriting a regular file succeeds via the real export writer.
    let file = scratch.0.join("chat.md");
    std::fs::write(&file, "original").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    super::write_markdown_export_file(&file, "updated").unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "updated");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o644,
            "overwriting a shared doc must not narrow permissions to 0600"
        );
    }
    assert_eq!(std::fs::read_dir(&scratch.0).unwrap().count(), 1);

    let original = std::fs::metadata(&file).unwrap().permissions();
    let mut readonly = original.clone();
    readonly.set_readonly(true);
    std::fs::set_permissions(&file, readonly).unwrap();
    assert!(super::write_markdown_export_file(&file, "forbidden").is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "updated");
    std::fs::set_permissions(&file, original).unwrap();

    // 2. Mid-write failure (e.g. FileTooLarge / ENOSPC) keeps the existing regular file intact
    //    and removes the staging temp file.
    let err = crate::settings::atomic_write_document_with(&file, |staged| {
        staged.write_all(b"partial write")?;
        Err(std::io::Error::new(
            std::io::ErrorKind::FileTooLarge,
            "simulated disk full",
        ))
    })
    .unwrap_err();
    assert!(err.contains("simulated disk full"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "updated");
    assert_eq!(std::fs::read_dir(&scratch.0).unwrap().count(), 1);

    // 3. Rename failure against a directory leaves destination untouched and cleans staging.
    let dir_dest = scratch.0.join("dir.md");
    std::fs::create_dir(&dir_dest).unwrap();
    std::fs::write(dir_dest.join("keep"), "old").unwrap();
    assert!(super::write_markdown_export_file(&dir_dest, "new").is_err());
    assert_eq!(std::fs::read_to_string(dir_dest.join("keep")).unwrap(), "old");
    assert_eq!(std::fs::read_dir(&scratch.0).unwrap().count(), 2);

    // 4. Symlink destination writes through to the link target without replacing the symlink.
    #[cfg(unix)]
    {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let target = scratch.0.join("real-doc.md");
        let link = scratch.0.join("link-doc.md");
        std::fs::write(&target, "before").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
        symlink(&target, &link).unwrap();

        super::write_markdown_export_file(&link, "through-link").unwrap();
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "symlink must stay a symlink"
        );
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "through-link");
        let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644);
    }
}

#[tokio::test]
async fn markdown_export_invalidates_workspace_vcs_cache() {
    let scratch = Scratch::new();
    let repo = scratch.0.join("repo");
    let file = commit_clean_file(&repo, "chat.md");
    let cached = crate::git::workspace_vcs_metadata_cached;
    assert!(!cached(repo.clone()).await.unwrap().dirty);
    super::write_markdown_export_file(&file, "updated").unwrap();
    assert!(cached(repo).await.unwrap().dirty);
}

fn commit_clean_file(repo_dir: &Path, relative: &str) -> PathBuf {
    let repo = git2::Repository::init(repo_dir).unwrap();
    let tracked = repo_dir.join(relative);
    std::fs::create_dir_all(tracked.parent().unwrap()).unwrap();
    std::fs::write(&tracked, "clean\n").unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(Path::new(relative)).unwrap();
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
        .unwrap();
    tracked
}

#[tokio::test]
async fn write_file_invalidates_global_workspace_vcs_cache() {
    let scratch = Scratch::new();
    let repo_dir = scratch.0.join("repo");
    let tracked = commit_clean_file(&repo_dir, "tracked.txt");

    // Seed global VCS cache with clean state (15s TTL).
    let before = crate::git::workspace_vcs_metadata_cached(repo_dir.clone())
        .await
        .unwrap();
    assert!(!before.dirty);

    // Save through in-app `write_file_in`; cache must be invalidated immediately.
    let db = crate::db::Db::open_at(&scratch.0.join("test.db")).unwrap();
    db.add_granted_root(&repo_dir.to_string_lossy()).unwrap();
    super::write_file_in(
        &db,
        &tracked.to_string_lossy(),
        "edited\n",
        None,
        false,
        None,
    )
    .unwrap();

    let after = crate::git::workspace_vcs_metadata_cached(repo_dir)
        .await
        .unwrap();
    assert!(
        after.dirty,
        "in-app file write must immediately invalidate cached clean VCS state"
    );
}

#[tokio::test]
async fn write_in_nested_repository_invalidates_parent_and_sibling_queries() {
    use crate::git::{workspace_vcs_metadata, workspace_vcs_metadata_cached};

    // A nested repo may cover files still tracked by the parent. Even an
    // empty nested repo can introduce a new untracked directory on save.
    for tracked in [true, false] {
        let scratch = Scratch::new();
        let root = scratch.0.join("repo");
        let sub = root.join("sub");
        let file = if tracked {
            commit_clean_file(&root, "sub/tracked.txt")
        } else {
            git2::Repository::init(&root).unwrap();
            sub.join("new.txt")
        };
        git2::Repository::init(&sub).unwrap();
        let sibling = root.join("sibling");
        std::fs::create_dir(&sibling).unwrap();
        let db = crate::db::Db::open_at(&scratch.0.join("test.db")).unwrap();
        db.add_granted_root(&root.to_string_lossy()).unwrap();

        for path in [&root, &sibling] {
            let before = workspace_vcs_metadata_cached(path.clone()).await.unwrap();
            assert!(!before.dirty);
        }
        super::write_file_in(&db, &file.to_string_lossy(), "edited\n", None, false, None).unwrap();
        let actual = workspace_vcs_metadata(&root).unwrap();
        assert!(actual.dirty);
        for path in [root, sibling] {
            let cached = workspace_vcs_metadata_cached(path).await.unwrap();
            assert_eq!(cached, actual, "parent tracked file: {tracked}");
        }
    }
}

#[tokio::test]
async fn write_during_missing_head_invalidates_parent_after_recovery() {
    use crate::git::{workspace_vcs_metadata, workspace_vcs_metadata_cached};

    let scratch = Scratch::new();
    let root = scratch.0.join("repo");
    let file = commit_clean_file(&root, "sub/tracked.txt");
    let db = crate::db::Db::open_at(&scratch.0.join("test.db")).unwrap();
    db.add_granted_root(&root.to_string_lossy()).unwrap();
    let before = workspace_vcs_metadata_cached(root.clone()).await.unwrap();
    assert!(!before.dirty);

    // Restore exactly the same HEAD so only the save can invalidate the cache.
    let head = root.join(".git/HEAD");
    let saved = root.join(".git/saved-head");
    std::fs::rename(&head, &saved).unwrap();
    super::write_file_in(&db, &file.to_string_lossy(), "edited\n", None, false, None).unwrap();
    std::fs::rename(&saved, &head).unwrap();

    let actual = workspace_vcs_metadata(&root).unwrap();
    assert!(actual.dirty);
    assert_eq!(workspace_vcs_metadata_cached(root).await.unwrap(), actual);
}
