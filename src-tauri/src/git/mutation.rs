use super::{open_repo, status::head_branch_label, GitCommitExpectation};
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// Index and ref writers used to queue on the IPC main thread. Off it, two
/// clicks in the changes panel (stage while an unstage is in flight) overlap,
/// and libgit2 fails the loser with "the index is locked". One gate per
/// repository path queues them instead; separate worktrees keep separate
/// gates because each has its own index.
pub(super) fn repo_write_gate(path: &str) -> std::sync::Arc<parking_lot::Mutex<()>> {
    static GATES: std::sync::OnceLock<
        parking_lot::Mutex<HashMap<std::path::PathBuf, std::sync::Arc<parking_lot::Mutex<()>>>>,
    > = std::sync::OnceLock::new();
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| std::path::PathBuf::from(path));
    let mut gates = GATES.get_or_init(Default::default).lock();
    std::sync::Arc::clone(gates.entry(key).or_default())
}

pub(super) fn git_stage_blocking(path: &str, files: &[String]) -> Result<(), String> {
    let gate = repo_write_gate(path);
    let _queued = gate.lock();
    let repo = open_repo(path)?;
    let mut index = repo.index().map_err(|e| e.to_string())?;
    for file in files {
        let file_path = std::path::Path::new(file);
        if repo
            .workdir()
            .map(|w| w.join(file_path))
            .map(|p| p.exists())
            .unwrap_or(false)
        {
            index.add_path(file_path).map_err(|e| e.to_string())?;
        } else {
            index.remove_path(file_path).map_err(|e| e.to_string())?;
        }
    }
    index.write().map_err(|e| e.to_string())
}

pub(super) fn git_unstage_blocking(path: &str, files: &[String]) -> Result<(), String> {
    let gate = repo_write_gate(path);
    let _queued = gate.lock();
    let repo = open_repo(path)?;
    let head = repo.head().and_then(|h| h.peel_to_commit());
    let mut index = repo.index().map_err(|e| e.to_string())?;
    match head {
        Ok(commit) => {
            let tree = commit.tree().map_err(|e| e.to_string())?;
            for file in files {
                let file_path = std::path::Path::new(file);
                match tree.get_path(file_path) {
                    Ok(entry) => {
                        index
                            .add(&git2::IndexEntry {
                                ctime: git2::IndexTime::new(0, 0),
                                mtime: git2::IndexTime::new(0, 0),
                                dev: 0,
                                ino: 0,
                                mode: entry.filemode() as u32,
                                uid: 0,
                                gid: 0,
                                file_size: 0,
                                id: entry.id(),
                                flags: 0,
                                flags_extended: 0,
                                path: file.as_bytes().to_vec(),
                            })
                            .map_err(|e| e.to_string())?;
                    }
                    Err(_) => {
                        // Not in HEAD: staged-new file -> remove from index.
                        let _ = index.remove_path(file_path);
                    }
                }
            }
        }
        Err(_) => {
            // No HEAD yet: clearing the index for these files un-stages them.
            for file in files {
                let _ = index.remove_path(std::path::Path::new(file));
            }
        }
    }
    index.write().map_err(|e| e.to_string())
}

/// Discard worktree changes (the panel's 撤销更改), matching
/// `git restore --worktree` + `git clean -f`: a path present in the index
/// restores from the index — so hunks already staged survive — while an
/// untracked path is deleted from disk. Staged deletions (in HEAD, removed
/// from the index) are not offered discard in the UI; here they are a no-op.
pub(crate) fn git_discard_blocking(path: &str, files: &[String]) -> Result<(), String> {
    let gate = repo_write_gate(path);
    let _queued = gate.lock();
    let repo = open_repo(path)?;
    let workdir = repo
        .workdir()
        .ok_or_else(|| "bare repository".to_string())?;
    let mut index = repo.index().map_err(|e| e.to_string())?;
    let mut mutated = false;
    let result = (|| -> Result<(), String> {
        for file in files {
            let file_path = Path::new(file);
            if index.get_path(file_path, 0).is_some() {
                let mut checkout = git2::build::CheckoutBuilder::new();
                checkout.path(file).force();
                repo.checkout_index(Some(&mut index), Some(&mut checkout))
                    .map_err(|e| e.to_string())?;
                mutated = true;
            } else {
                let abs = workdir.join(file_path);
                if abs.is_dir() {
                    std::fs::remove_dir_all(&abs).map_err(|e| e.to_string())?;
                    mutated = true;
                } else if abs.exists() {
                    std::fs::remove_file(&abs).map_err(|e| e.to_string())?;
                    mutated = true;
                }
            }
        }
        Ok(())
    })();
    if mutated {
        super::vcs_cache::invalidate_workspace_vcs_metadata(Path::new(path));
    }
    result
}

/// Compare the immutable trees used by commit, not a second read of the index.
/// Raw Git paths keep filenames that cannot be represented by the UI distinct.
fn verify_commit(
    repo: &git2::Repository,
    parent: Option<&git2::Commit>,
    tree: &git2::Tree,
    expected: &GitCommitExpectation,
) -> Result<(), String> {
    let base = parent
        .map(git2::Commit::tree)
        .transpose()
        .map_err(|e| e.to_string())?;
    let diff = repo
        .diff_tree_to_tree(base.as_ref(), Some(tree), None)
        .map_err(|e| e.to_string())?;
    let selected: HashSet<_> = expected.files.iter().map(|path| path.as_bytes()).collect();
    let mut actual = HashSet::new();
    for delta in diff.deltas() {
        let file = if delta.status() == git2::Delta::Deleted {
            delta.old_file()
        } else {
            delta.new_file()
        };
        actual.insert(file.path_bytes().ok_or("GIT_COMMIT_CHANGED")?);
    }
    if actual.is_empty() || actual != selected || expected.branch != head_branch_label(repo) {
        return Err("GIT_COMMIT_CHANGED".into());
    }
    Ok(())
}

pub(super) fn git_commit_blocking(
    path: &str,
    message: &str,
    expected: Option<&GitCommitExpectation>,
) -> Result<String, String> {
    let gate = repo_write_gate(path);
    let _queued = gate.lock();
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return Err("empty commit message".to_string());
    }
    let repo = open_repo(path)?;
    let mut index = repo.index().map_err(|e| e.to_string())?;
    let tree_id = index.write_tree().map_err(|e| e.to_string())?;
    let tree = repo.find_tree(tree_id).map_err(|e| e.to_string())?;
    let sig = repo
        .signature()
        .map_err(|e| format!("git identity not configured (user.name/user.email): {e}"))?;
    let parent = match repo.head() {
        Ok(head) => Some(head.peel_to_commit().map_err(|e| e.to_string())?),
        Err(e) if e.code() == git2::ErrorCode::UnbornBranch => None,
        Err(e) => return Err(e.to_string()),
    };
    if let Some(expected) = expected {
        verify_commit(&repo, parent.as_ref(), &tree, expected)?;
    }
    let parents: Vec<&git2::Commit> = parent.iter().collect();
    let oid = repo
        .commit(Some("HEAD"), &sig, &sig, trimmed, &tree, &parents)
        .map_err(|e| e.to_string())?;
    Ok(oid.to_string())
}

#[cfg(test)]
mod tests;
