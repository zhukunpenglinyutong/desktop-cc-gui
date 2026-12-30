use super::{open_repo, GitFileEntry, GitStatus};
use git2::{Repository, StatusOptions};
use std::collections::HashMap;
use std::path::Path;

fn status_label(status: git2::Status) -> &'static str {
    if status.contains(git2::Status::WT_DELETED) || status.contains(git2::Status::INDEX_DELETED) {
        "deleted"
    } else if status.contains(git2::Status::WT_RENAMED)
        || status.contains(git2::Status::INDEX_RENAMED)
    {
        "renamed"
    } else if status.contains(git2::Status::WT_NEW) || status.contains(git2::Status::INDEX_NEW) {
        "added"
    } else if status.contains(git2::Status::WT_TYPECHANGE)
        || status.contains(git2::Status::INDEX_TYPECHANGE)
    {
        "typechange"
    } else {
        "modified"
    }
}

/// Aggregate per-file (+additions, -deletions) from one diff. Binary deltas
/// emit no line callbacks, so they stay at the (0, 0) seeded by the delta cb.
fn diff_line_counts(diff: &mut git2::Diff) -> HashMap<String, (usize, usize)> {
    use std::cell::RefCell;
    let counts = RefCell::new(HashMap::<String, (usize, usize)>::new());
    let file = RefCell::new(String::new());
    if let Err(e) = diff.foreach(
        &mut |delta, _| {
            let path = delta
                .new_file()
                .path()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            counts.borrow_mut().entry(path.clone()).or_insert((0, 0));
            *file.borrow_mut() = path;
            true
        },
        None,
        None,
        Some(&mut |_, _, line| {
            let mut counts = counts.borrow_mut();
            let Some(entry) = counts.get_mut(file.borrow().as_str()) else {
                return true;
            };
            match line.origin() {
                '+' => entry.0 += 1,
                '-' => entry.1 += 1,
                _ => {}
            }
            true
        }),
    ) {
        eprintln!("[git] diff line-count walk failed: {e}");
    }
    counts.into_inner()
}

const MAX_UNTRACKED_BYTES: usize = 1024 * 1024;
const MAX_UNTRACKED_LINES: usize = 100_000;

/// Exact (+lines, 0) for regular untracked text within 1 MiB and 100k lines.
/// Unsupported files and exceeded budgets leave the optional stats unknown.
fn count_untracked_lines(repo: &Repository, file: &str) -> Option<(usize, usize)> {
    let full = repo.workdir()?.join(file);
    let metadata = std::fs::symlink_metadata(&full).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_UNTRACKED_BYTES as u64 {
        return None;
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let reader = options.open(full).ok()?;
    let metadata = reader.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > MAX_UNTRACKED_BYTES as u64 {
        return None;
    }
    count_untracked_reader(reader)
}

fn count_untracked_reader(mut reader: impl std::io::Read) -> Option<(usize, usize)> {
    let mut bytes_read = 0usize;
    let mut lines = 0usize;
    let mut last_byte: Option<u8> = None;
    let mut chunk = [0u8; 16 * 1024];
    loop {
        let read_limit = chunk.len().min(MAX_UNTRACKED_BYTES + 1 - bytes_read);
        match reader.read(&mut chunk[..read_limit]) {
            Ok(0) => break,
            Ok(n) => {
                bytes_read += n;
                if bytes_read > MAX_UNTRACKED_BYTES || chunk[..n].contains(&0) {
                    return None;
                }
                lines += chunk[..n].iter().filter(|b| **b == b'\n').count();
                last_byte = Some(chunk[n - 1]);
                if lines > MAX_UNTRACKED_LINES {
                    return None;
                }
            }
            Err(_) => return None,
        }
    }
    if last_byte.is_some_and(|b| b != b'\n') {
        lines += 1;
    }
    (lines <= MAX_UNTRACKED_LINES).then_some((lines, 0))
}

/// libgit2 `GIT_INDEX_ENTRY_SKIP_WORKTREE` (1 << 14): the entry is tracked
/// but intentionally absent from the working tree (sparse checkout). The
/// git2 bindings do not expose the constant; status filtering and worktree
/// creation both need it.
pub(crate) const INDEX_ENTRY_SKIP_WORKTREE: u16 = 1 << 14;

/// True when the index marks `path` skip-worktree: tracked but intentionally
/// absent from the working tree (sparse checkout), so never a user change.
pub(super) fn is_skip_worktree(index: Option<&git2::Index>, path: &str) -> bool {
    index
        .and_then(|index| index.get_path(Path::new(path), 0))
        .is_some_and(|entry| entry.flags_extended & INDEX_ENTRY_SKIP_WORKTREE != 0)
}

/// Bucket status entries into staged/unstaged/untracked file lists.
fn collect_status_entries(
    index: &git2::Index,
    statuses: &git2::Statuses,
) -> (Vec<GitFileEntry>, Vec<GitFileEntry>, Vec<GitFileEntry>) {
    let mut staged = Vec::new();
    let mut unstaged = Vec::new();
    let mut untracked = Vec::new();
    for entry in statuses.iter() {
        let path = entry.path().unwrap_or("").to_string();
        if path.is_empty() {
            continue;
        }
        let status = entry.status();
        // A cached removal may leave a new file at the same path. Neither
        // side of the status may hide or supply the label of the other.
        let index_flags = status
            & (git2::Status::INDEX_NEW
                | git2::Status::INDEX_MODIFIED
                | git2::Status::INDEX_DELETED
                | git2::Status::INDEX_RENAMED
                | git2::Status::INDEX_TYPECHANGE);
        let worktree_flags = status
            & (git2::Status::WT_MODIFIED
                | git2::Status::WT_DELETED
                | git2::Status::WT_TYPECHANGE
                | git2::Status::WT_RENAMED);
        // Sparse paths not materialized on disk are not worktree deletions.
        let skip_worktree = !worktree_flags.is_empty() && is_skip_worktree(Some(index), &path);
        if !index_flags.is_empty() {
            staged.push(GitFileEntry {
                path: path.clone(),
                status: status_label(index_flags).to_string(),
                additions: None,
                deletions: None,
                discardable: false,
            });
        }
        let discardable = !path.ends_with('/')
            && entry.index_to_workdir().is_some_and(|delta| {
                !matches!(
                    delta.new_file().mode(),
                    git2::FileMode::Tree | git2::FileMode::Commit | git2::FileMode::Link
                ) && delta.old_file().mode() != git2::FileMode::Commit
            });
        if status.contains(git2::Status::WT_NEW) {
            untracked.push(GitFileEntry {
                path,
                status: "added".to_string(),
                additions: None,
                deletions: None,
                discardable,
            });
        } else if !skip_worktree && !worktree_flags.is_empty() {
            unstaged.push(GitFileEntry {
                path,
                status: status_label(worktree_flags).to_string(),
                additions: None,
                deletions: None,
                discardable,
            });
        }
    }
    (staged, unstaged, untracked)
}

/// Fill per-file (+/-) stats from one staged + one unstaged diff, and line
/// counts for untracked files straight off disk.
fn fill_line_stats(
    repo: &Repository,
    staged: &mut [GitFileEntry],
    unstaged: &mut [GitFileEntry],
    untracked: &mut [GitFileEntry],
) {
    let head_tree = repo.head().and_then(|h| h.peel_to_tree()).ok();
    let staged_counts = repo
        .diff_tree_to_index(head_tree.as_ref(), None, None)
        .map(|mut d| diff_line_counts(&mut d))
        .unwrap_or_default();
    let unstaged_counts = repo
        .diff_index_to_workdir(None, None)
        .map(|mut d| diff_line_counts(&mut d))
        .unwrap_or_default();
    for entry in staged.iter_mut() {
        if let Some(&(a, d)) = staged_counts.get(&entry.path) {
            entry.additions = Some(a);
            entry.deletions = Some(d);
        }
    }
    for entry in unstaged.iter_mut() {
        // libgit2 can report a deletion for a tracked file now occupied by
        // an untracked directory. Never offer to replace the directory.
        if entry.status == "deleted"
            && repo
                .workdir()
                .is_some_and(|root| root.join(&entry.path).is_dir())
        {
            entry.discardable = false;
        }
        if let Some(&(a, d)) = unstaged_counts.get(&entry.path) {
            entry.additions = Some(a);
            entry.deletions = Some(d);
        }
    }
    for entry in untracked.iter_mut() {
        if let Some((a, d)) = count_untracked_lines(repo, &entry.path) {
            entry.additions = Some(a);
            entry.deletions = Some(d);
        }
    }
}

/// Ahead/behind counts vs the branch's upstream. Cheap: two ref lookups plus
/// one commit-graph walk. Returns `None` when there is no upstream to compare
/// against — the UI hides the indicator rather than showing a misleading 0/0.
fn ahead_behind(repo: &Repository) -> Option<(usize, usize)> {
    let head = repo.head().ok()?;
    let local_oid = head.target()?;
    let upstream_name = repo.branch_upstream_name(head.name()?).ok()?;
    let upstream_ref = repo.find_reference(upstream_name.as_str()?).ok()?;
    let upstream_oid = upstream_ref.target()?;
    repo.graph_ahead_behind(local_oid, upstream_oid).ok()
}

/// Branch label for the status header. An unborn HEAD (fresh `git init`, no
/// commit yet) fails `repo.head()` but still points at its branch
/// symbolically — show that name rather than a bare "HEAD".
pub(super) fn head_branch_label(repo: &Repository) -> String {
    if let Some(name) = repo
        .head()
        .ok()
        .and_then(|h| h.shorthand().map(str::to_string))
    {
        return name;
    }
    repo.find_reference("HEAD")
        .ok()
        .and_then(|head| {
            head.symbolic_target()
                .and_then(|target| target.strip_prefix("refs/heads/"))
                .map(str::to_string)
        })
        .unwrap_or_else(|| "HEAD".to_string())
}

/// Sync body of `git_status` — libgit2 walks can touch thousands of files,
/// far too heavy for the IPC main thread.
pub(super) fn git_status_blocking(path: &str) -> Result<GitStatus, String> {
    let repo = open_repo(path)?;
    let mut status = repository_status(&repo, false)?;
    fill_line_stats(
        &repo,
        &mut status.staged,
        &mut status.unstaged,
        &mut status.untracked,
    );
    Ok(status)
}

pub(crate) fn repository_status(
    repo: &Repository,
    require_complete: bool,
) -> Result<GitStatus, String> {
    let branch = head_branch_label(repo);
    let mut opts = StatusOptions::new();
    opts.include_untracked(true).recurse_untracked_dirs(true);
    let index = repo.index().map_err(|e| e.to_string())?;
    let statuses = repo.statuses(Some(&mut opts)).map_err(|e| e.to_string())?;
    // The ordinary status view can skip paths it cannot display. Never
    // authorize discarding edits from a partial list.
    if require_complete
        && (index.has_conflicts()
            || statuses.iter().any(|entry| {
                entry.path().is_none_or(str::is_empty) || entry.status().is_conflicted()
            }))
    {
        return Err("WORKTREE_CHANGED".into());
    }
    let (staged, unstaged, untracked) = collect_status_entries(&index, &statuses);
    let (ahead, behind) = ahead_behind(repo).unzip();
    Ok(GitStatus {
        branch,
        staged,
        unstaged,
        untracked,
        ahead,
        behind,
    })
}

#[cfg(test)]
mod tests;
