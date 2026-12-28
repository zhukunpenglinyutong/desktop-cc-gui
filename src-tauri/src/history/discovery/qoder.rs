use super::{strip_verbatim_prefix, try_peek_head_json_lines, SessionFile};
use std::path::{Path, PathBuf};

/// `/Users/foo/bar` → `-Users-foo-bar` (qodercli project dir names; reference
/// engine/qoder_history.rs::encode_qoder_project_slug).
fn qoder_encode_project_slug(path: &str) -> String {
    let mut value = path.trim().replace('\\', "/");
    while value.ends_with('/') && value.len() > 1 {
        value.pop();
    }
    if value.is_empty() {
        return String::new();
    }
    // Windows rejects a drive colon in a directory name (mkdir fails with
    // `目录名称无效`, ERROR_DIRECTORY), so `C:\ws\proj` has to encode to
    // `C--ws-proj`. The old `C:-ws-proj` could never exist on disk — and
    // `Path::join` reads it as a *drive-relative* path, which replaced the
    // whole base, sending both distributions to the process's working
    // directory instead of their own home.
    value.replace(['/', ':'], "-")
}

/// qodercli replaces non-ASCII-alphanumeric UTF-16 units with dashes.
fn qoder_cli_project_slug(path: &str) -> String {
    const PREFIX_LEN: usize = 200;
    let mut slug = String::new();
    let mut hash = 5381_i32;
    for unit in path.encode_utf16() {
        let ascii = u8::try_from(unit).ok().filter(u8::is_ascii_alphanumeric);
        slug.push(ascii.map_or('-', char::from));
        hash = hash.wrapping_mul(33) ^ i32::from(unit);
    }
    if slug.len() > PREFIX_LEN {
        slug.truncate(PREFIX_LEN);
        let mut hash = hash.unsigned_abs();
        let mut suffix = Vec::new();
        loop {
            suffix.push(char::from_digit(hash % 36, 36).expect("base36 digit"));
            hash /= 36;
            if hash == 0 {
                break;
            }
        }
        slug.push('-');
        slug.extend(suffix.into_iter().rev());
    }
    slug
}

struct CachedQoderCwd {
    signature: (u64, std::time::SystemTime),
    cwd: Option<String>,
}

static QODER_CWD_CACHE: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<PathBuf, CachedQoderCwd>>,
> = std::sync::LazyLock::new(|| parking_lot::Mutex::new(std::collections::HashMap::new()));

fn read_qoder_transcript_cwd(path: &Path, bucket: &str) -> Option<String> {
    const HEAD_LINES: usize = 64;
    // Use the first cwd consistent with the containing directory. Later
    // turns can record another cwd (for example after entering a worktree).
    // The shared head reader bounds both lines and bytes.
    try_peek_head_json_lines(path, false, HEAD_LINES)
        .ok()?
        .into_iter()
        .find_map(|line| {
            let cwd = line.get("cwd")?.as_str()?;
            (!cwd.is_empty()
                && (qoder_cli_project_slug(cwd) == bucket
                    || qoder_encode_project_slug(cwd) == bucket))
                .then(|| cwd.to_owned())
        })
}

fn qoder_transcript_cwd(path: &Path, bucket: &str, metadata: &std::fs::Metadata) -> Option<String> {
    const CACHE_CAPACITY: usize = 4096;
    let signature = metadata
        .modified()
        .ok()
        .map(|mtime| (metadata.len(), mtime));
    if let Some(signature) = signature {
        if let Some(cached) = QODER_CWD_CACHE.lock().get(path) {
            if cached.signature == signature {
                return cached.cwd.clone();
            }
        }
    }
    let cwd = read_qoder_transcript_cwd(path, bucket);
    if let Some(signature) = signature {
        let mut cache = QODER_CWD_CACHE.lock();
        if cache.len() >= CACHE_CAPACITY && !cache.contains_key(path) {
            cache.clear();
        }
        cache.insert(
            path.to_path_buf(),
            CachedQoderCwd {
                signature,
                cwd: cwd.clone(),
            },
        );
    }
    cwd
}

/// Candidate `<projects>/<slug>` dirs for one workspace — same spelling
/// spread as [`crate::history::discovery::claude_project_dirs`] (raw / trailing-trimmed / canonical).
/// `cli_encoded` marks the lossy qodercli namespace, where a transcript
/// without a usable cwd must not be assigned by directory name alone.
#[derive(Debug)]
struct QoderProjectDir {
    path: PathBuf,
    cli_encoded: bool,
}

fn qoder_project_dirs(base: &Path, workspace: &Path) -> Vec<QoderProjectDir> {
    fn push(
        out: &mut Vec<QoderProjectDir>,
        seen: &mut std::collections::HashSet<String>,
        base: &Path,
        spelling: &str,
    ) {
        // Qoder also uses ASCII-sanitized project names (notably for Chinese
        // and spaces). Prefer that spelling while retaining legacy dirs.
        for (slug, cli_encoded) in [
            (qoder_cli_project_slug(spelling), true),
            (qoder_encode_project_slug(spelling), false),
        ] {
            if !slug.is_empty() && seen.insert(slug.clone()) {
                out.push(QoderProjectDir {
                    path: base.join(slug),
                    cli_encoded,
                });
            }
        }
    }
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let raw = workspace.to_string_lossy().to_string();
    let trimmed = raw.trim_end_matches(['/', '\\']).to_string();
    push(&mut out, &mut seen, base, &raw);
    push(&mut out, &mut seen, base, &trimmed);
    for spelling in [&raw, &trimmed] {
        if let Ok(canonical) = std::fs::canonicalize(spelling) {
            let canonical = strip_verbatim_prefix(&canonical.to_string_lossy()).to_string();
            push(&mut out, &mut seen, base, &canonical);
        }
    }
    out
}

fn qoder_cwd_matches_workspace(
    cwd: &str,
    workspace: &Path,
    canonical_workspace: Option<&Path>,
) -> bool {
    let cwd = Path::new(cwd);
    cwd == workspace
        || canonical_workspace.is_some_and(|canonical| {
            std::fs::canonicalize(cwd).is_ok_and(|resolved| resolved == canonical)
        })
}

/// Qoder sessions: `<config-home>/projects/<cwd-slug>/<sessionId>.jsonl`, one
/// claude-shaped NDJSON file per session (reference qoder_history.rs). Each
/// distribution (Global `~/.qoder` / CN `~/.qoder-cn`) owns an independent
/// home. Directory candidates narrow the scan; the transcript cwd resolves
/// collisions before session IDs are deduplicated.
pub(in crate::history) fn discover_qoder(
    workspace: &Path,
    distribution: crate::engine::qoder::QoderDistribution,
) -> Vec<SessionFile> {
    let base =
        crate::engine::engine_home(None, distribution.default_config_dir_name()).join("projects");
    let mut out = Vec::new();
    let mut seen_sessions = std::collections::HashSet::new();
    let canonical_workspace = std::fs::canonicalize(workspace).ok();
    for dir in qoder_project_dirs(&base, workspace) {
        let Some(bucket) = dir.path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Ok(entries) = std::fs::read_dir(&dir.path) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Ok(metadata) = std::fs::metadata(&path) else {
                continue;
            };
            if !metadata.is_file() {
                continue;
            }
            match qoder_transcript_cwd(&path, bucket, &metadata) {
                Some(cwd)
                    if !qoder_cwd_matches_workspace(
                        &cwd,
                        workspace,
                        canonical_workspace.as_deref(),
                    ) =>
                {
                    continue;
                }
                // A lossy CLI bucket can contain sessions from several
                // workspaces. Without a matching cwd there is no safe way to
                // choose one; retain the old fallback only for legacy dirs.
                None if dir.cli_encoded => continue,
                _ => {}
            }
            if !seen_sessions.insert(stem.to_string()) {
                continue;
            }
            out.push(SessionFile {
                engine: distribution.engine_id(),
                session_id: stem.to_string(),
                workspace_path: workspace.to_string_lossy().to_string(),
                file_path: path,
            });
        }
    }
    out
}

/// True only when a readable transcript positively identifies another
/// workspace. Unknown or unreadable ownership stays conservative during GC.
pub(in crate::history) fn qoder_transcript_conflicts_with_workspace(
    path: &Path,
    workspace: &Path,
) -> bool {
    let Some(bucket) = path
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
    else {
        return false;
    };
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    let canonical_workspace = std::fs::canonicalize(workspace).ok();
    // A destructive GC decision must not depend on a cached head if the file
    // was replaced while preserving its size and mtime.
    read_qoder_transcript_cwd(path, bucket).is_some_and(|cwd| {
        if Path::new(&cwd) == workspace {
            return false;
        }
        // A dangling symlink or detached volume makes canonicalization fail.
        // Without it, a spelling difference is not positive evidence that the
        // transcript belongs elsewhere; preserve the user's indexed metadata.
        let Some(canonical) = canonical_workspace.as_deref() else {
            return false;
        };
        !qoder_cwd_matches_workspace(&cwd, workspace, Some(canonical))
    })
}

#[cfg(test)]
mod tests;
