use super::{open_repo, GitImageDiff};
use base64::Engine as _;
use git2::Repository;
use std::path::Path;

/// Hard cap on the patch text handed to the frontend — with untracked content
/// included, an arbitrarily large new file (build artifact, log) would
/// otherwise be expanded into a full-content patch crossing IPC, while the
/// frontend only ever renders the first DIFF_TRUNCATE_LINES lines.
const MAX_DIFF_PATCH_BYTES: usize = 2 * 1024 * 1024;
/// Appended when MAX_DIFF_PATCH_BYTES cuts the patch short, so the preview
/// shows an explicit boundary instead of silently ending mid-file.
const DIFF_TRUNCATED_MARKER: &str = "[... diff truncated: file too large to preview ...]\n";

/// Sync body of `git_diff` — with untracked content included, a large new
/// file turns into a full-content patch; far too heavy for the IPC main
/// thread, same rationale as `git_status_blocking`.
pub(super) fn git_diff_blocking(path: &str, file: &str, staged: bool) -> Result<String, String> {
    let repo = open_repo(path)?;
    let mut opts = git2::DiffOptions::new();
    opts.pathspec(file).disable_pathspec_match(true);
    if !staged {
        // Worktree diffs exclude untracked files by default. Include their
        // content so a newly created file produces a real patch for preview.
        opts.include_untracked(true)
            .recurse_untracked_dirs(true)
            .show_untracked_content(true);
    }
    let diff = if staged {
        let head_tree = repo.head().and_then(|h| h.peel_to_tree()).ok();
        repo.diff_tree_to_index(head_tree.as_ref(), None, Some(&mut opts))
    } else {
        repo.diff_index_to_workdir(None, Some(&mut opts))
    }
    .map_err(|e| e.to_string())?;
    let mut text = String::new();
    let mut truncated = false;
    let print_result = diff.print(git2::DiffFormat::Patch, |_delta, _hunk, line| {
        let content = line.content();
        if text.len() + content.len() + 1 > MAX_DIFF_PATCH_BYTES {
            truncated = true;
            return false;
        }
        let origin = line.origin();
        if origin == '+' || origin == '-' || origin == ' ' {
            text.push(origin);
        }
        text.push_str(std::str::from_utf8(content).unwrap_or(""));
        true
    });
    match print_result {
        Ok(()) => {}
        // Our own truncation stop: git2 maps a `false` callback to GIT_EUSER.
        Err(e) if truncated && e.code() == git2::ErrorCode::User => {}
        Err(e) => return Err(e.to_string()),
    }
    if truncated {
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(DIFF_TRUNCATED_MARKER);
    }
    Ok(text)
}

fn image_data_url(file: &str, bytes: &[u8]) -> String {
    format!(
        "data:{};base64,{}",
        crate::files::image_mime(Path::new(file)),
        base64::engine::general_purpose::STANDARD.encode(bytes)
    )
}

/// The 5 MiB preview cap is applied before copying blob/worktree bytes, so a
/// huge asset never gets duplicated into memory just to be rejected.
fn ensure_image_size(size: usize) -> Result<(), String> {
    if size > crate::files::MAX_IMAGE_BYTES {
        return Err("image exceeds 5MB preview limit".to_string());
    }
    Ok(())
}

/// `file` in the HEAD tree; `None` for an unborn HEAD (no commits yet) or a
/// path absent from that revision.
fn head_blob_bytes(repo: &Repository, file: &str) -> Result<Option<Vec<u8>>, String> {
    let Ok(head) = repo.head() else {
        return Ok(None);
    };
    let tree = head.peel_to_tree().map_err(|e| e.to_string())?;
    let Ok(entry) = tree.get_path(Path::new(file)) else {
        return Ok(None);
    };
    let object = entry.to_object(repo).map_err(|e| e.to_string())?;
    let Some(blob) = object.as_blob() else {
        return Ok(None);
    };
    ensure_image_size(blob.size())?;
    Ok(Some(blob.content().to_vec()))
}

/// `file` in the index; `None` when the path is not staged (untracked or
/// removed from the index).
fn index_blob_bytes(repo: &Repository, file: &str) -> Result<Option<Vec<u8>>, String> {
    let index = repo.index().map_err(|e| e.to_string())?;
    let Some(entry) = index.get_path(Path::new(file), 0) else {
        return Ok(None);
    };
    let blob = repo.find_blob(entry.id).map_err(|e| e.to_string())?;
    ensure_image_size(blob.size())?;
    Ok(Some(blob.content().to_vec()))
}

/// Current worktree bytes, confined to the repository directory so a crafted
/// path (`../…` or a symlink pointing outside) cannot turn this into an
/// arbitrary file read.
fn worktree_image_bytes(repo: &Repository, file: &str) -> Result<Option<Vec<u8>>, String> {
    let Some(workdir) = repo.workdir() else {
        return Ok(None);
    };
    let candidate = workdir.join(file);
    if !candidate.is_file() {
        return Ok(None);
    }
    let root = std::fs::canonicalize(workdir).map_err(|e| e.to_string())?;
    let real = std::fs::canonicalize(&candidate).map_err(|e| e.to_string())?;
    if !real.starts_with(&root) {
        return Err(format!("path escapes repository: {file}"));
    }
    let size = std::fs::metadata(&real).map_err(|e| e.to_string())?.len();
    ensure_image_size(size as usize)?;
    std::fs::read(&real)
        .map(Some)
        .map_err(|e| format!("read {file}: {e}"))
}

pub(super) fn git_diff_images_blocking(
    path: &str,
    file: &str,
    staged: bool,
) -> Result<GitImageDiff, String> {
    if !crate::files::is_image(Path::new(file)) {
        return Err(format!("not an image file: {file}"));
    }
    let repo = open_repo(path)?;
    let (old, new) = if staged {
        (
            head_blob_bytes(&repo, file)?,
            index_blob_bytes(&repo, file)?,
        )
    } else {
        (
            index_blob_bytes(&repo, file)?,
            worktree_image_bytes(&repo, file)?,
        )
    };
    Ok(GitImageDiff {
        old: old.map(|bytes| image_data_url(file, &bytes)),
        new: new.map(|bytes| image_data_url(file, &bytes)),
    })
}

#[cfg(test)]
mod tests;
