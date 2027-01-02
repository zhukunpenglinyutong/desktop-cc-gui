use super::*;

#[tokio::test]
async fn deletion_checks_the_reviewed_revision_and_requires_consent_to_discard_changes() {
    let scratch = Scratch::new();
    let root = scratch.join("repo");
    init_repo(&root);
    let target = scratch.join("review");
    let args = create_args(&root, "review", &target);
    run_create(None, None, "create", &args, &cancel_handle())
        .await
        .unwrap();
    let inspect = || strict_removal_status(args.repo_path.clone(), args.worktree_path.clone());
    let remove = |review| {
        remove_worktree(
            None,
            args.repo_path.clone(),
            args.worktree_path.clone(),
            Some("review".into()),
            false,
            review,
            false,
            false,
        )
    };
    let clean = inspect().await.unwrap();
    std::fs::write(target.join("notes"), "first").unwrap();
    assert!(remove(Some(clean.revision)).await.is_err());
    assert!(remove(None).await.is_err());
    let dirty = inspect().await.unwrap();
    std::fs::write(target.join("notes"), "updated").unwrap();
    assert!(remove(Some(dirty.revision)).await.is_err());
    assert_eq!(
        std::fs::read_to_string(target.join("notes")).unwrap(),
        "updated"
    );
    remove(Some(inspect().await.unwrap().revision))
        .await
        .unwrap();
    assert!(!target.exists());
}

#[tokio::test]
async fn removal_never_accepts_a_partial_status_during_a_merge_conflict() {
    let scratch = Scratch::new();
    let root = scratch.join("repo");
    let repo = init_repo(&root);
    let target = scratch.join("conflict");
    let args = create_args(&root, "conflict", &target);
    run_create(None, None, "create", &args, &cancel_handle())
        .await
        .unwrap();
    let linked = git2::Repository::open(&target).unwrap();
    commit_file(&linked, &target, "init.txt", "local\n");
    let incoming = commit_file(&repo, &root, "init.txt", "upstream\n");
    linked
        .merge(
            &[&linked.find_annotated_commit(incoming).unwrap()],
            None,
            None,
        )
        .unwrap();
    assert!(linked.index().unwrap().has_conflicts());
    std::fs::write(target.join("untracked"), "also visible").unwrap();
    assert!(strict_removal_status(args.repo_path, args.worktree_path)
        .await
        .is_err());
    assert!(target.join("init.txt").is_file());
    drop(linked);
    force_remove_path(&root, &target).await.unwrap();
    assert!(!target.exists());
    assert!(repo
        .find_branch("conflict", git2::BranchType::Local)
        .is_ok());
}

#[tokio::test]
async fn ordinary_removal_requires_a_durable_ref_for_detached_commits() {
    let scratch = Scratch::new();
    let root = scratch.join("repo");
    let repo = init_repo(&root);
    let target = scratch.join("detached");
    let (out, _) = run_git(
        &root,
        &["worktree", "add", "--detach", target.to_str().unwrap()],
        None,
    )
    .await
    .unwrap();
    assert!(out.status.success());
    let before = strict_removal_status(
        root.to_string_lossy().into_owned(),
        target.to_string_lossy().into_owned(),
    )
    .await
    .unwrap();
    assert_eq!(before.status.branch, "HEAD");
    assert!(before.head_saved);
    assert!(serde_json::to_value(&before)
        .unwrap()
        .get("branchMerge")
        .is_none());
    let oid = commit_file(
        &git2::Repository::open(&target).unwrap(),
        &target,
        "saved.txt",
        "local",
    );
    assert!(remove_path(&root, &target).await.is_err());
    assert!(target.join("saved.txt").exists());
    repo.branch("saved", &repo.find_commit(oid).unwrap(), false)
        .unwrap();
    assert!(remove_worktree(
        None,
        root.to_string_lossy().into_owned(),
        target.to_string_lossy().into_owned(),
        None,
        false,
        Some(before.revision),
        false,
        false,
    )
    .await
    .is_err());
    assert!(target.join("saved.txt").exists());
    remove_path(&root, &target).await.unwrap();
    assert!(!target.exists());
}

#[tokio::test]
async fn confirmed_removal_discards_unsaved_detached_head_and_edits() {
    let scratch = Scratch::new();
    let root = scratch.join("repo");
    init_repo(&root);
    let target = scratch.join("review");
    let (out, _) = run_git(
        &root,
        &["worktree", "add", "--detach", target.to_str().unwrap()],
        None,
    )
    .await
    .unwrap();
    assert!(out.status.success());
    commit_file(
        &git2::Repository::open(&target).unwrap(),
        &target,
        "local",
        "only here",
    );
    let status = strict_removal_status(
        root.to_string_lossy().into_owned(),
        target.to_string_lossy().into_owned(),
    )
    .await
    .unwrap();
    assert!(!status.head_saved);
    std::fs::write(target.join("notes"), "discard").unwrap();
    assert!(remove_path(&root, &target).await.is_err());
    let result = force_remove_path(&root, &target).await.unwrap();
    assert!(!result.branch_deleted);
    assert!(!target.exists());
    assert_eq!(list_worktrees_cli(&root).await.unwrap().len(), 1);
}

#[tokio::test]
async fn confirmed_removal_after_checkout_keeps_both_branches() {
    let scratch = Scratch::new();
    let root = scratch.join("repo");
    let repo = init_repo(&root);
    let target = scratch.join("pr-2140-724");
    let args = create_args(&root, "pr-2140-724", &target);
    run_create(None, None, "create", &args, &cancel_handle())
        .await
        .unwrap();
    let (out, _) = run_git(&target, &["checkout", "-b", "pr-2140-latest"], None)
        .await
        .unwrap();
    assert!(out.status.success());
    let tip = commit_file(
        &git2::Repository::open(&target).unwrap(),
        &target,
        "local",
        "latest",
    );
    let review = strict_removal_status(args.repo_path.clone(), args.worktree_path.clone())
        .await
        .unwrap();
    assert!(remove_worktree(
        None,
        args.repo_path,
        args.worktree_path,
        Some(args.branch),
        true,
        Some(review.revision),
        true,
        false,
    )
    .await
    .is_err());
    assert!(target.exists());
    force_remove_path(&root, &target).await.unwrap();
    assert!(!target.exists());
    assert!(repo
        .find_branch("pr-2140-724", git2::BranchType::Local)
        .is_ok());
    assert_eq!(
        repo.refname_to_id("refs/heads/pr-2140-latest").unwrap(),
        tip
    );
}

#[tokio::test]
async fn lost_registration_cannot_authorize_recursive_deletion() {
    let scratch = Scratch::new();
    let repo_dir = scratch.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_repo(&repo_dir);

    let target = scratch.join("wt-orphan");
    let args = create_args(&repo_dir, "orphan-branch", &target);
    run_create(None, None, "t11", &args, &cancel_handle())
        .await
        .unwrap();
    // Simulate a lost registration: git forgets the worktree, the
    // directory stays.
    let _ = run_git(&repo_dir, &["worktree", "prune"], None).await;
    // prune only drops missing directories; deregister manually instead.
    let gitdir = repo_dir.join(".git/worktrees");
    for entry in std::fs::read_dir(&gitdir).unwrap().flatten() {
        let _ = std::fs::remove_dir_all(entry.path());
    }

    std::fs::write(target.join("untracked"), "local").unwrap();
    let result = remove_worktree(
        None,
        repo_dir.to_string_lossy().into_owned(),
        target.to_string_lossy().into_owned(),
        Some("orphan-branch".to_string()),
        false,
        None,
        false,
        false,
    )
    .await;
    assert!(result.is_err());
    assert!(force_remove_path(&repo_dir, &target).await.is_err());
    assert!(target.join("init.txt").exists());
    assert_eq!(
        std::fs::read_to_string(target.join("untracked")).unwrap(),
        "local"
    );
}

async fn remove_path(repo_dir: &Path, target: &Path) -> Result<WorktreeRemoveResult, String> {
    remove_worktree(
        None,
        repo_dir.to_string_lossy().into_owned(),
        target.to_string_lossy().into_owned(),
        None,
        false,
        None,
        false,
        false,
    )
    .await
}

async fn force_remove_path(repo_dir: &Path, target: &Path) -> Result<WorktreeRemoveResult, String> {
    let repo = repo_dir.to_string_lossy().into_owned();
    let path = target.to_string_lossy().into_owned();
    // Also exercise the removal command when preflight rejected a non-worktree.
    let revision = match git_worktree_removal_status(repo.clone(), path.clone(), Some(true)).await {
        Ok(review) => review.revision().to_owned(),
        Err(_) => "invalid".to_string(),
    };
    remove_worktree(None, repo, path, None, false, Some(revision), true, false).await
}

#[tokio::test]
async fn locked_worktree_requires_explicit_force() {
    let scratch = Scratch::new();
    let repo_dir = scratch.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let repo = init_repo(&repo_dir);
    let target = scratch.join("wt-locked");
    run_create(
        None,
        None,
        "t12",
        &create_args(&repo_dir, "locked-branch", &target),
        &cancel_handle(),
    )
    .await
    .unwrap();
    let tip = commit_file(
        &git2::Repository::open(&target).unwrap(),
        &target,
        "file",
        "review",
    );
    std::fs::write(target.join("work.txt"), "unsaved\n").unwrap();
    let (out, _) = run_git(
        &repo_dir,
        &["worktree", "lock", &target.to_string_lossy()],
        None,
    )
    .await
    .unwrap();
    assert!(out.status.success());

    assert!(remove_path(&repo_dir, &target).await.is_err());
    assert!(target.join("work.txt").is_file());
    let repo_path = repo_dir.to_string_lossy().into_owned();
    let path = target.to_string_lossy().into_owned();
    let review = strict_removal_status(repo_path.clone(), path.clone())
        .await
        .unwrap();
    assert!(remove_worktree(
        None,
        repo_path.clone(),
        path.clone(),
        Some("locked-branch".into()),
        true,
        Some(review.revision.clone()),
        false,
        true,
    )
    .await
    .is_err());
    let remove = |revision| {
        remove_worktree(
            None,
            repo_path.clone(),
            path.clone(),
            None,
            false,
            revision,
            true,
            false,
        )
    };
    assert_eq!(remove(None).await.unwrap_err(), "WORKTREE_CHANGED");
    std::fs::write(target.join("notes"), "new").unwrap();
    assert_eq!(
        remove(Some(review.revision)).await.unwrap_err(),
        "WORKTREE_CHANGED"
    );
    assert!(target.join("notes").is_file());
    force_remove_path(&repo_dir, &target).await.unwrap();
    assert!(!target.exists());
    assert_eq!(repo.refname_to_id("refs/heads/locked-branch").unwrap(), tip);
}

#[tokio::test]
async fn main_worktree_is_never_deleted() {
    let scratch = Scratch::new();
    let repo_dir = scratch.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_repo(&repo_dir);

    assert!(remove_path(&repo_dir, &repo_dir).await.is_err());
    assert!(force_remove_path(&repo_dir, &repo_dir).await.is_err());
    assert!(repo_dir.join("init.txt").is_file());
    assert!(repo_dir.join(".git").is_dir());
}

#[tokio::test]
async fn unrelated_directory_is_never_deleted() {
    let scratch = Scratch::new();
    let repo_dir = scratch.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_repo(&repo_dir);
    let precious = scratch.join("precious");
    std::fs::create_dir_all(&precious).unwrap();
    std::fs::write(precious.join("notes.md"), "keep me\n").unwrap();

    assert!(remove_path(&repo_dir, &precious).await.is_err());
    assert!(force_remove_path(&repo_dir, &precious).await.is_err());
    assert!(precious.join("notes.md").is_file());
}

#[tokio::test]
async fn forged_git_file_pointing_elsewhere_is_never_deleted() {
    let scratch = Scratch::new();
    let repo_dir = scratch.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_repo(&repo_dir);
    let other_dir = scratch.join("other");
    std::fs::create_dir_all(&other_dir).unwrap();
    init_repo(&other_dir);
    let precious = scratch.join("precious");
    std::fs::create_dir_all(&precious).unwrap();
    std::fs::write(precious.join("notes.md"), "keep me\n").unwrap();
    // .git 文件指向另一个仓库的 worktrees/：不是本仓库的孤儿 worktree。
    let forged = format!(
        "gitdir: {}\n",
        other_dir.join(".git/worktrees/x").to_string_lossy()
    );
    std::fs::write(precious.join(".git"), forged).unwrap();

    assert!(remove_path(&repo_dir, &precious).await.is_err());
    assert!(force_remove_path(&repo_dir, &precious).await.is_err());
    assert!(precious.join("notes.md").is_file());

    // 指向本仓库 .git 目录本身（而不是 worktrees/ 下）也不算。
    let at_root = format!("gitdir: {}\n", repo_dir.join(".git").to_string_lossy());
    std::fs::write(precious.join(".git"), at_root).unwrap();
    assert!(remove_path(&repo_dir, &precious).await.is_err());
    assert!(force_remove_path(&repo_dir, &precious).await.is_err());
    assert!(precious.join("notes.md").is_file());
}

#[tokio::test]
async fn submodule_gitdir_inside_a_worktree_is_never_deleted() {
    let scratch = Scratch::new();
    let repo_dir = scratch.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_repo(&repo_dir);
    let target = scratch.join("wt-sub");
    run_create(
        None,
        None,
        "t13",
        &create_args(&repo_dir, "sub-branch", &target),
        &cancel_handle(),
    )
    .await
    .unwrap();
    // 子模块的 gitdir 在 <common>/worktrees/<wt>/modules/<sub>：比孤儿 worktree 深一层。
    let sub = target.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("work.txt"), "unsaved\n").unwrap();
    let admin = repo_dir.join(".git/worktrees/wt-sub/modules/sub");
    std::fs::write(
        sub.join(".git"),
        format!("gitdir: {}\n", admin.to_string_lossy()),
    )
    .unwrap();

    assert!(remove_path(&repo_dir, &sub).await.is_err());
    assert!(force_remove_path(&repo_dir, &sub).await.is_err());
    assert!(sub.join("work.txt").is_file());
}

#[tokio::test]
async fn moved_locked_worktree_is_never_deleted() {
    let scratch = Scratch::new();
    let repo_dir = scratch.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_repo(&repo_dir);
    let target = scratch.join("wt-usb");
    run_create(
        None,
        None,
        "t14",
        &create_args(&repo_dir, "usb-branch", &target),
        &cancel_handle(),
    )
    .await
    .unwrap();
    let (out, _) = run_git(
        &repo_dir,
        &["worktree", "lock", &target.to_string_lossy()],
        None,
    )
    .await
    .unwrap();
    assert!(out.status.success());
    // 移动硬盘换了挂载点：git 仍登记旧路径，新路径不在列表里。
    let moved = scratch.join("wt-usb-mounted-elsewhere");
    std::fs::rename(&target, &moved).unwrap();
    std::fs::write(moved.join("work.txt"), "unsaved\n").unwrap();

    assert!(remove_path(&repo_dir, &moved).await.is_err());
    assert!(force_remove_path(&repo_dir, &moved).await.is_err());
    assert!(moved.join("work.txt").is_file());
}

#[tokio::test]
async fn even_an_empty_directory_without_a_git_link_is_preserved() {
    // Windows：--force 已删掉 .git 与登记，但根目录被终端占用没删掉；重试时目录是空的。
    let scratch = Scratch::new();
    let repo_dir = scratch.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_repo(&repo_dir);
    let leftover = scratch.join("wt-leftover");
    std::fs::create_dir_all(&leftover).unwrap();

    assert!(remove_path(&repo_dir, &leftover).await.is_err());
    assert!(force_remove_path(&repo_dir, &leftover).await.is_err());
    assert!(leftover.is_dir());
}

#[tokio::test]
async fn relative_worktree_path_is_rejected() {
    let scratch = Scratch::new();
    let repo_dir = scratch.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_repo(&repo_dir);

    let err = remove_worktree(
        None,
        repo_dir.to_string_lossy().into_owned(),
        "some/relative/dir".to_string(),
        None,
        false,
        None,
        false,
        false,
    )
    .await
    .unwrap_err();
    assert!(err.contains("absolute"), "{err}");
}

#[tokio::test]
async fn merge_check_follows_reachability_from_base_and_never_force_deletes() {
    let scratch = Scratch::new();
    let root = scratch.join("repo");
    let repo = init_repo(&root);
    let target = scratch.join("feature");
    let args = create_args(&root, "feature", &target);
    run_create(None, None, "create", &args, &cancel_handle())
        .await
        .unwrap();
    let merged = |branch: &str, base: &str| {
        git_branch_merged(args.repo_path.clone(), branch.to_owned(), base.to_owned())
    };
    assert!(merged("feature", "master").await.unwrap());
    let tip = commit_file(
        &git2::Repository::open(&target).unwrap(),
        &target,
        "file",
        "only here",
    );
    assert!(!merged("feature", "master").await.unwrap());
    assert!(merged("master", "feature").await.unwrap());
    assert!(merged("feature", "missing").await.is_err());
    commit_file(&repo, &root, "other", "diverged");
    assert!(!merged("feature", "master").await.unwrap());
    let result = remove_worktree(
        None,
        args.repo_path,
        args.worktree_path,
        Some(args.branch),
        true,
        None,
        false,
        false,
    )
    .await
    .unwrap();
    assert!(!target.exists());
    assert!(!result.branch_deleted);
    assert_eq!(result.branch_kept_reason, Some("unknown"));
    assert_eq!(
        serde_json::to_value(&result).unwrap()["branchKeptDetail"],
        serde_json::json!({"kind": "unmerged", "base": "master"})
    );
    assert_eq!(repo.refname_to_id("refs/heads/feature").unwrap(), tip);
}

#[tokio::test]
async fn deletion_preflight_uses_the_resolved_upstream_or_the_parent_head() {
    let scratch = Scratch::new();
    let root = scratch.join("repo");
    let repo = init_repo(&root);
    let target = scratch.join("feature");
    let args = create_args(&root, "feature", &target);
    run_create(None, None, "create", &args, &cancel_handle())
        .await
        .unwrap();
    let tip = commit_file(
        &git2::Repository::open(&target).unwrap(),
        &target,
        "file",
        "review",
    );
    let inspect = || strict_removal_status(args.repo_path.clone(), args.worktree_path.clone());
    let fallback = serde_json::json!({"base": "master", "merged": false});
    assert_eq!(
        serde_json::to_value(inspect().await.unwrap()).unwrap()["branchMerge"],
        fallback
    );

    // Only the local remote-tracking ref contains the new commit. No network access.
    repo.remote("origin", root.to_str().unwrap()).unwrap();
    let mut upstream = repo
        .reference("refs/remotes/origin/main", tip, false, "test")
        .unwrap();
    repo.find_branch("feature", git2::BranchType::Local)
        .unwrap()
        .set_upstream(Some("origin/main"))
        .unwrap();
    let tracked = inspect().await.unwrap();
    assert_eq!(
        serde_json::to_value(&tracked).unwrap()["branchMerge"],
        serde_json::json!({"base": "origin/main", "merged": true})
    );
    upstream.delete().unwrap();
    let gone = inspect().await.unwrap();
    assert_eq!(
        serde_json::to_value(&gone).unwrap()["branchMerge"],
        fallback
    );
    assert_ne!(gone.revision, tracked.revision);
    repo.reference("refs/remotes/origin/main", tip, false, "restore")
        .unwrap();
    let result = remove_worktree(
        None,
        args.repo_path,
        args.worktree_path,
        Some(args.branch),
        true,
        Some(tracked.revision),
        false,
        false,
    )
    .await
    .unwrap();
    assert!(result.branch_deleted);
    assert_eq!(repo.refname_to_id("refs/remotes/origin/main").unwrap(), tip);
}

#[tokio::test]
async fn force_branch_deletion_requires_consent_bound_to_the_unmerged_tip_and_base() {
    let scratch = Scratch::new();
    let root = scratch.join("repo");
    let repo = init_repo(&root);
    let target = scratch.join("review");
    let args = create_args(&root, "review", &target);
    run_create(None, None, "create", &args, &cancel_handle())
        .await
        .unwrap();
    let inspect = || strict_removal_status(args.repo_path.clone(), args.worktree_path.clone());
    let force = |branch: &str, delete, revision, directory_force| {
        remove_worktree(
            None,
            args.repo_path.clone(),
            args.worktree_path.clone(),
            Some(branch.into()),
            delete,
            revision,
            directory_force,
            true,
        )
    };
    let merged = inspect().await.unwrap();
    assert_eq!(
        force("review", true, Some(merged.revision), false)
            .await
            .unwrap_err(),
        "WORKTREE_CHANGED"
    );
    let linked = git2::Repository::open(&target).unwrap();
    commit_file(&linked, &target, "local", "first");
    let reviewed = inspect().await.unwrap().revision;
    for (branch, delete, revision, directory_force) in [
        ("review", true, None, false),
        ("review", false, Some(reviewed.clone()), false),
        ("master", true, Some(reviewed.clone()), false),
        ("review", true, Some(reviewed.clone()), true),
    ] {
        assert_eq!(
            force(branch, delete, revision, directory_force)
                .await
                .unwrap_err(),
            "WORKTREE_CHANGED"
        );
    }
    let tip = commit_file(&linked, &target, "local", "new edits");
    drop(linked);
    assert_eq!(
        force("review", true, Some(reviewed), false)
            .await
            .unwrap_err(),
        "WORKTREE_CHANGED"
    );
    let before_base_change = inspect().await.unwrap().revision;
    commit_file(&repo, &root, "other", "new baseline");
    assert_eq!(
        force("review", true, Some(before_base_change), false)
            .await
            .unwrap_err(),
        "WORKTREE_CHANGED"
    );
    assert_eq!(repo.refname_to_id("refs/heads/review").unwrap(), tip);
    assert!(target.join("local").is_file());

    let fresh = inspect().await.unwrap();
    let mut config = repo.config().unwrap();
    config
        .set_str("branch.review.description", "old review")
        .unwrap();
    config
        .set_str("branch.review.other.description", "other branch")
        .unwrap();
    let result = force("review", true, Some(fresh.revision), false)
        .await
        .unwrap();
    assert!(result.branch_deleted);
    assert!(result.branch_kept_reason.is_none());
    assert!(!target.exists());
    assert!(repo.find_branch("review", git2::BranchType::Local).is_err());
    assert!(repo.find_branch("master", git2::BranchType::Local).is_ok());
    assert!(config.get_string("branch.review.description").is_err());
    assert_eq!(
        config
            .get_string("branch.review.other.description")
            .unwrap(),
        "other branch"
    );
}

#[tokio::test]
async fn branch_lock_error_does_not_hide_successful_worktree_removal() {
    let scratch = Scratch::new();
    let root = scratch.join("repo");
    let repo = init_repo(&root);
    let target = scratch.join("review");
    let args = create_args(&root, "review", &target);
    run_create(None, None, "create", &args, &cancel_handle())
        .await
        .unwrap();
    let review = strict_removal_status(args.repo_path.clone(), args.worktree_path.clone())
        .await
        .unwrap();
    std::fs::write(repo.path().join("refs/heads/review.lock"), "").unwrap();
    let result = remove_worktree(
        None,
        args.repo_path,
        args.worktree_path,
        Some(args.branch),
        true,
        Some(review.revision),
        false,
        false,
    )
    .await
    .unwrap();
    assert!(!target.exists());
    assert!(!result.branch_deleted);
    assert!(repo.find_branch("review", git2::BranchType::Local).is_ok());
    let value = serde_json::to_value(&result).unwrap();
    assert_eq!(value["branchKeptDetail"]["kind"], "git_error");
    assert!(value["branchKeptDetail"]["message"]
        .as_str()
        .unwrap()
        .contains("review.lock"));
}

#[tokio::test]
async fn force_branch_deletion_reports_another_checkout_that_appeared_after_review() {
    let scratch = Scratch::new();
    let root = scratch.join("repo");
    let repo = init_repo(&root);
    let target = scratch.join("review");
    let args = create_args(&root, "review", &target);
    run_create(None, None, "create", &args, &cancel_handle())
        .await
        .unwrap();
    let tip = commit_file(
        &git2::Repository::open(&target).unwrap(),
        &target,
        "file",
        "review",
    );
    let review = strict_removal_status(args.repo_path.clone(), args.worktree_path.clone())
        .await
        .unwrap();
    let other = scratch.join("other review");
    let (out, _) = run_git(
        &root,
        &[
            "worktree",
            "add",
            "--force",
            other.to_str().unwrap(),
            "review",
        ],
        None,
    )
    .await
    .unwrap();
    assert!(out.status.success(), "{}", out.stderr);
    let result = remove_worktree(
        None,
        args.repo_path,
        args.worktree_path,
        Some(args.branch),
        true,
        Some(review.revision),
        false,
        true,
    )
    .await
    .unwrap();
    assert!(!target.exists());
    assert!(!result.branch_deleted);
    assert_eq!(result.branch_kept_reason, Some("checked_out_elsewhere"));
    let value = serde_json::to_value(&result).unwrap();
    assert_eq!(value["branchKeptDetail"]["kind"], "checked_out_elsewhere");
    assert!(discovery::same_path(
        value["branchKeptDetail"]["path"].as_str().unwrap(),
        other.to_str().unwrap()
    ));
    assert!(other.join("file").is_file());
    assert_eq!(repo.refname_to_id("refs/heads/review").unwrap(), tip);
}

#[tokio::test]
async fn force_removal_preserves_a_replacement_checkout_at_the_reviewed_path() {
    let scratch = Scratch::new();
    let root = scratch.join("repo");
    init_repo(&root);
    let target = scratch.join("review");
    let args = create_args(&root, "first-review", &target);
    run_create(None, None, "create", &args, &cancel_handle())
        .await
        .unwrap();
    let (out, _) = run_git(&root, &["worktree", "lock", target.to_str().unwrap()], None)
        .await
        .unwrap();
    assert!(out.status.success());
    let before = strict_removal_status(args.repo_path.clone(), args.worktree_path.clone())
        .await
        .unwrap();
    assert!(!before.dirty());
    // Replace checkout during the delay before pressing Delete.
    let (out, _) = run_git(
        &root,
        &["worktree", "unlock", target.to_str().unwrap()],
        None,
    )
    .await
    .unwrap();
    assert!(out.status.success());
    remove_path(&root, &target).await.unwrap();
    let replacement = create_args(&root, "other-review", &target);
    run_create(None, None, "create2", &replacement, &cancel_handle())
        .await
        .unwrap();
    std::fs::write(target.join("new-notes"), "not reviewed").unwrap();
    let after = strict_removal_status(args.repo_path.clone(), args.worktree_path.clone())
        .await
        .unwrap();
    assert!(after.dirty());
    assert_ne!(before.revision, after.revision);
    let result = remove_worktree(
        None,
        args.repo_path,
        args.worktree_path,
        None,
        false,
        Some(before.revision),
        true,
        false,
    )
    .await;
    assert_eq!(result.unwrap_err(), "WORKTREE_CHANGED");
    assert_eq!(
        std::fs::read_to_string(target.join("new-notes")).unwrap(),
        "not reviewed"
    );
}

#[tokio::test]
async fn broken_index_requires_a_fresh_directory_review_and_detects_nested_changes() {
    let scratch = Scratch::new();
    let root = scratch.join("repo");
    init_repo(&root);
    let target = scratch.join("broken");
    let args = create_args(&root, "broken", &target);
    run_create(None, None, "create", &args, &cancel_handle())
        .await
        .unwrap();
    let index = git2::Repository::open(&target)
        .unwrap()
        .path()
        .join("index");
    std::fs::write(index, "damaged index").unwrap();
    let notes = target.join(".private/notes");
    std::fs::create_dir(notes.parent().unwrap()).unwrap();
    std::fs::write(&notes, "draft").unwrap();
    let inspect = |allow| {
        git_worktree_removal_status(args.repo_path.clone(), args.worktree_path.clone(), allow)
    };
    assert!(inspect(None).await.is_err());
    let review = inspect(Some(true)).await.unwrap();
    let value = serde_json::to_value(&review).unwrap();
    let RemovalReview::Directory { revision } = review else {
        panic!("the broken index must not look like a clean status")
    };
    assert_eq!(value, serde_json::json!({ "revision": revision }));
    std::fs::write(&notes, "more edits").unwrap();
    let result = remove_worktree(
        None,
        args.repo_path,
        args.worktree_path,
        None,
        false,
        Some(revision),
        true,
        false,
    )
    .await;
    assert_eq!(result.unwrap_err(), "WORKTREE_CHANGED");
    assert_eq!(std::fs::read_to_string(&notes).unwrap(), "more edits");
    force_remove_path(&root, &target).await.unwrap();
    assert!(!target.exists());
}

#[tokio::test]
async fn force_branch_deletion_preserves_detached_rebase_and_bisect_targets() {
    let scratch = Scratch::new();
    let root = scratch.join("repo");
    let repo = init_repo(&root);
    let other = scratch.join("other");
    let (out, _) = run_git(
        &root,
        &["worktree", "add", "--detach", other.to_str().unwrap()],
        None,
    )
    .await
    .unwrap();
    assert!(out.status.success());
    let linked = git2::Repository::open(&other).unwrap();
    for (i, file) in [
        "BISECT_START",
        "rebase-apply/head-name",
        "rebase-merge/head-name",
        "rebase-merge/update-refs",
    ]
    .iter()
    .enumerate()
    {
        let target = scratch.join("review");
        let name = format!("review-{i}");
        let args = create_args(&root, &name, &target);
        run_create(None, None, "create", &args, &cancel_handle())
            .await
            .unwrap();
        let tip = commit_file(
            &git2::Repository::open(&target).unwrap(),
            &target,
            "file",
            "review",
        );
        let review = strict_removal_status(args.repo_path.clone(), args.worktree_path.clone())
            .await
            .unwrap();
        let admin = linked.path().join(file);
        std::fs::create_dir_all(admin.parent().unwrap()).unwrap();
        let marker = match *file {
            "BISECT_START" => format!("{name}\n"),
            "rebase-merge/update-refs" => format!("refs/heads/{name}\n{tip}\n{tip}\n"),
            _ => format!("refs/heads/{name}\n"),
        };
        std::fs::write(&admin, marker).unwrap();
        let result = remove_worktree(
            None,
            args.repo_path,
            args.worktree_path,
            Some(name.clone()),
            true,
            Some(review.revision),
            false,
            true,
        )
        .await
        .unwrap();
        assert_eq!(
            result.branch_kept_reason,
            Some("checked_out_elsewhere"),
            "{file}"
        );
        assert_eq!(
            repo.refname_to_id(&format!("refs/heads/{name}")).unwrap(),
            tip
        );
        std::fs::remove_file(admin).unwrap();
    }
}
