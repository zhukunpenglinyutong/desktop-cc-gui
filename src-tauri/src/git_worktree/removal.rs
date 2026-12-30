use super::{is_plain_dir, validate_linked_checkout};
use crate::git::{repository_status, GitStatus};
use git2::{Oid, Repository};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::Path;

const CHANGED: &str = "WORKTREE_CHANGED";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemovalStatus {
    #[serde(flatten)]
    pub(super) status: GitStatus,
    pub(super) head: String,
    pub(super) head_saved: bool,
    pub(super) revision: String,
}

impl RemovalStatus {
    pub(super) fn dirty(&self) -> bool {
        !self.status.staged.is_empty()
            || !self.status.unstaged.is_empty()
            || !self.status.untracked.is_empty()
    }
}

// The worktree's own HEAD and reflog disappear on removal. A local branch,
// tag or remote-tracking branch must still reach the detached commit.
fn reachable(repo: &Repository, head: Oid) -> Result<bool, String> {
    for reference in repo.references().map_err(|_| CHANGED)? {
        let reference = reference.map_err(|_| CHANGED)?;
        if !(reference.is_branch() || reference.is_tag() || reference.is_remote()) {
            continue;
        }
        let Ok(commit) = reference.peel_to_commit() else {
            continue;
        };
        if commit.id() == head
            || repo
                .graph_descendant_of(commit.id(), head)
                .map_err(|_| CHANGED)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn checkout_gitfile(target: &Path) -> Result<std::fs::Metadata, String> {
    let gitfile = target
        .join(".git")
        .symlink_metadata()
        .map_err(|_| CHANGED)?;
    if !is_plain_dir(target) || !gitfile.is_file() {
        return Err(CHANGED.into());
    }
    Ok(gitfile)
}

/// A directory-only confirmation does not depend on a readable index,
/// branch name, or another ref retaining a detached commit.
pub(super) fn validate_force_target(parent: &str, path: &str) -> Result<(), String> {
    checkout_gitfile(Path::new(path))?;
    super::discovery::open_linked_checkout(parent, path)?;
    Ok(())
}

fn inspect(parent: &str, path: &str) -> Result<RemovalStatus, String> {
    let target = Path::new(path);
    let gitfile = checkout_gitfile(target)?;
    let repo = Repository::open(target).map_err(|_| CHANGED)?;
    let head = repo.refname_to_id("HEAD").map_err(|_| CHANGED)?;
    let detached = repo.head_detached().map_err(|_| CHANGED)?;
    let status = repository_status(&repo, true)?;
    let branch = (!detached).then_some(status.branch.as_str());
    validate_linked_checkout(parent, path, branch)?;
    let head_saved = !detached || reachable(&repo, head)?;

    // The UI confirms a particular checkout and set of changes. Include
    // changed-file metadata so edits to an already dirty path invalidate it.
    let mut hash = Sha256::new();
    hash.update(repo.path().as_os_str().as_encoded_bytes());
    hash.update(head.as_bytes());
    serde_json::to_writer(&mut hash, &gitfile.modified().map_err(|_| CHANGED)?)
        .map_err(|e| e.to_string())?;
    // Different staged blobs can have identical line counts and worktree metadata.
    if !status.staged.is_empty() {
        for entry in repo.index().map_err(|_| CHANGED)?.iter() {
            hash.update(&entry.path);
            hash.update(entry.id.as_bytes());
            hash.update(entry.mode.to_le_bytes());
        }
    }
    serde_json::to_writer(&mut hash, &status).map_err(|e| e.to_string())?;
    for file in status
        .staged
        .iter()
        .chain(&status.unstaged)
        .chain(&status.untracked)
    {
        match target.join(&file.path).symlink_metadata() {
            Ok(meta) => {
                hash.update(meta.len().to_le_bytes());
                serde_json::to_writer(&mut hash, &meta.modified().map_err(|_| CHANGED)?)
                    .map_err(|e| e.to_string())?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => hash.update(b"missing"),
            Err(_) => return Err(CHANGED.into()),
        }
    }
    if repo.refname_to_id("HEAD").ok() != Some(head) {
        return Err(CHANGED.into());
    }
    Ok(RemovalStatus {
        status,
        head: head.to_string(),
        head_saved,
        revision: format!("{:x}", hash.finalize()),
    })
}

#[tauri::command]
pub async fn git_worktree_removal_status(
    repo_path: String,
    worktree_path: String,
) -> Result<RemovalStatus, String> {
    tauri::async_runtime::spawn_blocking(move || inspect(&repo_path, &worktree_path))
        .await
        .map_err(|e| e.to_string())?
}
