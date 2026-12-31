use super::{run_git, summarize_stderr, WorktreeInfo};
use std::path::Path;

/// Parses `git worktree list --porcelain`. The first block is the main
/// worktree. `locked [reason]` and `prunable` lines follow the block they
/// belong to (git ≥ 2.36 prints reasons inline).
pub fn parse_worktree_porcelain(text: &str) -> Vec<WorktreeInfo> {
    let mut out: Vec<WorktreeInfo> = Vec::new();
    let mut cur: Option<WorktreeInfo> = None;
    for line in text.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            if let Some(done) = cur.take() {
                out.push(done);
            }
            cur = Some(WorktreeInfo {
                path: path.to_string(),
                registered_paths: Vec::new(),
                branch: None,
                head: String::new(),
                is_main: out.is_empty(),
                locked: false,
                lock_reason: None,
                prunable: false,
            });
            continue;
        }
        let Some(w) = cur.as_mut() else { continue };
        if let Some(head) = line.strip_prefix("HEAD ") {
            w.head = head.to_string();
        } else if let Some(reference) = line.strip_prefix("branch ") {
            w.branch = Some(
                reference
                    .strip_prefix("refs/heads/")
                    .unwrap_or(reference)
                    .to_string(),
            );
        } else if line == "detached" {
            w.branch = None;
        } else if line == "locked" {
            w.locked = true;
        } else if let Some(reason) = line.strip_prefix("locked ") {
            w.locked = true;
            w.lock_reason = Some(reason.to_string());
        } else if line == "prunable" || line.starts_with("prunable ") {
            w.prunable = true;
        }
    }
    if let Some(done) = cur.take() {
        out.push(done);
    }
    out
}

pub(super) fn same_path(a: &str, b: &str) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a.trim_end_matches(['/', '\\']) == b.trim_end_matches(['/', '\\']),
    }
}

/// Canonicalize each local path once, without holding the database lock
/// across filesystem operations. Never probe a remote workspace locally.
pub(super) fn mark_registered(
    db: &crate::db::Db,
    entries: &mut [WorktreeInfo],
) -> Result<(), String> {
    let mut aliases = std::collections::HashMap::<_, Vec<String>>::new();
    for path in db.local_workspace_paths()? {
        if let Ok(key) = std::fs::canonicalize(&path) {
            aliases.entry(key).or_default().push(path);
        }
    }
    for entry in entries {
        if let Ok(key) = std::fs::canonicalize(&entry.path) {
            if let Some(paths) = aliases.get(&key) {
                entry.registered_paths = paths.clone();
            }
        }
    }
    Ok(())
}

pub(crate) fn ensure_unregistered(db: &crate::db::Db, path: &str) -> Result<(), String> {
    let target = std::fs::canonicalize(path).map_err(|_| "WORKTREE_CHANGED")?;
    for registered in db.local_workspace_paths()? {
        if registered == path || std::fs::canonicalize(registered).is_ok_and(|p| p == target) {
            return Err("WORKTREE_CHANGED".into());
        }
    }
    Ok(())
}

/// The two-way association with the parent is independent of HEAD, the
/// current branch and the state of the index.
pub(super) fn open_linked_checkout(parent: &str, path: &str) -> Result<git2::Repository, String> {
    const CHANGED: &str = "WORKTREE_CHANGED";
    if !Path::new(path).is_absolute() {
        return Err(CHANGED.into());
    }
    let repo = crate::git::open_repo(parent)?;
    let target = git2::Repository::open(path).map_err(|_| CHANGED)?;
    if repo.is_worktree()
        || !target.is_worktree()
        || repo.commondir().canonicalize().map_err(|_| CHANGED)?
            != target.commondir().canonicalize().map_err(|_| CHANGED)?
    {
        return Err(CHANGED.into());
    }
    let linked = git2::Worktree::open_from_repository(&target).map_err(|_| CHANGED)?;
    linked.validate().map_err(|_| CHANGED)?;
    if !same_path(&linked.path().to_string_lossy(), path) {
        return Err(CHANGED.into());
    }
    Ok(target)
}

pub(crate) fn validate_linked_checkout(
    parent: &str,
    path: &str,
    branch: Option<&str>,
) -> Result<(), String> {
    const CHANGED: &str = "WORKTREE_CHANGED";
    let target = open_linked_checkout(parent, path)?;
    let head = target.head().map_err(|_| CHANGED)?;
    let current = if head.is_branch() {
        Some(
            head.name()
                .and_then(|s| s.strip_prefix("refs/heads/"))
                .ok_or(CHANGED)?,
        )
    } else {
        None
    };
    if current != branch {
        return Err(CHANGED.into());
    }
    Ok(())
}

pub(super) async fn list_worktrees_cli(repo: &Path) -> Result<Vec<WorktreeInfo>, String> {
    let (out, _) = run_git(repo, &["worktree", "list", "--porcelain"], None).await?;
    if !out.status.success() {
        return Err(summarize_stderr(&out.stderr));
    }
    Ok(parse_worktree_porcelain(&out.stdout))
}
