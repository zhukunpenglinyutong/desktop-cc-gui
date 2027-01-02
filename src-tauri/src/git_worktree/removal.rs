use super::{is_plain_dir, validate_linked_checkout};
use crate::git::{repository_status, GitStatus};
use git2::{Oid, Repository};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs::Metadata;
use std::path::Path;

const CHANGED: &str = "WORKTREE_CHANGED";

#[derive(Serialize)]
pub(super) struct BranchMerge {
    pub(super) base: String,
    pub(super) merged: bool,
    #[serde(skip)]
    base_oid: Oid,
}

/// Match the reference used by git branch -d, including the HEAD fallback
/// for a missing upstream. HEAD belongs to the invoking parent checkout.
fn branch_merge(parent: &str, name: &str, tip: Oid) -> Option<BranchMerge> {
    let repo = crate::git::open_repo(parent).ok()?;
    let branch = repo.find_branch(name, git2::BranchType::Local).ok()?;
    if branch.get().target() != Some(tip) {
        return None;
    }
    let reference = match branch.upstream() {
        Ok(upstream) => upstream.into_reference(),
        Err(e) if e.code() == git2::ErrorCode::NotFound => repo.head().ok()?,
        Err(_) => return None,
    };
    let base_oid = reference.peel_to_commit().ok()?.id();
    let base = reference.shorthand()?.to_owned();
    let merged = tip == base_oid || repo.graph_descendant_of(base_oid, tip).ok()?;
    Some(BranchMerge {
        base,
        merged,
        base_oid,
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemovalStatus {
    #[serde(flatten)]
    pub(super) status: GitStatus,
    pub(super) head: String,
    pub(super) head_saved: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) branch_merge: Option<BranchMerge>,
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

fn checkout_gitfile(target: &Path) -> Result<Metadata, String> {
    let gitfile = target
        .join(".git")
        .symlink_metadata()
        .map_err(|_| CHANGED)?;
    if !is_plain_dir(target) || !gitfile.is_file() {
        return Err(CHANGED.into());
    }
    Ok(gitfile)
}

fn hash_metadata(hash: &mut Sha256, meta: &Metadata) -> Result<(), String> {
    hash.update([meta.is_dir() as u8, meta.is_symlink() as u8]);
    hash.update(meta.len().to_le_bytes());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        hash.update(meta.dev().to_le_bytes());
        hash.update(meta.ino().to_le_bytes());
    }
    let times = (meta.modified().map_err(|_| CHANGED)?, meta.created().ok());
    serde_json::to_writer(hash, &times).map_err(|_| CHANGED.into())
}

fn hash_path(hash: &mut Sha256, path: &Path) -> Result<(), String> {
    let name = path.as_os_str().as_encoded_bytes();
    hash.update(name.len().to_le_bytes());
    hash.update(name);
    match path.symlink_metadata() {
        Ok(meta) => hash_metadata(hash, &meta)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => hash.update(b"missing"),
        Err(_) => return Err(CHANGED.into()),
    }
    Ok(())
}

// A broken or conflicted index cannot provide a complete Git status. In
// that case bind directory-only consent to the linked checkout and its
// on-disk entries, including hidden paths. Never follow symlinks or accept
// a partial scan. Cap this fallback so a large build tree fails closed.
fn directory_revision(parent: &str, path: &str) -> Result<String, String> {
    const MAX_ENTRIES: usize = 32_768;
    let target = Path::new(path);
    let gitfile = checkout_gitfile(target)?;
    let repo = super::discovery::open_linked_checkout(parent, path)?;
    let mut hash = Sha256::new();
    hash_metadata(&mut hash, &gitfile)?;
    hash.update(repo.refname_to_id("HEAD").map_err(|_| CHANGED)?.as_bytes());
    for file in ["HEAD", "index", "locked"] {
        hash_path(&mut hash, &repo.path().join(file))?;
    }
    let mut entries = Vec::new();
    for entry in ignore::WalkBuilder::new(target)
        .standard_filters(false)
        .follow_links(false)
        .build()
    {
        if entries.len() >= MAX_ENTRIES {
            return Err(CHANGED.into());
        }
        entries.push(entry.map_err(|_| CHANGED)?.into_path());
    }
    entries.sort_unstable();
    for path in entries {
        hash_path(&mut hash, &path)?;
    }
    Ok(format!("directory:{:x}", hash.finalize()))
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
    // A locked checkout can only be removed via directory-only consent.
    let locked = repo.path().join("locked");
    let branch_merge = branch
        .filter(|_| matches!(locked.try_exists(), Ok(false)))
        .and_then(|name| branch_merge(parent, name, head));

    // The UI confirms a particular checkout and set of changes. Include
    // changed-file metadata so edits to an already dirty path invalidate it.
    let mut hash = Sha256::new();
    hash.update(repo.path().as_os_str().as_encoded_bytes());
    hash.update(head.as_bytes());
    hash.update([head_saved as u8]);
    hash_metadata(&mut hash, &gitfile)?;
    hash_path(&mut hash, &locked)?;
    // A force-delete decision is tied to both sides of the reviewed comparison.
    serde_json::to_writer(&mut hash, &branch_merge).map_err(|_| CHANGED)?;
    if let Some(merge) = &branch_merge {
        hash.update(merge.base_oid.as_bytes());
    }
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
        hash_path(&mut hash, &target.join(&file.path))?;
    }
    if repo.refname_to_id("HEAD").ok() != Some(head) {
        return Err(CHANGED.into());
    }
    Ok(RemovalStatus {
        status,
        head: head.to_string(),
        head_saved,
        branch_merge,
        revision: format!("{:x}", hash.finalize()),
    })
}

#[derive(Serialize)]
#[serde(untagged)]
pub enum RemovalReview {
    Complete(RemovalStatus),
    Directory { revision: String },
}

impl RemovalReview {
    pub(super) fn revision(&self) -> &str {
        match self {
            Self::Complete(status) => &status.revision,
            Self::Directory { revision } => revision,
        }
    }
}

#[tauri::command]
pub async fn git_worktree_removal_status(
    repo_path: String,
    worktree_path: String,
    allow_directory_review: Option<bool>,
) -> Result<RemovalReview, String> {
    tauri::async_runtime::spawn_blocking(move || match inspect(&repo_path, &worktree_path) {
        Ok(status) => Ok(RemovalReview::Complete(status)),
        Err(_) if allow_directory_review == Some(true) => {
            let revision = directory_revision(&repo_path, &worktree_path)?;
            Ok(RemovalReview::Directory { revision })
        }
        Err(error) => Err(error),
    })
    .await
    .map_err(|e| e.to_string())?
}
