use super::{open_repo, status::head_branch_label, GitCommitExpectation};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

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
    stage(&repo, &mut index, files, None)?;
    index.write().map_err(|e| e.to_string())
}

fn stage(
    repo: &git2::Repository,
    index: &mut git2::Index,
    files: &[String],
    deletions: Option<&HashSet<&String>>,
) -> Result<(), String> {
    let workdir = repo.workdir().ok_or("bare repository")?;
    for file in files {
        let path = Path::new(file);
        let absent = match fs::symlink_metadata(workdir.join(path)) {
            Ok(_) => false,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
            Err(e) => return Err(e.to_string()),
        };
        if deletions.is_some_and(|reviewed| reviewed.contains(file) != absent) {
            return Err("GIT_COMMIT_CHANGED".into());
        }
        if absent {
            index.remove_path(path)
        } else {
            index.add_path(path)
        }
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub(super) fn git_unstage_blocking(path: &str, files: &[String]) -> Result<(), String> {
    let gate = repo_write_gate(path);
    let _queued = gate.lock();
    let repo = open_repo(path)?;
    let parent = head_commit(&repo)?;
    let mut index = repo.index().map_err(|e| e.to_string())?;
    unstage(&mut index, parent.as_ref(), files)?;
    index.write().map_err(|e| e.to_string())
}

fn head_commit(repo: &git2::Repository) -> Result<Option<git2::Commit<'_>>, String> {
    match repo.head() {
        Ok(head) => head.peel_to_commit().map(Some).map_err(|e| e.to_string()),
        Err(e) if e.code() == git2::ErrorCode::UnbornBranch => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

fn unstage(
    index: &mut git2::Index,
    parent: Option<&git2::Commit>,
    files: &[String],
) -> Result<(), String> {
    let tree = parent
        .map(git2::Commit::tree)
        .transpose()
        .map_err(|e| e.to_string())?;
    for file in files {
        let path = Path::new(file);
        let entry = match tree.as_ref().map(|tree| tree.get_path(path)).transpose() {
            Ok(entry) => entry,
            Err(e) if e.code() == git2::ErrorCode::NotFound => None,
            Err(e) => return Err(e.to_string()),
        };
        if let Some(entry) = entry {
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
        } else if index.get_path(path, 0).is_some() {
            index.remove_path(path).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

// A directory can be an independent repository even when the parent lists
// it as a single untracked item. Never follow links or replace a directory.
fn check_discard_path(workdir: &Path, file: &Path, tracked: bool) -> Result<(), String> {
    let mut path = workdir.to_owned();
    let target = workdir.join(file);
    for component in file.components() {
        if !matches!(component, std::path::Component::Normal(_)) {
            return Err("GIT_DISCARD_UNSAFE".into());
        }
        path.push(component);
        match fs::symlink_metadata(&path) {
            Ok(meta) if path == target && meta.is_file() => (),
            Ok(meta)
                if path != target
                    && meta.is_dir()
                    && matches!(path.join(".git").try_exists(), Ok(false)) =>
            {
                ()
            }
            Err(e) if tracked && e.kind() == std::io::ErrorKind::NotFound => (),
            _ => return Err("GIT_DISCARD_UNSAFE".into()),
        }
    }
    Ok(())
}

pub(crate) fn git_discard_blocking(path: &str, files: &[String]) -> Result<(), String> {
    let gate = repo_write_gate(path);
    let _queued = gate.lock();
    let repo = open_repo(path)?;
    let workdir = repo.workdir().ok_or("bare repository")?;
    let mut index = repo.index().map_err(|e| e.to_string())?;
    let mut untracked = None;
    let mut mutated = false;
    let result = (|| -> Result<(), String> {
        for file in files {
            let file_path = Path::new(file);
            let entry = index.get_path(file_path, 0);
            check_discard_path(workdir, file_path, entry.is_some())?;
            if let Some(entry) = entry {
                if entry.mode == u32::from(git2::FileMode::Commit)
                    || super::status::is_skip_worktree(Some(&index), file)
                {
                    return Err("GIT_DISCARD_UNSAFE".into());
                }
                let mut checkout = git2::build::CheckoutBuilder::new();
                checkout.disable_pathspec_match(true).path(file).force();
                repo.checkout_index(Some(&mut index), Some(&mut checkout))
                    .map_err(|e| e.to_string())?;
            } else {
                // Only remove a regular file still listed by this repository.
                if untracked.is_none() {
                    untracked = Some(
                        super::repository_status(&repo, false)?
                            .untracked
                            .into_iter()
                            .filter(|f| f.discardable)
                            .map(|f| f.path)
                            .collect::<HashSet<_>>(),
                    );
                }
                if !untracked.as_mut().is_some_and(|paths| paths.remove(file)) {
                    return Err("GIT_DISCARD_UNSAFE".into());
                }
                fs::remove_file(workdir.join(file_path)).map_err(|e| e.to_string())?;
            }
            mutated = true;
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
    let mut deleted = HashSet::new();
    for delta in diff.deltas() {
        let file = if delta.status() == git2::Delta::Deleted {
            delta.old_file()
        } else {
            delta.new_file()
        };
        let path = file.path_bytes().ok_or("GIT_COMMIT_CHANGED")?;
        if delta.status() == git2::Delta::Deleted {
            deleted.insert(path);
        }
        actual.insert(path);
    }
    if let Some(reviewed) = &expected.deletions {
        if deleted != reviewed.iter().map(|p| p.as_bytes()).collect() {
            return Err("GIT_COMMIT_CHANGED".into());
        }
    }
    if actual.is_empty() || actual != selected || expected.branch != head_branch_label(repo) {
        return Err("GIT_COMMIT_CHANGED".into());
    }
    Ok(())
}

/// Use Git's own index lock protocol across the entire read/verify/commit
/// sequence. A failed check or HEAD update drops only our pending index.
/// Never restore an old snapshot over another writer's changes.
struct PendingIndex {
    lock_path: PathBuf,
    index: git2::Index,
    published: bool,
}

impl PendingIndex {
    fn acquire(repo: &git2::Repository) -> Result<Self, String> {
        let lock_path = repo.path().join("index.lock");
        if lock_path.try_exists().map_err(|e| e.to_string())? {
            return Err("GIT_WRITE_BUSY".into());
        }
        // libgit2 can open an absent index, but not a zero-byte lock file.
        let index = git2::Index::open(&lock_path).map_err(|e| e.to_string())?;
        let mut lock = fs::File::create_new(&lock_path).map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists => "GIT_WRITE_BUSY".into(),
            _ => e.to_string(),
        })?;
        let mut pending = Self {
            lock_path,
            index,
            published: false,
        };
        match fs::File::open(repo.path().join("index")) {
            Ok(mut original) => {
                std::io::copy(&mut original, &mut lock).map_err(|e| e.to_string())?;
                lock.set_modified(
                    original
                        .metadata()
                        .and_then(|m| m.modified())
                        .map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?;
                pending.index.read(true).map_err(|e| e.to_string())?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                pending.index.clear().map_err(|e| e.to_string())?
            }
            Err(e) => return Err(e.to_string()),
        };
        Ok(pending)
    }

    fn prepare(
        &mut self,
        repo: &git2::Repository,
        candidate: &git2::Index,
        plan: &GitCommitExpectation,
        tree: git2::Oid,
    ) -> Result<(), String> {
        // Copy only touched entries. The repository-bound candidate uses
        // core.filemode, core.symlinks and core.ignorecase while staging.
        for file in plan.to_stage.iter().chain(&plan.to_unstage) {
            let path = Path::new(file);
            if let Some(entry) = candidate.get_path(path, 0) {
                self.index.add(&entry).map_err(|e| e.to_string())?;
            } else if self.index.get_path(path, 0).is_some() {
                self.index.remove_path(path).map_err(|e| e.to_string())?;
            }
        }
        if self.index.write_tree_to(repo).map_err(|e| e.to_string())? != tree {
            return Err("GIT_COMMIT_CHANGED".into());
        }
        repo.set_index(&mut self.index).map_err(|e| e.to_string())?;
        self.index.write().map_err(|e| e.to_string())
    }

    fn publish(mut self, repo: &git2::Repository, oid: git2::Oid) -> Result<(), String> {
        fs::rename(&self.lock_path, repo.path().join("index"))
            .map_err(|e| format!("GIT_COMMIT_INDEX_FAILED:{oid} ({e})"))?;
        self.published = true;
        Ok(())
    }
}

impl Drop for PendingIndex {
    fn drop(&mut self) {
        if !self.published {
            let _ = fs::remove_file(&self.lock_path);
        }
    }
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
    let plan = expected.filter(|p| !p.to_stage.is_empty() || !p.to_unstage.is_empty());
    let mut pending = plan.map(|_| PendingIndex::acquire(&repo)).transpose()?;
    let parent = head_commit(&repo)?;
    let mut index = repo.index().map_err(|e| e.to_string())?;
    if let Some(plan) = plan {
        let selected: HashSet<_> = plan.files.iter().collect();
        if plan.branch != head_branch_label(&repo)
            || index.has_conflicts()
            || plan.to_stage.iter().any(|f| !selected.contains(f))
            || plan.to_unstage.iter().any(|f| selected.contains(f))
        {
            return Err("GIT_COMMIT_CHANGED".into());
        }
        // Even a confirmed unstage must not remove the only remaining copy
        // if the working file was deleted in another window.
        let workdir = repo.workdir().ok_or("bare repository")?;
        for file in &plan.to_unstage {
            if index.get_path(Path::new(file), 0).is_some()
                && !fs::symlink_metadata(workdir.join(file))
                    .is_ok_and(|m| m.is_file() || m.is_symlink())
            {
                return Err("GIT_COMMIT_CHANGED".into());
            }
        }
        unstage(&mut index, parent.as_ref(), &plan.to_unstage)?;
        let deletions = plan.deletions.iter().flatten().collect();
        stage(&repo, &mut index, &plan.to_stage, Some(&deletions))?;
    }
    let tree_id = index.write_tree().map_err(|e| e.to_string())?;
    let tree = repo.find_tree(tree_id).map_err(|e| e.to_string())?;
    let sig = repo
        .signature()
        .map_err(|e| format!("git identity not configured (user.name/user.email): {e}"))?;
    if let (Some(lock), Some(plan)) = (pending.as_mut(), plan) {
        lock.prepare(&repo, &index, plan, tree_id)?;
    }
    if let Some(expected) = expected {
        verify_commit(&repo, parent.as_ref(), &tree, expected)?;
    }
    let parents: Vec<&git2::Commit> = parent.iter().collect();
    let oid = repo
        .commit(Some("HEAD"), &sig, &sig, trimmed, &tree, &parents)
        .map_err(|e| e.to_string())?;
    if let Some(lock) = pending {
        lock.publish(&repo, oid)?;
    }
    Ok(oid.to_string())
}

#[cfg(test)]
mod tests;
