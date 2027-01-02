//! Branch deletion starts only after the checkout has been removed.
//! A refusal here must not leave a stale sidebar registration.
use super::{list_worktrees_cli, run_git, summarize_stderr, BranchKeptDetail as Kept};
use std::path::Path;

fn git_error(message: impl ToString) -> Kept {
    Kept::GitError {
        message: summarize_stderr(&message.to_string()),
    }
}

fn still_reviewed(repo_path: &str, reference: &str, head: &str) -> bool {
    crate::git::open_repo(repo_path)
        .ok()
        .and_then(|repo| repo.find_reference(reference).ok()?.target())
        .is_some_and(|tip| tip.to_string() == head)
}

async fn check_occupancy(repo_path: &str, branch: &str) -> Result<(), Kept> {
    let (path, name) = (repo_path.to_owned(), branch.to_owned());
    tauri::async_runtime::spawn_blocking(move || check_reservations(&path, &name))
        .await
        .map_err(git_error)??;
    let entries = list_worktrees_cli(Path::new(repo_path))
        .await
        .map_err(git_error)?;
    if let Some(entry) = entries
        .into_iter()
        .find(|w| w.branch.as_deref() == Some(branch))
    {
        return Err(Kept::CheckedOutElsewhere { path: entry.path });
    }
    Ok(())
}

// Rebase and bisect can reserve a branch even though the checkout is
// temporarily detached. update-ref alone would bypass this porcelain guard.
fn reserved(git_dir: &Path, branch: &str) -> Result<bool, Kept> {
    let reference = format!("refs/heads/{branch}");
    for file in [
        "rebase-merge/head-name",
        "rebase-apply/head-name",
        "rebase-merge/update-refs",
        "BISECT_START",
    ] {
        let path = git_dir.join(file);
        match path.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Ok(meta) if meta.is_file() && meta.len() <= 1024 * 1024 => {}
            _ => return Err(Kept::Changed),
        }
        let contents = std::fs::read_to_string(path).map_err(|_| Kept::Changed)?;
        if contents
            .lines()
            .any(|line| line == reference || (file == "BISECT_START" && line == branch))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn check_reservations(repo_path: &str, branch: &str) -> Result<(), Kept> {
    let repo = crate::git::open_repo(repo_path).map_err(git_error)?;
    if reserved(repo.path(), branch)? {
        return Err(Kept::CheckedOutElsewhere {
            path: repo_path.to_owned(),
        });
    }
    for id in repo.worktrees().map_err(git_error)?.iter() {
        let id = id.ok_or(Kept::Changed)?;
        if reserved(&repo.commondir().join("worktrees").join(id), branch)? {
            let tree = repo.find_worktree(id).map_err(git_error)?;
            return Err(Kept::CheckedOutElsewhere {
                path: tree.path().to_string_lossy().into_owned(),
            });
        }
    }
    Ok(())
}

/// The old OID is checked by Git under its ref lock. A standalone branch -D
/// could otherwise delete a different tip written after the last review.
async fn delete_if_unchanged(repo_path: &str, reference: &str, head: &str) -> Result<(), Kept> {
    let (out, _) = run_git(
        Path::new(repo_path),
        &["update-ref", "--no-deref", "-d", reference, head],
        None,
    )
    .await
    .map_err(git_error)?;
    if out.status.success() {
        Ok(())
    } else if !still_reviewed(repo_path, reference, head) {
        Err(Kept::Changed)
    } else {
        Err(git_error(out.stderr))
    }
}

pub(super) async fn delete_reviewed_branch(
    repo_path: &str,
    branch: &str,
    head: &str,
    merge: Option<&super::removal::BranchMerge>,
    force: bool,
) -> Result<(), Kept> {
    let repo = Path::new(repo_path);
    let reference = format!("refs/heads/{branch}");
    if !still_reviewed(repo_path, &reference, head) {
        return Err(Kept::Changed);
    }
    if force {
        if merge.is_none_or(|m| m.merged) {
            return Err(Kept::Changed);
        }
        check_occupancy(repo_path, branch).await?;
        return delete_if_unchanged(repo_path, &reference, head).await;
    }
    // Never escalate an ordinary deletion. Git also protects branches in
    // use by another checkout during the removal of this worktree.
    let (out, _) = run_git(repo, &["branch", "-d", "--", branch], None)
        .await
        .map_err(git_error)?;
    if out.status.success() {
        return Ok(());
    }
    if let Err(occupied @ Kept::CheckedOutElsewhere { .. }) =
        check_occupancy(repo_path, branch).await
    {
        return Err(occupied);
    }
    if let Some(merge) = merge.filter(|m| !m.merged && out.stderr.contains("not fully merged")) {
        return Err(Kept::Unmerged {
            base: merge.base.clone(),
        });
    }
    Err(git_error(out.stderr))
}

fn has_local_config(repo_path: &str, branch: &str, section: &str) -> Result<bool, String> {
    let repo = crate::git::open_repo(repo_path)?;
    match repo.find_reference(&format!("refs/heads/{branch}")) {
        Ok(_) => return Ok(false), // The name has already been reused.
        Err(e) if e.code() == git2::ErrorCode::NotFound => {}
        Err(e) => return Err(e.to_string()),
    }
    let config = repo
        .config()
        .and_then(|c| c.open_level(git2::ConfigLevel::Local))
        .map_err(|e| e.to_string())?;
    let mut entries = config
        .entries(Some("^branch\\."))
        .map_err(|e| e.to_string())?;
    while let Some(entry) = entries.next() {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.name().and_then(|n| n.rsplit_once('.'));
        if entry.include_depth() == 0 && name.is_some_and(|(s, _)| s == section) {
            return Ok(true);
        }
    }
    Ok(false)
}

// update-ref only removes the reference. Match branch -D's cleanup of the
// exact local section, but only after conditional deletion succeeded.
pub(super) async fn cleanup_branch_config(repo_path: &str, branch: &str) -> Result<(), String> {
    let section = format!("branch.{branch}");
    if has_local_config(repo_path, branch, &section)? {
        let (out, _) = run_git(
            Path::new(repo_path),
            &["config", "--local", "--remove-section", &section],
            None,
        )
        .await?;
        if !out.status.success() {
            return Err(summarize_stderr(&out.stderr));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn conditional_delete_preserves_a_tip_written_after_the_last_check() {
        let root = std::env::temp_dir().join(format!("ccgui-ref-{}", uuid::Uuid::new_v4()));
        {
            let repo = git2::Repository::init(&root).unwrap();
            let sig = git2::Signature::now("test", "test@example.org").unwrap();
            let tree = repo
                .find_tree(repo.treebuilder(None).unwrap().write().unwrap())
                .unwrap();
            let reference = "refs/heads/review";
            let old = repo
                .commit(Some(reference), &sig, &sig, "first", &tree, &[])
                .unwrap();
            let new = repo
                .commit(
                    Some(reference),
                    &sig,
                    &sig,
                    "next",
                    &tree,
                    &[&repo.find_commit(old).unwrap()],
                )
                .unwrap();
            let result =
                delete_if_unchanged(root.to_str().unwrap(), reference, &old.to_string()).await;
            assert!(matches!(result, Err(Kept::Changed)));
            assert_eq!(repo.refname_to_id(reference).unwrap(), new);
        }
        std::fs::remove_dir_all(&root).unwrap();
    }
}
