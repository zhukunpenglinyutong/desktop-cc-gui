//! git worktree lifecycle: create (progress events + cancellation), remove,
//! list, branch-merged check, and GitHub PR preview resolution.
//!
//! Mutating ops run through the git CLI: a fetch/worktree-add subprocess is
//! killable (cancel), and its stderr is the mature error wording users
//! already know from the terminal. The worktree list also comes from the CLI
//! (`--porcelain`): git2's worktree API cannot report the *main* worktree's
//! branch or lock state uniformly. Other reads (branch existence, merged
//! check) use git2 like the rest of git.rs.

mod branch_removal;
mod cli;
mod create;
mod discovery;
mod pull_request;
mod registration;
pub mod removal;
mod target;

use cli::{run_git, summarize_stderr};
use create::run_create;
use discovery::list_worktrees_cli;
pub use discovery::parse_worktree_porcelain;
pub(crate) use discovery::{ensure_unregistered, validate_linked_checkout};
pub use pull_request::{github_owner_repo, parse_pr_input};
use removal::{git_worktree_removal_status, RemovalReview};
use target::{is_plain_dir, TargetLease};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::Emitter;
use tokio::sync::Notify;

pub const CREATE_PROGRESS_EVENT: &str = "worktree://create-progress";

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeInfo {
    pub path: String,
    /// Original local workspace keys for this checkout, including symlink aliases.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub registered_paths: Vec<String>,
    /// Local branch checked out there; None when detached.
    pub branch: Option<String>,
    pub head: String,
    pub is_main: bool,
    pub locked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lock_reason: Option<String>,
    /// git 判定该 worktree 目录已丢失（prunable）；侧栏据此渲染「目录已丢失」态。
    pub prunable: bool,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeCreateArgs {
    /// Parent repo (main checkout) the worktree is added to.
    pub repo_path: String,
    /// Sidebar parent row; registration happens in the register stage.
    pub parent_workspace_id: String,
    pub branch: String,
    pub worktree_path: String,
    /// New-branch flow: base the branch starts from (e.g. "origin/main").
    pub base_ref: Option<String>,
    /// PR flow: fetch refs/pull/<n>/head into `branch` first.
    pub pr_number: Option<u64>,
    /// PR metadata carried into workspace meta (preview may be degraded).
    pub pr_title: Option<String>,
    pub pr_url: Option<String>,
    /// true = check out an existing local branch instead of creating one.
    pub existing_branch: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateProgress {
    pub creation_id: String,
    /// validate | fetch | add | register | done | failed | canceled
    pub stage: &'static str,
    /// Stage detail (e.g. "pull/1842/head"); UI composes the readable text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_kind: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeRemoveResult {
    /// Retained for plugin compatibility. Unregistered directories are refused.
    pub orphan_directory: bool,
    pub branch_deleted: bool,
    /// Why the branch survived: "not_requested" is not reported (None).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch_kept_reason: Option<&'static str>,
    /// More specific host feedback without changing the plugin reason codes.
    #[serde(skip_serializing_if = "Option::is_none")]
    branch_kept_detail: Option<BranchKeptDetail>,
    #[serde(skip_serializing_if = "Option::is_none")]
    branch_config_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum BranchKeptDetail {
    CheckedOutElsewhere { path: String },
    Unmerged { base: String },
    Changed,
    GitError { message: String },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrPreview {
    pub number: u64,
    /// "owner/repo" on GitHub.
    pub repo: String,
    /// true = gh CLI unavailable/failed; only the number is confirmed.
    pub degraded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub additions: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deletions: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    pub branch_conflict: bool,
    pub dir_conflict: bool,
}

#[derive(Debug)]
struct CreateFailure {
    kind: &'static str,
    message: String,
}

fn fail(kind: &'static str, message: impl Into<String>) -> CreateFailure {
    CreateFailure {
        kind,
        message: message.into(),
    }
}

/// `open_repo` 失败 → 创建失败。只有确实没有仓库才是 `not_a_repo`；属主校验
/// 等打不开的情况带着 `open_repo` 的分类原话（`GIT_UNSAFE_REPO:` /
/// `GIT_OPEN_FAILED:`）给界面，不再误报「不是 Git 仓库」。
fn open_failure(repo_path: &str, error: String) -> CreateFailure {
    if error == "NOT_A_REPO" {
        fail("not_a_repo", format!("{repo_path} is not a git repository"))
    } else {
        fail("repo_open_failed", error)
    }
}

// ---------------------------------------------------------------------------
// Cancellation registry (stored on AppState)
// ---------------------------------------------------------------------------

pub struct CreationCancel {
    cancelled: AtomicBool,
    notify: Notify,
}

impl CreationCancel {
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

#[derive(Clone, Default)]
pub struct CreationRegistry {
    inner: Arc<Mutex<HashMap<String, Arc<CreationCancel>>>>,
}

impl CreationRegistry {
    pub fn register(&self, creation_id: &str) -> Arc<CreationCancel> {
        let cancel = Arc::new(CreationCancel {
            cancelled: AtomicBool::new(false),
            notify: Notify::new(),
        });
        self.inner
            .lock()
            .insert(creation_id.to_string(), Arc::clone(&cancel));
        cancel
    }

    /// true when a live creation was signalled; false = nothing to cancel.
    pub fn cancel(&self, creation_id: &str) -> bool {
        let Some(cancel) = self.inner.lock().get(creation_id).cloned() else {
            return false;
        };
        cancel.cancelled.store(true, Ordering::SeqCst);
        // A single git step may still be spawning. Keep the cancellation permit.
        cancel.notify.notify_one();
        true
    }

    pub fn finish(&self, creation_id: &str) {
        self.inner.lock().remove(creation_id);
    }
}

// ---------------------------------------------------------------------------
// Create flow
// ---------------------------------------------------------------------------

fn emit_progress(
    app: Option<&tauri::AppHandle>,
    creation_id: &str,
    stage: &'static str,
    message: Option<String>,
    error_kind: Option<&'static str>,
    error: Option<String>,
) {
    let Some(app) = app else { return };
    let _ = app.emit(
        CREATE_PROGRESS_EVENT,
        CreateProgress {
            creation_id: creation_id.to_string(),
            stage,
            message,
            error_kind,
            error,
        },
    );
}

/// Serialize sidebar registration with creation and removal, including aliases.
pub(crate) fn registration_lease(path: &Path) -> Result<impl Drop, String> {
    TargetLease::acquire(path).map_err(|_| "WORKTREE_CHANGED".to_owned())
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn git_worktree_list(
    state: tauri::State<'_, crate::AppState>,
    repo_path: String,
) -> Result<Vec<WorktreeInfo>, String> {
    crate::git::open_repo(&repo_path)?;
    let mut entries = list_worktrees_cli(Path::new(&repo_path)).await?;
    // Most repositories only have the main checkout. Avoid probing every
    // registered directory per sidebar row when there is no linked checkout.
    if entries.len() <= 1 {
        return Ok(entries);
    }
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        discovery::mark_registered(&db, &mut entries)?;
        Ok(entries)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn git_worktree_create(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    creation_id: String,
    args: WorktreeCreateArgs,
) -> Result<(), String> {
    let id = creation_id.trim().to_string();
    if id.is_empty() {
        return Err("empty creation_id".to_string());
    }
    let cancel = state.worktree_creations.register(&id);
    let result = run_create(Some(&app), Some(&state.db), &id, &args, &cancel).await;
    state.worktree_creations.finish(&id);
    match result {
        Ok(()) => {
            crate::history::scanner::spawn_scan(Arc::clone(&state.db), Arc::clone(&state.sink));
            emit_progress(Some(&app), &id, "done", None, None, None);
            Ok(())
        }
        Err(f) if f.kind == "canceled" => {
            emit_progress(Some(&app), &id, "canceled", None, None, None);
            Ok(())
        }
        Err(f) => {
            emit_progress(
                Some(&app),
                &id,
                "failed",
                None,
                Some(f.kind),
                Some(f.message.clone()),
            );
            Err(f.message)
        }
    }
}

/// Signals a running creation to stop at the next stage boundary; a git
/// subprocess in flight is killed. false = no such live creation.
#[tauri::command]
pub fn git_worktree_create_cancel(
    state: tauri::State<'_, crate::AppState>,
    creation_id: String,
) -> bool {
    state.worktree_creations.cancel(&creation_id)
}

#[tauri::command]
pub async fn git_worktree_remove(
    state: tauri::State<'_, crate::AppState>,
    repo_path: String,
    worktree_path: String,
    branch: Option<String>,
    delete_branch: bool,
    reviewed_revision: Option<String>,
    expect_unregistered: Option<bool>,
    force: Option<bool>,
    force_delete_branch: Option<bool>,
) -> Result<WorktreeRemoveResult, String> {
    remove_worktree(
        expect_unregistered
            .unwrap_or(false)
            .then(|| state.db.clone()),
        repo_path,
        worktree_path,
        branch,
        delete_branch,
        reviewed_revision,
        force.unwrap_or(false),
        force_delete_branch.unwrap_or(false),
    )
    .await
}

async fn remove_worktree(
    external_db: Option<Arc<crate::db::Db>>,
    repo_path: String,
    worktree_path: String,
    branch: Option<String>,
    delete_branch: bool,
    reviewed_revision: Option<String>,
    force: bool,
    force_delete_branch: bool,
) -> Result<WorktreeRemoveResult, String> {
    let repo = PathBuf::from(&repo_path);
    // Git and the filesystem would resolve relative paths against different roots.
    if !Path::new(&worktree_path).is_absolute() {
        return Err(format!("worktree path must be absolute: {worktree_path}"));
    }
    let target = Path::new(&worktree_path);
    let _lease = TargetLease::acquire(target).map_err(|_| "WORKTREE_CHANGED")?;
    // A different window may have registered the checkout since discovery.
    // Check registration first, then re-inspect as close as possible to Git.
    if let Some(db) = external_db {
        let path = worktree_path.clone();
        tauri::async_runtime::spawn_blocking(move || ensure_unregistered(&db, &path))
            .await
            .map_err(|e| e.to_string())??;
    }
    // Directory-only force and deletion of unmerged commits are independent
    // choices. Neither can be inferred from a legacy or plugin request.
    if (force && (delete_branch || branch.is_some() || reviewed_revision.is_none()))
        || (force_delete_branch && (!delete_branch || reviewed_revision.is_none()))
    {
        return Err("WORKTREE_CHANGED".into());
    }
    let review =
        git_worktree_removal_status(repo_path.clone(), worktree_path.clone(), Some(force)).await?;
    if reviewed_revision
        .as_deref()
        .is_some_and(|r| r != review.revision())
    {
        return Err("WORKTREE_CHANGED".into());
    }
    let mut args = vec!["worktree", "remove"];
    let requested = if force {
        // Explicit directory-only confirmation. Git requires --force twice
        // for a locked checkout. Never infer force from a missing revision.
        args.extend(["--force", "--force"]);
        None
    } else {
        let RemovalReview::Complete(check) = review else {
            return Err("WORKTREE_CHANGED".into());
        };
        if !check.head_saved
            || branch.as_ref().is_some_and(|b| b != &check.status.branch)
            || (delete_branch && (branch.is_none() || check.status.branch == "HEAD"))
            || (force_delete_branch && check.branch_merge.as_ref().is_none_or(|m| m.merged))
            || (check.dirty() && reviewed_revision.is_none())
        {
            return Err("WORKTREE_CHANGED".into());
        }
        if check.dirty() {
            args.push("--force");
        }
        branch
            .filter(|b| delete_branch && !b.trim().is_empty())
            .map(|name| (name, check.head, check.branch_merge))
    };
    args.push(&worktree_path);
    let (out, _) = run_git(&repo, &args, None).await?;
    if !out.status.success() {
        return Err(summarize_stderr(&out.stderr));
    }

    // The directory is gone. Even a Git launch failure from here on must
    // let the caller unregister it and report the separate branch outcome.
    let mut branch_config_error = None;
    let detail = if let Some((name, head, merge)) = &requested {
        let deletion = branch_removal::delete_reviewed_branch(
            &repo_path,
            name,
            head,
            merge.as_ref(),
            force_delete_branch,
        )
        .await;
        if deletion.is_ok() && force_delete_branch {
            branch_config_error = branch_removal::cleanup_branch_config(&repo_path, name)
                .await
                .err();
        }
        deletion.err()
    } else {
        None
    };

    Ok(WorktreeRemoveResult {
        orphan_directory: false,
        branch_deleted: requested.is_some() && detail.is_none(),
        branch_kept_reason: detail.as_ref().map(|detail| match detail {
            BranchKeptDetail::CheckedOutElsewhere { .. } => "checked_out_elsewhere",
            _ => "unknown",
        }),
        branch_kept_detail: detail,
        branch_config_error,
    })
}

/// Whether `branch`'s tip is an ancestor of `base` (i.e. fully merged).
/// Squash merges report false — the UI wording says so.
#[tauri::command]
pub async fn git_branch_merged(
    repo_path: String,
    branch: String,
    base: String,
) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let repo = crate::git::open_repo(&repo_path)?;
        let branch_tip = repo
            .revparse_single(&format!("refs/heads/{branch}"))
            .and_then(|o| o.peel_to_commit())
            .map_err(|e| format!("branch {branch}: {e}"))?;
        let base_tip = repo
            .revparse_single(&base)
            .and_then(|o| o.peel_to_commit())
            .map_err(|e| format!("base {base}: {e}"))?;
        // git2's descendant check is strict (a commit is not its own
        // descendant); a fresh branch sitting on the base tip IS merged.
        Ok(branch_tip.id() == base_tip.id()
            || repo
                .graph_descendant_of(base_tip.id(), branch_tip.id())
                .map_err(|e| e.to_string())?)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// PR preview for the create dialog: parse the input, confirm the repo is a
/// GitHub remote, enrich via gh when available, flag branch/dir conflicts.
/// Errors are stable machine strings the UI maps to i18n: invalid_pr_input |
/// not_a_repo | no_origin | not_github.
#[tauri::command]
pub async fn git_resolve_pr(
    repo_path: String,
    input: String,
    suggested_branch: String,
    worktree_path: String,
) -> Result<PrPreview, String> {
    pull_request::resolve_pr(repo_path, input, suggested_branch, worktree_path).await
}

#[cfg(test)]
mod tests;
