use super::{same_or_child, try_peek_head_json_lines, SessionFile};
use std::path::{Path, PathBuf};

/// One CodeBuddy transcript found on disk. `session_id`/`cwd` come from its
/// head lines; the project directory name is CLI-private.
pub(in crate::history) struct CodebuddyTranscript {
    pub session_id: String,
    pub cwd: String,
    pub path: PathBuf,
    canonical_cwd: Option<PathBuf>,
    modified: std::time::SystemTime,
}

#[derive(Clone)]
struct CodebuddyIdentity {
    session_id: String,
    cwd: String,
}

struct CachedCodebuddyHead {
    signature: (i64, i64),
    identity: Option<CodebuddyIdentity>,
}

// Keep identity peeks out of no-op scans. Clearing at the bound is cheaper
// than LRU bookkeeping and mirrors the other small, rebuildable disk caches.
const CODEBUDDY_HEAD_CACHE_CAPACITY: usize = 4096;
static CODEBUDDY_HEAD_CACHE: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<PathBuf, CachedCodebuddyHead>>,
> = std::sync::LazyLock::new(|| parking_lot::Mutex::new(std::collections::HashMap::new()));

#[cfg(test)]
static CODEBUDDY_HEAD_READS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
pub(in crate::history) fn reset_codebuddy_head_read_count() {
    CODEBUDDY_HEAD_READS.store(0, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
pub(in crate::history) fn codebuddy_head_read_count() -> usize {
    CODEBUDDY_HEAD_READS.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
static CODEBUDDY_HEAD_TEST_IO_ERRORS: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashSet<PathBuf>>,
> = std::sync::LazyLock::new(|| parking_lot::Mutex::new(std::collections::HashSet::new()));

#[cfg(test)]
pub(in crate::history) fn inject_codebuddy_head_io_error(path: &Path) {
    CODEBUDDY_HEAD_TEST_IO_ERRORS
        .lock()
        .insert(path.to_path_buf());
}

/// Enumerate every CodeBuddy transcript once per scan.
///
/// The CLI names project dirs with its own encoding (drops the leading
/// separator, keeps spaces/underscores/case: /Users/a/CCGUI 项目/b →
/// Users-a-CCGUI 项目-b), which differs from claude_encode_project_path and is
/// not publicly specified. Attribution therefore uses the cwd recorded on each
/// transcript. A bounded (path, size, mtime) cache keeps unchanged heads out
/// of no-op scans; a changed or new file is identified once, not once per
/// workspace (the scan used to pay O(workspaces × transcripts) head reads).
/// Deduping by session id here, newest transcript wins, makes the retained
/// file deterministic: read_dir order is unspecified, and a session
/// can appear under several project dirs after a resume or workspace move.
pub(in crate::history) fn codebuddy_transcripts() -> Vec<CodebuddyTranscript> {
    let mut by_session: std::collections::HashMap<String, CodebuddyTranscript> =
        std::collections::HashMap::new();
    for transcript in codebuddy_raw_transcripts() {
        let session_id = transcript.session_id.clone();
        match by_session.entry(session_id) {
            std::collections::hash_map::Entry::Occupied(mut current) => {
                let kept = current.get();
                if (transcript.modified, &transcript.path) > (kept.modified, &kept.path) {
                    current.insert(transcript);
                }
            }
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(transcript);
            }
        }
    }
    let mut found: Vec<CodebuddyTranscript> = by_session.into_values().collect();
    // Stable candidate order regardless of hash iteration order.
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found
}

/// Every transcript path on disk, without reading content. Scanning and
/// deletion share this enumeration so a damaged duplicate remains deletable.
fn codebuddy_transcript_paths() -> Vec<PathBuf> {
    let base =
        crate::engine::engine_home(Some("CODEBUDDY_CONFIG_DIR"), ".codebuddy").join("projects");
    let mut found = Vec::new();
    let Ok(projects) = std::fs::read_dir(&base) else {
        return found;
    };
    for project in projects.flatten() {
        let dir = project.path();
        if !dir.is_dir() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                found.push(path);
            }
        }
    }
    found
}

/// Every parseable transcript on disk (no dedupe). Newest-wins selection must
/// compare all copies before choosing the retained one.
fn codebuddy_raw_transcripts() -> Vec<CodebuddyTranscript> {
    let mut found = Vec::new();
    for path in codebuddy_transcript_paths() {
        let metadata = std::fs::metadata(&path).ok();
        let signature = metadata
            .as_ref()
            .and_then(|metadata| codebuddy_metadata_signature(metadata));
        let Ok(Some(identity)) = codebuddy_head_with_signature(&path, signature) else {
            continue;
        };
        let modified = metadata
            .and_then(|metadata| metadata.modified().ok())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        // Resolve once per transcript per scan, not once per workspace. Keep
        // this outside the content cache so retargeting a symlink is observed.
        let canonical_cwd = std::fs::canonicalize(&identity.cwd).ok();
        found.push(CodebuddyTranscript {
            session_id: identity.session_id,
            cwd: identity.cwd,
            canonical_cwd,
            path,
            modified,
        });
    }
    found
}

pub(in crate::history) fn discover_codebuddy_in(
    transcripts: &[CodebuddyTranscript],
    workspace: &Path,
) -> Vec<SessionFile> {
    // Canonicalize each workspace once per scan. Transcript cwd resolution was
    // done once during enumeration, avoiding a canonicalize per workspace×transcript.
    let canonical_workspace = std::fs::canonicalize(workspace).ok();
    transcripts
        .iter()
        .filter(|transcript| {
            same_or_child(Path::new(&transcript.cwd), workspace)
                || canonical_workspace.as_ref().is_some_and(|workspace| {
                    transcript
                        .canonical_cwd
                        .as_ref()
                        .is_some_and(|cwd| same_or_child(cwd, workspace))
                })
        })
        .map(|transcript| SessionFile {
            engine: "codebuddy",
            session_id: transcript.session_id.clone(),
            workspace_path: workspace.to_string_lossy().to_string(),
            file_path: transcript.path.clone(),
        })
        .collect()
}

#[cfg(test)]
pub(in crate::history) fn discover_codebuddy(workspace: &Path) -> Vec<SessionFile> {
    discover_codebuddy_in(&codebuddy_transcripts(), workspace)
}

/// Session id recorded in a transcript's head. `Ok(None)` means the file was
/// read successfully but carried no identity; `Err` means that is still unknown.
pub(in crate::history) fn codebuddy_session_id(path: &Path) -> std::io::Result<Option<String>> {
    Ok(codebuddy_head(path)?.map(|identity| identity.session_id))
}

/// Every on-disk transcript carrying `session_id`. A successfully read copy
/// with a damaged/identity-free head falls back to its file stem. An I/O error
/// skips that copy: its stem is not evidence of the session it belongs to.
pub(in crate::history) fn codebuddy_session_paths(session_id: &str) -> Vec<PathBuf> {
    codebuddy_transcript_paths()
        .into_iter()
        .filter(|path| match codebuddy_session_id(path) {
            Ok(Some(id)) => id == session_id,
            Ok(None) => path.file_stem().and_then(|stem| stem.to_str()) == Some(session_id),
            Err(_) => false,
        })
        .collect()
}

fn codebuddy_metadata_signature(metadata: &std::fs::Metadata) -> Option<(i64, i64)> {
    let mtime_ms = metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_millis() as i64;
    Some((metadata.len() as i64, mtime_ms))
}

fn codebuddy_head(path: &Path) -> std::io::Result<Option<CodebuddyIdentity>> {
    let signature = std::fs::metadata(path)
        .ok()
        .and_then(|metadata| codebuddy_metadata_signature(&metadata));
    codebuddy_head_with_signature(path, signature)
}

fn codebuddy_head_with_signature(
    path: &Path,
    signature: Option<(i64, i64)>,
) -> std::io::Result<Option<CodebuddyIdentity>> {
    if let Some(signature) = signature {
        let cached = CODEBUDDY_HEAD_CACHE
            .lock()
            .get(path)
            .and_then(|cached| (cached.signature == signature).then(|| cached.identity.clone()));
        if let Some(identity) = cached {
            return Ok(identity);
        }
    }

    // Only successful reads enter the cache, including confirmed malformed or
    // identity-free files. A transient error must be retried on the next scan.
    let identity = read_codebuddy_head(path)?;
    if let Some(signature) = signature {
        let mut cache = CODEBUDDY_HEAD_CACHE.lock();
        if cache.len() >= CODEBUDDY_HEAD_CACHE_CAPACITY && !cache.contains_key(path) {
            cache.clear();
        }
        cache.insert(
            path.to_path_buf(),
            CachedCodebuddyHead {
                signature,
                identity: identity.clone(),
            },
        );
    }
    Ok(identity)
}

/// Session identity from a CodeBuddy transcript's head lines: every
/// conversation line carries `sessionId` and `cwd` (e.g.
/// `{"type":"message","role":"user",...,"sessionId":...,"cwd":...}`).
/// Non-conversation head lines (file-history-snapshot, ai-title) are skipped
/// while scanning. Falls back to the file stem when the line carries cwd
/// but no sessionId. Bookkeeping lines consume the same budget as
/// conversation lines, and `peek_head_json_lines` already caps total bytes,
/// so a generous line budget costs nothing and avoids dropping sessions whose
/// head carries many snapshots.
fn read_codebuddy_head(path: &Path) -> std::io::Result<Option<CodebuddyIdentity>> {
    #[cfg(test)]
    if CODEBUDDY_HEAD_TEST_IO_ERRORS.lock().remove(path) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "injected CodeBuddy head read failure",
        ));
    }

    #[cfg(test)]
    CODEBUDDY_HEAD_READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

    for head in try_peek_head_json_lines(path, false, 64)? {
        let Some(cwd) = head
            .get("cwd")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(id) = head
            .get("sessionId")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                path.file_stem()
                    .and_then(|s| s.to_str())
                    .map(str::to_string)
            })
        else {
            return Ok(None);
        };
        return Ok(Some(CodebuddyIdentity {
            session_id: id,
            cwd: cwd.to_string(),
        }));
    }
    Ok(None)
}

#[cfg(test)]
mod tests;
