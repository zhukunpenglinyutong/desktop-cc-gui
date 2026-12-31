//! Git IPC commands and public response types. Keep libgit2 walks, index
//! writes and network activity on their existing blocking workers.
mod branches;
mod diff;
mod mutation;
mod remote;
mod repository;
mod status;
mod tree;
mod vcs_cache;

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use branches::{git_branches_blocking, git_checkout_blocking, git_create_branch_blocking};
use diff::{git_diff_blocking, git_diff_images_blocking};
use mutation::{
    git_commit_blocking, git_discard_blocking, git_stage_blocking, git_unstage_blocking,
};
use remote::{git_pull_blocking, git_push_blocking};
pub(crate) use repository::open_repo;
use repository::{init_repository, workspace_owners_blocking};
pub use repository::{workspace_vcs_metadata, WorkspaceVcsMetadata};
use status::git_status_blocking;
pub(crate) use status::{repository_status, INDEX_ENTRY_SKIP_WORKTREE};
pub use tree::file_tree_colors;
use tree::{repository_summaries_blocking, tree_status_blocking, TreeSnapshots};
pub(crate) use vcs_cache::{invalidate_workspace_vcs_metadata, workspace_vcs_metadata_cached};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitFileEntry {
    pub path: String,
    pub status: String, // "modified" | "added" | "deleted" | "renamed" | "typechange"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub additions: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deletions: Option<usize>,
    pub discardable: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitStatus {
    pub branch: String,
    pub staged: Vec<GitFileEntry>,
    pub unstaged: Vec<GitFileEntry>,
    pub untracked: Vec<GitFileEntry>,
    /// Commits the branch is ahead of / behind its upstream; `None` when the
    /// branch has no upstream (or HEAD is detached/unborn).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ahead: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub behind: Option<usize>,
}

/// The changes panel's reviewed commit scope. Older clients omit it.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitCommitExpectation {
    pub branch: String,
    pub files: Vec<String>,
    #[serde(default)]
    pub to_stage: Vec<String>,
    #[serde(default)]
    pub to_unstage: Vec<String>,
    /// Older clients reviewed paths only. An explicit empty list permits no deletion.
    pub deletions: Option<Vec<String>>,
}

/// Compact status for a directory that is itself a Git worktree root,
/// rendered inline in the file tree. Unlike `GitStatus` it carries no file
/// paths or diff stats — only the branch plus change counts.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepositorySummary {
    pub path: String,
    pub branch: String,
    pub changed: usize,
    pub untracked: usize,
}

/// Sidebar row icon source: the GitHub account behind a workspace's `origin`
/// remote. Only github.com remotes resolve — a local-only repo, a GitLab /
/// Gitee remote, or a missing origin is omitted so the row keeps its folder
/// icon instead of showing a guessed avatar.
#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceOwner {
    pub path: String,
    pub login: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitTreeLevel {
    pub path: String,
    pub files: Vec<String>,
    pub directories: Vec<String>,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitTreeStatus {
    pub repositories: Vec<RepositorySummary>,
    pub file_colors: HashMap<String, HashMap<String, String>>,
}

/// Both sides of an image change as base64 data URLs. A `None` side means the
/// file does not exist in that revision (added / deleted). Patch text is
/// useless for images — libgit2 only emits "Binary files … differ" — so the
/// diff view renders these instead.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitImageDiff {
    pub old: Option<String>,
    pub new: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchInfo {
    pub name: String,
    /// Remote-tracking branch (`origin/<name>`). Checkout materializes the
    /// local tracking branch instead of detaching HEAD.
    pub is_remote: bool,
}

#[tauri::command]
pub async fn git_repository_summaries(paths: Vec<String>) -> Vec<RepositorySummary> {
    tauri::async_runtime::spawn_blocking(move || repository_summaries_blocking(paths))
        .await
        .unwrap_or_default()
}

#[tauri::command]
pub async fn git_workspace_owners(paths: Vec<String>) -> Vec<WorkspaceOwner> {
    tauri::async_runtime::spawn_blocking(move || workspace_owners_blocking(paths))
        .await
        .unwrap_or_default()
}

#[tauri::command]
pub async fn git_file_colors(
    path: String,
    files: Vec<String>,
) -> Result<HashMap<String, String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        file_tree_colors(&path, &files)
            .into_iter()
            .map(|(file, color)| (file, color.to_string()))
            .collect()
    })
    .await
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn git_tree_status(levels: Vec<GitTreeLevel>) -> Result<GitTreeStatus, String> {
    tauri::async_runtime::spawn_blocking(move || {
        tree_status_blocking(levels, &mut TreeSnapshots::new(true))
    })
    .await
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn git_status(path: String) -> Result<GitStatus, String> {
    tauri::async_runtime::spawn_blocking(move || git_status_blocking(&path))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn git_diff(path: String, file: String, staged: bool) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || git_diff_blocking(&path, &file, staged))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn git_diff_images(
    path: String,
    file: String,
    staged: bool,
) -> Result<GitImageDiff, String> {
    tauri::async_runtime::spawn_blocking(move || git_diff_images_blocking(&path, &file, staged))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn git_stage(path: String, files: Vec<String>) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || git_stage_blocking(&path, &files))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn git_unstage(path: String, files: Vec<String>) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || git_unstage_blocking(&path, &files))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn git_discard(path: String, files: Vec<String>) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || git_discard_blocking(&path, &files))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn git_commit(
    path: String,
    message: String,
    expected: Option<GitCommitExpectation>,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        git_commit_blocking(&path, &message, expected.as_ref())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn git_push(path: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || git_push_blocking(&path))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn git_pull(path: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || git_pull_blocking(&path))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn git_branches(path: String) -> Result<Vec<BranchInfo>, String> {
    tauri::async_runtime::spawn_blocking(move || git_branches_blocking(&path))
        .await
        .map_err(|e| e.to_string())?
}

/// `git init` for a workspace the changes panel reported as NOT_A_REPO. The
/// initial branch follows the user's `init.defaultBranch`, like the CLI.
/// Unlike the other git commands this creates a repository where none
/// exists, so it keeps to the registered workspaces like the file tree's
/// create commands — the remote bridge routes here too.
#[tauri::command]
pub async fn git_init(
    db: tauri::State<'_, std::sync::Arc<crate::db::Db>>,
    path: String,
) -> Result<(), String> {
    let db = std::sync::Arc::clone(db.inner());
    tauri::async_runtime::spawn_blocking(move || {
        let allowed = crate::files::ensure_allowed(&path, &db)?;
        let path = dunce::simplified(&allowed)
            .to_str()
            .ok_or("invalid workspace path")?;
        let gate = mutation::repo_write_gate(path);
        let _queued = gate.lock();
        init_repository(path)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn git_checkout(path: String, branch: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || git_checkout_blocking(&path, &branch))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn git_create_branch(path: String, name: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || git_create_branch_blocking(&path, &name))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests;
