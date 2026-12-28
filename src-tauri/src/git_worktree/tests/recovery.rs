use super::*;

#[tokio::test]
async fn registration_retry_only_reuses_our_unregistered_checkout() {
    let scratch = Scratch::new();
    let root = scratch.join("repo");
    let repo = init_repo(&root);
    let db = crate::db::Db::open_at(&scratch.join("app.db")).unwrap();
    let parent =
        crate::history::reader::upsert_workspace(&db, root.to_str().unwrap(), None, None, None)
            .unwrap();
    for existing in [false, true] {
        let branch = if existing { "topic" } else { "fresh" };
        if existing {
            repo.branch(
                branch,
                &repo.head().unwrap().peel_to_commit().unwrap(),
                false,
            )
            .unwrap();
        }
        let target = scratch.join(branch);
        let mut args = create_args(&root, branch, &target);
        args.existing_branch = existing;
        if existing {
            args.base_ref = None;
        }
        args.parent_workspace_id = parent.id.clone();
        db.0.lock()
            .execute_batch(
                "CREATE TRIGGER refuse_child BEFORE INSERT ON workspaces
             BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
            )
            .unwrap();
        let err = run_create(None, Some(&db), "first", &args, &cancel_handle())
            .await
            .unwrap_err();
        assert_eq!(err.kind, "register_failed");
        db.0.lock()
            .execute_batch("DROP TRIGGER refuse_child")
            .unwrap();
        std::fs::write(target.join("untracked"), "keep").unwrap();
        run_create(None, Some(&db), "retry", &args, &cancel_handle())
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(target.join("untracked")).unwrap(),
            "keep"
        );
        let rows = crate::history::reader::list_workspaces_from(&db).unwrap();
        assert_eq!(
            rows.iter().filter(|w| w.path == args.worktree_path).count(),
            1
        );
        assert!(
            run_create(None, Some(&db), "again", &args, &cancel_handle())
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn successful_create_is_not_a_registration_retry() {
    let scratch = Scratch::new();
    let repo_dir = scratch.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_repo(&repo_dir);

    let target = scratch.join("wt-resume");
    let args = create_args(&repo_dir, "resume-branch", &target);
    run_create(None, None, "t9", &args, &cancel_handle())
        .await
        .unwrap();
    // No failed registration was recorded. An unrelated caller cannot claim it.
    let err = run_create(None, None, "t10", &args, &cancel_handle())
        .await
        .unwrap_err();
    assert_eq!(err.kind, "branch_exists");
}
