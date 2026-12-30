use super::{mutation::repo_write_gate, open_repo, BranchInfo};
use git2::Repository;

pub(crate) fn git_branches_blocking(path: &str) -> Result<Vec<BranchInfo>, String> {
    let repo = open_repo(path)?;
    // No is_current flag: consumers compare against the live status branch —
    // a cached flag here goes stale on external (CLI) checkouts.
    let mut out = Vec::new();
    // Locals first, then remote-tracking branches. A branch that only exists
    // on the remote (e.g. right after a fetch) must still be listed: hiding
    // it made the picker unable to find what the CLI/VSCode can see.
    for branch_type in [git2::BranchType::Local, git2::BranchType::Remote] {
        let branches = repo
            .branches(Some(branch_type))
            .map_err(|e| e.to_string())?;
        for branch in branches.flatten() {
            let (b, _) = branch;
            // `refs/remotes/origin/HEAD` is a symbolic alias for the remote
            // default branch, not a checkout target; listing it would offer a
            // dead row (`git_branch_set_upstream` on a phantom `HEAD` too).
            if b.get().target().is_none() {
                continue;
            }
            if let Ok(Some(name)) = b.name() {
                out.push(BranchInfo {
                    name: name.to_string(),
                    is_remote: branch_type == git2::BranchType::Remote,
                });
            }
        }
    }
    Ok(out)
}

/// Local branch name git creates for `origin/release/1.0`: the remote name
/// (the longest configured one that prefix-matches — remote names may contain
/// slashes) is stripped, the rest is the local name.
fn local_name_for_remote_branch(repo: &Repository, remote_shorthand: &str) -> Option<String> {
    let remotes = repo.remotes().ok()?;
    let remote = remotes
        .iter()
        .flatten()
        .filter(|name| {
            remote_shorthand.starts_with(*name)
                && remote_shorthand.as_bytes().get(name.len()) == Some(&b'/')
        })
        .max_by_key(|name| name.len())?;
    Some(remote_shorthand[remote.len() + 1..].to_string())
}

/// `git checkout <remote>/<branch>` semantics: switch to the local branch of
/// the same short name — creating it, tracking the remote, when absent. An
/// existing local branch wins untouched: it may hold local commits, so the
/// remote tip must never be forced onto it.
fn checkout_remote_branch(
    repo: &Repository,
    remote_shorthand: &str,
    remote: &git2::Branch<'_>,
) -> Result<(), String> {
    // Symbolic refs (origin/HEAD) have no target of their own and no local
    // branch to materialize.
    if remote.get().target().is_none() {
        return Err(format!("{remote_shorthand} is not a branch"));
    }
    let target = remote.get().peel_to_commit().map_err(|e| e.to_string())?;
    let local_name = local_name_for_remote_branch(repo, remote_shorthand)
        .ok_or_else(|| format!("no remote matches {remote_shorthand}"))?;
    let (mut local, created) = match repo.find_branch(&local_name, git2::BranchType::Local) {
        Ok(existing) => (existing, false),
        Err(_) => (
            repo.branch(&local_name, &target, false)
                .map_err(|e| e.to_string())?,
            true,
        ),
    };
    // Check out the branch actually being switched to: for an existing local
    // branch that is its own tip, not the remote's — the remote tip may lack
    // local commits, and checking it out would leave the worktree inconsistent
    // with HEAD.
    let checkout_commit = local.get().peel_to_commit().map_err(|e| e.to_string())?;
    if let Err(e) = repo.checkout_tree(checkout_commit.as_object(), None) {
        // The checkout failed (e.g. uncommitted edits in the way) and HEAD
        // stays put: drop the just-created branch instead of stranding it.
        if created {
            let _ = local.delete();
        }
        return Err(e.to_string());
    }
    if created {
        // Track only after a successful checkout: nothing to clean out of the
        // config when the branch above was deleted.
        local
            .set_upstream(Some(remote_shorthand))
            .map_err(|e| e.to_string())?;
    }
    repo.set_head(&format!("refs/heads/{local_name}"))
        .map_err(|e| e.to_string())
}

pub(crate) fn git_checkout_blocking(path: &str, branch: &str) -> Result<(), String> {
    let gate = repo_write_gate(path);
    let _queued = gate.lock();
    let repo = open_repo(path)?;
    // A remote-tracking branch never receives HEAD directly (that would
    // detach it): it is materialized as a local tracking branch instead.
    // A same-named local branch wins, matching `git checkout` resolution.
    if repo.find_branch(branch, git2::BranchType::Local).is_err() {
        if let Ok(remote) = repo.find_branch(branch, git2::BranchType::Remote) {
            return checkout_remote_branch(&repo, branch, &remote);
        }
    }
    let (object, reference) = repo
        .revparse_ext(branch)
        .map_err(|e| format!("unknown branch {branch}: {e}"))?;
    repo.checkout_tree(&object, None)
        .map_err(|e| e.to_string())?;
    match reference {
        Some(r) => repo
            .set_head(r.name().ok_or("invalid ref name")?)
            .map_err(|e| e.to_string()),
        None => repo
            .set_head_detached(object.id())
            .map_err(|e| e.to_string()),
    }
}

pub(super) fn git_create_branch_blocking(path: &str, name: &str) -> Result<(), String> {
    let gate = repo_write_gate(path);
    let _queued = gate.lock();
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("empty branch name".to_string());
    }
    let repo = open_repo(path)?;
    let head = repo
        .head()
        .and_then(|h| h.peel_to_commit())
        .map_err(|e| e.to_string())?;
    let branch = repo
        .branch(trimmed, &head, false)
        .map_err(|e| e.to_string())?;
    let refname = format!(
        "refs/heads/{}",
        branch.name().map_err(|e| e.to_string())?.unwrap_or(trimmed)
    );
    let object = head.as_object().clone();
    repo.checkout_tree(&object, None)
        .map_err(|e| e.to_string())?;
    repo.set_head(&refname).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests;
