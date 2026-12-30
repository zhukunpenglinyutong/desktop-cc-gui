use super::super::git_status_blocking;
use super::super::tests::{commit_file, Scratch};
use super::*;

#[test]
fn workspace_owners_resolve_github_origin_from_repo_subdirs() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    repo.remote("origin", "git@github.com:owner/repo.git")
        .unwrap();
    let subdir = scratch.0.join("src");
    std::fs::create_dir_all(&subdir).unwrap();
    let path = subdir.to_string_lossy().into_owned();

    let owners = workspace_owners_blocking(vec![path.clone()]);

    assert_eq!(
        owners,
        vec![WorkspaceOwner {
            path,
            login: "owner".to_string()
        }]
    );
}

#[test]
fn workspace_owners_skip_non_github_and_non_repo_paths() {
    let scratch = Scratch::new();
    let gitlab = scratch.0.join("gitlab");
    let plain = scratch.0.join("plain");
    std::fs::create_dir_all(&gitlab).unwrap();
    std::fs::create_dir_all(&plain).unwrap();
    let repo = Repository::init(&gitlab).unwrap();
    repo.remote("origin", "https://gitlab.com/owner/repo.git")
        .unwrap();
    let no_origin = scratch.0.join("no-origin");
    Repository::init(&no_origin).unwrap();

    // No origin, non-GitHub origin, and a plain directory all stay
    // unlabeled — the sidebar keeps its folder icon for each.
    let owners = workspace_owners_blocking(vec![
        no_origin.to_string_lossy().into_owned(),
        gitlab.to_string_lossy().into_owned(),
        plain.to_string_lossy().into_owned(),
    ]);

    assert!(owners.is_empty());
}

#[test]
fn init_turns_a_plain_directory_into_a_repository() {
    let scratch = Scratch::new();
    std::fs::write(scratch.0.join("a.txt"), "a\n").unwrap();
    let path = scratch.0.to_string_lossy().into_owned();
    assert_eq!(git_status_blocking(&path).unwrap_err(), "NOT_A_REPO");

    init_repository(&path).unwrap();

    let status = git_status_blocking(&path).unwrap();
    let untracked: Vec<_> = status.untracked.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(untracked, vec!["a.txt"]);
}

#[test]
fn status_names_the_unborn_branch_of_a_fresh_repository() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    // Whatever init.defaultBranch the machine has, the label must be
    // that branch rather than the bare "HEAD" an unborn head reads as.
    let expected = repo
        .find_reference("HEAD")
        .unwrap()
        .symbolic_target()
        .and_then(|target| target.strip_prefix("refs/heads/"))
        .unwrap()
        .to_string();

    let status = git_status_blocking(scratch.0.to_str().unwrap()).unwrap();

    assert_eq!(status.branch, expected);
    assert_ne!(status.branch, "HEAD");
}

#[test]
fn init_inside_an_existing_repository_leaves_it_alone() {
    let scratch = Scratch::new();
    Repository::init(&scratch.0).unwrap();
    let nested = scratch.0.join("sub");
    std::fs::create_dir_all(&nested).unwrap();

    init_repository(nested.to_str().unwrap()).unwrap();

    // A stale NOT_A_REPO must not nest a second repository that would
    // hide the outer one's changes under `sub/`.
    assert!(!nested.join(".git").exists());
}

#[test]
fn init_never_creates_a_missing_directory() {
    let scratch = Scratch::new();
    let missing = scratch.0.join("gone");

    assert!(init_repository(missing.to_str().unwrap()).is_err());
    assert!(!missing.exists());
}

#[test]
fn open_repo_error_mapping_keeps_real_causes() {
    assert_eq!(
        map_open_repo_error(git2::Error::new(
            git2::ErrorCode::NotFound,
            git2::ErrorClass::Repository,
            "could not find repository"
        )),
        "NOT_A_REPO"
    );
    // libgit2 的属主校验失败：GIT_EOWNER + GIT_ERROR_CONFIG（repository.c
    // validate_ownership）。按错误码判定，不依赖提示语措辞。
    assert_eq!(
        map_open_repo_error(git2::Error::new(
            git2::ErrorCode::Owner,
            git2::ErrorClass::Config,
            "repository path 'C:/x' is owned by someone else"
        )),
        "GIT_UNSAFE_REPO:repository path 'C:/x' is owned by someone else"
    );
    // 错误码丢失时（例如经过别的包装）仍按 libgit2 的提示语兜底。
    assert!(map_open_repo_error(git2::Error::new(
        git2::ErrorCode::GenericError,
        git2::ErrorClass::Os,
        "repository path 'C:/x' is not owned by current user"
    ))
    .starts_with("GIT_UNSAFE_REPO:"));
    assert!(map_open_repo_error(git2::Error::new(
        git2::ErrorCode::GenericError,
        git2::ErrorClass::Os,
        "path too long"
    ))
    .starts_with("GIT_OPEN_FAILED:"));
}

#[test]
fn open_repo_non_repo_is_not_a_repo() {
    let scratch = Scratch::new();
    match open_repo(scratch.0.to_str().unwrap()) {
        Err(error) => assert_eq!(error, "NOT_A_REPO"),
        Ok(_) => panic!("plain directory should not open as a repository"),
    }
}

/// 中文/空格路径不应被误判为「不是仓库」。
#[test]
fn open_repo_supports_unicode_paths() {
    let scratch = Scratch::new();
    let path = scratch.0.join("中文 目录");
    let repo = Repository::init(&path).unwrap();
    commit_file(&repo, "a.txt", "a\n");
    let opened = open_repo(path.to_str().unwrap()).expect("unicode path opens");
    assert!(opened.workdir().is_some());
}

#[test]
fn workspace_vcs_metadata_detects_clean_staged_unstaged_untracked_and_ignored() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();

    // Unborn empty repository is clean.
    let unborn = workspace_vcs_metadata(&scratch.0).unwrap();
    assert_eq!(unborn.git_branch, None);
    assert_eq!(unborn.git_head, None);
    assert!(!unborn.dirty);

    // Unborn repository with an untracked file is dirty.
    std::fs::write(scratch.0.join("a.txt"), "hello\n").unwrap();
    assert!(workspace_vcs_metadata(&scratch.0).unwrap().dirty);

    // Commit baseline + .gitignore -> clean.
    commit_file(&repo, ".gitignore", "ignored/\n*.log\n");
    commit_file(&repo, "a.txt", "hello\n");
    let clean = workspace_vcs_metadata(&scratch.0).unwrap();
    assert!(clean.git_branch.is_some());
    assert!(clean.git_head.is_some());
    assert!(!clean.dirty);

    // Ignored files, ignored directories, unignored directories containing only
    // ignored files (e.g. `logs/a.log` matching `*.log`), and empty directories
    // must all stay clean even without `recurse_untracked_dirs`.
    std::fs::write(scratch.0.join("debug.log"), "noise\n").unwrap();
    std::fs::create_dir_all(scratch.0.join("ignored/nested")).unwrap();
    std::fs::write(scratch.0.join("ignored/nested/big.bin"), "x").unwrap();
    std::fs::create_dir_all(scratch.0.join("logs/sub")).unwrap();
    std::fs::write(scratch.0.join("logs/sub/app.log"), "ignored-by-glob\n").unwrap();
    std::fs::create_dir_all(scratch.0.join("empty_dir")).unwrap();
    assert!(!workspace_vcs_metadata(&scratch.0).unwrap().dirty);

    // Nested untracked file inside an untracked directory marks dirty without
    // requiring `recurse_untracked_dirs`.
    std::fs::create_dir_all(scratch.0.join("new_dir/deep")).unwrap();
    std::fs::write(scratch.0.join("new_dir/deep/file.txt"), "new\n").unwrap();
    assert!(workspace_vcs_metadata(&scratch.0).unwrap().dirty);
    std::fs::remove_dir_all(scratch.0.join("new_dir")).unwrap();
    assert!(!workspace_vcs_metadata(&scratch.0).unwrap().dirty);

    // Unstaged modification -> dirty.
    std::fs::write(scratch.0.join("a.txt"), "modified\n").unwrap();
    assert!(workspace_vcs_metadata(&scratch.0).unwrap().dirty);

    // Staged modification (Stage 1 shortcut) -> dirty.
    let mut index = repo.index().unwrap();
    index.add_path(Path::new("a.txt")).unwrap();
    index.write().unwrap();
    assert!(workspace_vcs_metadata(&scratch.0).unwrap().dirty);

    // Commit the staged change -> clean again.
    commit_file(&repo, "a.txt", "modified\n");
    assert!(!workspace_vcs_metadata(&scratch.0).unwrap().dirty);

    // Unstaged deletion -> dirty.
    std::fs::remove_file(scratch.0.join("a.txt")).unwrap();
    assert!(workspace_vcs_metadata(&scratch.0).unwrap().dirty);
}

#[test]
fn workspace_vcs_metadata_ignores_sparse_skip_worktree_and_omits_detached_branch() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    commit_file(&repo, "kept.txt", "kept\n");
    commit_file(&repo, "sparse.txt", "sparse\n");

    // Simulate sparse checkout: delete file on disk and set SKIP_WORKTREE bit.
    std::fs::remove_file(scratch.0.join("sparse.txt")).unwrap();
    let mut index = repo.index().unwrap();
    let mut entry = index.get_path(Path::new("sparse.txt"), 0).unwrap();
    entry.flags_extended |= crate::git::INDEX_ENTRY_SKIP_WORKTREE;
    index.add(&entry).unwrap();
    index.write().unwrap();

    let meta = workspace_vcs_metadata(&scratch.0).unwrap();
    assert!(
        !meta.dirty,
        "sparse-checkout SKIP_WORKTREE entries must not report dirty"
    );

    // Detached HEAD must keep git_head but omit git_branch.
    let head_oid = repo.head().unwrap().target().unwrap();
    repo.set_head_detached(head_oid).unwrap();
    let detached = workspace_vcs_metadata(&scratch.0).unwrap();
    assert_eq!(detached.git_branch, None);
    assert_eq!(detached.git_head.as_deref(), Some(head_oid.to_string().as_str()));
}

#[test]
fn workspace_vcs_metadata_bare_repository_reports_conservative_dirty() {
    let scratch = Scratch::new();
    let bare_dir = scratch.0.join("bare.git");
    let bare = Repository::init_bare(&bare_dir).unwrap();

    // Unborn bare repository: no working tree to verify as clean, so keep
    // the conservative `dirty = true` contract.
    let empty_meta = workspace_vcs_metadata(&bare_dir).unwrap();
    assert_eq!(empty_meta.git_branch, None);
    assert_eq!(empty_meta.git_head, None);
    assert!(empty_meta.dirty);

    // Populate a commit on the bare repo's default branch and verify branch/HEAD
    // are still reported while `dirty` stays conservatively `true`.
    let tree_oid = bare.treebuilder(None).unwrap().write().unwrap();
    let tree = bare.find_tree(tree_oid).unwrap();
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    let commit_oid = bare
        .commit(Some("HEAD"), &sig, &sig, "init bare", &tree, &[])
        .unwrap();

    let populated = workspace_vcs_metadata(&bare_dir).unwrap();
    assert!(populated.git_branch.is_some());
    assert_eq!(
        populated.git_head.as_deref(),
        Some(commit_oid.to_string().as_str())
    );
    assert!(populated.dirty);
}
