use super::{ensure_allowed, DirEntry, FileIndexEntry, SearchHit, MAX_READ_BYTES};
use std::path::Path;

const MAX_SEARCH_RESULTS: usize = 200;
/// @-mention file index: bounds the walk on monster trees (the gitignore
/// filter drops build output, the cap is the last line of defense).
pub(super) const MAX_INDEX_ENTRIES: usize = 20_000;

fn mtime_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Sync body of `list_dir`; the command wrapper runs it off the main thread
/// because the ignore check opens the enclosing Git repository.
///
/// `git_ignore_root` opts into the per-entry `ignored` flag: the file tree
/// passes its root, which bounds how far ignore state is inherited (see
/// `git_ignore.rs`). Other callers only need names and skip the Git work.
pub(super) fn list_dir_blocking(
    db: &crate::db::Db,
    path: &str,
    git_ignore_root: Option<&str>,
) -> Result<Vec<DirEntry>, String> {
    let dir = ensure_allowed(path, db)?;
    let ignore_root = git_ignore_root
        .map(|root| ensure_allowed(root, db))
        .transpose()?;
    let entries = std::fs::read_dir(&dir).map_err(|e| format!("read {}: {e}", dir.display()))?;
    let raw: Vec<(String, Option<std::fs::Metadata>)> = entries
        .flatten()
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().to_string(),
                entry.metadata().ok(),
            )
        })
        .collect();
    let is_dir = |meta: &Option<std::fs::Metadata>| meta.as_ref().is_some_and(|m| m.is_dir());
    let ignored = match &ignore_root {
        Some(root) => crate::git_ignore::ignored_names(
            &dir,
            root,
            raw.iter().map(|(name, meta)| (name.as_str(), is_dir(meta))),
        ),
        None => Default::default(),
    };
    let mut out: Vec<DirEntry> = raw
        .into_iter()
        .map(|(name, meta)| DirEntry {
            is_dir: is_dir(&meta),
            size: meta.as_ref().map(|m| m.len()).unwrap_or(0),
            mtime_ms: meta.as_ref().map(mtime_ms).unwrap_or(0),
            ignored: ignored.contains(&name),
            name,
        })
        .collect();
    out.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
    Ok(out)
}

/// Case-insensitive substring check. ASCII haystack+needle take an
/// allocation-free fast path; Unicode input falls back to `to_lowercase`
/// to preserve the old case-folding semantics exactly.
fn contains_case_insensitive(line: &str, needle_lower: &str) -> bool {
    if line.is_ascii() && needle_lower.is_ascii() {
        line.as_bytes()
            .windows(needle_lower.len())
            .any(|w| w.eq_ignore_ascii_case(needle_lower.as_bytes()))
    } else {
        line.to_lowercase().contains(needle_lower)
    }
}

/// Sync body of `search_text` (recursive grep is far too heavy for the main
/// thread on large trees).
pub(super) fn search_text_blocking(
    db: &crate::db::Db,
    path: &str,
    query: &str,
) -> Result<Vec<SearchHit>, String> {
    let root = ensure_allowed(path, db)?;
    let needle = query.trim().to_string();
    if needle.is_empty() {
        return Ok(Vec::new());
    }
    let needle_lower = needle.to_lowercase();
    let mut hits = Vec::new();
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        if hits.len() >= MAX_SEARCH_RESULTS {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if hits.len() >= MAX_SEARCH_RESULTS {
                break;
            }
            let p = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') || name == "node_modules" || name == "target" {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                stack.push(p);
                continue;
            }
            if meta.len() > MAX_READ_BYTES as u64 * 4 {
                continue;
            }
            collect_matches(&p, &needle_lower, &mut hits);
        }
    }
    Ok(hits)
}

fn collect_matches(path: &Path, needle_lower: &str, hits: &mut Vec<SearchHit>) {
    use std::io::BufRead;

    let Ok(file) = std::fs::File::open(path) else {
        return;
    };
    let reader = std::io::BufReader::new(file);
    for (index, line) in reader.lines().enumerate() {
        let Ok(line) = line else { break };
        if contains_case_insensitive(&line, needle_lower) {
            hits.push(SearchHit {
                path: path.to_string_lossy().to_string(),
                line: index + 1,
                text: line.trim().chars().take(200).collect(),
            });
            if hits.len() >= MAX_SEARCH_RESULTS {
                break;
            }
        }
    }
}

/// Sync body of `list_file_index`: full-tree walk for the composer's
/// @-mention picker. Gitignore-aware via the `ignore` crate (ripgrep's
/// walker): .gitignore/.git/info/exclude/global excludes are honored even
/// outside a git repo (require_git(false)); hidden files are skipped and
/// node_modules/target are dropped even when a repo forgot to ignore them.
///
/// `include_ignored` serves the chat file-link fallback: build outputs
/// (`release/`, `dist/`) are gitignored in most repos, so the normal index
/// can never see them. The flag turns the ignore filters off — the same
/// node_modules/target prunes (plus __pycache__) and the entry cap apply.
pub(super) fn list_file_index_blocking(
    db: &crate::db::Db,
    path: &str,
    include_ignored: bool,
) -> Result<Vec<FileIndexEntry>, String> {
    let root = ensure_allowed(path, db)?;
    let mut out: Vec<FileIndexEntry> = Vec::new();
    for entry in workspace_walk(&root, include_ignored) {
        let Ok(entry) = entry else { continue };
        let p = entry.path();
        if p == root {
            continue;
        }
        let rel = p
            .strip_prefix(&root)
            .unwrap_or(p)
            .to_string_lossy()
            .replace('\\', "/");
        out.push(FileIndexEntry {
            rel,
            is_dir: entry.file_type().is_some_and(|t| t.is_dir()),
        });
        if out.len() >= MAX_INDEX_ENTRIES {
            break;
        }
    }
    Ok(out)
}

pub(super) fn workspace_walk(root: &Path, include_ignored: bool) -> ignore::Walk {
    ignore::WalkBuilder::new(root)
        .hidden(true)
        .ignore(!include_ignored)
        .git_ignore(!include_ignored)
        .git_global(!include_ignored)
        .git_exclude(!include_ignored)
        .require_git(false)
        .follow_links(false)
        .filter_entry(move |e| {
            if !e.file_type().is_some_and(|t| t.is_dir()) {
                return true;
            }
            if e.file_name() == "node_modules" || e.file_name() == "target" {
                return false;
            }
            !(include_ignored && e.file_name() == "__pycache__")
        })
        .build()
}

#[cfg(test)]
mod tests;
