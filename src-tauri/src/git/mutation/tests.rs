use super::super::tests::{commit_file, Scratch};
use super::*;
use git2::Repository;

#[test]
fn a_non_utf8_path_cannot_match_a_lossy_display_name() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    let mut builder = repo.treebuilder(None).unwrap();
    builder
        .insert(&b"bad-\xff"[..], repo.blob(b"data").unwrap(), 0o100644)
        .unwrap();
    let tree = repo.find_tree(builder.write().unwrap()).unwrap();
    let expected = GitCommitExpectation {
        branch: head_branch_label(&repo),
        files: vec!["bad-\u{fffd}".into()],
    };
    assert_eq!(
        verify_commit(&repo, None, &tree, &expected).unwrap_err(),
        "GIT_COMMIT_CHANGED"
    );
}

#[test]
fn commit_requires_the_reviewed_branch_and_exact_staged_paths() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    let path = scratch.0.to_str().unwrap();
    repo.config().unwrap().set_str("user.name", "test").unwrap();
    repo.config()
        .unwrap()
        .set_str("user.email", "test@example.com")
        .unwrap();
    let mut expected = GitCommitExpectation {
        branch: head_branch_label(&repo),
        files: vec![],
    };
    let commit = |selection: &GitCommitExpectation| {
        git_commit_blocking(path, "selected only", Some(selection))
    };
    assert_eq!(commit(&expected).unwrap_err(), "GIT_COMMIT_CHANGED");
    std::fs::write(scratch.0.join("a.txt"), "first").unwrap();
    expected.files.push("a.txt".into());
    git_stage_blocking(path, &expected.files).unwrap();
    let first = commit(&expected).unwrap();

    // A deletion was staged by another writer after the panel's last check.
    std::fs::remove_file(scratch.0.join("a.txt")).unwrap();
    std::fs::write(scratch.0.join("b.txt"), "second").unwrap();
    git_stage_blocking(path, &["a.txt".into(), "b.txt".into()]).unwrap();
    expected.files = vec!["b.txt".into()];
    assert_eq!(commit(&expected).unwrap_err(), "GIT_COMMIT_CHANGED");
    expected.files.push("a.txt".into());
    let original = expected.branch.clone();
    expected.branch.push_str("-other");
    assert_eq!(commit(&expected).unwrap_err(), "GIT_COMMIT_CHANGED");
    assert_eq!(repo.head().unwrap().target().unwrap().to_string(), first);

    expected.branch = original;
    commit(&expected).unwrap();
    let tree = repo.head().unwrap().peel_to_tree().unwrap();
    assert!(tree.get_name("a.txt").is_none());
    assert!(tree.get_name("b.txt").is_some());
    // No remaining change for the paths the user selected.
    assert_eq!(commit(&expected).unwrap_err(), "GIT_COMMIT_CHANGED");
}

/// Index writes used to queue on the IPC main thread. Off it, two clicks
/// in the changes panel (stage while an unstage is in flight) overlap,
/// and libgit2 fails the loser with "the index is locked". Both must land.
#[test]
fn overlapping_index_writes_on_one_repo_both_land() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    {
        // A larger index widens the read-modify-write window.
        let mut index = repo.index().unwrap();
        for i in 0..2000 {
            let relative = format!("f{i}.txt");
            std::fs::write(scratch.0.join(&relative), format!("{i}\n")).unwrap();
            index.add_path(Path::new(&relative)).unwrap();
        }
        index.write().unwrap();
    }
    commit_file(&repo, "a.txt", "base\n");
    commit_file(&repo, "b.txt", "base\n");
    let path = scratch.0.to_string_lossy().into_owned();

    for round in 0..10 {
        std::fs::write(scratch.0.join("a.txt"), format!("a{round}\n")).unwrap();
        std::fs::write(scratch.0.join("b.txt"), format!("b{round}\n")).unwrap();
        let start = std::sync::Arc::new(std::sync::Barrier::new(2));
        let stage = |file: &'static str| {
            let path = path.clone();
            let start = std::sync::Arc::clone(&start);
            std::thread::spawn(move || {
                start.wait();
                git_stage_blocking(&path, &[file.to_string()])
            })
        };
        let (a, b) = (stage("a.txt"), stage("b.txt"));
        a.join().unwrap().expect("staging a.txt");
        b.join().unwrap().expect("staging b.txt");

        let index = Repository::open(&scratch.0).unwrap().index().unwrap();
        let head = repo.head().unwrap().peel_to_tree().unwrap();
        for file in ["a.txt", "b.txt"] {
            assert_ne!(
                index.get_path(Path::new(file), 0).unwrap().id,
                head.get_path(Path::new(file)).unwrap().id(),
                "{file} staged in round {round}"
            );
        }
        git_unstage_blocking(&path, &["a.txt".to_string(), "b.txt".to_string()]).unwrap();
    }
}

#[test]
fn discard_restores_worktree_from_index_preserving_staged_hunks() {
    for (autocrlf, expected) in [(false, "staged\n"), (true, "staged\r\n")] {
        let scratch = Scratch::new();
        let repo = Repository::init(&scratch.0).unwrap();
        repo.config()
            .unwrap()
            .set_bool("core.autocrlf", autocrlf)
            .unwrap();
        repo.config().unwrap().set_str("core.eol", "lf").unwrap();
        commit_file(&repo, "a.txt", "base\n");
        std::fs::write(scratch.0.join("a.txt"), "staged\n").unwrap();
        {
            let mut index = repo.index().unwrap();
            index.add_path(Path::new("a.txt")).unwrap();
            index.write().unwrap();
        }
        let staged_blob = repo
            .index()
            .unwrap()
            .get_path(Path::new("a.txt"), 0)
            .unwrap()
            .id;
        std::fs::write(scratch.0.join("a.txt"), "unstaged\n").unwrap();

        git_discard_blocking(scratch.0.to_str().unwrap(), &["a.txt".to_string()]).unwrap();

        assert_eq!(
            std::fs::read_to_string(scratch.0.join("a.txt")).unwrap(),
            expected
        );
        assert_eq!(
            repo.index()
                .unwrap()
                .get_path(Path::new("a.txt"), 0)
                .unwrap()
                .id,
            staged_blob
        );
        assert_eq!(repo.find_blob(staged_blob).unwrap().content(), b"staged\n");
    }
}

#[test]
fn discard_restores_unstaged_deletion() {
    for (autocrlf, expected) in [(false, "keep\n"), (true, "keep\r\n")] {
        let scratch = Scratch::new();
        let repo = Repository::init(&scratch.0).unwrap();
        repo.config()
            .unwrap()
            .set_bool("core.autocrlf", autocrlf)
            .unwrap();
        repo.config().unwrap().set_str("core.eol", "lf").unwrap();
        commit_file(&repo, "a.txt", "keep\n");
        let staged_tree = repo.index().unwrap().write_tree().unwrap();
        std::fs::remove_file(scratch.0.join("a.txt")).unwrap();

        git_discard_blocking(scratch.0.to_str().unwrap(), &["a.txt".to_string()]).unwrap();

        assert_eq!(
            std::fs::read_to_string(scratch.0.join("a.txt")).unwrap(),
            expected
        );
        assert_eq!(repo.index().unwrap().write_tree().unwrap(), staged_tree);
    }
}

#[test]
fn discard_keeps_staged_new_file_content() {
    for (autocrlf, expected) in [(false, "fresh\n"), (true, "fresh\r\n")] {
        let scratch = Scratch::new();
        let repo = Repository::init(&scratch.0).unwrap();
        repo.config()
            .unwrap()
            .set_bool("core.autocrlf", autocrlf)
            .unwrap();
        repo.config().unwrap().set_str("core.eol", "lf").unwrap();
        commit_file(&repo, "base.txt", "base\n");
        std::fs::write(scratch.0.join("new.txt"), "fresh\n").unwrap();
        {
            let mut index = repo.index().unwrap();
            index.add_path(Path::new("new.txt")).unwrap();
            index.write().unwrap();
        }
        let staged_tree = repo.index().unwrap().write_tree().unwrap();

        git_discard_blocking(scratch.0.to_str().unwrap(), &["new.txt".to_string()]).unwrap();

        assert_eq!(
            std::fs::read_to_string(scratch.0.join("new.txt")).unwrap(),
            expected
        );
        assert_eq!(repo.index().unwrap().write_tree().unwrap(), staged_tree);
    }
}

#[test]
fn discard_removes_untracked_file() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    commit_file(&repo, "a.txt", "a\n");
    std::fs::create_dir_all(scratch.0.join("sub")).unwrap();
    std::fs::write(scratch.0.join("sub/new.txt"), "x\n").unwrap();

    git_discard_blocking(scratch.0.to_str().unwrap(), &["sub/new.txt".to_string()]).unwrap();

    assert!(!scratch.0.join("sub/new.txt").exists());
    assert_eq!(
        std::fs::read_to_string(scratch.0.join("a.txt")).unwrap(),
        "a\n"
    );
}

#[test]
fn write_gate_serializes_path_aliases_without_blocking_other_worktrees() {
    let scratch = Scratch::new();
    let root = scratch.0.join("repo");
    let alias = root.join("nested").join("..");
    let other = scratch.0.join("other");
    std::fs::create_dir_all(root.join("nested")).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let gate = repo_write_gate(root.to_str().unwrap());
    let _lock = gate.lock();
    let same = repo_write_gate(alias.to_str().unwrap());
    let independent = repo_write_gate(other.to_str().unwrap());
    assert!(same.try_lock().is_none());
    assert!(independent.try_lock().is_some());
}
