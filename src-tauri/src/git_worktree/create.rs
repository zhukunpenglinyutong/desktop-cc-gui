use super::{
    emit_progress, fail, list_worktrees_cli, open_failure,
    registration::{register, Registration},
    run_git, summarize_stderr, validate_linked_checkout, CreateFailure, CreationCancel,
    TargetLease, WorktreeCreateArgs,
};
use std::path::Path;
use std::sync::Arc;

/// Remote prefix of a ref like "origin/main" when "origin" is a real remote.
fn split_remote<'a>(repo: &git2::Repository, base: &'a str) -> Option<(&'a str, &'a str)> {
    let remotes = repo.remotes().ok()?;
    for name in remotes.iter().flatten() {
        if let Some(rest) = base.strip_prefix(name).and_then(|r| r.strip_prefix('/')) {
            if !rest.is_empty() {
                return Some((&base[..name.len()], rest));
            }
        }
    }
    None
}

/// A failed or interrupted add does not establish ownership of the path.
/// Git cleans up its own failed checkout; never force-remove a winner or
/// prune unrelated registrations, even when the path was absent at validate.
pub(super) async fn add_checkout(
    repo: &Path,
    args: &[&str],
    cancel: &Arc<CreationCancel>,
) -> Result<(), CreateFailure> {
    let (out, cancelled) = run_git(repo, args, Some(cancel))
        .await
        .map_err(|e| fail("unknown", e))?;
    if cancelled {
        return Err(fail("canceled", String::new()));
    }
    if !out.status.success() {
        let kind = if out.stderr.contains("already checked out") {
            "branch_checked_out"
        } else {
            "add_failed"
        };
        return Err(fail(kind, summarize_stderr(&out.stderr)));
    }
    Ok(())
}

/// New branches push without an upstream; with --no-track git would
/// otherwise make the first push a manual -u affair. Set the repo-level
/// default once (only when the user configured nothing at any scope).
async fn ensure_push_auto_setup(repo: &Path) {
    let get = run_git(repo, &["config", "--get", "push.autoSetupRemote"], None).await;
    let unset = match get {
        Ok((out, _)) => !out.status.success() || out.stdout.trim().is_empty(),
        Err(_) => true,
    };
    if unset {
        let _ = run_git(repo, &["config", "push.autoSetupRemote", "true"], None).await;
    }
}

/// True when every indexed path is skip-worktree, i.e. sparse-checkout rules
/// excluded the whole tree and `git worktree add` produced a directory with
/// no files in it. Such a worktree is unusable, so creation fails instead of
/// registering an empty workspace.
fn worktree_is_empty_checkout(path: &Path) -> bool {
    let Ok(repo) = git2::Repository::open(path) else {
        return false;
    };
    let Ok(index) = repo.index() else {
        return false;
    };
    !index.is_empty()
        && index
            .iter()
            .all(|entry| entry.flags_extended & crate::git::INDEX_ENTRY_SKIP_WORKTREE != 0)
}

fn check_cancel(cancel: &CreationCancel) -> Result<(), CreateFailure> {
    if cancel.is_cancelled() {
        Err(fail("canceled", String::new()))
    } else {
        Ok(())
    }
}

async fn validate_branch_name(
    repo_path: &Path,
    args: &WorktreeCreateArgs,
) -> Result<(), CreateFailure> {
    let fmt = run_git(
        repo_path,
        &["check-ref-format", "--branch", &args.branch],
        None,
    )
    .await
    .map_err(|e| fail("unknown", e))?;
    if !fmt.0.status.success() {
        return Err(fail(
            "invalid_branch",
            format!("invalid branch name: {}", args.branch),
        ));
    }

    Ok(())
}

fn validate_target(
    repo: &git2::Repository,
    args: &WorktreeCreateArgs,
    resume: bool,
) -> Result<(), CreateFailure> {
    let target = Path::new(&args.worktree_path);
    let branch_exists = repo
        .find_branch(&args.branch, git2::BranchType::Local)
        .is_ok();
    if args.existing_branch && !branch_exists {
        return Err(fail(
            "branch_not_found",
            format!("branch {} does not exist", args.branch),
        ));
    }
    if !resume && !args.existing_branch && branch_exists {
        return Err(fail(
            "branch_exists",
            format!("branch {} already exists", args.branch),
        ));
    }

    if resume {
        validate_linked_checkout(&args.repo_path, &args.worktree_path, Some(&args.branch))
            .map_err(|e| fail("register_failed", e))?;
    } else if target.symlink_metadata().is_ok() {
        return Err(fail(
            "dir_exists",
            format!("{} already exists", args.worktree_path),
        ));
    }

    Ok(())
}

async fn ensure_branch_available(
    repo_path: &Path,
    args: &WorktreeCreateArgs,
) -> Result<(), CreateFailure> {
    let list = list_worktrees_cli(repo_path)
        .await
        .map_err(|e| fail("unknown", e))?;
    if list
        .iter()
        .any(|w| w.branch.as_deref() == Some(args.branch.as_str()))
    {
        return Err(fail(
            "branch_checked_out",
            format!(
                "branch {} is already checked out in another worktree",
                args.branch
            ),
        ));
    }
    Ok(())
}

async fn fetch_pull_request(
    app: Option<&tauri::AppHandle>,
    creation_id: &str,
    args: &WorktreeCreateArgs,
    number: u64,
    cancel: &Arc<CreationCancel>,
) -> Result<(), CreateFailure> {
    let repo_path = Path::new(&args.repo_path);
    let detail = format!("pull/{number}/head");
    emit_progress(app, creation_id, "fetch", Some(detail), None, None);
    let refspec = format!("+refs/pull/{number}/head:refs/heads/{}", args.branch);
    let (out, cancelled) = run_git(repo_path, &["fetch", "origin", &refspec], Some(cancel))
        .await
        .map_err(|e| fail("unknown", e))?;
    if cancelled {
        return Err(fail("canceled", String::new()));
    }
    if !out.status.success() {
        let kind = if out.stderr.contains("couldn't find remote ref") {
            "pr_not_found"
        } else {
            "fetch_failed"
        };
        return Err(fail(kind, summarize_stderr(&out.stderr)));
    }
    Ok(())
}

async fn verify_base(
    app: Option<&tauri::AppHandle>,
    creation_id: &str,
    repo_path: &Path,
    base: &str,
    remote_ref: Option<(&str, &str)>,
    cancel: &Arc<CreationCancel>,
) -> Result<(), CreateFailure> {
    // Refresh the remote-tracking base when there is one; a failed fetch
    // only blocks creation when the base doesn't resolve locally at all.
    if let Some((remote, rest)) = remote_ref {
        emit_progress(
            app,
            creation_id,
            "fetch",
            Some(base.to_string()),
            None,
            None,
        );
        let (_, cancelled) = run_git(repo_path, &["fetch", remote, rest], Some(cancel))
            .await
            .map_err(|e| fail("unknown", e))?;
        if cancelled {
            return Err(fail("canceled", String::new()));
        }
    }
    let verify = run_git(
        repo_path,
        &["rev-parse", "--verify", &format!("{base}^{{commit}}")],
        None,
    )
    .await
    .map_err(|e| fail("unknown", e))?;
    if !verify.0.status.success() {
        return Err(fail(
            "base_not_found",
            format!("base ref {base} does not resolve"),
        ));
    }
    Ok(())
}

async fn create_checkout(
    repo_path: &Path,
    args: &WorktreeCreateArgs,
    new_branch_base: Option<&str>,
    cancel: &Arc<CreationCancel>,
) -> Result<(), CreateFailure> {
    let add_args: Vec<&str> = if let Some(base) = new_branch_base {
        vec![
            "worktree",
            "add",
            "--no-track",
            "-b",
            &args.branch,
            &args.worktree_path,
            base,
        ]
    } else {
        vec!["worktree", "add", &args.worktree_path, &args.branch]
    };
    add_checkout(repo_path, &add_args, cancel).await?;
    ensure_push_auto_setup(repo_path).await;
    Ok(())
}

async fn reject_empty_checkout(
    repo_path: &Path,
    args: &WorktreeCreateArgs,
    resume: bool,
) -> Result<(), CreateFailure> {
    let target = Path::new(&args.worktree_path);
    // Sparse-checkout rules that exclude every path make `git worktree add`
    // succeed with an empty directory (every index entry skip-worktree). The
    // worktree is unusable, so fail with guidance instead of registering it.
    // A resumed directory is left on disk (the user may be mid-repair) but is
    // still not registered until it holds files.
    if worktree_is_empty_checkout(target) {
        if !resume
            && validate_linked_checkout(&args.repo_path, &args.worktree_path, Some(&args.branch))
                .is_ok()
        {
            // Successful, verified add only. Let Git refuse a changed checkout.
            let _ = run_git(
                repo_path,
                &["worktree", "remove", &args.worktree_path],
                None,
            )
            .await;
        }
        return Err(fail(
            "sparse_checkout_empty",
            format!(
            "{} checked out no files: the repository's sparse-checkout rules exclude every path",
            args.worktree_path
        ),
        ));
    }
    Ok(())
}

/// The whole create pipeline, split from the command for tests (no AppHandle
/// / AppState needed: pass None to skip event emission and registration).
pub(super) async fn run_create(
    app: Option<&tauri::AppHandle>,
    db: Option<&crate::db::Db>,
    creation_id: &str,
    args: &WorktreeCreateArgs,
    cancel: &Arc<CreationCancel>,
) -> Result<(), CreateFailure> {
    let repo_path = Path::new(&args.repo_path);
    // ---- validate ----------------------------------------------------------
    emit_progress(app, creation_id, "validate", None, None, None);
    let repo = crate::git::open_repo(&args.repo_path)
        .map_err(|error| open_failure(&args.repo_path, error))?;
    validate_branch_name(repo_path, args).await?;
    // Keep the same lease through registration, including resumed checkouts.
    let _lease = TargetLease::acquire(Path::new(&args.worktree_path))?;
    let recovery = Registration::pending(args);
    let resume = recovery.is_some();
    validate_target(&repo, args, resume)?;
    if !resume && args.existing_branch {
        ensure_branch_available(repo_path, args).await?;
    }
    check_cancel(cancel)?;

    // ---- fetch -------------------------------------------------------------
    let new_branch_base = if !resume && !args.existing_branch && args.pr_number.is_none() {
        Some(
            args.base_ref
                .as_deref()
                .filter(|b| !b.trim().is_empty())
                .ok_or_else(|| fail("invalid_args", "base_ref is required for a new branch"))?,
        )
    } else {
        None
    };
    if let Some(number) = args.pr_number.filter(|_| !resume) {
        fetch_pull_request(app, creation_id, args, number, cancel).await?;
    } else if let Some(base) = new_branch_base {
        let remote_ref = split_remote(&repo, base);
        verify_base(app, creation_id, repo_path, base, remote_ref, cancel).await?;
    }
    check_cancel(cancel)?;

    // ---- add ---------------------------------------------------------------
    if !resume {
        emit_progress(
            app,
            creation_id,
            "add",
            Some(args.branch.clone()),
            None,
            None,
        );
        create_checkout(repo_path, args, new_branch_base, cancel).await?;
    }
    reject_empty_checkout(repo_path, args, resume).await?;
    check_cancel(cancel)?;

    // ---- register ----------------------------------------------------------
    if let Some(db) = db {
        emit_progress(app, creation_id, "register", None, None, None);
        register(db, args, recovery.as_ref())?;
    }

    Ok(())
}
