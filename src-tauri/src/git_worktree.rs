//! git worktree lifecycle: create (progress events + cancellation), remove,
//! list, branch-merged check, and GitHub PR preview resolution.
//!
//! Mutating ops run through the git CLI: a fetch/worktree-add subprocess is
//! killable (cancel), and its stderr is the mature error wording users
//! already know from the terminal. The worktree list also comes from the CLI
//! (`--porcelain`): git2's worktree API cannot report the *main* worktree's
//! branch or lock state uniformly. Other reads (branch existence, merged
//! check) use git2 like the rest of git.rs.

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use tauri::Emitter;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::Notify;

pub const CREATE_PROGRESS_EVENT: &str = "worktree://create-progress";

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeInfo {
    pub path: String,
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
// Pure helpers (unit-tested without git)
// ---------------------------------------------------------------------------

/// Accepts "1842", "#1842", or a GitHub PR URL (any suffix after the number).
pub fn parse_pr_input(input: &str) -> Option<u64> {
    let t = input.trim();
    let bare = t.strip_prefix('#').unwrap_or(t);
    if let Ok(n) = bare.parse::<u64>() {
        return (n > 0).then_some(n);
    }
    let marker = "/pull/";
    let idx = t.find(marker)?;
    let digits: String = t[idx + marker.len()..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse::<u64>().ok().filter(|n| *n > 0)
}

/// Extracts "owner/repo" from a GitHub remote URL (https, ssh://, scp-style).
pub fn github_owner_repo(url: &str) -> Option<String> {
    let path = if let Some(rest) = url.strip_prefix("git@github.com:") {
        rest
    } else {
        url.strip_prefix("https://github.com/")
            .or_else(|| url.strip_prefix("http://github.com/"))
            .or_else(|| url.strip_prefix("ssh://git@github.com/"))?
    };
    let path = path.trim_end_matches('/').trim_end_matches(".git");
    let mut parts = path.split('/');
    let owner = parts.next().filter(|s| !s.is_empty())?;
    let repo = parts.next().filter(|s| !s.is_empty())?;
    if parts.next().is_some() {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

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

fn same_path(a: &str, b: &str) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => {
            a.trim_end_matches(['/', '\\']) == b.trim_end_matches(['/', '\\'])
        }
    }
}

/// Attaching never runs worktree add or checkout. Check both sides of the
/// link so a stale entry, another repository or the main checkout cannot
/// become a deletable child workspace.
pub(crate) fn validate_linked_checkout(
    parent: &str,
    path: &str,
    branch: Option<&str>,
) -> Result<(), String> {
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
    if current != branch || !same_path(&linked.path().to_string_lossy(), path) {
        return Err(CHANGED.into());
    }
    Ok(())
}

fn summarize_stderr(stderr: &str) -> String {
    let text = stderr.trim();
    const CAP: usize = 300;
    if text.len() > CAP {
        format!("{}…", &text[..text.floor_char_boundary(CAP)])
    } else {
        text.to_string()
    }
}

// ---------------------------------------------------------------------------
// git CLI runner
// ---------------------------------------------------------------------------

struct GitOutput {
    stdout: String,
    stderr: String,
    status: std::process::ExitStatus,
}

/// Runs `git -C <repo> <args>` to completion, draining both pipes (a full
/// stderr pipe would otherwise deadlock a chatty fetch). With `cancel`, the
/// subprocess is killed on cancellation and the returned flag is true.
async fn run_git(
    repo: &Path,
    args: &[&str],
    cancel: Option<&Arc<CreationCancel>>,
) -> Result<(GitOutput, bool), String> {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(repo)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    // Same spawn contract as cli_lifecycle: own process group on unix so a
    // cancel sweeps fetch's helper children (ssh) too; job object on
    // Windows so app exit never orphans the tree.
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    crate::engine::hide_console(&mut command);
    let mut child = command.spawn().map_err(|e| format!("spawn git: {e}"))?;
    let pid = child.id();
    #[cfg(windows)]
    let _tree_guard = crate::engine::job::assign_kill_on_close(&child);

    async fn drain(pipe: Option<impl tokio::io::AsyncRead + Unpin>) -> Vec<u8> {
        let mut buf = Vec::new();
        if let Some(mut s) = pipe {
            let _ = s.read_to_end(&mut buf).await;
        }
        buf
    }
    let out_task = tokio::spawn(drain(child.stdout.take()));
    let err_task = tokio::spawn(drain(child.stderr.take()));

    let mut cancelled = false;
    let status = if let Some(cancel) = cancel {
        tokio::select! {
            s = child.wait() => s,
            _ = cancel.notify.notified() => {
                cancelled = true;
                if let Some(pid) = pid.filter(|p| *p != 0) {
                    crate::engine::kill_process_group(pid);
                }
                let _ = child.start_kill();
                child.wait().await
            }
        }
    } else {
        child.wait().await
    }
    .map_err(|e| format!("wait git: {e}"))?;

    let stdout = String::from_utf8_lossy(&out_task.await.map_err(|e| e.to_string())?).into_owned();
    let stderr = String::from_utf8_lossy(&err_task.await.map_err(|e| e.to_string())?).into_owned();
    Ok((GitOutput { stdout, stderr, status }, cancelled))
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

async fn list_worktrees_cli(repo: &Path) -> Result<Vec<WorktreeInfo>, String> {
    let (out, _) = run_git(repo, &["worktree", "list", "--porcelain"], None).await?;
    if !out.status.success() {
        return Err(summarize_stderr(&out.stderr));
    }
    Ok(parse_worktree_porcelain(&out.stdout))
}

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

// One target across all windows, MCP and plugins. This is not proof of
// ownership: an external Git client can still win the race during fetch.
static ACTIVE_TARGETS: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Default::default);

struct TargetLease(PathBuf);

impl TargetLease {
    fn acquire(target: &Path) -> Result<Self, CreateFailure> {
        if !target.is_absolute() {
            return Err(fail("invalid_args", "worktree path must be absolute"));
        }
        let key = normalize_lexically(&canonical_lossy(target));
        #[cfg(any(windows, target_os = "macos"))]
        let key = PathBuf::from(key.to_string_lossy().to_lowercase());
        if !ACTIVE_TARGETS.lock().insert(key.clone()) {
            return Err(fail("dir_exists", "worktree target is in use"));
        }
        Ok(Self(key))
    }
}

impl Drop for TargetLease {
    fn drop(&mut self) {
        ACTIVE_TARGETS.lock().remove(&self.0);
    }
}

// A failed DB insert is the *only* resumable stage. Keep bounded recovery
// evidence for the lifetime of the sidebar task. After restart, discovery
// still lets the user explicitly attach an existing checkout.
#[derive(PartialEq)]
struct Registration {
    args: WorktreeCreateArgs,
    gitdir: PathBuf,
    gitfile_modified: std::time::SystemTime,
    head: git2::Oid,
}

static UNREGISTERED: Mutex<VecDeque<Registration>> = Mutex::new(VecDeque::new());

impl Registration {
    fn capture(args: &WorktreeCreateArgs) -> Option<Self> {
        let path = Path::new(&args.worktree_path);
        let gitfile = path.join(".git").symlink_metadata().ok()?;
        if !gitfile.is_file() || !is_plain_dir(path) {
            return None;
        }
        let gitfile_modified = gitfile.modified().ok()?;
        let repo = git2::Repository::open(path).ok()?;
        let gitdir = repo.path().canonicalize().ok()?;
        let head = repo.refname_to_id("HEAD").ok()?;
        Some(Self {
            args: args.clone(),
            gitdir,
            gitfile_modified,
            head,
        })
    }

    fn remember(self) {
        let mut pending = UNREGISTERED.lock();
        pending.retain(|item| item.args.worktree_path != self.args.worktree_path);
        if pending.len() >= 64 {
            pending.pop_front();
        }
        pending.push_back(self);
    }
}

/// A failed or interrupted add does not establish ownership of the path.
/// Git cleans up its own failed checkout; never force-remove a winner or
/// prune unrelated registrations, even when the path was absent at validate.
async fn add_checkout(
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

/// The whole create pipeline, split from the command for tests (no AppHandle
/// / AppState needed: pass None to skip event emission and registration).
async fn run_create(
    app: Option<&tauri::AppHandle>,
    db: Option<&crate::db::Db>,
    creation_id: &str,
    args: &WorktreeCreateArgs,
    cancel: &Arc<CreationCancel>,
) -> Result<(), CreateFailure> {
    let repo_path = PathBuf::from(&args.repo_path);
    let check_cancel = |cancel: &Arc<CreationCancel>| -> Result<(), CreateFailure> {
        if cancel.is_cancelled() {
            Err(fail("canceled", String::new()))
        } else {
            Ok(())
        }
    };

    // ---- validate ----------------------------------------------------------
    emit_progress(app, creation_id, "validate", None, None, None);
    let repo = crate::git::open_repo(&args.repo_path)
        .map_err(|error| open_failure(&args.repo_path, error))?;

    let fmt = run_git(
        &repo_path,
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

    let target = PathBuf::from(&args.worktree_path);
    let _lease = TargetLease::acquire(&target)?;
    let pending = UNREGISTERED.lock().iter().any(|item| item.args == *args);
    let recovery = if pending {
        Registration::capture(args).filter(|record| UNREGISTERED.lock().contains(record))
    } else {
        None
    };
    let resume = recovery.is_some();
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

    if !resume && args.existing_branch {
        let list = list_worktrees_cli(&repo_path)
            .await
            .map_err(|e| fail("unknown", e))?;
        if list
            .iter()
            .any(|w| w.branch.as_deref() == Some(args.branch.as_str()))
        {
            return Err(fail(
                "branch_checked_out",
                format!("branch {} is already checked out in another worktree", args.branch),
            ));
        }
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
        let detail = format!("pull/{number}/head");
        emit_progress(app, creation_id, "fetch", Some(detail), None, None);
        let refspec = format!("+refs/pull/{number}/head:refs/heads/{}", args.branch);
        let (out, cancelled) = run_git(&repo_path, &["fetch", "origin", &refspec], Some(cancel))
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
    } else if let Some(base) = new_branch_base {
        // Refresh the remote-tracking base when there is one; a failed fetch
        // only blocks creation when the base doesn't resolve locally at all.
        if let Some((remote, rest)) = split_remote(&repo, base) {
            emit_progress(app, creation_id, "fetch", Some(base.to_string()), None, None);
            let (_, cancelled) = run_git(&repo_path, &["fetch", remote, rest], Some(cancel))
                .await
                .map_err(|e| fail("unknown", e))?;
            if cancelled {
                return Err(fail("canceled", String::new()));
            }
        }
        let verify = run_git(
            &repo_path,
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
    }
    check_cancel(cancel)?;

    // ---- add ---------------------------------------------------------------
    if !resume {
        emit_progress(app, creation_id, "add", Some(args.branch.clone()), None, None);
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
        add_checkout(&repo_path, &add_args, cancel).await?;
        ensure_push_auto_setup(&repo_path).await;
    }

    // Sparse-checkout rules that exclude every path make `git worktree add`
    // succeed with an empty directory (every index entry skip-worktree). The
    // worktree is unusable, so fail with guidance instead of registering it.
    // A resumed directory is left on disk (the user may be mid-repair) but is
    // still not registered until it holds files.
    if worktree_is_empty_checkout(&target) {
        if !resume
            && validate_linked_checkout(&args.repo_path, &args.worktree_path, Some(&args.branch))
                .is_ok()
        {
            // Successful, verified add only. Let Git refuse a changed checkout.
            let _ = run_git(
                &repo_path,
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
    check_cancel(cancel)?;

    // ---- register ----------------------------------------------------------
    if let Some(db) = db {
        emit_progress(app, creation_id, "register", None, None, None);
        let registration = Registration::capture(args)
            .ok_or_else(|| fail("register_failed", "WORKTREE_CHANGED"))?;
        if recovery
            .as_ref()
            .is_some_and(|original| original != &registration)
        {
            return Err(fail("register_failed", "WORKTREE_CHANGED"));
        }
        let mut meta = serde_json::Map::new();
        meta.insert("branch".into(), args.branch.clone().into());
        if let Some(base) = &args.base_ref {
            meta.insert("baseRef".into(), base.clone().into());
        }
        if let Some(number) = args.pr_number {
            meta.insert("prNumber".into(), number.into());
        } else {
            meta.insert("baseCommit".into(), registration.head.to_string().into());
        }
        if let Some(title) = &args.pr_title {
            meta.insert("prTitle".into(), title.clone().into());
        }
        if let Some(url) = &args.pr_url {
            meta.insert("prUrl".into(), url.clone().into());
        }
        let meta = serde_json::json!({ "worktree": serde_json::Value::Object(meta) });
        if let Err(error) = crate::history::reader::attach_worktree(
            db,
            &args.worktree_path,
            Some(meta),
            args.parent_workspace_id.clone(),
        ) {
            registration.remember();
            return Err(fail("register_failed", error));
        }
        UNREGISTERED
            .lock()
            .retain(|item| item.args.worktree_path != args.worktree_path);
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn git_worktree_list(repo_path: String) -> Result<Vec<WorktreeInfo>, String> {
    crate::git::open_repo(&repo_path)?;
    list_worktrees_cli(&PathBuf::from(repo_path)).await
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
            emit_progress(Some(&app), &id, "failed", None, Some(f.kind), Some(f.message.clone()));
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

pub mod removal;
use removal::git_worktree_removal_status;

#[tauri::command]
pub async fn git_worktree_remove(
    repo_path: String,
    worktree_path: String,
    branch: Option<String>,
    delete_branch: bool,
    reviewed_revision: Option<String>,
) -> Result<WorktreeRemoveResult, String> {
    let repo = PathBuf::from(&repo_path);
    // Git and the filesystem would resolve relative paths against different roots.
    if !Path::new(&worktree_path).is_absolute() {
        return Err(format!("worktree path must be absolute: {worktree_path}"));
    }
    let target = Path::new(&worktree_path);
    let _lease = TargetLease::acquire(target).map_err(|_| "WORKTREE_CHANGED")?;
    // A missing link cannot prove ownership, even for an empty directory.
    let check = git_worktree_removal_status(repo_path.clone(), worktree_path.clone()).await?;
    if !check.head_saved
        || branch.as_ref().is_some_and(|b| b != &check.status.branch)
        || reviewed_revision
            .as_ref()
            .is_some_and(|r| r != &check.revision)
        || (delete_branch && (branch.is_none() || check.status.branch == "HEAD"))
    {
        return Err("WORKTREE_CHANGED".into());
    }
    // Legacy callers and plugins cannot consent to discarding unseen edits.
    // Clean checkouts also keep Git's last-moment dirty-tree guard.
    let mut args = vec!["worktree", "remove"];
    if check.dirty() {
        if reviewed_revision.is_none() {
            return Err("WORKTREE_CHANGED".into());
        }
        args.push("--force");
    }
    args.push(&worktree_path);
    let (out, _) = run_git(&repo, &args, None).await?;
    if !out.status.success() {
        return Err(summarize_stderr(&out.stderr));
    }

    let mut branch_deleted = false;
    let mut branch_kept_reason = None;
    if delete_branch {
        if let Some(branch) = branch.as_deref().filter(|b| !b.trim().is_empty()) {
            let still_reviewed = || {
                crate::git::open_repo(&repo_path)
                    .ok()
                    .and_then(|repo| repo.refname_to_id(&format!("refs/heads/{branch}")).ok())
                    .is_some_and(|oid| oid.to_string() == check.head)
            };
            if !still_reviewed() {
                return Ok(WorktreeRemoveResult {
                    orphan_directory: false,
                    branch_deleted: false,
                    branch_kept_reason: Some("unknown"),
                });
            }
            // Conservative first: -d refuses unmerged branches. The user
            // explicitly opted into deletion after seeing the merged check,
            // so a refusal is followed by -D.
            let (soft, _) = run_git(&repo, &["branch", "-d", "--", branch], None).await?;
            if soft.status.success() {
                branch_deleted = true;
            } else if !still_reviewed() {
                branch_kept_reason = Some("unknown");
            } else {
                let (hard, _) = run_git(&repo, &["branch", "-D", "--", branch], None).await?;
                if hard.status.success() {
                    branch_deleted = true;
                } else {
                    branch_kept_reason = Some(
                        if hard.stderr.contains("checked out") {
                            "checked_out_elsewhere"
                        } else {
                            "unknown"
                        },
                    );
                }
            }
        }
    }

    Ok(WorktreeRemoveResult {
        orphan_directory: false,
        branch_deleted,
        branch_kept_reason,
    })
}

/// Use the same key before and after Git creates the worktree directory.
fn canonical_lossy(path: &Path) -> PathBuf {
    let mut existing = path.to_path_buf();
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(real) = std::fs::canonicalize(&existing) {
            return rest.iter().rev().fold(real, |acc, part| acc.join(part));
        }
        match (
            existing.file_name().map(|n| n.to_os_string()),
            existing.parent(),
        ) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                existing = parent.to_path_buf();
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// Resolve dot segments in the not-yet-created part of a target path.
fn normalize_lexically(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn is_plain_dir(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir)
        .map(|m| m.is_dir())
        .unwrap_or(false)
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
                .graph_descendant_of(branch_tip.id(), base_tip.id())
                .map_err(|e| e.to_string())?)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Debug, Deserialize)]
struct GhPrView {
    title: Option<String>,
    author: Option<GhPrAuthor>,
    additions: Option<i64>,
    deletions: Option<i64>,
    state: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GhPrAuthor {
    login: Option<String>,
}

/// `gh pr view` with a hard deadline: the CLI may be absent, logged out, or
/// slow — every failure degrades the preview instead of blocking creation.
async fn gh_pr_view(number: u64, repo_slug: &str) -> Option<GhPrView> {
    let output = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        Command::new("gh")
            .args([
                "pr",
                "view",
                &number.to_string(),
                "--repo",
                repo_slug,
                "--json",
                "title,author,additions,deletions,state",
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output()
            .await
    })
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    serde_json::from_slice(&output.stdout).ok()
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
    let number = parse_pr_input(&input).ok_or_else(|| "invalid_pr_input".to_string())?;
    let repo = crate::git::open_repo(&repo_path)?;
    let url = repo
        .find_remote("origin")
        .ok()
        .and_then(|r| r.url().map(str::to_string))
        .ok_or_else(|| "no_origin".to_string())?;
    let slug = github_owner_repo(&url).ok_or_else(|| "not_github".to_string())?;
    let branch_conflict = repo
        .find_branch(&suggested_branch, git2::BranchType::Local)
        .is_ok();
    let dir_conflict = Path::new(&worktree_path).exists();

    let gh = gh_pr_view(number, &slug).await;
    Ok(PrPreview {
        number,
        repo: slug,
        degraded: gh.is_none(),
        title: gh.as_ref().and_then(|g| g.title.clone()),
        author: gh.as_ref().and_then(|g| g.author.as_ref()?.login.clone()),
        additions: gh.as_ref().and_then(|g| g.additions),
        deletions: gh.as_ref().and_then(|g| g.deletions),
        state: gh.as_ref().and_then(|g| g.state.clone()),
        branch_conflict,
        dir_conflict,
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let path = std::env::temp_dir()
                .join(format!("ccgui-next-git-worktree-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn join(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn commit_file(repo: &git2::Repository, root: &Path, name: &str, content: &str) -> git2::Oid {
        std::fs::write(root.join(name), content).unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new(name)).unwrap();
        index.write().unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        let sig = git2::Signature::now("test", "t@e.st").unwrap();
        let parent = repo.head().ok().and_then(|h| h.peel_to_commit().ok());
        let parents: Vec<&git2::Commit> = parent.iter().collect();
        repo.commit(Some("HEAD"), &sig, &sig, name, &tree, &parents)
            .unwrap()
    }

    fn init_repo(dir: &Path) -> git2::Repository {
        let repo = git2::Repository::init(dir).unwrap();
        commit_file(&repo, dir, "init.txt", "one\n");
        repo
    }

    fn create_args(repo: &Path, branch: &str, target: &Path) -> WorktreeCreateArgs {
        WorktreeCreateArgs {
            repo_path: repo.to_string_lossy().into_owned(),
            parent_workspace_id: "pw".to_string(),
            branch: branch.to_string(),
            worktree_path: target.to_string_lossy().into_owned(),
            base_ref: Some("master".to_string()),
            pr_number: None,
            pr_title: None,
            pr_url: None,
            existing_branch: false,
        }
    }

    fn cancel_handle() -> Arc<CreationCancel> {
        Arc::new(CreationCancel {
            cancelled: AtomicBool::new(false),
            notify: Notify::new(),
        })
    }

    // ---- pure helpers -------------------------------------------------------

    #[test]
    fn pr_input_accepts_numbers_and_urls() {
        assert_eq!(parse_pr_input("1842"), Some(1842));
        assert_eq!(parse_pr_input(" #1842 "), Some(1842));
        assert_eq!(
            parse_pr_input("https://github.com/owner/repo/pull/1842"),
            Some(1842)
        );
        assert_eq!(
            parse_pr_input("https://github.com/owner/repo/pull/1842/files"),
            Some(1842)
        );
        assert_eq!(parse_pr_input("pulls"), None);
        assert_eq!(parse_pr_input("0"), None);
        assert_eq!(parse_pr_input(""), None);
        assert_eq!(
            parse_pr_input("https://github.com/owner/repo/issues/12"),
            None
        );
    }

    #[test]
    fn owner_repo_parses_all_remote_shapes() {
        assert_eq!(
            github_owner_repo("https://github.com/owner/repo.git"),
            Some("owner/repo".to_string())
        );
        assert_eq!(
            github_owner_repo("https://github.com/owner/repo"),
            Some("owner/repo".to_string())
        );
        assert_eq!(
            github_owner_repo("git@github.com:owner/repo.git"),
            Some("owner/repo".to_string())
        );
        assert_eq!(
            github_owner_repo("ssh://git@github.com/owner/repo"),
            Some("owner/repo".to_string())
        );
        assert_eq!(github_owner_repo("https://gitlab.com/owner/repo"), None);
        assert_eq!(github_owner_repo("https://github.com/owner"), None);
    }

    #[test]
    fn porcelain_parses_main_linked_locked_and_detached() {
        let text = "worktree /repo/main\nHEAD aaa111\nbranch refs/heads/main\n\
                    \nworktree /repo/wt-1\nHEAD bbb222\nbranch refs/heads/feat\n\
                    \nworktree /repo/wt-2\nHEAD ccc333\ndetached\nlocked out on loan\n\
                    \nworktree /repo/wt-3\nHEAD ddd444\nbranch refs/heads/b2\nlocked\n\
                    \nworktree /repo/wt-4\nHEAD eee555\nbranch refs/heads/gone\nprunable gitdir file points to non-existent location\n";
        let list = parse_worktree_porcelain(text);
        assert_eq!(list.len(), 5);
        assert!(list[0].is_main);
        assert_eq!(list[0].branch.as_deref(), Some("main"));
        assert!(!list[1].is_main);
        assert_eq!(list[1].branch.as_deref(), Some("feat"));
        assert_eq!(list[2].branch, None);
        assert!(list[2].locked);
        assert_eq!(list[2].lock_reason.as_deref(), Some("out on loan"));
        assert!(list[3].locked);
        assert_eq!(list[3].lock_reason, None);
        assert!(!list[3].prunable);
        assert!(list[4].prunable);
        assert!(!list[4].locked);
    }

    // ---- end-to-end against real (local) git --------------------------------

    #[tokio::test]
    async fn missing_branch_or_base_never_falls_back_to_parent_head() {
        let scratch = Scratch::new();
        let root = scratch.join("repo");
        let repo = init_repo(&root);
        let target = scratch.join("wt");
        for (existing, base, kind) in [
            (false, None, "invalid_args"),
            (false, Some("release/missing"), "base_not_found"),
            (true, None, "branch_not_found"),
        ] {
            let mut args = create_args(&root, "fix/missing", &target);
            args.existing_branch = existing;
            args.base_ref = base.map(str::to_owned);
            let error = run_create(None, None, "missing", &args, &cancel_handle())
                .await
                .unwrap_err();
            assert_eq!(error.kind, kind);
            assert!(!target.exists());
            assert!(repo
                .find_branch(&args.branch, git2::BranchType::Local)
                .is_err());
        }
    }

    #[tokio::test]
    async fn attach_existing_worktree_checks_checkout_and_preserves_existing_rows() {
        use crate::history::reader::{attach_worktree, list_workspaces_from, upsert_workspace};

        let scratch = Scratch::new();
        let root = scratch.join("示例 repo");
        init_repo(&root);
        let db = crate::db::Db::open_at(&scratch.join("app.db")).unwrap();
        let parent = upsert_workspace(&db, &root.to_string_lossy(), None, None, None).unwrap();
        let target = scratch.join("外部 mobile");
        let args = create_args(&root, "codex/mobile-app", &target);
        run_create(None, None, "test", &args, &cancel_handle())
            .await
            .unwrap();
        let meta = serde_json::json!({"worktree":{"branch":args.branch}});
        let attach = |path: &str, meta| attach_worktree(&db, path, meta, parent.id.clone());
        assert!(attach(&parent.path, Some(meta.clone())).is_err());
        assert!(attach(&args.worktree_path, None).is_err());
        let other = scratch.join("other");
        init_repo(&other);
        assert!(validate_linked_checkout(
            &other.to_string_lossy(),
            &args.worktree_path,
            Some(&args.branch)
        )
        .is_err());
        let child = attach(&args.worktree_path, Some(meta.clone())).unwrap();
        assert_eq!(child.parent_id.as_deref(), Some(parent.id.as_str()));
        assert_eq!(child.kind.as_deref(), Some("worktree"));
        assert!(attach(&args.worktree_path, Some(meta.clone())).is_err());
        let rows = list_workspaces_from(&db).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows.iter().find(|w| w.id == child.id).unwrap().meta,
            Some(meta)
        );

        let detached = scratch.join("detached");
        let detached_path = detached.to_string_lossy();
        let (out, _) = run_git(
            &root,
            &["worktree", "add", "--detach", &detached_path],
            None,
        )
        .await
        .unwrap();
        assert!(out.status.success());
        let child = attach(&detached_path, None).unwrap();
        assert!(child.meta.is_none());
        assert_eq!(child.parent_id, Some(parent.id.clone()));
        assert!(validate_linked_checkout(&parent.path, &detached_path, Some("main")).is_err());
        assert!(validate_linked_checkout(
            &parent.path,
            &scratch.join("missing").to_string_lossy(),
            None
        )
        .is_err());
    }

    #[tokio::test]
    async fn attach_does_not_reparent_a_standalone_workspace() {
        use crate::history::reader::{attach_worktree, list_workspaces_from, upsert_workspace};
        let scratch = Scratch::new();
        let root = scratch.join("repo");
        init_repo(&root);
        let db = crate::db::Db::open_at(&scratch.join("app.db")).unwrap();
        let parent = upsert_workspace(&db, &root.to_string_lossy(), None, None, None).unwrap();
        let args = create_args(&root, "feature", &scratch.join("standalone"));
        run_create(None, None, "test", &args, &cancel_handle())
            .await
            .unwrap();
        let existing = upsert_workspace(&db, &args.worktree_path, None, None, None).unwrap();
        let meta = serde_json::json!({"worktree":{"branch":args.branch}});
        let result = attach_worktree(&db, &args.worktree_path, Some(meta), parent.id);
        assert_eq!(result.err().as_deref(), Some("WORKTREE_CHANGED"));
        let rows = list_workspaces_from(&db).unwrap();
        let row = rows.iter().find(|w| w.id == existing.id).unwrap();
        assert!(row.parent_id.is_none() && row.kind.is_none() && row.meta.is_none());
    }

    #[tokio::test]
    async fn branch_worktrees_record_the_checked_out_commit_instead_of_parent_head() {
        let scratch = Scratch::new();
        let root = scratch.join("示例 repo");
        let repo = init_repo(&root);
        let db = crate::db::Db::open_at(&scratch.join("app.db")).unwrap();
        let parent = crate::history::reader::upsert_workspace(
            &db,
            &root.to_string_lossy(),
            None,
            None,
            None,
        )
        .unwrap();
        let release = repo.head().unwrap().peel_to_commit().unwrap();
        repo.branch("release/1.0.3", &release, false).unwrap();
        let tip = commit_file(&repo, &root, "later.txt", "only on parent\n");
        assert_ne!(release.id(), tip);
        for (branch, existing, directory) in [
            ("fix/issue42", false, "fix-issue42"),
            ("release/1.0.3", true, "release-1.0.3"),
        ] {
            let target = scratch.join("示例 repo-worktrees").join(directory);
            let mut args = create_args(&root, branch, &target);
            args.base_ref = (!existing).then(|| "release/1.0.3".to_string());
            args.existing_branch = existing;
            args.parent_workspace_id = parent.id.clone();
            run_create(None, Some(&db), "test", &args, &cancel_handle())
                .await
                .unwrap();
            assert!(!target.join("later.txt").exists());
            assert!(target.join("init.txt").exists());
            let child = crate::history::reader::list_workspaces_from(&db)
                .unwrap()
                .into_iter()
                .find(|row| row.path == args.worktree_path)
                .unwrap();
            assert_eq!(child.kind.as_deref(), Some("worktree"));
            assert_eq!(child.parent_id.as_ref(), Some(&parent.id));
            assert!(!child.id.is_empty());
            let meta = child.meta.unwrap();
            assert_eq!(meta["worktree"]["branch"], branch);
            assert_eq!(
                meta["worktree"]["baseRef"].as_str(),
                args.base_ref.as_deref()
            );
            assert_eq!(meta["worktree"]["baseCommit"], release.id().to_string());
            assert_eq!(repo.head().unwrap().target(), Some(tip));
        }
    }

    #[tokio::test]
    async fn create_list_merged_remove_round_trip() {
        let scratch = Scratch::new();
        let repo_dir = scratch.join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        init_repo(&repo_dir);

        let target = scratch.join("wt-feat");
        let args = create_args(&repo_dir, "feat-x", &target);
        run_create(None, None, "t1", &args, &cancel_handle())
            .await
            .unwrap();
        assert!(target.join("init.txt").is_file());

        let list = list_worktrees_cli(&repo_dir).await.unwrap();
        assert_eq!(list.len(), 2);
        let wt = list
            .iter()
            .find(|w| w.branch.as_deref() == Some("feat-x"))
            .unwrap();
        assert!(same_path(&wt.path, &target.to_string_lossy()));

        // Same tip as the base → merged (equality OR strict descendant,
        // matching git_branch_merged's semantics).
        let merged = git_branch_merged(
            repo_dir.to_string_lossy().into_owned(),
            "feat-x".to_string(),
            "master".to_string(),
        )
        .await
        .unwrap();
        assert!(merged);

        let result = git_worktree_remove(
            repo_dir.to_string_lossy().into_owned(),
            target.to_string_lossy().into_owned(),
            Some("feat-x".to_string()),
            true,
            None,
        )
        .await
        .unwrap();
        assert!(!result.orphan_directory);
        assert!(result.branch_deleted);
        assert!(!target.exists());
        let repo = crate::git::open_repo(&repo_dir.to_string_lossy()).unwrap();
        assert!(repo
            .find_branch("feat-x", git2::BranchType::Local)
            .is_err());
    }

    #[tokio::test]
    async fn sparse_checkout_excluding_everything_fails_instead_of_empty_worktree() {
        let scratch = Scratch::new();
        let repo_dir = scratch.join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        let repo = init_repo(&repo_dir);

        // Sparse rules that match no path: `worktree add` writes no files at
        // all, so the new directory would be an empty workspace.
        repo.config()
            .unwrap()
            .set_bool("core.sparseCheckout", true)
            .unwrap();
        std::fs::write(
            repo.path().join("info/sparse-checkout"),
            "/definitely-not-a-path\n",
        )
        .unwrap();

        let target = scratch.join("wt-empty");
        let args = create_args(&repo_dir, "feat-empty", &target);
        let error = run_create(None, None, "t-empty", &args, &cancel_handle())
            .await
            .expect_err("empty checkout must fail creation");
        assert_eq!(error.kind, "sparse_checkout_empty");
        assert!(!target.exists(), "partial add cleaned up");
    }

    #[tokio::test]
    async fn create_reports_a_plain_directory_as_not_a_repo() {
        let scratch = Scratch::new();
        let plain = scratch.join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        let args = create_args(&plain, "feat", &scratch.join("wt"));
        let err = run_create(None, None, "t-plain", &args, &cancel_handle())
            .await
            .unwrap_err();
        assert_eq!(err.kind, "not_a_repo");
    }

    /// 仓库存在但打不开（属主校验等）不能报成「不是 Git 仓库」，原因要带给界面。
    #[test]
    fn open_failure_keeps_the_cause_of_a_repository_that_will_not_open() {
        assert_eq!(
            open_failure("/r", "NOT_A_REPO".to_string()).kind,
            "not_a_repo"
        );
        let cause = "GIT_UNSAFE_REPO:repository path '/r' is not owned by current user";
        let unsafe_repo = open_failure("/r", cause.to_string());
        assert_eq!(unsafe_repo.kind, "repo_open_failed");
        assert_eq!(unsafe_repo.message, cause);
    }

    #[tokio::test]
    async fn pr_flow_fetches_pull_ref_and_checks_it_out() {
        let scratch = Scratch::new();
        let origin_dir = scratch.join("origin");
        std::fs::create_dir_all(&origin_dir).unwrap();
        let origin = init_repo(&origin_dir);
        let pr_tip = commit_file(&origin, &origin_dir, "pr.txt", "from pr\n");
        origin
            .reference("refs/pull/7/head", pr_tip, true, "pr ref")
            .unwrap();

        let clone_dir = scratch.join("clone");
        git2::Repository::clone(origin_dir.to_str().unwrap(), &clone_dir).unwrap();

        let target = scratch.join("wt-pr7");
        let mut args = create_args(&clone_dir, "pr-7", &target);
        args.pr_number = Some(7);
        args.base_ref = None;
        run_create(None, None, "t2", &args, &cancel_handle())
            .await
            .unwrap();
        // The checkout carries the PR-only file, not just the clone's base.
        assert!(target.join("pr.txt").is_file());

        // Unknown PR number → pr_not_found, nothing left behind.
        let mut missing = create_args(&clone_dir, "pr-404", &scratch.join("wt-404"));
        missing.pr_number = Some(404);
        missing.base_ref = None;
        let err = run_create(None, None, "t3", &missing, &cancel_handle())
            .await
            .unwrap_err();
        assert_eq!(err.kind, "pr_not_found");
        assert!(!scratch.join("wt-404").exists());
    }

    #[tokio::test]
    async fn conflicts_and_occupancy_are_reported_before_any_mutation() {
        let scratch = Scratch::new();
        let repo_dir = scratch.join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        let repo = init_repo(&repo_dir);
        repo.branch("taken", &repo.head().unwrap().peel_to_commit().unwrap(), false)
            .unwrap();

        // Existing branch without existing_branch → branch_exists.
        let args = create_args(&repo_dir, "taken", &scratch.join("wt-a"));
        let err = run_create(None, None, "t4", &args, &cancel_handle())
            .await
            .unwrap_err();
        assert_eq!(err.kind, "branch_exists");

        // Occupied branch in existing-branch flow → branch_checked_out.
        let occupied_target = scratch.join("wt-taken");
        let mut occupy = create_args(&repo_dir, "taken", &occupied_target);
        occupy.existing_branch = true;
        occupy.base_ref = None;
        run_create(None, None, "t5", &occupy, &cancel_handle())
            .await
            .unwrap();
        let second = scratch.join("wt-taken-2");
        let mut dup = create_args(&repo_dir, "taken", &second);
        dup.existing_branch = true;
        dup.base_ref = None;
        let err = run_create(None, None, "t6", &dup, &cancel_handle())
            .await
            .unwrap_err();
        assert_eq!(err.kind, "branch_checked_out");
        assert!(!second.exists());

        // A leftover directory that is not our worktree → dir_exists.
        let stale = scratch.join("wt-stale");
        std::fs::create_dir_all(&stale).unwrap();
        let args = create_args(&repo_dir, "fresh-branch", &stale);
        let err = run_create(None, None, "t7", &args, &cancel_handle())
            .await
            .unwrap_err();
        assert_eq!(err.kind, "dir_exists");
        assert!(stale.exists(), "the user's directory is left untouched");
    }

    #[tokio::test]
    async fn cancel_before_start_aborts_cleanly() {
        let scratch = Scratch::new();
        let repo_dir = scratch.join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        init_repo(&repo_dir);

        let cancel = cancel_handle();
        cancel.cancelled.store(true, Ordering::SeqCst);
        cancel.notify.notify_waiters();
        let args = create_args(&repo_dir, "never", &scratch.join("wt-never"));
        let err = run_create(None, None, "t8", &args, &cancel)
            .await
            .unwrap_err();
        assert_eq!(err.kind, "canceled");
        assert!(!scratch.join("wt-never").exists());
    }

    #[tokio::test]
    async fn losing_add_never_removes_the_winner_or_its_untracked_files() {
        let scratch = Scratch::new();
        let root = scratch.join("repo");
        init_repo(&root);
        let target = scratch.join("fix-a");
        let lease = TargetLease::acquire(&target).unwrap();
        assert!(TargetLease::acquire(&root.join("../fix-a")).is_err());
        #[cfg(any(windows, target_os = "macos"))]
        assert!(TargetLease::acquire(&scratch.join("Fix-A")).is_err());
        // An external client does not participate in our in-memory lock.
        let path = target.to_str().unwrap();
        let (out, _) = run_git(&root, &["worktree", "add", "-b", "fix-a", path], None)
            .await
            .unwrap();
        assert!(out.status.success());
        std::fs::write(target.join("untracked"), "preserve").unwrap();
        let result = add_checkout(
            &root,
            &["worktree", "add", "-b", "fix/a", path],
            &cancel_handle(),
        )
        .await;
        assert_eq!(result.unwrap_err().kind, "add_failed");
        assert_eq!(
            std::fs::read_to_string(target.join("untracked")).unwrap(),
            "preserve"
        );
        assert_eq!(list_worktrees_cli(&root).await.unwrap().len(), 2);
        drop(lease);
        assert!(TargetLease::acquire(&target).is_ok());
    }

    #[tokio::test]
    async fn registration_retry_only_reuses_our_unregistered_checkout() {
        let scratch = Scratch::new();
        let root = scratch.join("repo");
        let repo = init_repo(&root);
        let db = crate::db::Db::open_at(&scratch.join("app.db")).unwrap();
        let parent =
            crate::history::reader::upsert_workspace(&db, root.to_str().unwrap(), None, None, None)
                .unwrap();
        for existing in [false, true] {
            let branch = if existing { "topic" } else { "fresh" };
            if existing {
                repo.branch(
                    branch,
                    &repo.head().unwrap().peel_to_commit().unwrap(),
                    false,
                )
                .unwrap();
            }
            let target = scratch.join(branch);
            let mut args = create_args(&root, branch, &target);
            args.existing_branch = existing;
            if existing {
                args.base_ref = None;
            }
            args.parent_workspace_id = parent.id.clone();
            db.0.lock()
                .execute_batch(
                    "CREATE TRIGGER refuse_child BEFORE INSERT ON workspaces
                 BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
                )
                .unwrap();
            let err = run_create(None, Some(&db), "first", &args, &cancel_handle())
                .await
                .unwrap_err();
            assert_eq!(err.kind, "register_failed");
            db.0.lock()
                .execute_batch("DROP TRIGGER refuse_child")
                .unwrap();
            std::fs::write(target.join("untracked"), "keep").unwrap();
            run_create(None, Some(&db), "retry", &args, &cancel_handle())
                .await
                .unwrap();
            assert_eq!(
                std::fs::read_to_string(target.join("untracked")).unwrap(),
                "keep"
            );
            let rows = crate::history::reader::list_workspaces_from(&db).unwrap();
            assert_eq!(
                rows.iter().filter(|w| w.path == args.worktree_path).count(),
                1
            );
            assert!(
                run_create(None, Some(&db), "again", &args, &cancel_handle())
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn deletion_checks_the_reviewed_revision_and_requires_consent_to_discard_changes() {
        let scratch = Scratch::new();
        let root = scratch.join("repo");
        init_repo(&root);
        let target = scratch.join("review");
        let args = create_args(&root, "review", &target);
        run_create(None, None, "create", &args, &cancel_handle())
            .await
            .unwrap();
        let inspect =
            || git_worktree_removal_status(args.repo_path.clone(), args.worktree_path.clone());
        let remove = |review| {
            git_worktree_remove(
                args.repo_path.clone(),
                args.worktree_path.clone(),
                Some("review".into()),
                false,
                review,
            )
        };
        let clean = inspect().await.unwrap();
        std::fs::write(target.join("notes"), "first").unwrap();
        assert!(remove(Some(clean.revision)).await.is_err());
        assert!(remove(None).await.is_err());
        let dirty = inspect().await.unwrap();
        std::fs::write(target.join("notes"), "updated").unwrap();
        assert!(remove(Some(dirty.revision)).await.is_err());
        assert_eq!(
            std::fs::read_to_string(target.join("notes")).unwrap(),
            "updated"
        );
        remove(Some(inspect().await.unwrap().revision))
            .await
            .unwrap();
        assert!(!target.exists());
    }

    #[tokio::test]
    async fn removal_never_accepts_a_partial_status_during_a_merge_conflict() {
        let scratch = Scratch::new();
        let root = scratch.join("repo");
        let repo = init_repo(&root);
        let target = scratch.join("conflict");
        let args = create_args(&root, "conflict", &target);
        run_create(None, None, "create", &args, &cancel_handle())
            .await
            .unwrap();
        let linked = git2::Repository::open(&target).unwrap();
        commit_file(&linked, &target, "init.txt", "local\n");
        let incoming = commit_file(&repo, &root, "init.txt", "upstream\n");
        linked
            .merge(
                &[&linked.find_annotated_commit(incoming).unwrap()],
                None,
                None,
            )
            .unwrap();
        assert!(linked.index().unwrap().has_conflicts());
        std::fs::write(target.join("untracked"), "also visible").unwrap();
        assert!(
            git_worktree_removal_status(args.repo_path, args.worktree_path)
                .await
                .is_err()
        );
        assert!(target.join("init.txt").is_file());
    }

    #[tokio::test]
    async fn detached_commit_must_have_a_durable_ref_before_removal() {
        let scratch = Scratch::new();
        let root = scratch.join("repo");
        let repo = init_repo(&root);
        let target = scratch.join("detached");
        let (out, _) = run_git(
            &root,
            &["worktree", "add", "--detach", target.to_str().unwrap()],
            None,
        )
        .await
        .unwrap();
        assert!(out.status.success());
        let before = git_worktree_removal_status(
            root.to_string_lossy().into_owned(),
            target.to_string_lossy().into_owned(),
        )
        .await
        .unwrap();
        assert_eq!(before.status.branch, "HEAD");
        assert!(before.head_saved);
        let oid = commit_file(
            &git2::Repository::open(&target).unwrap(),
            &target,
            "saved.txt",
            "local",
        );
        assert!(remove_path(&root, &target).await.is_err());
        assert!(target.join("saved.txt").exists());
        repo.branch("saved", &repo.find_commit(oid).unwrap(), false)
            .unwrap();
        assert!(git_worktree_remove(
            root.to_string_lossy().into_owned(),
            target.to_string_lossy().into_owned(),
            None,
            false,
            Some(before.revision)
        )
        .await
        .is_err());
        assert!(target.join("saved.txt").exists());
        remove_path(&root, &target).await.unwrap();
        assert!(!target.exists());
    }

    #[tokio::test]
    async fn successful_create_is_not_a_registration_retry() {
        let scratch = Scratch::new();
        let repo_dir = scratch.join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        init_repo(&repo_dir);

        let target = scratch.join("wt-resume");
        let args = create_args(&repo_dir, "resume-branch", &target);
        run_create(None, None, "t9", &args, &cancel_handle())
            .await
            .unwrap();
        // No failed registration was recorded. An unrelated caller cannot claim it.
        let err = run_create(None, None, "t10", &args, &cancel_handle())
            .await
            .unwrap_err();
        assert_eq!(err.kind, "branch_exists");
    }

    #[tokio::test]
    async fn lost_registration_cannot_authorize_recursive_deletion() {
        let scratch = Scratch::new();
        let repo_dir = scratch.join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        init_repo(&repo_dir);

        let target = scratch.join("wt-orphan");
        let args = create_args(&repo_dir, "orphan-branch", &target);
        run_create(None, None, "t11", &args, &cancel_handle())
            .await
            .unwrap();
        // Simulate a lost registration: git forgets the worktree, the
        // directory stays.
        let _ = run_git(&repo_dir, &["worktree", "prune"], None).await;
        // prune only drops missing directories; deregister manually instead.
        let gitdir = repo_dir.join(".git/worktrees");
        for entry in std::fs::read_dir(&gitdir).unwrap().flatten() {
            let _ = std::fs::remove_dir_all(entry.path());
        }

        std::fs::write(target.join("untracked"), "local").unwrap();
        let result = git_worktree_remove(
            repo_dir.to_string_lossy().into_owned(),
            target.to_string_lossy().into_owned(),
            Some("orphan-branch".to_string()),
            false,
            None,
        )
        .await;
        assert!(result.is_err());
        assert!(target.join("init.txt").exists());
        assert_eq!(
            std::fs::read_to_string(target.join("untracked")).unwrap(),
            "local"
        );
    }

    async fn remove_path(repo_dir: &Path, target: &Path) -> Result<WorktreeRemoveResult, String> {
        git_worktree_remove(
            repo_dir.to_string_lossy().into_owned(),
            target.to_string_lossy().into_owned(),
            None,
            false,
            None,
        )
        .await
    }

    #[tokio::test]
    async fn locked_worktree_is_never_deleted() {
        let scratch = Scratch::new();
        let repo_dir = scratch.join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        init_repo(&repo_dir);
        let target = scratch.join("wt-locked");
        run_create(
            None,
            None,
            "t12",
            &create_args(&repo_dir, "locked-branch", &target),
            &cancel_handle(),
        )
        .await
        .unwrap();
        std::fs::write(target.join("work.txt"), "unsaved\n").unwrap();
        let (out, _) = run_git(
            &repo_dir,
            &["worktree", "lock", &target.to_string_lossy()],
            None,
        )
        .await
        .unwrap();
        assert!(out.status.success());

        assert!(remove_path(&repo_dir, &target).await.is_err());
        assert!(
            target.join("work.txt").is_file(),
            "locked worktree must survive"
        );
    }

    #[tokio::test]
    async fn main_worktree_is_never_deleted() {
        let scratch = Scratch::new();
        let repo_dir = scratch.join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        init_repo(&repo_dir);

        assert!(remove_path(&repo_dir, &repo_dir).await.is_err());
        assert!(repo_dir.join("init.txt").is_file());
        assert!(repo_dir.join(".git").is_dir());
    }

    #[tokio::test]
    async fn unrelated_directory_is_never_deleted() {
        let scratch = Scratch::new();
        let repo_dir = scratch.join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        init_repo(&repo_dir);
        let precious = scratch.join("precious");
        std::fs::create_dir_all(&precious).unwrap();
        std::fs::write(precious.join("notes.md"), "keep me\n").unwrap();

        assert!(remove_path(&repo_dir, &precious).await.is_err());
        assert!(precious.join("notes.md").is_file());
    }

    #[tokio::test]
    async fn forged_git_file_pointing_elsewhere_is_never_deleted() {
        let scratch = Scratch::new();
        let repo_dir = scratch.join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        init_repo(&repo_dir);
        let other_dir = scratch.join("other");
        std::fs::create_dir_all(&other_dir).unwrap();
        init_repo(&other_dir);
        let precious = scratch.join("precious");
        std::fs::create_dir_all(&precious).unwrap();
        std::fs::write(precious.join("notes.md"), "keep me\n").unwrap();
        // .git 文件指向另一个仓库的 worktrees/：不是本仓库的孤儿 worktree。
        let forged = format!(
            "gitdir: {}\n",
            other_dir.join(".git/worktrees/x").to_string_lossy()
        );
        std::fs::write(precious.join(".git"), forged).unwrap();

        assert!(remove_path(&repo_dir, &precious).await.is_err());
        assert!(precious.join("notes.md").is_file());

        // 指向本仓库 .git 目录本身（而不是 worktrees/ 下）也不算。
        let at_root = format!("gitdir: {}\n", repo_dir.join(".git").to_string_lossy());
        std::fs::write(precious.join(".git"), at_root).unwrap();
        assert!(remove_path(&repo_dir, &precious).await.is_err());
        assert!(precious.join("notes.md").is_file());
    }

    #[tokio::test]
    async fn submodule_gitdir_inside_a_worktree_is_never_deleted() {
        let scratch = Scratch::new();
        let repo_dir = scratch.join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        init_repo(&repo_dir);
        let target = scratch.join("wt-sub");
        run_create(
            None,
            None,
            "t13",
            &create_args(&repo_dir, "sub-branch", &target),
            &cancel_handle(),
        )
        .await
        .unwrap();
        // 子模块的 gitdir 在 <common>/worktrees/<wt>/modules/<sub>：比孤儿 worktree 深一层。
        let sub = target.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("work.txt"), "unsaved\n").unwrap();
        let admin = repo_dir.join(".git/worktrees/wt-sub/modules/sub");
        std::fs::write(
            sub.join(".git"),
            format!("gitdir: {}\n", admin.to_string_lossy()),
        )
        .unwrap();

        assert!(remove_path(&repo_dir, &sub).await.is_err());
        assert!(sub.join("work.txt").is_file());
    }

    #[tokio::test]
    async fn moved_locked_worktree_is_never_deleted() {
        let scratch = Scratch::new();
        let repo_dir = scratch.join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        init_repo(&repo_dir);
        let target = scratch.join("wt-usb");
        run_create(
            None,
            None,
            "t14",
            &create_args(&repo_dir, "usb-branch", &target),
            &cancel_handle(),
        )
        .await
        .unwrap();
        let (out, _) = run_git(
            &repo_dir,
            &["worktree", "lock", &target.to_string_lossy()],
            None,
        )
        .await
        .unwrap();
        assert!(out.status.success());
        // 移动硬盘换了挂载点：git 仍登记旧路径，新路径不在列表里。
        let moved = scratch.join("wt-usb-mounted-elsewhere");
        std::fs::rename(&target, &moved).unwrap();
        std::fs::write(moved.join("work.txt"), "unsaved\n").unwrap();

        assert!(remove_path(&repo_dir, &moved).await.is_err());
        assert!(moved.join("work.txt").is_file());
    }

    #[tokio::test]
    async fn even_an_empty_directory_without_a_git_link_is_preserved() {
        // Windows：--force 已删掉 .git 与登记，但根目录被终端占用没删掉；重试时目录是空的。
        let scratch = Scratch::new();
        let repo_dir = scratch.join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        init_repo(&repo_dir);
        let leftover = scratch.join("wt-leftover");
        std::fs::create_dir_all(&leftover).unwrap();

        assert!(remove_path(&repo_dir, &leftover).await.is_err());
        assert!(leftover.is_dir());
    }

    #[tokio::test]
    async fn relative_worktree_path_is_rejected() {
        let scratch = Scratch::new();
        let repo_dir = scratch.join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        init_repo(&repo_dir);

        let err = git_worktree_remove(
            repo_dir.to_string_lossy().into_owned(),
            "some/relative/dir".to_string(),
            None,
            false,
            None,
        )
        .await
        .unwrap_err();
        assert!(err.contains("absolute"), "{err}");
    }
}
