use super::{
    repository::open_exact_repo, status::is_skip_worktree, GitTreeLevel, GitTreeStatus,
    RepositorySummary,
};
use git2::{Repository, StatusOptions};
use std::collections::HashMap;
use std::path::Path;

pub(super) fn exact_repository_summary(path: &std::path::Path) -> Option<RepositorySummary> {
    repository_summary_cached(path, &mut TreeSnapshots::new(true))
}

fn repository_summary_cached(
    path: &Path,
    snapshots: &mut TreeSnapshots,
) -> Option<RepositorySummary> {
    let repo = open_exact_repo(path)?;
    let branch = repo
        .head()
        .ok()
        .and_then(|head| head.shorthand().map(str::to_string))
        .unwrap_or_else(|| "HEAD".to_string());
    let statuses = snapshots.get(&repo)?;
    // Paths can appear both staged and worktree-modified; count each file
    // once per bucket so `M1` means one modified file, not one diff.
    let mut changed = std::collections::HashSet::new();
    let mut untracked = std::collections::HashSet::new();
    for (file, status) in statuses {
        if status.contains(git2::Status::WT_NEW) && !status.contains(git2::Status::INDEX_NEW) {
            untracked.insert(file.clone());
        } else {
            changed.insert(file.clone());
        }
    }
    Some(RepositorySummary {
        path: path.to_string_lossy().into_owned(),
        branch,
        changed: changed.len(),
        untracked: untracked.len(),
    })
}

/// Sync body of `git_repository_summaries`: one batch answers one loaded
/// tree level, so a status walk per candidate stays off the IPC thread.
pub(super) fn repository_summaries_blocking(paths: Vec<String>) -> Vec<RepositorySummary> {
    paths
        .iter()
        .filter_map(|path| exact_repository_summary(std::path::Path::new(path)))
        .collect()
}

/// Bulk colors for one loaded tree level. Two sources, merged:
/// 1. The repo *containing* the listed directory (any depth — the workspace
///    root itself, an ancestor, or none). Status paths are repo-relative, so
///    they are re-based onto the listed dir before matching; that way both a
///    root-level listing and a subdirectory listing inside one repo work.
/// 2. Each listed directory that is itself a nested repo root: its own
///    status decides its color, because the enclosing repo usually only sees
///    the whole subtree as one entry (or nothing at all when the workspace
///    root is not a repository).
pub fn file_tree_colors(path: &str, files: &[String]) -> HashMap<String, &'static str> {
    file_tree_colors_cached(path, files, &mut TreeSnapshots::new(false))
}

fn file_tree_colors_cached(
    path: &str,
    files: &[String],
    snapshots: &mut TreeSnapshots,
) -> HashMap<String, &'static str> {
    let listed = Path::new(path);
    let mut out: HashMap<String, &'static str> = HashMap::new();
    // O(1) membership for the two hot loops below (status entries × files).
    let file_set: std::collections::HashSet<&str> = files.iter().map(String::as_str).collect();

    let mut prefix = String::new();
    if let Ok(repo) = Repository::discover(listed) {
        let walk_ok = (|| {
            let workdir = repo.workdir()?;
            let listed_c = std::fs::canonicalize(listed).ok()?;
            let root_c = std::fs::canonicalize(workdir).ok()?;
            let rel = listed_c.strip_prefix(&root_c).ok()?;
            prefix = rel.to_string_lossy().replace('\\', "/");
            let statuses = snapshots.get(&repo)?;
            let with_prefix = if prefix.is_empty() {
                None
            } else {
                Some(format!("{prefix}/"))
            };
            for (raw, status) in statuses {
                // A trailing slash marks a collapsed untracked DIRECTORY —
                // strip it so the directory itself (and its ancestors) can
                // light up green.
                let file = raw.strip_suffix('/').unwrap_or(raw);
                // Re-base onto the listed directory: entries elsewhere in the
                // repo are irrelevant at this level.
                let rel_file = match &with_prefix {
                    Some(p) => match file.strip_prefix(p.as_str()) {
                        Some(r) => r,
                        None => continue,
                    },
                    None => file,
                };
                // INDEX_NEW is "added" (staged but never committed) — the
                // worktree side is a plain untracked file, so it paints as
                // untracked.
                let color = if status.intersects(git2::Status::INDEX_NEW | git2::Status::WT_NEW) {
                    "untracked"
                } else {
                    "modified"
                };
                // Direct hits at this level (files, or the collapsed
                // untracked dir itself)…
                if file_set.contains(rel_file) {
                    out.insert(rel_file.to_string(), color);
                }
                // …and parent propagation: a folder inherits the state of
                // anything under it, so parents light up without expanding.
                // Modified (uncommitted) wins over untracked when a folder
                // holds both kinds.
                let mut dir = Path::new(rel_file);
                while let Some(parent) = dir.parent() {
                    if parent.as_os_str().is_empty() {
                        break;
                    }
                    let key = parent.to_string_lossy().into_owned();
                    if file_set.contains(key.as_str()) {
                        let next = match out.get(&key).copied() {
                            Some("modified") => "modified",
                            _ => color,
                        };
                        out.insert(key, next);
                    }
                    dir = parent;
                }
            }
            Some(())
        })();
        let _ = walk_ok;
    }

    // Repo-root directories among the requested names paint blue — the tree
    // marks repository boundaries (nested repos like `CialloAssist` next to
    // plain folders like `ai-client-integration`), independent of their own
    // dirty state: the branch badge already carries that.
    for name in files {
        let dir = listed.join(name);
        if open_exact_repo(&dir).is_some() {
            out.insert(name.clone(), "repository");
        }
    }
    out
}

pub(super) struct TreeSnapshots {
    statuses: HashMap<std::path::PathBuf, Option<Vec<(String, git2::Status)>>>,
    recurse_untracked_dirs: bool,
    #[cfg(test)]
    scans: usize,
}

impl TreeSnapshots {
    pub(super) fn new(recurse_untracked_dirs: bool) -> Self {
        Self {
            statuses: HashMap::new(),
            recurse_untracked_dirs,
            #[cfg(test)]
            scans: 0,
        }
    }

    fn get(&mut self, repo: &Repository) -> Option<&Vec<(String, git2::Status)>> {
        let key = std::fs::canonicalize(repo.path()).ok()?;
        self.statuses
            .entry(key)
            .or_insert_with(|| {
                #[cfg(test)]
                {
                    self.scans += 1;
                }
                let mut opts = StatusOptions::new();
                opts.include_untracked(true)
                    .recurse_untracked_dirs(self.recurse_untracked_dirs);
                // Sparse checkouts hide unmaterialized paths from the tree:
                // same skip-worktree filter as `git_status`.
                let index = repo.index().ok();
                repo.statuses(Some(&mut opts)).ok().map(|statuses| {
                    statuses
                        .iter()
                        .filter_map(|entry| {
                            let path = entry.path().filter(|path| !path.is_empty())?;
                            if is_skip_worktree(index.as_ref(), path) {
                                return None;
                            }
                            Some((path.to_string(), entry.status()))
                        })
                        .collect()
                })
            })
            .as_ref()
    }
}

pub(super) fn tree_status_blocking(
    levels: Vec<GitTreeLevel>,
    snapshots: &mut TreeSnapshots,
) -> GitTreeStatus {
    let mut result = GitTreeStatus::default();
    let mut roots = std::collections::HashSet::new();
    for level in levels {
        let colors = file_tree_colors_cached(&level.path, &level.files, snapshots);
        result.file_colors.insert(
            level.path.clone(),
            colors
                .into_iter()
                .map(|(name, color)| (name, color.to_string()))
                .collect(),
        );
        let paths = std::iter::once(std::path::PathBuf::from(&level.path)).chain(
            level
                .directories
                .iter()
                .map(|name| Path::new(&level.path).join(name)),
        );
        for path in paths {
            if roots.insert(path.clone()) {
                if let Some(summary) = repository_summary_cached(&path, snapshots) {
                    result.repositories.push(summary);
                }
            }
        }
    }
    result
}

#[cfg(test)]
mod tests;
