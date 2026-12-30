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
        ..Default::default()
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
        ..Default::default()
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

#[test]
fn discard_and_diff_treat_route_filenames_as_literal() {
    let scratch = Scratch::new();
    let path = scratch.0.to_str().unwrap();
    let repo = Repository::init(path).unwrap();
    for file in ["[id].tsx", "i.tsx"] {
        commit_file(&repo, file, "base");
        std::fs::write(scratch.0.join(file), format!("edited {file}")).unwrap();
    }
    let diff = super::super::git_diff_blocking(path, "[id].tsx", false).unwrap();
    assert!(diff.contains("edited [id].tsx"));
    assert!(!diff.contains("edited i.tsx"));
    git_discard_blocking(path, &["[id].tsx".into()]).unwrap();
    assert_eq!(
        std::fs::read_to_string(scratch.0.join("[id].tsx")).unwrap(),
        "base"
    );
    assert_eq!(
        std::fs::read_to_string(scratch.0.join("i.tsx")).unwrap(),
        "edited i.tsx"
    );
}

#[test]
fn discard_never_recurses_into_directories_or_nested_repositories() {
    let scratch = Scratch::new();
    let path = scratch.0.to_str().unwrap();
    let repo = Repository::init(path).unwrap();
    commit_file(&repo, "tracked", "base");
    std::fs::remove_file(scratch.0.join("tracked")).unwrap();
    for dir in ["embedded", "tracked"] {
        let child = scratch.0.join(dir);
        Repository::init(&child).unwrap();
        std::fs::write(child.join("notes"), "private").unwrap();
        for file in [dir.to_owned(), format!("{dir}/"), format!("{dir}/notes")] {
            assert_eq!(
                git_discard_blocking(path, &[file]).unwrap_err(),
                "GIT_DISCARD_UNSAFE"
            );
            assert!(child.join(".git").is_dir());
            assert_eq!(
                std::fs::read_to_string(child.join("notes")).unwrap(),
                "private"
            );
        }
    }
}

fn init_selected(scratch: &Scratch) -> Repository {
    let repo = Repository::init(&scratch.0).unwrap();
    repo.config().unwrap().set_str("user.name", "test").unwrap();
    repo.config()
        .unwrap()
        .set_str("user.email", "test@example.com")
        .unwrap();
    repo
}

#[test]
fn failed_selection_never_loses_the_only_staged_copy() {
    let scratch = Scratch::new();
    let repo = init_selected(&scratch);
    let path = scratch.0.to_str().unwrap();
    fs::write(scratch.0.join("A"), "only copy").unwrap();
    fs::write(scratch.0.join("B"), "new").unwrap();
    git_stage_blocking(path, &["A".into()]).unwrap();
    let original = fs::read(repo.path().join("index")).unwrap();
    fs::remove_file(scratch.0.join("A")).unwrap();
    for (include_a, deletions) in [(true, vec![]), (true, vec!["A".into()]), (false, vec![])] {
        let mut plan = GitCommitExpectation {
            branch: head_branch_label(&repo),
            files: vec!["B".into()],
            to_stage: vec!["B".into()],
            deletions: Some(deletions),
            ..Default::default()
        };
        if include_a {
            plan.files.push("A".into());
            plan.to_stage.push("A".into());
        } else {
            plan.to_unstage.push("A".into());
        }
        assert_eq!(
            git_commit_blocking(path, "selected", Some(&plan)).unwrap_err(),
            "GIT_COMMIT_CHANGED"
        );
        assert_eq!(fs::read(repo.path().join("index")).unwrap(), original);
        assert!(!repo.path().join("index.lock").exists());
        assert!(repo.head().is_err());
    }
}

#[test]
fn selected_commit_preserves_index_on_lock_and_ref_failures_and_supports_cached_removal() {
    let scratch = Scratch::new();
    let repo = init_selected(&scratch);
    let path = scratch.0.to_str().unwrap();
    commit_file(&repo, "README.md", "keep");
    let mut index = repo.index().unwrap();
    index.remove_path(Path::new("README.md")).unwrap();
    index.write().unwrap();
    let original = fs::read(repo.path().join("index")).unwrap();
    // The user reviewed an edit, not a deletion. Even if staging changed
    // after IPC preflight, path equality alone must not authorize git rm.
    let stale = GitCommitExpectation {
        branch: head_branch_label(&repo),
        files: vec!["README.md".into()],
        deletions: Some(vec![]),
        ..Default::default()
    };
    assert_eq!(
        git_commit_blocking(path, "stale", Some(&stale)).unwrap_err(),
        "GIT_COMMIT_CHANGED"
    );
    assert_eq!(fs::read(repo.path().join("index")).unwrap(), original);
    fs::write(scratch.0.join("B"), "new").unwrap();
    let plan: GitCommitExpectation = serde_json::from_value(serde_json::json!({
        "branch": head_branch_label(&repo), "files": ["B"], "toStage": ["B"], "toUnstage": ["README.md"]
    })).unwrap();
    let commit = || git_commit_blocking(path, "selected", Some(&plan));
    let lock = repo.path().join("index.lock");
    fs::write(&lock, "external").unwrap();
    assert_eq!(commit().unwrap_err(), "GIT_WRITE_BUSY");
    assert_eq!(fs::read_to_string(&lock).unwrap(), "external");
    fs::remove_file(&lock).unwrap();
    let ref_lock = repo
        .path()
        .join(format!("{}.lock", repo.head().unwrap().name().unwrap()));
    fs::write(&ref_lock, "external").unwrap();
    assert!(commit().is_err());
    assert_eq!(fs::read(repo.path().join("index")).unwrap(), original);
    assert!(!lock.exists());
    fs::remove_file(ref_lock).unwrap();

    commit().unwrap();
    let fresh = Repository::open(path).unwrap();
    let head = fresh.head().unwrap().peel_to_tree().unwrap();
    assert!(head.get_name("B").is_some());
    assert!(head.get_name("README.md").is_some());
    assert_eq!(head.id(), fresh.index().unwrap().write_tree().unwrap());
    assert_eq!(
        fs::read_to_string(scratch.0.join("README.md")).unwrap(),
        "keep"
    );
    assert!(!lock.exists());
}

#[test]
fn selected_commit_handles_absent_index_and_explicit_deletions() {
    let scratch = Scratch::new();
    let repo = init_selected(&scratch);
    let path = scratch.0.to_str().unwrap();
    let mut plan = GitCommitExpectation {
        branch: head_branch_label(&repo),
        files: vec!["A".into()],
        to_stage: vec!["A".into()],
        ..Default::default()
    };
    fs::write(scratch.0.join("A"), "blob").unwrap();
    git_commit_blocking(path, "first", Some(&plan)).unwrap();
    fs::remove_file(scratch.0.join("A")).unwrap();
    assert_eq!(
        git_commit_blocking(path, "second", Some(&plan)).unwrap_err(),
        "GIT_COMMIT_CHANGED"
    );
    plan.deletions = Some(vec!["A".into()]);
    git_commit_blocking(path, "second", Some(&plan)).unwrap();
    let fresh = Repository::open(path).unwrap();
    assert!(fresh.index().unwrap().is_empty());
    assert!(fresh.head().unwrap().peel_to_tree().unwrap().is_empty());
}
