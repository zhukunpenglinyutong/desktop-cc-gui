use super::WorkspaceOwner;
use git2::{Delta, DiffOptions, ErrorCode, Repository};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceVcsMetadata {
    pub git_branch: Option<String>,
    pub git_head: Option<String>,
    pub dirty: bool,
}

/// Fast HEAD-only VCS identity (`git_branch` + `git_head`). Reads only
/// `.git/HEAD` and its target ref without walking the working tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct WorkspaceVcsHead {
    pub git_branch: Option<String>,
    pub git_head: Option<String>,
}

pub(super) fn read_vcs_head(repo: &Repository) -> WorkspaceVcsHead {
    let head = repo.head().ok();
    // A detached HEAD's shorthand is the literal "HEAD" — that is not a
    // branch name, and plugins key per-branch state off this field.
    let git_branch = head
        .as_ref()
        .filter(|_| !repo.head_detached().unwrap_or(false))
        .and_then(|head| head.shorthand().map(str::to_owned));
    let git_head = head
        .as_ref()
        .and_then(|head| head.target())
        .map(|oid| oid.to_string());
    WorkspaceVcsHead {
        git_branch,
        git_head,
    }
}

/// Check whether a repository has staged, unstaged, conflicted, or untracked
/// changes without building a full status list or recursing into large
/// untracked directories.
///
/// Unknown is not clean: a failed read must not report a spotless worktree.
/// Conservative `dirty = true` only makes a plugin refresh more.
pub(super) fn repo_is_dirty(repo: &Repository) -> bool {
    if repo.is_bare() {
        // Bare repositories have no working tree to verify as clean; keep the
        // previous conservative contract (`statuses().unwrap_or(true)`).
        return true;
    }
    let Ok(index) = repo.index() else {
        return true;
    };
    if index.has_conflicts() {
        return true;
    }

    // Stage 1: HEAD -> index (in-memory/index only, never stats the worktree).
    let head_tree = match repo.head() {
        Ok(head) => match head.peel_to_tree() {
            Ok(tree) => Some(tree),
            Err(_) => return true,
        },
        Err(error)
            if matches!(
                error.code(),
                ErrorCode::UnbornBranch | ErrorCode::NotFound
            ) =>
        {
            None
        }
        Err(_) => return true,
    };

    let mut staged_opts = DiffOptions::new();
    staged_opts.include_typechange(true).skip_binary_check(true);
    match repo.diff_tree_to_index(head_tree.as_ref(), Some(&index), Some(&mut staged_opts)) {
        Ok(diff) if diff.deltas().len() > 0 => return true,
        Ok(_) => {}
        Err(_) => return true,
    }

    // Stage 2: index -> workdir. Deliberately omits `recurse_untracked_dirs`:
    // detecting a single untracked directory is enough for a boolean `dirty`
    // and avoids enumerating thousands of untracked files beneath it.
    let mut workdir_opts = DiffOptions::new();
    workdir_opts
        .include_untracked(true)
        .include_typechange(true)
        .skip_binary_check(true);
    let Ok(diff) = repo.diff_index_to_workdir(Some(&index), Some(&mut workdir_opts)) else {
        return true;
    };

    diff.deltas().any(|delta| {
        if delta.status() == Delta::Untracked {
            return true;
        }
        let path = delta
            .old_file()
            .path()
            .or_else(|| delta.new_file().path())
            .and_then(|p| p.to_str());
        // Match `git_status`: sparse-checkout `SKIP_WORKTREE` entries are
        // intentionally absent from disk, not user deletions.
        !path.is_some_and(|p| super::status::is_skip_worktree(Some(&index), p))
    })
}

/// Small read-only VCS summary used by the generic workspace metadata API.
pub fn workspace_vcs_metadata(path: &Path) -> Option<WorkspaceVcsMetadata> {
    let repo = Repository::discover(path).ok()?;
    let head = read_vcs_head(&repo);
    let dirty = repo_is_dirty(&repo);
    Some(WorkspaceVcsMetadata {
        git_branch: head.git_branch,
        git_head: head.git_head,
        dirty,
    })
}

/// Open `path` only when that directory is itself a worktree root. Standard
/// worktrees have a `.git` directory; linked worktrees carry a `.git` file.
/// The cheap `.git` existence guard avoids `Repository::discover` walking up
/// and mislabeling every ordinary folder under the workspace repo. The
/// canonicalized comparison then rejects a parent repo opened through a
/// stale/odd `.git` layout.
pub(super) fn open_exact_repo(path: &std::path::Path) -> Option<Repository> {
    if !path.join(".git").exists() {
        return None;
    }
    let repo = Repository::open(path).ok()?;
    let workdir = repo.workdir()?;
    let expected = std::fs::canonicalize(path).ok()?;
    let actual = std::fs::canonicalize(workdir).ok()?;
    (actual == expected).then_some(repo)
}

/// Sync body of `git_workspace_owners`. `Repository::discover` matches
/// `git_status`: a workspace opened on a repo subdirectory still counts.
pub(super) fn workspace_owners_blocking(paths: Vec<String>) -> Vec<WorkspaceOwner> {
    paths
        .into_iter()
        .filter_map(|path| {
            let repo = Repository::discover(&path).ok()?;
            let url = repo.find_remote("origin").ok()?.url()?.to_string();
            let slug = crate::git_worktree::github_owner_repo(&url)?;
            let login = slug.split('/').next()?.to_string();
            Some(WorkspaceOwner { path, login })
        })
        .collect()
}

pub(crate) fn open_repo(path: &str) -> Result<Repository, String> {
    Repository::discover(path).map_err(map_open_repo_error)
}

/// libgit2 打开仓库失败的分类。
///
/// 旧实现把**所有**错误都报成 `NOT_A_REPO`：Windows 上常见的「所有权不受
/// 信任」（仓库由其它用户/管理员创建）、路径过长、仓库损坏、无权限等，
/// 在界面上全部被误报成「不是 Git 仓库」，用户无法判断真正原因。
/// 这里按错误类型分流：确实不是仓库才给 `NOT_A_REPO`（前端据此显示空态），
/// 其余错误保留可操作的具体信息。
fn map_open_repo_error(error: git2::Error) -> String {
    if error.code() == git2::ErrorCode::NotFound {
        return "NOT_A_REPO".to_string();
    }
    let message = error.message().trim().to_string();
    // libgit2 的属主校验以 GIT_EOWNER 失败（git2 的 `ErrorCode::Owner`）；
    // 提示语只作兜底，措辞变了也不会退回成通用失败。
    if error.code() == git2::ErrorCode::Owner
        || message.to_lowercase().contains("not owned by current user")
    {
        return format!("GIT_UNSAFE_REPO:{message}");
    }
    format!("GIT_OPEN_FAILED:{message}")
}

pub(super) fn init_repository(path: &str) -> Result<(), String> {
    let dir = Path::new(path);
    if !dir.is_dir() {
        return Err(format!("not a directory: {path}"));
    }
    match Repository::discover(dir) {
        // The panel's NOT_A_REPO can be stale (`git init` ran in a terminal
        // meanwhile); a nested repository would hide the outer one's changes.
        Ok(_) => return Ok(()),
        // Anything but "none found" — e.g. libgit2's ownership check on a
        // repository cloned by another account — may hide one above us.
        Err(e) if e.code() != git2::ErrorCode::NotFound => return Err(e.message().to_string()),
        Err(_) => {}
    }
    let mut opts = git2::RepositoryInitOptions::new();
    opts.mkdir(false).mkpath(false).no_reinit(true);
    Repository::init_opts(dir, &opts)
        .map(|_| {
            super::vcs_cache::invalidate_workspace_vcs_metadata(dir);
        })
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests;
