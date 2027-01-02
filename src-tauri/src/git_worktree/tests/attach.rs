use super::*;

#[tokio::test]
async fn attach_existing_worktree_checks_checkout_and_preserves_existing_rows() {
    use crate::history::reader::{attach_worktree, list_workspaces_from, upsert_workspace};

    let scratch = Scratch::new();
    let root = scratch.join("示例 repo");
    init_repo(&root);
    let db = crate::db::Db::open_at(&scratch.join("app.db")).unwrap();
    let parent = upsert_workspace(&db, &root.to_string_lossy(), None, None, None).unwrap();
    let target = scratch.join("外部 mobile");
    let args = create_args(&root, "codex/mobile-app", &target);
    run_create(None, None, "test", &args, &cancel_handle())
        .await
        .unwrap();
    let meta = serde_json::json!({"worktree":{"branch":args.branch}});
    let attach = |path: &str, meta| attach_worktree(&db, path, meta, parent.id.clone());
    assert!(attach(&parent.path, Some(meta.clone())).is_err());
    assert!(attach(&args.worktree_path, None).is_err());
    let other = scratch.join("other");
    init_repo(&other);
    assert!(validate_linked_checkout(
        &other.to_string_lossy(),
        &args.worktree_path,
        Some(&args.branch)
    )
    .is_err());
    let child = attach(&args.worktree_path, Some(meta.clone())).unwrap();
    assert_eq!(child.parent_id.as_deref(), Some(parent.id.as_str()));
    assert_eq!(child.kind.as_deref(), Some("worktree"));
    assert!(attach(&args.worktree_path, Some(meta.clone())).is_err());
    let rows = list_workspaces_from(&db).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows.iter().find(|w| w.id == child.id).unwrap().meta,
        Some(meta)
    );

    let detached = scratch.join("detached");
    let detached_path = detached.to_string_lossy();
    let (out, _) = run_git(
        &root,
        &["worktree", "add", "--detach", &detached_path],
        None,
    )
    .await
    .unwrap();
    assert!(out.status.success());
    let child = attach(&detached_path, None).unwrap();
    assert!(child.meta.is_none());
    assert_eq!(child.parent_id, Some(parent.id.clone()));
    assert!(validate_linked_checkout(&parent.path, &detached_path, Some("main")).is_err());
    assert!(validate_linked_checkout(
        &parent.path,
        &scratch.join("missing").to_string_lossy(),
        None
    )
    .is_err());
}

#[tokio::test]
async fn attach_does_not_reparent_a_standalone_workspace() {
    use crate::history::reader::{attach_worktree, list_workspaces_from, upsert_workspace};
    let scratch = Scratch::new();
    let root = scratch.join("repo");
    init_repo(&root);
    let db = crate::db::Db::open_at(&scratch.join("app.db")).unwrap();
    let parent = upsert_workspace(&db, &root.to_string_lossy(), None, None, None).unwrap();
    let args = create_args(&root, "feature", &scratch.join("standalone"));
    run_create(None, None, "test", &args, &cancel_handle())
        .await
        .unwrap();
    let existing = upsert_workspace(&db, &args.worktree_path, None, None, None).unwrap();
    let meta = serde_json::json!({"worktree":{"branch":args.branch}});
    let result = attach_worktree(&db, &args.worktree_path, Some(meta), parent.id);
    assert_eq!(result.err().as_deref(), Some("WORKTREE_CHANGED"));
    let rows = list_workspaces_from(&db).unwrap();
    let row = rows.iter().find(|w| w.id == existing.id).unwrap();
    assert!(row.parent_id.is_none() && row.kind.is_none() && row.meta.is_none());
}

#[tokio::test]
async fn branch_worktrees_record_the_checked_out_commit_instead_of_parent_head() {
    let scratch = Scratch::new();
    let root = scratch.join("示例 repo");
    let repo = init_repo(&root);
    let db = crate::db::Db::open_at(&scratch.join("app.db")).unwrap();
    let parent =
        crate::history::reader::upsert_workspace(&db, &root.to_string_lossy(), None, None, None)
            .unwrap();
    let release = repo.head().unwrap().peel_to_commit().unwrap();
    repo.branch("release/1.0.3", &release, false).unwrap();
    let tip = commit_file(&repo, &root, "later.txt", "only on parent\n");
    assert_ne!(release.id(), tip);
    for (branch, existing, directory) in [
        ("fix/issue42", false, "fix-issue42"),
        ("release/1.0.3", true, "release-1.0.3"),
    ] {
        let target = scratch.join("示例 repo-worktrees").join(directory);
        let mut args = create_args(&root, branch, &target);
        args.base_ref = (!existing).then(|| "release/1.0.3".to_string());
        args.existing_branch = existing;
        args.parent_workspace_id = parent.id.clone();
        run_create(None, Some(&db), "test", &args, &cancel_handle())
            .await
            .unwrap();
        assert!(!target.join("later.txt").exists());
        assert!(target.join("init.txt").exists());
        let child = crate::history::reader::list_workspaces_from(&db)
            .unwrap()
            .into_iter()
            .find(|row| row.path == args.worktree_path)
            .unwrap();
        assert_eq!(child.kind.as_deref(), Some("worktree"));
        assert_eq!(child.parent_id.as_ref(), Some(&parent.id));
        assert!(!child.id.is_empty());
        let meta = child.meta.unwrap();
        assert_eq!(meta["worktree"]["branch"], branch);
        assert_eq!(
            meta["worktree"]["baseRef"].as_str(),
            args.base_ref.as_deref()
        );
        assert_eq!(meta["worktree"]["baseCommit"], release.id().to_string());
        assert_eq!(repo.head().unwrap().target(), Some(tip));
    }
}

#[tokio::test]
async fn discovery_and_removal_recheck_workspace_identity_under_the_target_lease() {
    use crate::history::reader::{attach_worktree, upsert_workspace};
    let scratch = Scratch::new();
    let root = scratch.join("repo");
    init_repo(&root);
    let db = Arc::new(crate::db::Db::open_at(&scratch.join("app.db")).unwrap());
    let parent = upsert_workspace(&db, &root.to_string_lossy(), None, None, None).unwrap();
    let dir = scratch.join("real-dir");
    std::fs::create_dir(&dir).unwrap();
    let target = dir.join("feature");
    let args = create_args(&root, "feature", &target);
    run_create(None, None, "create", &args, &cancel_handle())
        .await
        .unwrap();
    let mut entries = list_worktrees_cli(&root).await.unwrap();
    discovery::mark_registered(&db, &mut entries).unwrap();
    assert!(entries[1].registered_paths.is_empty());
    let review = strict_removal_status(args.repo_path.clone(), args.worktree_path.clone())
        .await
        .unwrap();
    #[cfg(unix)]
    let alias = {
        std::os::unix::fs::symlink(&dir, scratch.join("alias")).unwrap();
        scratch.join("alias/feature")
    };
    #[cfg(not(unix))]
    let alias = dir.join(".").join("feature");
    let lease = TargetLease::acquire(&target).unwrap();
    assert!(registration_lease(&alias).is_err());
    drop(lease);

    // Another window attached this checkout after the user opened the dialog.
    let meta = serde_json::json!({"worktree":{"branch":"feature"}});
    let child = attach_worktree(
        &db,
        alias.to_str().unwrap(),
        Some(meta.clone()),
        parent.id.clone(),
    )
    .unwrap();
    assert!(attach_worktree(&db, &args.worktree_path, Some(meta), parent.id).is_err());
    discovery::mark_registered(&db, &mut entries).unwrap();
    assert_eq!(entries[1].registered_paths, [child.path]);
    let forced = remove_worktree(
        Some(db.clone()),
        args.repo_path.clone(),
        args.worktree_path.clone(),
        None,
        false,
        Some(review.revision.clone()),
        true,
        false,
    )
    .await;
    assert_eq!(forced.unwrap_err(), "WORKTREE_CHANGED");
    let result = remove_worktree(
        Some(db),
        args.repo_path,
        args.worktree_path,
        Some(args.branch),
        false,
        Some(review.revision),
        false,
        false,
    )
    .await;
    assert_eq!(result.unwrap_err(), "WORKTREE_CHANGED");
    assert!(target.join("init.txt").exists());
}
