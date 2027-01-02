use super::*;

use super::super::{create::add_checkout, discovery::same_path};

#[tokio::test]
async fn missing_branch_or_base_never_falls_back_to_parent_head() {
    let scratch = Scratch::new();
    let root = scratch.join("repo");
    let repo = init_repo(&root);
    let target = scratch.join("wt");
    for (existing, base, kind) in [
        (false, None, "invalid_args"),
        (false, Some("release/missing"), "base_not_found"),
        (true, None, "branch_not_found"),
    ] {
        let mut args = create_args(&root, "fix/missing", &target);
        args.existing_branch = existing;
        args.base_ref = base.map(str::to_owned);
        let error = run_create(None, None, "missing", &args, &cancel_handle())
            .await
            .unwrap_err();
        assert_eq!(error.kind, kind);
        assert!(!target.exists());
        assert!(repo
            .find_branch(&args.branch, git2::BranchType::Local)
            .is_err());
    }
}

#[tokio::test]
async fn create_list_merged_remove_round_trip() {
    let scratch = Scratch::new();
    let repo_dir = scratch.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_repo(&repo_dir);

    let target = scratch.join("wt-feat");
    let args = create_args(&repo_dir, "feat-x", &target);
    run_create(None, None, "t1", &args, &cancel_handle())
        .await
        .unwrap();
    assert!(target.join("init.txt").is_file());

    let list = list_worktrees_cli(&repo_dir).await.unwrap();
    assert_eq!(list.len(), 2);
    let wt = list
        .iter()
        .find(|w| w.branch.as_deref() == Some("feat-x"))
        .unwrap();
    assert!(same_path(&wt.path, &target.to_string_lossy()));

    // Same tip as the base → merged (equality OR strict descendant,
    // matching git_branch_merged's semantics).
    let merged = git_branch_merged(
        repo_dir.to_string_lossy().into_owned(),
        "feat-x".to_string(),
        "master".to_string(),
    )
    .await
    .unwrap();
    assert!(merged);

    let result = remove_worktree(
        None,
        repo_dir.to_string_lossy().into_owned(),
        target.to_string_lossy().into_owned(),
        Some("feat-x".to_string()),
        true,
        None,
        false,
        false,
    )
    .await
    .unwrap();
    assert!(!result.orphan_directory);
    assert!(result.branch_deleted);
    assert!(!target.exists());
    let repo = crate::git::open_repo(&repo_dir.to_string_lossy()).unwrap();
    assert!(repo.find_branch("feat-x", git2::BranchType::Local).is_err());
}

#[tokio::test]
async fn sparse_checkout_excluding_everything_fails_instead_of_empty_worktree() {
    let scratch = Scratch::new();
    let repo_dir = scratch.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let repo = init_repo(&repo_dir);

    // Sparse rules that match no path: `worktree add` writes no files at
    // all, so the new directory would be an empty workspace.
    repo.config()
        .unwrap()
        .set_bool("core.sparseCheckout", true)
        .unwrap();
    std::fs::write(
        repo.path().join("info/sparse-checkout"),
        "/definitely-not-a-path\n",
    )
    .unwrap();

    let target = scratch.join("wt-empty");
    let args = create_args(&repo_dir, "feat-empty", &target);
    let error = run_create(None, None, "t-empty", &args, &cancel_handle())
        .await
        .expect_err("empty checkout must fail creation");
    assert_eq!(error.kind, "sparse_checkout_empty");
    assert!(!target.exists(), "partial add cleaned up");
}

#[tokio::test]
async fn create_reports_a_plain_directory_as_not_a_repo() {
    let scratch = Scratch::new();
    let plain = scratch.join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let args = create_args(&plain, "feat", &scratch.join("wt"));
    let err = run_create(None, None, "t-plain", &args, &cancel_handle())
        .await
        .unwrap_err();
    assert_eq!(err.kind, "not_a_repo");
}

/// 仓库存在但打不开（属主校验等）不能报成「不是 Git 仓库」，原因要带给界面。
#[test]
fn open_failure_keeps_the_cause_of_a_repository_that_will_not_open() {
    assert_eq!(
        open_failure("/r", "NOT_A_REPO".to_string()).kind,
        "not_a_repo"
    );
    let cause = "GIT_UNSAFE_REPO:repository path '/r' is not owned by current user";
    let unsafe_repo = open_failure("/r", cause.to_string());
    assert_eq!(unsafe_repo.kind, "repo_open_failed");
    assert_eq!(unsafe_repo.message, cause);
}

#[tokio::test]
async fn pr_flow_fetches_pull_ref_and_checks_it_out() {
    let scratch = Scratch::new();
    let origin_dir = scratch.join("origin");
    std::fs::create_dir_all(&origin_dir).unwrap();
    let origin = init_repo(&origin_dir);
    let pr_tip = commit_file(&origin, &origin_dir, "pr.txt", "from pr\n");
    origin
        .reference("refs/pull/7/head", pr_tip, true, "pr ref")
        .unwrap();

    let clone_dir = scratch.join("clone");
    git2::Repository::clone(origin_dir.to_str().unwrap(), &clone_dir).unwrap();

    let target = scratch.join("wt-pr7");
    let mut args = create_args(&clone_dir, "pr-7", &target);
    args.pr_number = Some(7);
    args.base_ref = None;
    run_create(None, None, "t2", &args, &cancel_handle())
        .await
        .unwrap();
    // The checkout carries the PR-only file, not just the clone's base.
    assert!(target.join("pr.txt").is_file());

    // Unknown PR number → pr_not_found, nothing left behind.
    let mut missing = create_args(&clone_dir, "pr-404", &scratch.join("wt-404"));
    missing.pr_number = Some(404);
    missing.base_ref = None;
    let err = run_create(None, None, "t3", &missing, &cancel_handle())
        .await
        .unwrap_err();
    assert_eq!(err.kind, "pr_not_found");
    assert!(!scratch.join("wt-404").exists());
}

#[tokio::test]
async fn conflicts_and_occupancy_are_reported_before_any_mutation() {
    let scratch = Scratch::new();
    let repo_dir = scratch.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let repo = init_repo(&repo_dir);
    repo.branch(
        "taken",
        &repo.head().unwrap().peel_to_commit().unwrap(),
        false,
    )
    .unwrap();

    // Existing branch without existing_branch → branch_exists.
    let args = create_args(&repo_dir, "taken", &scratch.join("wt-a"));
    let err = run_create(None, None, "t4", &args, &cancel_handle())
        .await
        .unwrap_err();
    assert_eq!(err.kind, "branch_exists");

    // Occupied branch in existing-branch flow → branch_checked_out.
    let occupied_target = scratch.join("wt-taken");
    let mut occupy = create_args(&repo_dir, "taken", &occupied_target);
    occupy.existing_branch = true;
    occupy.base_ref = None;
    run_create(None, None, "t5", &occupy, &cancel_handle())
        .await
        .unwrap();
    let second = scratch.join("wt-taken-2");
    let mut dup = create_args(&repo_dir, "taken", &second);
    dup.existing_branch = true;
    dup.base_ref = None;
    let err = run_create(None, None, "t6", &dup, &cancel_handle())
        .await
        .unwrap_err();
    assert_eq!(err.kind, "branch_checked_out");
    assert!(!second.exists());

    // A leftover directory that is not our worktree → dir_exists.
    let stale = scratch.join("wt-stale");
    std::fs::create_dir_all(&stale).unwrap();
    let args = create_args(&repo_dir, "fresh-branch", &stale);
    let err = run_create(None, None, "t7", &args, &cancel_handle())
        .await
        .unwrap_err();
    assert_eq!(err.kind, "dir_exists");
    assert!(stale.exists(), "the user's directory is left untouched");
}

#[tokio::test]
async fn cancel_before_start_aborts_cleanly() {
    let scratch = Scratch::new();
    let repo_dir = scratch.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_repo(&repo_dir);

    let cancel = cancel_handle();
    cancel.cancelled.store(true, Ordering::SeqCst);
    cancel.notify.notify_waiters();
    let args = create_args(&repo_dir, "never", &scratch.join("wt-never"));
    let err = run_create(None, None, "t8", &args, &cancel)
        .await
        .unwrap_err();
    assert_eq!(err.kind, "canceled");
    assert!(!scratch.join("wt-never").exists());
}

#[tokio::test]
async fn losing_add_never_removes_the_winner_or_its_untracked_files() {
    let scratch = Scratch::new();
    let root = scratch.join("repo");
    init_repo(&root);
    let target = scratch.join("fix-a");
    let lease = TargetLease::acquire(&target).unwrap();
    assert!(TargetLease::acquire(&root.join("../fix-a")).is_err());
    #[cfg(any(windows, target_os = "macos"))]
    assert!(TargetLease::acquire(&scratch.join("Fix-A")).is_err());
    // An external client does not participate in our in-memory lock.
    let path = target.to_str().unwrap();
    let (out, _) = run_git(&root, &["worktree", "add", "-b", "fix-a", path], None)
        .await
        .unwrap();
    assert!(out.status.success());
    std::fs::write(target.join("untracked"), "preserve").unwrap();
    let result = add_checkout(
        &root,
        &["worktree", "add", "-b", "fix/a", path],
        &cancel_handle(),
    )
    .await;
    assert_eq!(result.unwrap_err().kind, "add_failed");
    assert_eq!(
        std::fs::read_to_string(target.join("untracked")).unwrap(),
        "preserve"
    );
    assert_eq!(list_worktrees_cli(&root).await.unwrap().len(), 2);
    drop(lease);
    assert!(TargetLease::acquire(&target).is_ok());
}

#[test]
fn lease_keeps_its_key_when_git_creates_the_directory() {
    let scratch = Scratch::new();
    let target = scratch.join("new checkout");
    let parent = scratch.join("existing");
    std::fs::create_dir_all(&parent).unwrap();
    let alias = parent.join("..").join("new checkout");
    let lease = TargetLease::acquire(&alias).unwrap();
    assert!(TargetLease::acquire(&target).is_err());
    std::fs::create_dir_all(&target).unwrap();
    assert!(TargetLease::acquire(&target).is_err());
    drop(lease);
    assert!(TargetLease::acquire(&target).is_ok());
}
