//! Session-file discovery: enumerate per-engine session files on disk and
//! identify head-keyed engine files. The scan pipeline that consumes these
//! candidates lives in `scanner.rs`; deletion (`reader.rs`) shares the
//! anchor roots so a discoverable session is always deletable.
use super::{same_or_child, SessionFile};
use std::path::{Path, PathBuf};

/// Bounded head peek: parse up to `max_lines` JSON lines from the head of a
/// file (plain or zstd). Reads in 16 KiB chunks and stops as soon as
/// `max_lines` complete lines have arrived, so a file costs ~tens of KB,
/// never the full cap. Codex embeds its full base_instructions system
/// prompt in the `session_meta` line, so line 1 alone runs to tens of KB —
/// a fixed 16 KiB read truncated it mid-JSON and every newer rollout failed
/// identification, while a fixed 1 MiB read would pull ~1 GB per 1000 files
/// on a cold scan for lines it never uses. Total reads stay bounded by
/// MAX_HEAD_BYTES. Newer pi-family files prepend a `title` line before the
/// `session` line, so line 1 alone is not enough either.
fn peek_head_json_lines(
    path: &Path,
    zstd_compressed: bool,
    max_lines: usize,
) -> Vec<serde_json::Value> {
    try_peek_head_json_lines(path, zstd_compressed, max_lines).unwrap_or_default()
}

/// Fallible variant for callers that must not confuse an unreadable file with
/// a successfully inspected file carrying no usable identity.
fn try_peek_head_json_lines(
    path: &Path,
    zstd_compressed: bool,
    max_lines: usize,
) -> std::io::Result<Vec<serde_json::Value>> {
    use std::io::{BufReader, Read};
    const CHUNK_BYTES: usize = 16 * 1024;
    const MAX_HEAD_BYTES: usize = 1024 * 1024;
    let file = std::fs::File::open(path)?;
    let mut reader: Box<dyn Read> = if zstd_compressed {
        Box::new(zstd::stream::read::Decoder::new(BufReader::new(file))?)
    } else {
        Box::new(file)
    };
    let mut buf = Vec::new();
    // Incremental newline count: re-scanning the whole buffer per chunk is
    // O(n²) on a long head.
    let mut newline_count = 0usize;
    let mut eof = false;
    while newline_count < max_lines && buf.len() < MAX_HEAD_BYTES {
        let mut chunk = [0u8; CHUNK_BYTES];
        match reader.read(&mut chunk) {
            Ok(0) => {
                eof = true;
                break;
            }
            Ok(n) => {
                newline_count += chunk[..n].iter().filter(|&&b| b == b'\n').count();
                buf.extend_from_slice(&chunk[..n]);
            }
            Err(error) => return Err(error),
        }
    }
    let head = String::from_utf8_lossy(&buf);
    let mut lines: Vec<&str> = head.split('\n').collect();
    if !eof {
        // The cap (or an unlucky chunk boundary) can leave the tail segment
        // mid-line; a partial line never parses, so drop it. At EOF the tail
        // is a complete final line.
        lines.pop();
    }
    Ok(lines
        .into_iter()
        .take(max_lines)
        .filter_map(|line| serde_json::from_str(line.trim()).ok())
        .collect())
}

pub(super) fn discover_claude(workspace: &Path) -> Vec<SessionFile> {
    // The CLI's config root honors CLAUDE_CONFIG_DIR; pinning ~/.claude here
    // would lose the history of users who relocate it.
    let base = crate::engine::engine_home(Some("CLAUDE_CONFIG_DIR"), ".claude").join("projects");
    let mut out = Vec::new();
    let mut seen_sessions = std::collections::HashSet::new();
    for dir in claude_project_dirs(&base, workspace) {
        let Ok(entries) = std::fs::read_dir(&dir) else {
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
            if stem == "history" || !seen_sessions.insert(stem.to_string()) {
                continue;
            }
            out.push(SessionFile {
                engine: "claude",
                session_id: stem.to_string(),
                workspace_path: workspace.to_string_lossy().to_string(),
                file_path: path,
            });
        }
    }
    out
}

/// One CodeBuddy transcript found on disk. `session_id`/`cwd` come from its
/// head lines; the project directory name is CLI-private.
pub(super) struct CodebuddyTranscript {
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
pub(super) fn reset_codebuddy_head_read_count() {
    CODEBUDDY_HEAD_READS.store(0, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
pub(super) fn codebuddy_head_read_count() -> usize {
    CODEBUDDY_HEAD_READS.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
static CODEBUDDY_HEAD_TEST_IO_ERRORS: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashSet<PathBuf>>,
> = std::sync::LazyLock::new(|| parking_lot::Mutex::new(std::collections::HashSet::new()));

#[cfg(test)]
pub(super) fn inject_codebuddy_head_io_error(path: &Path) {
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
pub(super) fn codebuddy_transcripts() -> Vec<CodebuddyTranscript> {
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

pub(super) fn discover_codebuddy_in(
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
pub(super) fn discover_codebuddy(workspace: &Path) -> Vec<SessionFile> {
    discover_codebuddy_in(&codebuddy_transcripts(), workspace)
}

/// Session id recorded in a transcript's head. `Ok(None)` means the file was
/// read successfully but carried no identity; `Err` means that is still unknown.
pub(super) fn codebuddy_session_id(path: &Path) -> std::io::Result<Option<String>> {
    Ok(codebuddy_head(path)?.map(|identity| identity.session_id))
}

/// Every on-disk transcript carrying `session_id`. A successfully read copy
/// with a damaged/identity-free head falls back to its file stem. An I/O error
/// skips that copy: its stem is not evidence of the session it belongs to.
pub(super) fn codebuddy_session_paths(session_id: &str) -> Vec<PathBuf> {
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
        let cached = CODEBUDDY_HEAD_CACHE.lock().get(path).and_then(|cached| {
            (cached.signature == signature).then(|| cached.identity.clone())
        });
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

/// Strip the `\\?\` verbatim prefix Windows `canonicalize` adds — the CLI
/// encodes the plain path, so the prefix would break the match.
fn strip_verbatim_prefix(path: &str) -> &str {
    path.strip_prefix(r"\\?\").unwrap_or(path)
}

/// Candidate `<projects>/<encoded>` dirs for one workspace. Windows terminals
/// disagree on drive-letter case, slash direction, and trailing separators,
/// and the CLI encodes whatever cwd spelling it saw — so try the raw
/// spelling, a trailing-separator-trimmed one, and the canonicalized path.
fn claude_project_dirs(base: &Path, workspace: &Path) -> Vec<PathBuf> {
    fn push(
        out: &mut Vec<PathBuf>,
        seen: &mut std::collections::HashSet<String>,
        base: &Path,
        spelling: &str,
    ) {
        if !spelling.is_empty() && seen.insert(spelling.to_string()) {
            out.push(base.join(super::claude_encode_project_path(spelling)));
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

/// v0.9 managed provider homes (`~/.ccgui/<engine>-provider-homes/<id>/`):
/// sessions launched under a managed provider profile wrote into these
/// CLI-home-shaped dirs. Scanned so users upgrading from v0.9 keep that
/// history instead of watching it vanish from the sidebar.
fn legacy_provider_homes(dir_name: &str) -> Vec<PathBuf> {
    let root = crate::paths::legacy_home().join(dir_name);
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect()
}

pub(super) fn discover_kimi(workspace: &Path) -> Vec<SessionFile> {
    let homes = dir_session_anchor_roots("kimi");
    let mut out = Vec::new();
    let mut seen_paths = std::collections::HashSet::new();
    for base in homes {
        for file in discover_kimi_in(&base, workspace) {
            if seen_paths.insert(file.file_path.clone()) {
                out.push(file);
            }
        }
    }
    out
}

fn discover_kimi_in(base: &Path, workspace: &Path) -> Vec<SessionFile> {
    let Ok(raw) = std::fs::read_to_string(base.join("session_index.jsonl")) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in raw.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let work_dir = value
            .get("workDir")
            .or_else(|| value.get("work_dir"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if work_dir.is_empty() || !same_or_child(Path::new(work_dir), workspace) {
            continue;
        }
        let session_id = value
            .get("sessionId")
            .or_else(|| value.get("session_id"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let session_dir = value
            .get("sessionDir")
            .or_else(|| value.get("session_dir"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if session_id.is_empty() || session_dir.is_empty() {
            continue;
        }
        let wire = PathBuf::from(&session_dir)
            .join("agents")
            .join("main")
            .join("wire.jsonl");
        if wire.is_file() {
            out.push(SessionFile {
                engine: "kimi",
                session_id,
                workspace_path: workspace.to_string_lossy().to_string(),
                file_path: wire,
            });
        }
    }
    out
}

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
                && (qoder_cli_project_slug(cwd) == bucket || qoder_encode_project_slug(cwd) == bucket))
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
/// spread as [`claude_project_dirs`] (raw / trailing-trimmed / canonical).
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
pub(super) fn discover_qoder(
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
pub(super) fn qoder_transcript_conflicts_with_workspace(path: &Path, workspace: &Path) -> bool {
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

/// OpenCode data roots holding `storage/{session,message,part}/…` and
/// `opencode.db` (reference commands_opencode_catalog.rs
/// ::opencode_data_candidate_roots).
fn opencode_data_roots(workspace: &Path) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(home) = std::env::var_os("OPENCODE_HOME") {
        roots.push(PathBuf::from(home));
    }
    if let Some(dir) = dirs::data_local_dir() {
        roots.push(dir.join("opencode"));
    }
    if let Some(dir) = dirs::data_dir() {
        roots.push(dir.join("opencode"));
    }
    // `dirs::home_dir()` reads the Windows Known Folder API, which ignores
    // HOME/USERPROFILE, so a scratch home never reached this root. Same split
    // `paths::home_dir` already applies for the v0.9 legacy homes; production
    // resolves identically either way.
    roots.push(
        crate::paths::home_dir()
            .join(".local")
            .join("share")
            .join("opencode"),
    );
    roots.push(workspace.join(".opencode"));
    let mut deduped: Vec<PathBuf> = Vec::new();
    for root in roots {
        if !deduped.contains(&root) {
            deduped.push(root);
        }
    }
    deduped
}

// OpenCode scan budgets. Session metadata files are ~400 bytes of pretty
// JSON; the caps exist so a bloated storage tree costs a bounded readdir
// count plus a few KB per file, never an unbounded walk (the repo has a
// 287MB-scan incident in its history).
const MAX_OPENCODE_PROJECT_DIRS: usize = 64;
const MAX_OPENCODE_SESSION_FILES: usize = 512;
const MAX_OPENCODE_META_BYTES: u64 = 64 * 1024;

/// Parse a small JSON file (opencode pretty-prints, so line readers do not
/// apply), reading at most `max_bytes`. Truncated or invalid JSON → None.
fn read_small_json(path: &Path, max_bytes: u64) -> Option<serde_json::Value> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    let mut buf = String::new();
    file.take(max_bytes).read_to_string(&mut buf).ok()?;
    serde_json::from_str(&buf).ok()
}

/// True when a one-row probe (`SELECT 1 …`) matches. Used to feature-detect
/// optional OpenCode schema (`session.parent_id`, the `message` table) before
/// referencing it in a query, so a database that predates a column still
/// scans instead of silently returning nothing.
fn sqlite_has(conn: &rusqlite::Connection, probe: &str) -> bool {
    conn.query_row(probe, [], |_| Ok(())).is_ok()
}

/// `AND …` fragment restricting `session` rows to those the sidebar should
/// show: no spawned subagents (`parent_id` set) and at least one message.
/// Empty when the schema predates `parent_id` / the `message` table, so such a
/// database degrades to "show everything" instead of "show nothing".
fn opencode_visible_filter(conn: &rusqlite::Connection) -> String {
    let mut filter = String::new();
    if sqlite_has(conn, "SELECT 1 FROM pragma_table_info('session') WHERE name='parent_id'") {
        filter.push_str(" AND parent_id IS NULL");
    }
    if sqlite_has(conn, "SELECT 1 FROM sqlite_master WHERE type='table' AND name='message'") {
        filter.push_str(" AND EXISTS (SELECT 1 FROM message m WHERE m.session_id = session.id)");
    }
    filter
}

/// Of `session_ids`, the subset still visible in the sidebar. `None` when the
/// address is not a db one or the database can't be read — callers must then
/// leave the indexed rows alone rather than prune on a transient failure.
pub(super) fn opencode_db_visible_sessions(
    db: &Path,
    session_ids: &[String],
) -> Option<std::collections::HashSet<String>> {
    if db.file_name().and_then(|n| n.to_str()) != Some("opencode.db") {
        return None;
    }
    let conn = rusqlite::Connection::open_with_flags(
        db,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .ok()?;
    let mut filter = opencode_visible_filter(&conn);
    // Discovery lists only unarchived rows; an archived one indexed earlier
    // must leave the sidebar too.
    if sqlite_has(&conn, "SELECT 1 FROM pragma_table_info('session') WHERE name='time_archived'") {
        filter.insert_str(0, " AND time_archived IS NULL");
    }
    let mut visible = std::collections::HashSet::new();
    // Chunk to stay well under SQLite's bound-variable limit.
    for chunk in session_ids.chunks(200) {
        let placeholders = std::iter::repeat_n("?", chunk.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!("SELECT id FROM session WHERE id IN ({placeholders}){filter}");
        let mut stmt = conn.prepare(&sql).ok()?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                r.get::<_, String>(0)
            })
            .ok()?;
        for id in rows.flatten() {
            visible.insert(id);
        }
    }
    Some(visible)
}

/// OpenCode sessions, from either storage generation. Legacy (≤1.1.x) keeps
/// one JSON tree per data root (`<root>/storage/session/<projectId>/<id>.json`,
/// shape `{id, projectID, directory, title, time:{created,updated}}`); ≥1.18
/// keeps one SQLite database per root (`<root>/opencode.db`). Both attribute a
/// session to a workspace by its recorded `directory`.
pub(super) fn discover_opencode(workspace: &Path) -> Vec<SessionFile> {
    let mut out = Vec::new();
    let mut seen_sessions = std::collections::HashSet::new();
    for root in opencode_data_roots(workspace) {
        let in_database = opencode_db_updated_times(&root);
        discover_opencode_tree(&root, workspace, &in_database, &mut seen_sessions, &mut out);
        discover_opencode_db(&root, workspace, &mut seen_sessions, &mut out);
    }
    out
}

/// `time_updated` of every session row, hidden (archived / subagent) rows
/// included. Empty when the database is missing, unreadable or predates the
/// column: its sessions are not discovered either, so the tree stays in use.
pub(super) fn opencode_db_updated_times(root: &Path) -> std::collections::HashMap<String, i64> {
    let db = root.join("opencode.db");
    if !db.is_file() {
        return Default::default();
    }
    let Ok(conn) = rusqlite::Connection::open_with_flags(
        &db,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ) else {
        return Default::default();
    };
    let Ok(mut stmt) = conn.prepare("SELECT id, time_updated FROM session") else {
        return Default::default();
    };
    let Ok(rows) = stmt.query_map([], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?.unwrap_or(0)))
    }) else {
        return Default::default();
    };
    // All or nothing: a partial set would flip a session between its copies
    // from one scan to the next.
    rows.collect::<Result<_, _>>().unwrap_or_default()
}

/// OpenCode 1.2+ copies the JSON tree into `opencode.db` once, never reads the
/// tree again and leaves it on disk. The database copy wins unless the tree
/// was updated later (a 1.1 binary still writing it after trying 1.2).
fn opencode_tree_superseded(
    in_database: &std::collections::HashMap<String, i64>,
    session_id: &str,
    meta: &serde_json::Value,
) -> bool {
    let tree_updated = meta
        .get("time")
        .and_then(|time| time.get("updated"))
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0);
    in_database
        .get(session_id)
        .is_some_and(|db_updated| *db_updated >= tree_updated)
}

/// `<root>` of a tree session file `<root>/storage/session/<project>/<id>.json`.
pub(super) fn opencode_tree_root(file: &Path) -> Option<&Path> {
    let session_dir = file.parent()?.parent()?;
    let storage = session_dir.parent()?;
    (session_dir.file_name()? == "session" && storage.file_name()? == "storage")
        .then(|| storage.parent())
        .flatten()
}

/// Whether an indexed tree session file is superseded by its root's database
/// (see [`opencode_tree_superseded`]); unreadable metadata never is.
pub(super) fn opencode_tree_file_superseded(
    in_database: &std::collections::HashMap<String, i64>,
    session_id: &str,
    file: &Path,
) -> bool {
    read_small_json(file, MAX_OPENCODE_META_BYTES)
        .is_some_and(|meta| opencode_tree_superseded(in_database, session_id, &meta))
}

/// Legacy JSON storage tree: `storage/session/<projectId>/<sessionId>.json`
/// (opencode ≤1.1.x). Attribution comes from the metadata's `directory`.
fn discover_opencode_tree(
    root: &Path,
    workspace: &Path,
    in_database: &std::collections::HashMap<String, i64>,
    seen_sessions: &mut std::collections::HashSet<String>,
    out: &mut Vec<SessionFile>,
) {
    let session_root = root.join("storage").join("session");
    let Ok(projects) = std::fs::read_dir(&session_root) else {
        return;
    };
    for (index, project) in projects.flatten().enumerate() {
        if index >= MAX_OPENCODE_PROJECT_DIRS {
            break;
        }
        let project_dir = project.path();
        if !project_dir.is_dir() {
            continue;
        }
        let Ok(files) = std::fs::read_dir(&project_dir) else {
            continue;
        };
        for (index, file) in files.flatten().enumerate() {
            if index >= MAX_OPENCODE_SESSION_FILES {
                break;
            }
            let path = file.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(meta) = read_small_json(&path, MAX_OPENCODE_META_BYTES) else {
                continue;
            };
            let directory = meta.get("directory").and_then(|v| v.as_str()).unwrap_or("");
            if directory.is_empty() || !same_or_child(Path::new(directory), workspace) {
                continue;
            }
            let session_id = meta
                .get("id")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .or_else(|| path.file_stem().and_then(|s| s.to_str()).map(str::to_string))
                .unwrap_or_default();
            if session_id.is_empty()
                || opencode_tree_superseded(in_database, &session_id, &meta)
                || !seen_sessions.insert(session_id.clone())
            {
                continue;
            }
            out.push(SessionFile {
                engine: "opencode",
                session_id,
                workspace_path: workspace.to_string_lossy().to_string(),
                file_path: path,
            });
        }
    }
}

/// OpenCode ≥1.18 collapsed the tree into one SQLite database per data root
/// (`<root>/opencode.db`, `session`/`message`/`part` tables). Without this
/// arm a restart finds no OpenCode session at all — the old tree no longer
/// exists to scan. Each row gets a virtual [`super::opencode_db_session_path`]
/// address so the path-keyed pipeline can read/delete it.
fn discover_opencode_db(
    root: &Path,
    workspace: &Path,
    seen_sessions: &mut std::collections::HashSet<String>,
    out: &mut Vec<SessionFile>,
) {
    let db = root.join("opencode.db");
    if !db.is_file() {
        return;
    }
    // Read-only: a live `opencode serve` holds the database (WAL), and a scan
    // must never mutate it.
    let Ok(conn) = rusqlite::Connection::open_with_flags(
        &db,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ) else {
        return;
    };
    // Since 1.18 a spawned subagent is its own `session` row: `parent_id` is
    // set and `directory` is the parent's workspace, so an unfiltered scan
    // lists every subagent next to its parent — the same duplicate-conversation
    // problem the codex/dsh subagent arms below already drop (the live turn
    // surfaces subagents in the subagent strip instead). A row that never
    // received a message is an abandoned new-chat and belongs in the same
    // bucket. `opencode_visible_filter` probes the columns/tables first: a
    // database whose schema predates them degrades to "list everything".
    let query = format!(
        "SELECT id, directory FROM session WHERE time_archived IS NULL{} \
         ORDER BY time_updated DESC LIMIT ?1",
        opencode_visible_filter(&conn)
    );
    let Ok(mut stmt) = conn.prepare(&query) else {
        return;
    };
    let Ok(rows) = stmt.query_map([MAX_OPENCODE_SESSION_FILES as i64], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    }) else {
        return;
    };
    for row in rows.flatten() {
        let (session_id, directory) = row;
        if session_id.is_empty() || directory.is_empty() {
            continue;
        }
        if !same_or_child(Path::new(&directory), workspace)
            || !seen_sessions.insert(session_id.clone())
        {
            continue;
        }
        out.push(SessionFile {
            engine: "opencode",
            session_id: session_id.clone(),
            workspace_path: workspace.to_string_lossy().to_string(),
            file_path: super::opencode_db_session_path(&db, &session_id),
        });
    }
}

fn grok_url_decode(encoded: &str) -> String {
    let bytes = encoded.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = &encoded[i + 1..i + 3];
            if let Ok(byte) = u8::from_str_radix(hex, 16) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

pub(super) fn discover_grok(workspace: &Path) -> Vec<SessionFile> {
    let roots = dir_session_anchor_roots("grok");
    let mut out = Vec::new();
    for root in roots {
        out.extend(discover_grok_in(&root, workspace));
    }
    out
}

/// 目录型引擎(kimi/grok/dsh)会话目录的锚定根。kimi 的会话目录直接落在
/// 各 home 下(session_index 记录绝对路径);grok/dsh 落在 <home>/sessions/
/// 的 cwd 子目录下。发现(本模块)与删除(reader)共用这一份,保证
/// 「扫得到的会话必然删得掉」——v0.9 的 legacy/provider home 也在其列。
pub(crate) fn dir_session_anchor_roots(engine: &str) -> Vec<PathBuf> {
    match engine {
        "kimi" => {
            // Current CLI home, the v0.9-era CLI home (`~/.kimi`, KIMI_HOME
            // override), and every v0.9 managed provider home.
            let mut homes = vec![crate::engine::engine_home(None, ".kimi-code")];
            homes.push(crate::engine::engine_home(Some("KIMI_HOME"), ".kimi"));
            homes.extend(legacy_provider_homes("kimi-provider-homes"));
            homes
        }
        "grok" => {
            let mut roots = vec![crate::engine::engine_home(None, ".grok").join("sessions")];
            roots.extend(
                legacy_provider_homes("grok-provider-homes")
                    .into_iter()
                    .map(|home| home.join("sessions")),
            );
            roots
        }
        "dsh" => vec![crate::engine::engine_home(Some("DSH_HOME"), ".dsh").join("sessions")],
        // minimax: 会话目录落在 <data>/v2/sessions/<日期>/…-session_<id>/ 下,
        // db 行的 history_relative_dir 记录相对路径;锚定根与发现同源。
        "minimax" => {
            vec![crate::engine::engine_home(Some("MINIMAX_DATA_DIR"), ".minimax")
                .join("v2")
                .join("sessions")]
        }
        _ => Vec::new(),
    }
}

fn discover_grok_in(sessions_root: &Path, workspace: &Path) -> Vec<SessionFile> {
    let Ok(cwd_dirs) = std::fs::read_dir(sessions_root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for cwd_entry in cwd_dirs.flatten() {
        let cwd_dir = cwd_entry.path();
        if !cwd_dir.is_dir() {
            continue;
        }
        let decoded = grok_url_decode(&cwd_entry.file_name().to_string_lossy());
        if !same_or_child(Path::new(&decoded), workspace) {
            continue;
        }
        let Ok(session_dirs) = std::fs::read_dir(&cwd_dir) else {
            continue;
        };
        for session_entry in session_dirs.flatten() {
            let session_dir = session_entry.path();
            if !session_dir.is_dir() {
                continue;
            }
            let chat = session_dir.join("chat_history.jsonl");
            if !chat.is_file() {
                continue;
            }
            let session_id = session_entry.file_name().to_string_lossy().to_string();
            if session_id.is_empty() {
                continue;
            }
            out.push(SessionFile {
                engine: "grok",
                session_id,
                workspace_path: workspace.to_string_lossy().to_string(),
                file_path: chat,
            });
        }
    }
    out
}

/// Match Windows drive/UNC paths as recorded by the CLI, the directory
/// picker and the grant dialog, without probing paths that may be offline.
pub(crate) fn agy_path_key(path: &Path) -> PathBuf {
    let path = path.to_string_lossy().replace('\\', "/").to_lowercase();
    if let Some(unc) = path.strip_prefix("//?/unc/") {
        return PathBuf::from(format!("//{unc}"));
    }
    PathBuf::from(path.strip_prefix("//?/").unwrap_or(&path))
}

#[derive(Default)]
struct AgyWorkspaces {
    launched: std::collections::HashMap<String, PathBuf>,
    indexed: std::collections::HashMap<String, (PathBuf, i64)>,
    granted: std::collections::HashSet<PathBuf>,
    revoked: std::collections::HashMap<PathBuf, i64>,
}

#[cfg(any(windows, test))]
fn agy_hints<K: Eq + std::hash::Hash, V>(
    conn: &rusqlite::Connection,
    sql: &str,
    decode: impl Fn(&rusqlite::Row<'_>) -> rusqlite::Result<(K, V)>,
) -> Result<std::collections::HashMap<K, V>, String> {
    let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
    let mut rows = stmt.query([]).map_err(|e| e.to_string())?;
    let mut hints = std::collections::HashMap::new();
    while let Some(row) = rows.next().map_err(|e| e.to_string())? {
        match decode(row) {
            Ok((key, value)) => {
                hints.insert(key, value);
            }
            Err(e) => eprintln!("[scanner] skipping undecodable AGY workspace hint: {e}"),
        }
    }
    Ok(hints)
}

impl AgyWorkspaces {
    #[cfg(any(windows, test))]
    fn load(db: &crate::db::Db) -> Result<Self, String> {
        let granted = db.granted_roots()?.iter()
            .map(|p| agy_path_key(p.as_ref()))
            .collect();
        let conn = db.read();
        Ok(Self {
            launched: agy_hints(
                &conn,
                "SELECT session_id, workspace_path FROM session_workspaces WHERE engine='agy'",
                |r| Ok((r.get(0)?, PathBuf::from(r.get::<_, String>(1)?))),
            )?,
            indexed: agy_hints(
                &conn,
                "SELECT session_id, workspace_path, COALESCE(created_at, file_mtime_ms)
                 FROM sessions WHERE engine='agy'",
                |r| Ok((r.get(0)?, (agy_path_key(r.get::<_, String>(1)?.as_ref()), r.get(2)?))),
            )?,
            revoked: agy_hints(
                &conn,
                "SELECT path, agy_revoked_at FROM workspaces WHERE agy_revoked_at IS NOT NULL",
                |r| Ok((agy_path_key(r.get::<_, String>(0)?.as_ref()), r.get(1)?)),
            )?,
            granted,
        })
    }

    // A grant is mutable and may also be a registered project. Never use it
    // to displace a direct match for the indexed workspace. An ancestor-only
    // match can still be corrected by a unique project in the summary.
    fn summary_owner<'a>(
        &self,
        id: &str,
        paths: impl Iterator<Item = PathBuf>,
        owner: impl Fn(&Path) -> Option<&'a PathBuf>,
    ) -> Option<&'a PathBuf> {
        let mut first = None;
        let mut previous = None;
        let mut primary = None;
        let mut direct = false;
        let mut ambiguous = false;
        let mut first_direct = None;
        let indexed = self.indexed.get(id);
        for path in paths {
            let Some(workspace) = owner(&path) else {
                continue;
            };
            first.get_or_insert(workspace);
            let path_key = agy_path_key(&path);
            let workspace_key = agy_path_key(workspace);
            let exact = path_key == workspace_key;
            if exact {
                first_direct.get_or_insert(workspace);
            }
            if indexed.is_some_and(|(old, _)| *old == workspace_key) {
                if exact {
                    return Some(workspace);
                }
                previous = Some(workspace);
            }
            // Revoking a formerly granted project is not new evidence of
            // ownership. This affects only sessions predating the revocation.
            let extra = self.granted.contains(&path_key)
                || indexed.is_some_and(|(_, created)| {
                    self.revoked.get(&path_key).is_some_and(|revoked| created <= revoked)
                });
            if !extra {
                ambiguous |= primary.is_some_and(|other| other != workspace);
                direct |= exact;
                primary = Some(workspace);
            }
        }
        if ambiguous {
            previous.or(first)
        } else if direct {
            primary
        } else {
            // Two ancestor matches remain equally weak after a grant is revoked.
            previous.or(first_direct).or(primary).or(first)
        }
    }
}

#[cfg(windows)]
pub(super) fn discover_agy(
    workspaces: &[PathBuf],
    db: &crate::db::Db,
) -> Result<Vec<SessionFile>, String> {
    let hints = AgyWorkspaces::load(db)?;
    Ok(discover_agy_in(
        &crate::engine::agy::agy_home(),
        workspaces,
        Some(&hints),
    ))
}

#[cfg(not(windows))]
pub(super) fn discover_agy(workspaces: &[PathBuf]) -> Vec<SessionFile> {
    discover_agy_in(&crate::engine::agy::agy_home(), workspaces, None)
}

/// Antigravity conversations live under `~/.gemini/antigravity-cli/` as
/// sqlite files, indexed by `conversation_summaries.db` (`workspace_uris`).
fn discover_agy_in(
    home: &Path,
    workspaces: &[PathBuf],
    hints: Option<&AgyWorkspaces>,
) -> Vec<SessionFile> {
    let windows_roots = hints.map(|_| {
        workspaces.iter().map(|root| (agy_path_key(root), root)).collect::<Vec<_>>()
    });
    let owner = |path: &Path| {
        if let Some(roots) = &windows_roots {
            let key = agy_path_key(path);
            return roots.iter().filter(|(root, _)| key.starts_with(root))
                .max_by_key(|(root, _)| root.components().count())
                .map(|(_, root)| *root);
        }
        workspaces
            .iter()
            .filter(|workspace| same_or_child(path, workspace))
            .max_by_key(|workspace| workspace.components().count())
    };
    let conv_dir = home.join("conversations");
    let mut by_id = std::collections::HashMap::<String, &PathBuf>::new();

    if let Ok(conn) = rusqlite::Connection::open_with_flags(
        home.join("conversation_summaries.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ) {
        if let Ok(mut stmt) =
            conn.prepare("SELECT conversation_id, workspace_uris FROM conversation_summaries")
        {
            if let Ok(rows) = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            }) {
                for row in rows.flatten() {
                    let (id, uris) = row;
                    if id.trim().is_empty() {
                        continue;
                    }
                    let Ok(uris) = serde_json::from_str::<Vec<String>>(&uris) else {
                        continue;
                    };
                    let paths = uris.iter().filter_map(|uri| file_uri_path(uri));
                    let workspace = match hints {
                        Some(hints) => hints.summary_owner(&id, paths, owner),
                        None => paths.filter_map(|path| owner(&path)).next(),
                    };
                    if let Some(workspace) = workspace {
                        by_id.entry(id).or_insert(workspace);
                    }
                }
            }
        }
    }

    if let Ok(text) = std::fs::read_to_string(home.join("cache").join("last_conversations.json")) {
        if let Ok(map) = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&text) {
            for (cwd, id) in map {
                let Some(id) = id.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    continue;
                };
                if let Some(workspace) = owner(Path::new(&cwd)) {
                    // The cached cwd identifies where the CLI ran. Summary URIs
                    // can also include directories granted through --add-dir.
                    if hints.is_some() {
                        by_id.insert(id.to_string(), workspace);
                    } else {
                        by_id.entry(id.to_string()).or_insert(workspace);
                    }
                }
            }
        }
    }

    // Creation can precede the first summary. The latest-id cache may have
    // advanced already, so the binding is also a source of candidates.
    if let (Some(hints), Some(roots)) = (hints, &windows_roots) {
        for (id, launched) in &hints.launched {
            let key = agy_path_key(launched);
            if let Some((_, workspace)) = roots.iter()
                .filter(|(root, _)| *root == key)
                .max_by_key(|(_, root)| *root == launched)
            {
                by_id.insert(id.clone(), workspace);
            }
        }
    }

    by_id
        .into_iter()
        .filter_map(|(session_id, workspace)| {
            // Native IDs from the CLI must name a single file inside conversations/.
            if hints.is_some() {
                super::edit::validate_session_id(&session_id).ok()?;
            }
            let file_path = conv_dir.join(format!("{session_id}.db"));
            file_path.is_file().then(|| SessionFile {
                engine: "agy",
                session_id,
                workspace_path: workspace.to_string_lossy().into_owned(),
                file_path,
            })
        })
        .collect()
}

/// MiniMax Code indexes its conversations in the runtime sqlite
/// (`<data>/v2/sqlite/runtime-state.sqlite`, columns `workspace_dir` /
/// `history_relative_dir`); transcripts live at
/// `<data>/v2/sessions/<history_relative_dir>/messages.jsonl`. The dated
/// directory names carry no workspace, so the db row is the only
/// workspace→session link.
pub(super) fn discover_minimax(workspace: &Path) -> Vec<SessionFile> {
    let data_dir = crate::engine::engine_home(Some("MINIMAX_DATA_DIR"), ".minimax");
    let sessions_root = data_dir.join("v2").join("sessions");
    let db_path = data_dir.join("v2").join("sqlite").join("runtime-state.sqlite");
    let mut out = Vec::new();
    let Ok(conn) = rusqlite::Connection::open_with_flags(
        &db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ) else {
        return out;
    };
    let Ok(mut stmt) = conn.prepare(
        "SELECT session_id, COALESCE(workspace_dir, ''), COALESCE(project_workspace_dir, ''), \
         COALESCE(history_relative_dir, '') FROM local_runtime_sessions \
         WHERE session_kind = 'conversation' AND visibility = 'visible' AND archived = 0",
    ) else {
        return out;
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    }) else {
        return out;
    };
    for (session_id, workspace_dir, project_dir, relative) in rows.flatten() {
        let session_id = session_id.trim();
        let relative = relative.trim().trim_matches('/');
        if session_id.is_empty() || relative.is_empty() {
            continue;
        }
        let matches = |session_workspace: &str| {
            !session_workspace.is_empty()
                && same_or_child(Path::new(session_workspace), workspace)
        };
        if !matches(workspace_dir.trim()) && !matches(project_dir.trim()) {
            continue;
        }
        // The db row can outlive a GUI-side delete (the CLI keeps its own
        // ledger); a missing transcript simply drops out of the list.
        let messages = sessions_root.join(relative).join("messages.jsonl");
        if !messages.is_file() {
            continue;
        }
        out.push(SessionFile {
            engine: "minimax",
            session_id: session_id.to_string(),
            workspace_path: workspace.to_string_lossy().to_string(),
            file_path: messages,
        });
    }
    out
}

fn file_uri_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let decoded = percent_decode_path(rest);
    #[cfg(windows)]
    if matches!(decoded.as_bytes(), [b'/', drive, b':', b'/', ..] if drive.is_ascii_alphabetic()) {
        return Some(PathBuf::from(&decoded[1..]));
    }
    Some(PathBuf::from(decoded))
}

fn percent_decode_path(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (from_hex(bytes[i + 1]), from_hex(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn from_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Codex Desktop / `codex exec` writes one rollout per spawned subagent.
/// Those files reuse the parent's first user line as the title, so listing
/// them next to the parent looks like duplicate conversations. The live
/// turn already surfaces them in the subagent strip.
fn is_codex_subagent_source(source: &serde_json::Value) -> bool {
    source
        .get("subagent")
        .map(|v| v.is_object() || v.as_bool() == Some(true))
        .unwrap_or(false)
}

fn is_codex_subagent_head(head: &serde_json::Value) -> bool {
    head.get("type").and_then(|v| v.as_str()) == Some("session_meta")
        && head
            .get("payload")
            .and_then(|p| p.get("source"))
            .is_some_and(is_codex_subagent_source)
}

pub(super) fn is_codex_subagent_file(path: &Path) -> bool {
    peek_head_json_lines(path, super::zstd_session_file("codex", path), 8)
        .iter()
        .any(is_codex_subagent_head)
}

/// DSH writes one session file per spawned child. The header stamps
/// `origin: "subagent"` (and a positive `delegationDepth`); listing those
/// next to the parent looks like leftover review chats. The live turn
/// already surfaces them in the subagent strip.
fn is_dsh_subagent_source(source: &serde_json::Value) -> bool {
    if source.get("origin").and_then(|v| v.as_str()) == Some("subagent") {
        return true;
    }
    source
        .get("delegationDepth")
        .and_then(|v| v.as_i64())
        .is_some_and(|depth| depth > 0)
}

fn is_dsh_subagent_head(head: &serde_json::Value) -> bool {
    head.get("type").and_then(|v| v.as_str()) == Some("session") && is_dsh_subagent_source(head)
}

pub(super) fn is_dsh_subagent_file(path: &Path) -> bool {
    peek_head_json_lines(path, true, 8)
        .iter()
        .any(is_dsh_subagent_head)
}

/// Pi resolves project resources from the session header. For permission
/// checks we need its exact cwd, including any trailing spaces, not the
/// normalized spelling used to attribute sessions in the sidebar.
pub(crate) fn pi_resume_matches(path: &Path, session_id: &str, root: &Path) -> bool {
    let heads = peek_head_json_lines(path, false, 8);
    let Some(head) = heads.iter().find(|line| line["type"] == "session") else {
        return false;
    };
    let Some(cwd) = head["cwd"].as_str().map(Path::new) else {
        return false;
    };
    head["id"].as_str() == Some(session_id) && cwd.is_absolute()
        && dunce::canonicalize(cwd).is_ok_and(|actual| actual == root)
}

/// 一个 dsh 会话文件**属于哪条会话**：读文件头的 `id`，**不看** `origin`。
///
/// 与 `identify_head` 分开的理由同 `codex_rollout_owner`：那个函数回答的是"要不要
/// 在侧栏列出来"，子代理文件会被它判成"没有身份"。拿它做归属判断，等于把"别人的
/// 文件"和"这条会话自己的文件"说成一件事。
pub(super) fn dsh_session_owner(path: &Path) -> Option<String> {
    peek_head_json_lines(path, true, 8)
        .iter()
        .find(|head| head.get("type").and_then(|v| v.as_str()) == Some("session"))
        .and_then(|head| head.get("id").and_then(|v| v.as_str()))
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

/// Engine file identity from the first JSON line (codex session_meta /
/// pi-family & dsh session line). Returns (session_id, cwd).
pub(super) fn identify_head(engine: &str, path: &Path) -> Option<(String, String)> {
    let expected = match engine {
        "codex" => "session_meta",
        "pi" | "omp" | "dsh" => "session",
        _ => return None,
    };
    // Scan the first few head lines: newer pi-family files prepend a
    // `title` line before the `session` line.
    for head in peek_head_json_lines(path, super::zstd_session_file(engine, path), 8) {
        if head.get("type").and_then(|v| v.as_str()) != Some(expected) {
            continue;
        }
        let source = if engine == "codex" {
            head.get("payload")?
        } else {
            &head
        };
        if engine == "codex" && source.get("source").is_some_and(is_codex_subagent_source) {
            return None;
        }
        if engine == "dsh" && is_dsh_subagent_source(source) {
            return None;
        }
        let id = source.get("id").and_then(|v| v.as_str())?.trim();
        let cwd = source.get("cwd").and_then(|v| v.as_str())?.trim();
        if id.is_empty() || cwd.is_empty() {
            return None;
        }
        return Some((id.to_string(), cwd.to_string()));
    }
    None
}

/// 一份 rollout 的文件头结论：属于哪条会话、能不能当明文用、有没有可展示正文。
pub(super) struct CodexRolloutHead {
    pub owner: Option<String>,
    /// 名字与字节都不是压缩：这份副本能按明文读。
    pub plaintext: bool,
    /// 明文且头部能给出 `(id, cwd)` 时的身份；子代理为 None。
    pub identity: Option<(String, String)>,
    pub body: RolloutBody,
}

/// 一份 rollout 里“有没有可展示正文”的三态结论。
///
/// 必须是三态：只写了 `session_meta` 的副本**确实**没有正文，而“文件头预算用完了、
/// 首条消息还在后面”只是**判不出来**。把后者当成前者，正是评审实测的丢正文路径：
/// 首条提问带 4.5MB 图片时明文头被 4MiB 预算截断，空压缩副本顶上来，打开 0 条、
/// 搜索 0 条，删除还先把唯一正文删了。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RolloutBody {
    /// 已经读到可展示的消息（问答 / 压缩摘要）。
    Body,
    /// 读到 EOF 也没有可展示的消息：这份副本确实没有正文。
    Empty,
    /// 预算（或读取错误）用完了，仍无法判断。
    Undecided,
}

/// 每次探测读多少：常见的 rollout 在第一个 64KiB 里就有 `session_meta` 与首轮问答，
/// 只有判不出来时才扩大预算（首条提问带大图时单行就有几 MB）。
const ROLLOUT_SMALL_PEEK: u64 = 64 * 1024;
/// 文件头最多读这么多；再往后交给 `scan_rollout_body` 流式判断。
const ROLLOUT_MAX_PEEK: u64 = 4 * 1024 * 1024;
/// 解压后最多看这么多；到顶仍判不出正文就算“还不知道”。
const ROLLOUT_MAX_DECODED: usize = 2 * 1024 * 1024;
/// 深读最多读这么多（解压后）：再长就承认判不出来，不把大文件读穿。
const ROLLOUT_DEEP_LIMIT: u64 = 256 * 1024 * 1024;
/// Codex 的 session_meta 是第一行；留 8 行余量给未来的前置元数据。
const ROLLOUT_OWNER_LINES: usize = 8;
struct RolloutPeek {
    plaintext: bool,
    owner: Option<String>,
    identity: Option<(String, String)>,
    body: RolloutBody,
    /// 已读到的内容里出现过 `session_meta`：没有的话再读多少也读不出归属。
    meta_seen: bool,
    /// 已经把文件读到底（明文 EOF / 压缩流完整解完且没被上限截断）。
    complete: bool,
}

/// 读一份 rollout 的文件头，同时给出“归属”、“能不能当明文用”与“有没有正文”。
///
/// 两件事必须分开判断：只写了一行完整 `session_meta` 的明文能认出 id / cwd，却一条
/// 消息也读不出来（评审实测）。把它当成这条会话的当前正文，打开会变成 0 条、建索引
/// 0 条；删除时它还会排在真有正文的副本之后，把那份正文一起带走。
///
/// “有正文”走**正式消息解析**（`DisplayRowProbe`：打开/建索引同一份提取器与规范化），
/// 不按原始行类型逐个排除——评审实测只写了 `session_meta` 加一条
/// `event_msg/task_started` 的明文被类型表当成了正文。
pub(super) fn codex_rollout_head(path: &Path) -> std::io::Result<CodexRolloutHead> {
    let mut peek = rollout_peek(path, ROLLOUT_SMALL_PEEK)?;
    if peek.body == RolloutBody::Undecided && !peek.complete {
        peek = rollout_peek(path, ROLLOUT_MAX_PEEK)?;
    }
    if peek.body == RolloutBody::Undecided {
        peek.body = scan_rollout_body(path);
    }
    Ok(CodexRolloutHead {
        owner: peek.owner,
        plaintext: peek.plaintext,
        identity: peek.identity,
        body: peek.body,
    })
}

fn rollout_peek(path: &Path, budget: u64) -> std::io::Result<RolloutPeek> {
    const ZSTD_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];
    use std::io::Read as _;

    let mut raw = Vec::new();
    std::fs::File::open(path)?.take(budget).read_to_end(&mut raw)?;
    let read_to_eof = (raw.len() as u64) < budget;
    // 按魔数而不是扩展名判断是否压缩：备份文件（`<name>.ccgui-backup`）装的是
    // 明文，名字却以 `.zst.ccgui-backup` 结尾，按后缀猜会把明文当压缩读。
    let compressed_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(".zst"));
    let compressed = raw.starts_with(&ZSTD_MAGIC);
    let plaintext = !compressed && !compressed_name;
    let (head, complete) = if compressed {
        let prefix = zstd_prefix(&raw, ROLLOUT_MAX_DECODED);
        (prefix.bytes, prefix.complete)
    } else {
        (raw, read_to_eof)
    };

    let mut owner = None;
    let mut identity = None;
    let mut identity_rejected = false;
    let mut probe = super::extract::DisplayRowProbe::new("codex");
    let mut has_body = false;
    let mut lines = head.split(|&byte| byte == b'\n').peekable();
    for index in 0.. {
        let Some(line) = lines.next() else { break };
        // 预算切在了一行中间：这一行（首条提问带图时可能几 MB）还没有读完。
        if lines.peek().is_none() && !complete {
            break;
        }
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(line) else {
            continue;
        };
        if value.get("type").and_then(|v| v.as_str()) == Some("session_meta") {
            // 身份只看 payload.id：`source.subagent` 是侧栏过滤，与归属无关。
            if owner.is_none() && index < ROLLOUT_OWNER_LINES {
                owner = value
                    .get("payload")
                    .and_then(|payload| payload.get("id"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .map(str::to_string);
            }
            // “能不能当明文用”与 `identify_head` 同一套判据：要 id + 非空 cwd，
            // 且不是子代理转录本。
            if plaintext
                && identity.is_none()
                && !identity_rejected
                && index < ROLLOUT_OWNER_LINES
            {
                let payload = value.get("payload");
                let id = payload
                    .and_then(|payload| payload.get("id"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|id| !id.is_empty());
                let cwd = payload
                    .and_then(|payload| payload.get("cwd"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|cwd| !cwd.is_empty());
                let subagent = payload
                    .and_then(|payload| payload.get("source"))
                    .is_some_and(is_codex_subagent_source);
                match (id, cwd) {
                    _ if subagent => identity_rejected = true,
                    (Some(id), Some(cwd)) => identity = Some((id.to_string(), cwd.to_string())),
                    _ => identity_rejected = true,
                }
            }
        }
        if !has_body && probe.feed(&value) {
            has_body = true;
        }
        // 归属与正文都定了就没必要再解析（一份 4MB 的 rollout 可能有几千行状态事件）。
        let identity_settled = !plaintext
            || index + 1 >= ROLLOUT_OWNER_LINES
            || identity.is_some()
            || identity_rejected;
        if owner.is_some() && has_body && identity_settled {
            break;
        }
    }
    let meta_seen = head
        .windows(b"\"session_meta\"".len())
        .any(|window| window == b"\"session_meta\"");
    let body = if has_body {
        RolloutBody::Body
    } else if complete && probe.finish() {
        RolloutBody::Body
    } else if complete {
        RolloutBody::Empty
    } else {
        RolloutBody::Undecided
    };
    Ok(RolloutPeek {
        plaintext,
        owner,
        identity,
        body,
        meta_seen,
        complete,
    })
}

/// 继续**流式**读到第一条可展示消息或 EOF：文件头预算里的“还不知道”只能这样回答。
///
/// 只在文件头判不出正文时调用（首条提问带图、单行几 MB）：正常 rollout 的第一个
/// 64KiB 就有问答，走不到这里。
fn scan_rollout_body(path: &Path) -> RolloutBody {
    const ZSTD_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];
    use std::io::{BufRead, BufReader, Read, Seek as _};

    let Ok(mut file) = std::fs::File::open(path) else {
        return RolloutBody::Undecided;
    };
    let mut magic = [0u8; 4];
    let compressed = match file.read(&mut magic) {
        Ok(read) if read == magic.len() => magic == ZSTD_MAGIC,
        Ok(_) => false,
        Err(_) => return RolloutBody::Undecided,
    };
    if file.rewind().is_err() {
        return RolloutBody::Undecided;
    }
    let reader: Box<dyn Read> = if compressed {
        match zstd::stream::read::Decoder::new(file) {
            Ok(decoder) => Box::new(decoder),
            Err(_) => return RolloutBody::Undecided,
        }
    } else {
        Box::new(file)
    };
    let mut probe = super::extract::DisplayRowProbe::new("codex");
    let mut read_bytes: u64 = 0;
    for line in BufReader::new(reader).split(b'\n') {
        let Ok(line) = line else {
            // 帧尾坏了：读出来的部分已经判过，剩下的没法证明“没有正文”。
            return RolloutBody::Undecided;
        };
        read_bytes += line.len() as u64 + 1;
        if read_bytes > ROLLOUT_DEEP_LIMIT {
            return RolloutBody::Undecided;
        }
        if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&line) {
            if probe.feed(&value) {
                return RolloutBody::Body;
            }
        }
    }
    if probe.finish() {
        RolloutBody::Body
    } else {
        RolloutBody::Empty
    }
}

/// 一个 codex rollout 文件**属于哪条会话**：读文件头的 `session_meta.payload.id`。
///
/// 与 `identify_head` 分开是刻意的：那个函数回答的是"要不要在侧栏列出来"，
/// 于是会把子代理 rollout（`source.subagent`）判成 `None`、读失败也返回 `None`。
/// 拿它做删除/打开的归属判断，等于把"别人的文件"和"读不出来的文件"都当成
/// "自己的"——删错会话、读出别人的正文都是这么来的（评审实测）。
///
/// 返回值的三种状态都要保留：`Ok(Some(id))`、`Ok(None)`（文件里没有 session_meta）、
/// `Err`（打不开/读不动）。调用方据此区分"别人的"与"无法确认"。
pub(super) fn codex_rollout_owner(path: &Path) -> std::io::Result<Option<String>> {
    let peek = rollout_peek(path, ROLLOUT_SMALL_PEEK)?;
    // 第一个 64KiB 里连 `session_meta` 都没有（图像原图备份这类附属文件），再读多少
    // 也读不出归属：别为一份附属文件把整个文件读一遍。
    if peek.complete || peek.owner.is_some() || !peek.meta_seen {
        return Ok(peek.owner);
    }
    Ok(rollout_peek(path, ROLLOUT_MAX_PEEK)?.owner)
}

/// `.原名.deleting-<uuid>` → 原名（不是本应用删除流程留下的形状时返回 None）。
///
/// 要一层层剥：重试删除时**又**停在改名之后，会留下
/// `..原名.deleting-<u1>.deleting-<u2>`（评审实测）。只剥一层的解析认不出它，本目录
/// 与全局查找都返回 0 份，重试报成功却还能从隐藏文件解出全文。
pub(super) fn pending_delete_original_name(name: &str) -> Option<&str> {
    let mut current = name;
    let mut stripped = false;
    while let Some(rest) = current.strip_prefix('.') {
        let Some((inner, suffix)) = rest.rsplit_once(".deleting-") else {
            break;
        };
        if uuid::Uuid::parse_str(suffix).is_err() {
            break;
        }
        current = inner;
        stripped = true;
    }
    stripped.then_some(current)
}

/// 解出压缩转录本**能解出来的前缀**，并告诉调用方这是不是完整内容。
///
/// 帧尾被截断（评审给的复现就是"末尾少 2 字节"）时，`zstd::stream::read::Decoder`
/// 会让整个 `read` 失败、把已经解出来的头部字节一起丢掉；而归属判断只需要文件开头
/// 的那一行 `session_meta`。所以直接用 zstd-safe 的流式接口：错误发生在帧尾，已产出
/// 的字节仍然是有效前缀。
struct ZstdPrefix {
    bytes: Vec<u8>,
    /// 输入全部吃完、帧完整解完、也没有被 `max_bytes` 截断。
    complete: bool,
}

fn zstd_prefix(input: &[u8], max_bytes: usize) -> ZstdPrefix {
    let mut out = Vec::new();
    let mut decoder = zstd::zstd_safe::DCtx::create();
    let mut src = zstd::zstd_safe::InBuffer::around(input);
    let mut failed = false;
    while out.len() < max_bytes {
        let consumed_before = src.pos;
        let mut chunk = vec![0u8; 64 * 1024];
        let (produced, error) = {
            let mut dst = zstd::zstd_safe::OutBuffer::around(&mut chunk);
            match decoder.decompress_stream(&mut dst, &mut src) {
                Ok(_) => (dst.pos(), false),
                Err(_) => (dst.pos(), true),
            }
        };
        out.extend_from_slice(&chunk[..produced]);
        if error {
            failed = true;
            break;
        }
        // 空帧/帧边界可能一次解出 0 字节但已经把输入推进到下一帧（评审实测：
        // 首个空帧后拼正常帧，旧实现在这里直接退出，归属变成“没有 session_meta”）。
        // 只有输入也没前进才算确实无法继续，避开无进展死循环。
        if produced == 0 && src.pos == consumed_before {
            break;
        }
    }
    let complete = !failed && out.len() < max_bytes && src.pos >= input.len();
    ZstdPrefix {
        bytes: out,
        complete,
    }
}

/// 所有 rollout 目录里的文件（**一次**枚举）。
///
/// 删除流程靠它把“列目录失败”提前到动任何文件之前，并且只枚举一遍：评审实测的旧
/// 顺序是“先删登记位置、再全局找待删文件”，无关的归档子目录不可列出时报错时原件
/// 已经消失。枚举错误必须上报（`walk_codex_rollout_files` 只把 NotFound 当不存在）。
pub(super) fn codex_rollout_files() -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    walk_codex_rollout_files(&mut |path| {
        out.push(path.to_path_buf());
        Ok(())
    })?;
    out.sort();
    Ok(out)
}

/// 枚举 codex 会话目录里本应用删除流程留下的待处理文件对应的**原 rollout 路径**
/// （`.rollout-….jsonl[.zst][.ccgui-backup].deleting-<uuid>`）。数据库行已被旧
/// 版本重扫清掉时，重试删除靠它找回残留；调用方仍按归属核对，不会动别人的文件。
///
/// 枚举失败返回 `Err`：目录列不了就不知道这里还有没有残留，不能当成“没有”。
pub(super) fn codex_pending_rollout_paths() -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    walk_codex_rollout_files(&mut |path| {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            return Ok(());
        };
        let Some(original) = pending_delete_original_name(name) else {
            return Ok(());
        };
        let base = original.strip_suffix(".ccgui-backup").unwrap_or(original);
        // 图像原始字节附属文件 `.ccgui-originals-<id>`：原 rollout 名在它前面。
        let base = match base.split_once(".ccgui-originals-") {
            Some((head, _)) => head,
            None => base,
        };
        if !base.starts_with("rollout-")
            || !(base.ends_with(".jsonl") || base.ends_with(".jsonl.zst"))
        {
            return Ok(());
        }
        let original_path = path.with_file_name(base);
        if seen.insert(original_path.clone()) {
            out.push(original_path);
        }
        Ok(())
    })?;
    out.sort();
    Ok(out)
}

/// Codex rollout 的根目录：活动 home 与每个 v0.9 托管 home 各自的 `sessions` /
/// `archived_sessions`。
fn codex_rollout_roots() -> Vec<PathBuf> {
    let mut homes = vec![crate::engine::codex_home()];
    homes.extend(legacy_provider_homes("codex-provider-homes"));
    homes
        .into_iter()
        .flat_map(|home| {
            [
                home.join("sessions"),
                home.join("archived_sessions"),
            ]
        })
        .collect()
}

/// 列一个目录。
///
/// 只包一层是为了测试能注入 PermissionDenied：真实的“目录可走不可列”（Unix 上
/// `0311`）只有 Unix 能造，注入让这条路径在所有平台上都有回归用例。
pub(super) fn codex_read_dir(dir: &Path) -> std::io::Result<std::fs::ReadDir> {
    #[cfg(test)]
    if READ_DIR_FAILURES
        .lock()
        .as_ref()
        .is_some_and(|set| set.contains(dir))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "目录不可读（测试注入）",
        ));
    }
    std::fs::read_dir(dir)
}

/// 测试专用：从现在起枚举这个目录失败，直到 `resume_read_dir`。
///
/// 不是“下一次”——删除流程会探好几次同一个目录，只失败一次验不出“留待删线索、
/// 报错、不清行”这件事。
#[cfg(test)]
pub(super) fn fail_read_dir(dir: &Path) {
    READ_DIR_FAILURES
        .lock()
        .get_or_insert_with(Default::default)
        .insert(dir.to_path_buf());
}

#[cfg(test)]
pub(super) fn resume_read_dir(dir: &Path) {
    if let Some(set) = READ_DIR_FAILURES.lock().as_mut() {
        set.remove(dir);
    }
}

#[cfg(test)]
static READ_DIR_FAILURES: parking_lot::Mutex<Option<std::collections::HashSet<PathBuf>>> =
    parking_lot::Mutex::new(None);

/// 目录项是不是链接类（符号链接 / Windows junction / 其它重解析点）。
///
/// 扫描与删除都不进链接目录：`path.is_dir()` / `DirEntry::file_type().is_dir()` 会
/// 跟随链接，把 Codex home 之外的备份目录当成本地目录（评审实测：删一条普通明文，
/// 外部备份一起消失）。`symlink_metadata` 是 lstat，不跟随；Windows 上 junction 只
/// 标记为重解析点而不一定是符号链接，所以额外查 `FILE_ATTRIBUTE_REPARSE_POINT`。
/// 查不清的目录项一律当成链接：进不去的目录宁可漏掉，也不能拿它去删文件。
fn is_link_like(path: &Path) -> bool {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return true;
    };
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

/// 递归走通所有 rollout 目录，把每个普通文件交给 `visit`。
///
/// 枚举错误必须上报，不能当成“这里没有文件”：临时父目录只留 `0311`（禁止列目录、
/// 保留按已知路径访问）时 `read_dir` 返回 PermissionDenied，忽略它就会一边报删除
/// 成功、一边把可读正文留在盘上（评审实测）。只有 NotFound 算“已确认不存在”。
///
/// 链接目录（符号链接/junction）不展开：它们指向 Codex home 之外的备份，不是本应用
/// 要清理的目录。
fn walk_codex_rollout_files(
    visit: &mut impl FnMut(&Path) -> Result<(), String>,
) -> Result<(), String> {
    for root in codex_rollout_roots() {
        let mut stack = vec![root];
        while let Some(dir) = stack.pop() {
            let entries = match codex_read_dir(&dir) {
                Ok(entries) => entries,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(format!("read {}: {error}", dir.display())),
            };
            for entry in entries {
                let entry = entry.map_err(|error| format!("read {}: {error}", dir.display()))?;
                let path = entry.path();
                if is_link_like(&path) {
                    continue;
                }
                if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                    stack.push(path);
                } else {
                    visit(&path)?;
                }
            }
        }
    }
    Ok(())
}

/// 删除/改名只能发生在这些目录里面（真实路径）。
fn codex_rollout_roots_canonical() -> Vec<PathBuf> {
    codex_rollout_roots()
        .iter()
        .filter_map(|root| std::fs::canonicalize(root).ok())
        .collect()
}

/// 这个路径（连同它的祖先）是不是落在 Codex rollout 目录里。
///
/// 逐级解析真实路径：登记路径本身可能是链接，也可能挂在链接目录下面（`sessions`
/// 里指向外部备份目录的一条链接）。任何一级跑到根目录之外就返回 false——外部备份
/// 一律原样保留（评审实测：删普通明文时，链接目录里的同名副本一起被删了）。
///
/// 路径不存在时用最近的已存在祖先判断：名字表里的备份/待删名本来就可能还没落盘。
/// 根目录自己的链接（用户把 `sessions` 移到别的盘再接回来）仍算命中：两边都解析。
pub(super) fn codex_path_is_anchored(path: &Path) -> bool {
    let roots = codex_rollout_roots_canonical();
    if roots.is_empty() {
        return false;
    }
    let mut probe = path.to_path_buf();
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(real) = std::fs::canonicalize(&probe) {
            let mut resolved = real;
            for part in suffix.iter().rev() {
                resolved.push(part);
            }
            return roots.iter().any(|root| resolved.starts_with(root));
        }
        let (Some(parent), Some(name)) = (probe.parent(), probe.file_name()) else {
            return false;
        };
        suffix.push(name.to_os_string());
        probe = parent.to_path_buf();
    }
}

/// Codex rollout files (readdir only, no content reads). Names are
/// `rollout-<ts>[-<id>].jsonl`, or `.jsonl.zst` when the CLI writes compressed
/// rollouts — both are history rows (issue #1611).
pub(super) fn codex_candidates() -> Vec<PathBuf> {
    // Beyond the active home, every v0.9 managed provider home keeps its
    // own sessions tree.
    let mut homes = vec![crate::engine::codex_home()];
    homes.extend(legacy_provider_homes("codex-provider-homes"));
    let mut out = Vec::new();
    for home in homes {
        for root in [home.join("sessions"), home.join("archived_sessions")] {
            let mut stack = vec![root];
            while let Some(dir) = stack.pop() {
                let Ok(entries) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let path = entry.path();
                    // 链接目录不展开：它指向的是别处的备份，不是本地会话树。
                    if is_link_like(&path) {
                        continue;
                    }
                    if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                        // A fork's private history prefix is not a standalone thread.
                        if entry.file_name() != crate::engine::codex_usage::REPLAY_DIR {
                            stack.push(path);
                        }
                    } else if path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| {
                            n.starts_with("rollout-")
                                && (n.ends_with(".jsonl") || n.ends_with(".jsonl.zst"))
                        })
                        .unwrap_or(false)
                        && !codex_copy_shadowed_by_sibling(&path)
                    {
                        out.push(path);
                    }
                }
            }
        }
    }
    out
}

/// 同一 stem 的两份副本（明文 / 压缩）里，这一份要不要进候选。
///
/// 两份都收会让**同一段对话**在列表里翻新旧内容：压缩副本是压缩功能留下的旧快照，
/// 只新增别的会话触发重扫时，这条会话的标题/首句会在「旧 → 新 → 旧」之间来回跳
/// （issue #1611 的后续报告）。Codex 0.174 自己的读取规则是“同一条 rollout 两份都在
/// 时以明文为准”（`codex-rs/rollout/src/compression.rs`）。
///
/// “同名”不等于“同一条”，“能确认归属”也不等于“有可读正文”：评审实测过同名空
/// 明文、同名属于 B 的明文，以及**只写了一行 `session_meta`** 的明文。前两种让压缩
/// 副本让位会丢掉 A；第三种让明文抢到正文位置，打开变成 0 条、建索引 0 条（评审
/// 实测）。所以按“这一份能不能读到正文”排序：
///
/// - 两份都能读 → 明文（Codex 自己的偏好）
/// - 只有一份能读 → 那一份；另一份没有可展示的内容，不该抢位置
/// - 都读不出 / 归属不同 → 各自照旧进候选，交给扫描按空文件、坏文件、两条会话处理
fn codex_copy_shadowed_by_sibling(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let Some(stem) = name
        .strip_suffix(".jsonl.zst")
        .or_else(|| name.strip_suffix(".jsonl"))
    else {
        return false;
    };
    if !stem.starts_with("rollout-") {
        return false;
    }
    let plain = path.with_file_name(format!("{stem}.jsonl"));
    let packed = path.with_file_name(format!("{stem}.jsonl.zst"));
    // 只有两份都在才谈得上“谁让位”：绝大多数文件只有一种格式，这里不读任何内容
    // （评审实测：旧实现在只有一种格式时也读文件内容，未变化重扫的候选发现从
    // 0.154 ms 涨到 27.647 ms）。读不动的目录就当没有那一份，候选照旧保留。
    if std::fs::symlink_metadata(&plain).is_err() || std::fs::symlink_metadata(&packed).is_err() {
        return false;
    }
    // “能读”= 读得出身份，而且文件头里确实有可展示的正文（正式消息解析，见
    // `CodexRolloutHead`）。判不出来（读错误）不算“能读”：让位给能读的那份。
    let plain_source = codex_rollout_head(&plain).ok().and_then(|head| {
        let (id, _) = head.identity?;
        (head.body == RolloutBody::Body).then_some(id)
    });
    let packed_source = codex_rollout_head(&packed).ok().and_then(|head| {
        if head.body == RolloutBody::Body {
            head.owner
        } else {
            None
        }
    });
    let plain_is_path = path == plain.as_path();
    match (plain_source, packed_source) {
        (Some(plain_id), Some(packed_id)) if plain_id == packed_id => !plain_is_path,
        // 同名但属于两条会话：各走各的，不拿别人的副本顶替。
        (Some(_), Some(_)) => false,
        (Some(_), None) => !plain_is_path,
        (None, Some(_)) => plain_is_path,
        (None, None) => false,
    }
}

pub(super) fn pi_family_candidates(home_dir_name: &str) -> Vec<PathBuf> {
    let root = crate::engine::engine_home(None, home_dir_name)
        .join("agent")
        .join("sessions");
    let mut out = Vec::new();
    let Ok(cwd_dirs) = std::fs::read_dir(&root) else {
        return out;
    };
    for cwd_entry in cwd_dirs.flatten() {
        let Ok(files) = std::fs::read_dir(cwd_entry.path()) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                out.push(path);
            }
        }
    }
    out
}

/// Canonical compressed DSH log generation. v0 is `session.jsonl.zstd`;
/// later formats are `session.vN.jsonl.zstd` (no leading zeros).
pub(crate) fn dsh_log_generation(name: &str) -> Option<u32> {
    const SUFFIX: &str = ".jsonl.zstd";
    let stem = name.strip_suffix(SUFFIX)?;
    if stem == "session" {
        return Some(0);
    }
    let digits = stem.strip_prefix("session.v")?;
    if digits.is_empty() || digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn dsh_session_log(dir: &Path) -> Option<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return None;
    };
    let mut best: Option<(u32, PathBuf)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(generation) = dsh_log_generation(name) else {
            continue;
        };
        if best
            .as_ref()
            .is_none_or(|(current, _)| generation > *current)
        {
            best = Some((generation, path));
        }
    }
    best.map(|(_, path)| path)
}

pub(super) fn dsh_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for root in dir_session_anchor_roots("dsh") {
        let Ok(cwd_dirs) = std::fs::read_dir(&root) else {
            continue;
        };
        for cwd_entry in cwd_dirs.flatten() {
            let Ok(session_dirs) = std::fs::read_dir(cwd_entry.path()) else {
                continue;
            };
            for session_entry in session_dirs.flatten() {
                if let Some(file) = dsh_session_log(&session_entry.path()) {
                    out.push(file);
                }
            }
        }
    }
    out
}

pub(super) fn path_is_under(path: &str, home: &Path) -> bool {
    let path = Path::new(path);
    if path.starts_with(home) {
        return true;
    }
    match (std::fs::canonicalize(path), std::fs::canonicalize(home)) {
        (Ok(path), Ok(home)) => path.starts_with(home),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::super::scanner::tests::{scratch_dir, write_zstd_jsonl, HomeGuard, HOME_LOCK};
    use super::*;

    #[test]
    fn windows_agy_revoked_project_is_not_new_evidence_for_an_old_session() {
        let home = scratch_dir("agy-revoked-project");
        let db_path = home.join("app.db");
        // Upgrade an existing workspaces table, then reopen after revoking.
        rusqlite::Connection::open(&db_path).unwrap().execute_batch(
            "CREATE TABLE workspaces(id TEXT PRIMARY KEY, path TEXT UNIQUE NOT NULL,
                name TEXT NOT NULL, last_opened_at INTEGER);
             INSERT INTO workspaces(id,path,name) VALUES('p','D:/Projects/demo','demo'),('e','E:/Docs','docs');"
        ).unwrap();
        let db = crate::db::Db::open_at(&db_path).unwrap();
        let project = PathBuf::from("D:/Projects/demo");
        let docs = PathBuf::from("E:/Docs");
        let src = project.join("src");
        let owner = |path: &Path| [&project, &docs].into_iter().find(|w| path.starts_with(w));
        db.0.lock().execute_batch(
            "INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms,created_at)
             VALUES('agy','old','D:/Projects/demo','a.db',1,1,1);"
        ).unwrap();
        db.add_granted_root(&src.to_string_lossy()).unwrap();
        let grant = r"e:\DOCS\";
        db.add_granted_root(grant).unwrap();
        let owner_for = |db: &crate::db::Db, id: &str| {
            let hints = AgyWorkspaces::load(db).unwrap();
            hints.summary_owner(id, [src.clone(), docs.clone()].into_iter(), owner)
        };
        assert_eq!(owner_for(&db, "old"), Some(&project));
        db.remove_granted_root(grant).unwrap();
        drop(db);
        let db = crate::db::Db::open_at(&db_path).unwrap();
        assert_eq!(owner_for(&db, "old"), Some(&project));
        assert_eq!(db.granted_roots().unwrap(), [src.to_string_lossy()]);
        // The new session has no such grant. Keep correcting an incorrect
        // ancestor-only index using its single direct project.
        db.0.lock().execute_batch(
            "INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms,created_at)
             SELECT 'agy','new','D:/Projects/demo','b.db',1,agy_revoked_at+1,agy_revoked_at+1
             FROM workspaces WHERE id='e';"
        ).unwrap();
        assert_eq!(owner_for(&db, "new"), Some(&docs));
        assert_eq!(owner_for(&db, "unindexed"), Some(&docs));
        db.add_granted_root(r"\\?\D:\PROJECTS\demo\").unwrap();
        let hints = AgyWorkspaces::load(&db).unwrap();
        let manual = docs.join("manual");
        for paths in [[&manual, &project], [&project, &manual]] {
            assert_eq!(
                hints.summary_owner("unindexed", paths.into_iter().cloned(), owner),
                Some(&project),
            );
        }
        drop(db);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn windows_agy_skips_invalid_workspace_rows_and_keeps_valid_bindings() {
        let home = scratch_dir("agy-invalid-workspace");
        let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
        db.0.lock().execute_batch(
            "INSERT INTO workspaces(id,path,name) VALUES('p','D:/demo','demo');
             INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms) VALUES
                ('agy','bad',X'ff','bad.db',1,1), ('agy','good','D:/demo','good.db',1,1);
             INSERT INTO session_workspaces(engine,session_id,workspace_path) VALUES('agy',X'ff','D:/demo');"
        ).unwrap();
        db.remember_agy_workspace("good", r"\\?\d:\DEMO\").unwrap();
        let hints = AgyWorkspaces::load(&db).unwrap();
        assert_eq!(hints.launched.len(), 1);
        assert_eq!(hints.launched["good"], PathBuf::from("D:/demo"));
        assert_eq!(hints.indexed.len(), 1);
        assert!(hints.indexed.contains_key("good"));
        drop(db);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn windows_agy_grant_changes_do_not_move_an_indexed_project() {
        let project = PathBuf::from(r"D:\Projects\demo");
        let docs = PathBuf::from(r"E:\Docs");
        let manual = docs.join("manual");
        let src = project.join("src");
        let mut hints = AgyWorkspaces::default();
        hints.indexed.insert("a".into(), (agy_path_key(&project), 1));
        let owner = |path: &Path| [&project, &docs].into_iter().find(|w| path.starts_with(w));
        for cwd in [&project, &src] {
            for grants in [vec![cwd, &manual], vec![cwd], vec![], vec![&manual]] {
                hints.granted = grants.into_iter().map(|p| agy_path_key(p)).collect();
                for paths in [[cwd, &manual], [&manual, cwd]] {
                    assert_eq!(
                        hints.summary_owner("a", paths.into_iter().cloned(), owner),
                        Some(&project),
                        "cwd={cwd:?}, grants={:?}",
                        hints.granted
                    );
                }
            }
        }
    }

    #[test]
    fn windows_agy_discovers_bound_files_before_the_first_summary() {
        let home = scratch_dir("agy-bound-only");
        let conversations = home.join("conversations");
        std::fs::create_dir_all(&conversations).unwrap();
        let project = PathBuf::from(r"D:\Projects\demo");
        let mut hints = AgyWorkspaces::default();
        for id in ["a", "missing", "../outside"] {
            hints.launched.insert(id.into(), project.clone());
        }
        hints
            .launched
            .insert("removed".into(), project.join("removed"));
        for name in ["a.db", "missing.db-wal", "../outside.db", "removed.db"] {
            std::fs::File::create(conversations.join(name)).unwrap();
        }
        let files = discover_agy_in(&home, std::slice::from_ref(&project), Some(&hints));
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].session_id, "a");
        assert_eq!(files[0].file_path, conversations.join("a.db"));
        assert_eq!(Path::new(&files[0].workspace_path), project);
        hints.launched.insert("a".into(), PathBuf::from(r"\\?\d:\projects\DEMO\"));
        let files = discover_agy_in(&home, std::slice::from_ref(&project), Some(&hints));
        assert_eq!(files.len(), 1);
        assert_eq!(Path::new(&files[0].workspace_path), project);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    #[cfg(windows)]
    fn windows_agy_discovers_drive_uris_and_prefers_the_cached_project() {
        let home = scratch_dir("windows-agy-discovery");
        let conversations = home.join("conversations");
        std::fs::create_dir_all(&conversations).unwrap();
        std::fs::create_dir_all(home.join("cache")).unwrap();
        let root = PathBuf::from(r"D:\");
        let project = PathBuf::from(r"D:\Projects\中文 demo");
        let extra = PathBuf::from(r"E:\shared");
        let conn = rusqlite::Connection::open(home.join("conversation_summaries.db")).unwrap();
        conn.execute(
            "CREATE TABLE conversation_summaries (conversation_id TEXT, workspace_uris TEXT)",
            [],
        )
        .unwrap();
        let project_uri = "file:///D:/Projects/%E4%B8%AD%E6%96%87%20demo";
        for (id, uris) in [
            ("uri-only", vec![project_uri]),
            ("cached", vec!["file:///E:/shared", project_uri]),
            ("missing", vec![project_uri]),
        ] {
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2)",
                rusqlite::params![id, serde_json::to_string(&uris).unwrap()],
            )
            .unwrap();
        }
        drop(conn);
        for file in ["uri-only.db", "cached.db", "fallback.db", "missing.db-wal"] {
            std::fs::File::create(conversations.join(file)).unwrap();
        }
        let cwd = project.to_string_lossy();
        let cached = serde_json::json!({
            (cwd.as_ref()): "cached",
            "D:\\Projects\\中文 demo\\src": "fallback",
        });
        std::fs::write(
            home.join("cache").join("last_conversations.json"),
            cached.to_string(),
        )
        .unwrap();

        for workspaces in [
            [root.clone(), extra.clone(), project.clone()],
            [project.clone(), extra.clone(), root],
        ] {
            let files = discover_agy_in(&home, &workspaces, Some(&AgyWorkspaces::default()));
            let mut ids: Vec<_> = files.iter().map(|file| file.session_id.as_str()).collect();
            ids.sort_unstable();
            assert_eq!(ids, ["cached", "fallback", "uri-only"]);
            assert!(files.iter().all(|file| Path::new(&file.workspace_path) == project));
        }
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    #[cfg(not(windows))]
    fn agy_file_uri_retains_posix_root() {
        assert_eq!(
            file_uri_path("file:///tmp/a%20b"),
            Some(PathBuf::from("/tmp/a b"))
        );
        assert_eq!(
            file_uri_path("file:///D:/Projects/demo"),
            Some(PathBuf::from("/D:/Projects/demo"))
        );
    }

    /// Env-mutating guard for CLAUDE_CONFIG_DIR; shares HOME_LOCK so every
    /// env-dependent scanner test stays serialized.
    struct ClaudeConfigDirGuard {
        _lock: parking_lot::MutexGuard<'static, ()>,
        prev: Option<std::ffi::OsString>,
    }
    impl ClaudeConfigDirGuard {
        fn set(dir: &Path) -> Self {
            let lock = HOME_LOCK.lock();
            let prev = std::env::var_os("CLAUDE_CONFIG_DIR");
            std::env::set_var("CLAUDE_CONFIG_DIR", dir);
            Self { _lock: lock, prev }
        }
    }
    impl Drop for ClaudeConfigDirGuard {
        fn drop(&mut self) {
            match &self.prev {
                Some(value) => std::env::set_var("CLAUDE_CONFIG_DIR", value),
                None => std::env::remove_var("CLAUDE_CONFIG_DIR"),
            }
        }
    }

    /// Env-mutating guard for CODEBUDDY_CONFIG_DIR; shares HOME_LOCK so every
    /// env-dependent scanner test stays serialized.
    struct CodebuddyConfigDirGuard {
        _lock: parking_lot::MutexGuard<'static, ()>,
        prev: Option<std::ffi::OsString>,
    }
    impl CodebuddyConfigDirGuard {
        fn set(dir: &Path) -> Self {
            let lock = HOME_LOCK.lock();
            let prev = std::env::var_os("CODEBUDDY_CONFIG_DIR");
            std::env::set_var("CODEBUDDY_CONFIG_DIR", dir);
            Self { _lock: lock, prev }
        }
    }
    impl Drop for CodebuddyConfigDirGuard {
        fn drop(&mut self) {
            match &self.prev {
                Some(value) => std::env::set_var("CODEBUDDY_CONFIG_DIR", value),
                None => std::env::remove_var("CODEBUDDY_CONFIG_DIR"),
            }
        }
    }

    #[test]
    fn identify_head_reads_session_line_after_title_line() {
        let dir = scratch_dir("identify");
        let path = dir.join("s.jsonl");
        std::fs::write(
            &path,
            concat!(
                "{\"type\":\"title\",\"v\":1,\"title\":\"t\"}\n",
                "{\"type\":\"session\",\"version\":3,\"id\":\"abc\",\"cwd\":\"/tmp/ws\"}\n",
            ),
        )
        .unwrap();
        assert_eq!(
            identify_head("omp", &path),
            Some(("abc".to_string(), "/tmp/ws".to_string()))
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn identify_head_skips_codex_subagent_rollout() {
        let dir = scratch_dir("identify-subagent");
        let path = dir.join("s.jsonl");
        std::fs::write(
            &path,
            concat!(
                "{\"type\":\"session_meta\",\"payload\":{\"id\":\"child\",\"cwd\":\"/ws\",",
                "\"source\":{\"subagent\":{\"thread_spawn\":{\"parent_thread_id\":\"parent\",",
                "\"depth\":1,\"agent_path\":\"/root/review\",\"agent_nickname\":\"Hypatia\"}}}}}\n",
            ),
        )
        .unwrap();
        assert_eq!(identify_head("codex", &path), None);
        assert!(is_codex_subagent_file(&path));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn dsh_log_generation_reads_v0_and_later() {
        assert_eq!(dsh_log_generation("session.jsonl.zstd"), Some(0));
        assert_eq!(dsh_log_generation("session.v3.jsonl.zstd"), Some(3));
        assert_eq!(dsh_log_generation("session.v12.jsonl.zstd"), Some(12));
        assert_eq!(dsh_log_generation("session.v03.jsonl.zstd"), None);
        assert_eq!(dsh_log_generation("session.v0.jsonl.zstd"), None);
        assert_eq!(dsh_log_generation("session.jsonl"), None);
        assert_eq!(dsh_log_generation("session.lock"), None);
    }

    #[test]
    fn dsh_session_log_picks_highest_generation() {
        let dir = scratch_dir("dsh-gen");
        write_zstd_jsonl(
            &dir.join("session.jsonl.zstd"),
            &[r#"{"type":"session","id":"old"}"#],
        );
        write_zstd_jsonl(
            &dir.join("session.v3.jsonl.zstd"),
            &[r#"{"type":"session","id":"new"}"#],
        );
        std::fs::write(dir.join("session.lock"), "").unwrap();
        let picked = dsh_session_log(&dir).unwrap();
        assert_eq!(picked.file_name().unwrap(), "session.v3.jsonl.zstd");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn identify_head_skips_dsh_subagent_session() {
        let dir = scratch_dir("identify-dsh-subagent");
        let path = dir.join("session.v3.jsonl.zstd");
        write_zstd_jsonl(
            &path,
            &[
                r#"{"type":"session","version":3,"id":"child","cwd":"/ws","createdAt":1,"isSeeded":false,"origin":"subagent","parentSession":"parent","delegationDepth":1}"#,
                r#"{"type":"user/message","time":1,"data":{"content":[{"type":"text","text":"你是一名只读代码评审员"}]}}"#,
            ],
        );
        assert_eq!(identify_head("dsh", &path), None);
        assert!(is_dsh_subagent_file(&path));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn identify_head_keeps_top_level_dsh_session() {
        let dir = scratch_dir("identify-dsh-parent");
        let path = dir.join("session.v3.jsonl.zstd");
        write_zstd_jsonl(
            &path,
            &[
                r#"{"type":"session","version":3,"id":"parent","cwd":"/ws","createdAt":1,"isSeeded":false,"delegationDepth":0}"#,
            ],
        );
        assert_eq!(
            identify_head("dsh", &path),
            Some(("parent".to_string(), "/ws".to_string()))
        );
        assert!(!is_dsh_subagent_file(&path));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn identify_head_first_line_session_still_works() {
        let dir = scratch_dir("identify-old");
        let path = dir.join("s.jsonl");
        std::fs::write(
            &path,
            "{\"type\":\"session\",\"version\":3,\"id\":\"old\",\"cwd\":\"/tmp/ws\"}\n",
        )
        .unwrap();
        assert_eq!(
            identify_head("pi", &path),
            Some(("old".to_string(), "/tmp/ws".to_string()))
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn strip_verbatim_prefix_removes_windows_prefix_only() {
        assert_eq!(
            strip_verbatim_prefix(r"\\?\C:\Users\zlt\proj"),
            r"C:\Users\zlt\proj"
        );
        assert_eq!(
            strip_verbatim_prefix(r"C:\Users\zlt\proj"),
            r"C:\Users\zlt\proj"
        );
        assert_eq!(
            strip_verbatim_prefix("/Users/demo/proj"),
            "/Users/demo/proj"
        );
    }

    /// A workspace recorded with a trailing separator must still find the
    /// history the CLI wrote under the trimmed spelling, and the config root
    /// must honor CLAUDE_CONFIG_DIR.
    #[test]
    fn discover_claude_matches_trailing_slash_spelling_under_config_dir() {
        let home = scratch_dir("discover-claude");
        let config_dir = home.join("claude-config");
        let workspace = home.join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let encoded = super::super::claude_encode_project_path(&workspace.to_string_lossy());
        let project_dir = config_dir.join("projects").join(&encoded);
        std::fs::create_dir_all(&project_dir).unwrap();
        std::fs::write(project_dir.join("s1.jsonl"), "{}\n").unwrap();

        let _guard = ClaudeConfigDirGuard::set(&config_dir);
        let spelled = PathBuf::from(format!("{}/", workspace.to_string_lossy()));
        let found = discover_claude(&spelled);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].session_id, "s1");

        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn discover_codebuddy_attributes_by_transcript_cwd_not_dir_name() {
        let home = scratch_dir("discover-codebuddy");
        let config_dir = home.join("codebuddy-config");
        let workspace = home.join("ws").join("CCGUI 项目");
        std::fs::create_dir_all(&workspace).unwrap();
        // Real CLI v2.175.0 dir naming: leading separator dropped,
        // spaces/underscores/case kept — nothing like the Claude slug the
        // old code derived. A name the app cannot recompute on purpose.
        let project_dir = config_dir
            .join("projects")
            .join("Users-someone-CCGUI 项目-ws_backup");
        std::fs::create_dir_all(&project_dir).unwrap();
        let cwd = workspace.to_string_lossy().replace('\\', "\\\\");
        std::fs::write(
            project_dir.join("sess-1.jsonl"),
            format!(
                "{{\"type\":\"file-history-snapshot\",\"messageId\":\"m0\",\"snapshot\":{{}}}}\n{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"hi\"}}],\"sessionId\":\"sess-1\",\"cwd\":\"{cwd}\"}}\n",
            ),
        )
        .unwrap();
        // A sibling project dir whose sessions belong to another workspace.
        let other_dir = config_dir.join("projects").join("elsewhere");
        std::fs::create_dir_all(&other_dir).unwrap();
        std::fs::write(
            other_dir.join("sess-2.jsonl"),
            "{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"x\"}],\"sessionId\":\"sess-2\",\"cwd\":\"/somewhere/else\"}\n",
        )
        .unwrap();

        let _guard = CodebuddyConfigDirGuard::set(&config_dir);
        let found = discover_codebuddy(&workspace);
        assert_eq!(found.len(), 1, "expected only the workspace session");
        assert_eq!(found[0].session_id, "sess-1");
        assert!(found[0].file_path.ends_with("sess-1.jsonl"));

        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn discover_codebuddy_retries_io_error_with_unchanged_stat() {
        let home = scratch_dir("discover-codebuddy-io-retry");
        let config_dir = home.join("codebuddy-config");
        let workspace = home.join("ws");
        let project_dir = config_dir.join("projects").join("project");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&project_dir).unwrap();
        let path = project_dir.join("recovered.jsonl");
        let line = serde_json::json!({
            "type": "message",
            "role": "user",
            "content": [],
            "sessionId": "recovered",
            "cwd": workspace.to_string_lossy(),
        });
        std::fs::write(&path, format!("{line}\n")).unwrap();
        let original_stat = crate::history::stat_signature(&path);

        let _guard = CodebuddyConfigDirGuard::set(&config_dir);
        inject_codebuddy_head_io_error(&path);
        assert!(discover_codebuddy(&workspace).is_empty());
        assert_eq!(crate::history::stat_signature(&path), original_stat);

        // No size/mtime change: only a transient error not entering the cache
        // allows the second discovery to see this session.
        let found = discover_codebuddy(&workspace);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].session_id, "recovered");
        assert_eq!(crate::history::stat_signature(&path), original_stat);

        std::fs::remove_dir_all(&home).ok();
    }

    #[cfg(unix)]
    #[test]
    fn discover_codebuddy_matches_symlink_and_raw_workspace_paths() {
        let home = scratch_dir("discover-codebuddy-symlink");
        let config_dir = home.join("codebuddy-config");
        let workspace = home.join("ws");
        let nested = workspace.join("nested");
        let alias = home.join("ws-alias");
        std::fs::create_dir_all(&nested).unwrap();
        std::os::unix::fs::symlink(&workspace, &alias).unwrap();
        let write_transcript = |project: &str, name: &str, id: &str, cwd: &Path| {
            let project_dir = config_dir.join("projects").join(project);
            std::fs::create_dir_all(&project_dir).unwrap();
            let line = serde_json::json!({
                "type": "message",
                "role": "user",
                "content": [],
                "sessionId": id,
                "cwd": cwd.to_string_lossy(),
            });
            std::fs::write(project_dir.join(name), format!("{line}\n")).unwrap();
        };
        let linked_cwd = alias.join("nested");
        write_transcript("linked", "linked.jsonl", "linked", &linked_cwd);

        let _guard = CodebuddyConfigDirGuard::set(&config_dir);
        // The recorded cwd uses the alias while the registered workspace is
        // its real path. Raw starts_with alone cannot attribute this session.
        let found = discover_codebuddy(&workspace);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].session_id, "linked");

        // The reverse spelling must work too: a raw transcript cwd belongs to
        // a workspace registered through its symlink.
        write_transcript("raw", "raw.jsonl", "raw", &nested);
        let found = discover_codebuddy(&alias);
        let mut ids: Vec<&str> = found.iter().map(|file| file.session_id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, ["linked", "raw"]);

        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn discover_codebuddy_falls_back_to_file_stem_without_session_id() {
        let home = scratch_dir("discover-codebuddy-stem");
        let config_dir = home.join("codebuddy-config");
        let workspace = home.join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let project_dir = config_dir.join("projects").join("any-name");
        std::fs::create_dir_all(&project_dir).unwrap();
        let cwd = workspace.to_string_lossy().replace('\\', "\\\\");
        std::fs::write(
            project_dir.join("stem-id.jsonl"),
            format!(
                "{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"hi\"}}],\"cwd\":\"{cwd}\"}}\n"
            ),
        )
        .unwrap();

        let _guard = CodebuddyConfigDirGuard::set(&config_dir);
        let found = discover_codebuddy(&workspace);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].session_id, "stem-id");

        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn codebuddy_transcripts_pick_newest_duplicate_deterministically() {
        let home = scratch_dir("discover-codebuddy-dupe");
        let config_dir = home.join("codebuddy-config");
        let workspace = home.join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let cwd = workspace.to_string_lossy().replace('\\', "\\\\");
        let mut paths = Vec::new();
        for dir in ["a", "b"] {
            let project = config_dir.join("projects").join(dir);
            std::fs::create_dir_all(&project).unwrap();
            let path = project.join("same.jsonl");
            std::fs::write(
                &path,
                format!(
                    "{{\"type\":\"message\",\"role\":\"user\",\"content\":[],\"sessionId\":\"dup\",\"cwd\":\"{cwd}\"}}\n"
                ),
            )
            .unwrap();
            paths.push(path);
        }
        // Make the second copy strictly newer: read_dir order is unspecified,
        // so selection must come from mtime, not enumeration order.
        let newer = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(&paths[1])
            .unwrap()
            .set_modified(newer)
            .unwrap();

        let _guard = CodebuddyConfigDirGuard::set(&config_dir);
        let transcripts = codebuddy_transcripts();
        assert_eq!(transcripts.len(), 1);
        assert_eq!(transcripts[0].path, paths[1]);
        let found = discover_codebuddy(&workspace);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].file_path, paths[1]);
        // Deletion must see every copy, not only the retained one.
        let copies = codebuddy_session_paths("dup");
        assert_eq!(copies.len(), 2);

        std::fs::remove_dir_all(&home).ok();
    }

    fn write_kimi_wire_session(
        index_dir: &Path,
        session_dir: &Path,
        workspace: &Path,
        session_id: &str,
    ) {
        let wire = session_dir.join("agents").join("main");
        std::fs::create_dir_all(index_dir).unwrap();
        std::fs::create_dir_all(&wire).unwrap();
        std::fs::write(wire.join("wire.jsonl"), "{}\n").unwrap();
        let line = format!(
            "{{\"workDir\":\"{}\",\"sessionId\":\"{session_id}\",\"sessionDir\":\"{}\"}}",
            workspace.to_string_lossy().replace('\\', "\\\\"),
            session_dir.to_string_lossy().replace('\\', "\\\\"),
        );
        std::fs::write(index_dir.join("session_index.jsonl"), format!("{line}\n")).unwrap();
    }

    /// v0.9 upgrade path: sessions under the old CLI home (~/.kimi) and under
    /// managed provider homes (~/.ccgui/kimi-provider-homes/<id>/) must both
    /// stay discoverable next to the current ~/.kimi-code home.
    #[test]
    fn discover_kimi_reads_legacy_and_provider_homes() {
        let home = scratch_dir("discover-kimi-legacy");
        let workspace = home.join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        write_kimi_wire_session(
            &home.join(".kimi"),
            &home.join("old-cli-session"),
            &workspace,
            "old-cli",
        );
        let provider_home = home.join(".ccgui").join("kimi-provider-homes").join("p1");
        write_kimi_wire_session(
            &provider_home,
            &home.join("managed-session"),
            &workspace,
            "managed",
        );

        let _guard = HomeGuard::set(&home);
        let found = discover_kimi(&workspace);
        let mut ids: Vec<&str> = found.iter().map(|f| f.session_id.as_str()).collect();
        ids.sort();
        assert_eq!(ids, ["managed", "old-cli"]);

        std::fs::remove_dir_all(&home).ok();
    }

    /// v0.9 upgrade path: grok sessions written under a managed provider home
    /// keep their <encoded-cwd>/<session>/chat_history.jsonl shape.
    #[test]
    fn discover_grok_reads_provider_homes() {
        let home = scratch_dir("discover-grok-legacy");
        let workspace = home.join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let encoded: String = workspace
            .to_string_lossy()
            .bytes()
            .map(|b| format!("%{b:02X}"))
            .collect();
        let session_dir = home
            .join(".ccgui")
            .join("grok-provider-homes")
            .join("p1")
            .join("sessions")
            .join(encoded)
            .join("g1");
        std::fs::create_dir_all(&session_dir).unwrap();
        std::fs::write(session_dir.join("chat_history.jsonl"), "{}\n").unwrap();

        let _guard = HomeGuard::set(&home);
        let found = discover_grok(&workspace);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].session_id, "g1");

        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn qoder_project_slug_matches_qodercli_encoding() {
        assert_eq!(
            qoder_encode_project_slug("/Users/foo/bar"),
            "-Users-foo-bar"
        );
        assert_eq!(
            qoder_encode_project_slug("/Users/foo/bar/"),
            "-Users-foo-bar"
        );
        assert_eq!(qoder_encode_project_slug(r"C:\ws\proj"), "C--ws-proj");
        assert_eq!(qoder_encode_project_slug("/"), "-");
        assert_eq!(qoder_encode_project_slug(""), "");
    }

    #[test]
    fn discover_qoder_finds_workspace_sessions_by_slug() {
        let home = scratch_dir("discover-qoder");
        let workspace = home.join("ws").join("proj");
        std::fs::create_dir_all(&workspace).unwrap();
        let slug = qoder_encode_project_slug(&workspace.to_string_lossy());
        let dir = home.join(".qoder").join("projects").join(&slug);
        std::fs::create_dir_all(&dir).unwrap();
        let line = serde_json::json!({"cwd": workspace.to_string_lossy()});
        std::fs::write(dir.join("sess-1.jsonl"), format!("{line}\n")).unwrap();
        std::fs::write(dir.join("notes.txt"), "x").unwrap();

        let _guard = HomeGuard::set(&home);
        let found = discover_qoder(&workspace, crate::engine::qoder::QoderDistribution::Global);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].engine, "qoder");
        assert_eq!(found[0].session_id, "sess-1");
        assert_eq!(found[0].workspace_path, workspace.to_string_lossy());

        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn discover_qoder_cn_reads_the_cn_home() {
        let home = scratch_dir("discover-qoder-cn");
        let workspace = home.join("ws").join("proj");
        std::fs::create_dir_all(&workspace).unwrap();
        let slug = qoder_encode_project_slug(&workspace.to_string_lossy());
        let dir = home.join(".qoder-cn").join("projects").join(&slug);
        std::fs::create_dir_all(&dir).unwrap();
        let line = serde_json::json!({"cwd": workspace.to_string_lossy()});
        std::fs::write(dir.join("sess-cn.jsonl"), format!("{line}\n")).unwrap();

        let _guard = HomeGuard::set(&home);
        let found = discover_qoder(&workspace, crate::engine::qoder::QoderDistribution::Cn);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].engine, "qoder-cn");
        assert_eq!(found[0].session_id, "sess-cn");
        // The CN distribution never reads the Global home.
        assert!(
            discover_qoder(&workspace, crate::engine::qoder::QoderDistribution::Global).is_empty()
        );

        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn qoder_project_dirs_include_reported_chinese_windows_slug() {
        let base = Path::new("projects");
        let dirs = qoder_project_dirs(
            base,
            Path::new(r"E:\公司\深圳睿服科技\04Project\RFKJ\261015RuiFuOperationsBusiPlat"),
        );
        assert!(dirs.iter().any(|dir| dir.path == base.join(
            "E------------04Project-RFKJ-261015RuiFuOperationsBusiPlat"
        )));
    }

    #[test]
    fn discover_qoder_accepts_sanitized_and_legacy_dirs_without_duplicates() {
        let home = scratch_dir("qoder-unicode");
        let workspace = home.join("中文 工作区");
        std::fs::create_dir_all(&workspace).unwrap();
        let spelling = workspace.to_string_lossy();
        let sanitized = super::super::claude_encode_project_path(&spelling);
        let legacy = qoder_encode_project_slug(&spelling);
        assert_ne!(sanitized, legacy);
        let _guard = HomeGuard::set(&home);
        for (distribution, config) in [
            (crate::engine::qoder::QoderDistribution::Global, ".qoder"),
            (crate::engine::qoder::QoderDistribution::Cn, ".qoder-cn"),
        ] {
            let base = home.join(config).join("projects");
            for (slug, id) in [
                (&sanitized, "shared"),
                (&legacy, "shared"),
                (&legacy, "legacy-only"),
            ] {
                let dir = base.join(slug);
                std::fs::create_dir_all(&dir).unwrap();
                let content = if slug == &sanitized {
                    serde_json::json!({"cwd": workspace.to_string_lossy()}).to_string()
                } else {
                    "{}".to_string()
                };
                std::fs::write(dir.join(format!("{id}.jsonl")), format!("{content}\n")).unwrap();
            }
            let found = discover_qoder(&workspace, distribution);
            let mut ids: Vec<_> = found.iter().map(|file| file.session_id.as_str()).collect();
            ids.sort();
            assert_eq!(ids, ["legacy-only", "shared"]);
            assert!(found
                .iter()
                .all(|file| file.engine == distribution.engine_id()));
            assert_eq!(
                found
                    .iter()
                    .find(|file| file.session_id == "shared")
                    .unwrap()
                    .file_path,
                base.join(&sanitized).join("shared.jsonl")
            );
        }
        std::fs::remove_dir_all(&home).unwrap();
    }

    /// OpenCode session metadata jsons are matched to the workspace by their
    /// `directory` field; the project dir name is a content hash.
    #[test]
    fn discover_opencode_matches_directory_field() {
        let home = scratch_dir("discover-opencode");
        let workspace = home.join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let project = home.join(".local/share/opencode/storage/session/b8119e41");
        std::fs::create_dir_all(&project).unwrap();
        let session = |id: &str, directory: &str| {
            serde_json::json!({
                "id": id, "projectID": "b8119e41", "directory": directory,
                "title": "t", "time": {"created": 1, "updated": 2}
            })
            .to_string()
        };
        std::fs::write(
            project.join("ses_a.json"),
            session("ses_a", &workspace.to_string_lossy()),
        )
        .unwrap();
        std::fs::write(project.join("ses_b.json"), session("ses_b", "/elsewhere")).unwrap();
        std::fs::write(project.join("broken.json"), "{ not json").unwrap();

        let _guard = HomeGuard::set(&home);
        let found = discover_opencode(&workspace);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].engine, "opencode");
        assert_eq!(found[0].session_id, "ses_a");

        std::fs::remove_dir_all(&home).ok();
    }

    /// OpenCode ≥1.18 dropped the JSON storage tree for a single
    /// `<root>/opencode.db`. Sessions attributed to the workspace by the
    /// `session.directory` column must still be discovered, addressed by a
    /// virtual path that round-trips to the db file + session id.
    #[test]
    fn discover_opencode_reads_sqlite_database() {
        let home = scratch_dir("discover-opencode-db");
        let workspace = home.join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let data_root = home.join(".local/share/opencode");
        std::fs::create_dir_all(&data_root).unwrap();
        let db = data_root.join("opencode.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE session(id TEXT PRIMARY KEY, directory TEXT NOT NULL,
                time_archived INTEGER, time_updated INTEGER NOT NULL);",
        )
        .unwrap();
        let insert = |id: &str, directory: &str, archived: Option<i64>, updated: i64| {
            conn.execute(
                "INSERT INTO session VALUES(?1,?2,?3,?4)",
                rusqlite::params![id, directory, archived, updated],
            )
            .unwrap();
        };
        insert("ses_live", &workspace.to_string_lossy(), None, 2);
        insert("ses_elsewhere", "/elsewhere", None, 1);
        insert("ses_archived", &workspace.to_string_lossy(), Some(9), 3);
        drop(conn);

        let _guard = HomeGuard::set(&home);
        let found = discover_opencode(&workspace);
        let ids: Vec<&str> = found.iter().map(|f| f.session_id.as_str()).collect();
        assert_eq!(ids, ["ses_live"]);
        let (db_path, session_id) =
            super::super::split_opencode_db_path(&found[0].file_path).unwrap();
        assert_eq!(db_path, db);
        assert_eq!(session_id, "ses_live");

        std::fs::remove_dir_all(&home).ok();
    }

    /// Since 1.18 a spawned subagent is its own `session` row: `parent_id` set,
    /// `directory` = the parent's workspace. A never-used new chat is a row
    /// with no `message`. An unfiltered scan lists both next to real sessions;
    /// the live turn already surfaces subagents in the subagent strip, so both
    /// must be dropped here while a top-level session with a message stays.
    #[test]
    fn discover_opencode_db_skips_subagent_and_empty_sessions() {
        let home = scratch_dir("discover-opencode-db-filter");
        let workspace = home.join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let data_root = home.join(".local/share/opencode");
        std::fs::create_dir_all(&data_root).unwrap();
        let db = data_root.join("opencode.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE session(id TEXT PRIMARY KEY, directory TEXT NOT NULL,
                parent_id TEXT, time_archived INTEGER, time_updated INTEGER NOT NULL);
             CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT NOT NULL);",
        )
        .unwrap();
        let ws = workspace.to_string_lossy().to_string();
        let insert =
            |id: &str, directory: &str, parent: Option<&str>, archived: Option<i64>, updated: i64| {
                conn.execute(
                    "INSERT INTO session VALUES(?1,?2,?3,?4,?5)",
                    rusqlite::params![id, directory, parent, archived, updated],
                )
                .unwrap();
            };
        let message = |id: &str, session_id: &str| {
            conn.execute(
                "INSERT INTO message VALUES(?1,?2)",
                rusqlite::params![id, session_id],
            )
            .unwrap();
        };
        insert("ses_top", &ws, None, None, 5); // top-level, has message: kept
        insert("ses_subagent", &ws, Some("ses_top"), None, 4); // subagent: dropped
        insert("ses_empty", &ws, None, None, 3); // no message: dropped
        insert("ses_archived", &ws, None, Some(9), 2); // archived: dropped
        insert("ses_elsewhere", "/elsewhere", None, None, 1); // other ws: dropped
        message("msg_top", "ses_top");
        message("msg_subagent", "ses_subagent");
        message("msg_archived", "ses_archived");
        message("msg_elsewhere", "ses_elsewhere");
        drop(conn);

        let _guard = HomeGuard::set(&home);
        let found = discover_opencode(&workspace);
        let ids: Vec<&str> = found.iter().map(|f| f.session_id.as_str()).collect();
        assert_eq!(ids, ["ses_top"]);

        std::fs::remove_dir_all(&home).ok();
    }

    /// OpenCode 1.2+ migrates the JSON tree into opencode.db and leaves the
    /// tree behind, frozen. A migrated session must resolve to its database
    /// row (history and editing), and a row the database hides (archived) must
    /// not resurface from the stale tree. Tree-only sessions stay visible, and
    /// a tree a 1.1 binary kept updating after a 1.2 trial stays authoritative.
    #[test]
    fn discover_opencode_prefers_database_rows_over_frozen_tree_copies() {
        let home = scratch_dir("discover-opencode-migrated");
        let workspace = home.join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let ws = workspace.to_string_lossy().to_string();
        let data_root = home.join(".local/share/opencode");
        let project = data_root.join("storage/session/b8119e41");
        std::fs::create_dir_all(&project).unwrap();
        for (id, updated) in [("ses_migrated", 2), ("ses_archived", 1), ("ses_tree_only", 1), ("ses_downgraded", 50)] {
            std::fs::write(
                project.join(format!("{id}.json")),
                serde_json::json!({"id": id, "projectID": "b8119e41", "directory": ws, "time": {"updated": updated}}).to_string(),
            )
            .unwrap();
        }
        let db = data_root.join("opencode.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE session(id TEXT PRIMARY KEY, directory TEXT NOT NULL,
                time_archived INTEGER, time_updated INTEGER NOT NULL);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session VALUES('ses_migrated',?1,NULL,2),('ses_archived',?1,9,1),('ses_downgraded',?1,NULL,10)",
            [&ws],
        )
        .unwrap();
        drop(conn);

        let _guard = HomeGuard::set(&home);
        let found = discover_opencode(&workspace);
        let mut ids: Vec<&str> = found.iter().map(|f| f.session_id.as_str()).collect();
        ids.sort();
        assert_eq!(ids, ["ses_downgraded", "ses_migrated", "ses_tree_only"]);
        let migrated = found.iter().find(|f| f.session_id == "ses_migrated").unwrap();
        assert_eq!(
            super::super::split_opencode_db_path(&migrated.file_path),
            Some((db.clone(), "ses_migrated".to_string()))
        );
        for id in ["ses_tree_only", "ses_downgraded"] {
            let tree = found.iter().find(|f| f.session_id == id).unwrap();
            assert_eq!(tree.file_path, project.join(format!("{id}.json")));
        }

        std::fs::remove_dir_all(&home).ok();
    }

    /// v0.9 upgrade path: codex rollouts under managed provider homes are
    /// enumerated alongside the active home's sessions.
    #[test]
    fn codex_candidates_include_provider_homes() {
        let home = scratch_dir("codex-candidates-legacy");
        let active = home
            .join(".codex")
            .join("sessions")
            .join("2026")
            .join("09")
            .join("01");
        let managed = home
            .join(".ccgui")
            .join("codex-provider-homes")
            .join("p1")
            .join("sessions")
            .join("2026")
            .join("08")
            .join("19");
        std::fs::create_dir_all(&active).unwrap();
        std::fs::create_dir_all(&managed).unwrap();
        std::fs::write(active.join("rollout-2026-09-01T00-00-00-new.jsonl"), "").unwrap();
        std::fs::write(managed.join("rollout-2026-08-19T00-00-00-old.jsonl"), "").unwrap();

        let _guard = HomeGuard::set(&home);
        let found = codex_candidates();
        let names: Vec<String> = found
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .collect();
        assert!(names.iter().any(|n| n.contains("new")));
        assert!(names.iter().any(|n| n.contains("old")));

        std::fs::remove_dir_all(&home).ok();
    }

    /// 同一条 rollout 的明文与压缩副本同在时只收明文（Codex 0.174 的读取规则）：
    /// 两条都收会让同一段对话在列表里翻新旧内容。
    #[test]
    fn codex_candidates_prefer_the_plain_rollout() {
        let home = scratch_dir("codex-candidates-plain-wins");
        let dir = home
            .join(".codex")
            .join("sessions")
            .join("2026")
            .join("12")
            .join("12");
        std::fs::create_dir_all(&dir).unwrap();
        // 两份副本带同一条会话的身份（`session_meta.payload.id`）和正文：让位的
        // 判据是“可用、ID 一致、有正文”，不是同名——空文件/只有文件头/别人的
        // 文件都不构成本条会话的明文。
        let body = |id: &str| {
            format!(
                "{}\n{}\n",
                serde_json::json!({"type":"session_meta","payload":{"id":id,"cwd":"/ws"}}),
                serde_json::json!({"type":"response_item","payload":{"type":"message",
                    "role":"user","content":[{"type":"input_text","text":"提问"}]}})
            )
        };
        std::fs::write(dir.join("rollout-2026-12-12T00-00-00-both.jsonl"), body("both")).unwrap();
        let packed = dir.join("rollout-2026-12-12T00-00-00-both.jsonl.zst");
        std::fs::write(&packed, zstd::stream::encode_all(body("both").as_bytes(), 0).unwrap())
            .unwrap();
        std::fs::write(dir.join("rollout-2026-12-12T00-00-01-onlyzst.jsonl.zst"), "").unwrap();

        let _guard = HomeGuard::set(&home);
        let names: Vec<String> = codex_candidates()
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .collect();
        assert!(names.contains(&"rollout-2026-12-12T00-00-00-both.jsonl".to_string()));
        assert!(
            !names.contains(&"rollout-2026-12-12T00-00-00-both.jsonl.zst".to_string()),
            "a stale compressed copy must not shadow the plain rollout: {names:?}"
        );
        assert!(names.contains(&"rollout-2026-12-12T00-00-01-onlyzst.jsonl.zst".to_string()));

        std::fs::remove_dir_all(&home).ok();
    }

    /// A first line past MAX_HEAD_BYTES must terminate the chunked read at
    /// the cap — no full-file read, no hang; identification just comes back
    /// empty and the file is skipped.
    #[test]
    fn peek_head_stays_bounded_when_line_exceeds_cap() {
        let dir = scratch_dir("peek-cap");
        let path = dir.join("big.jsonl");
        let huge = "x".repeat(2 * 1024 * 1024);
        std::fs::write(
            &path,
            format!(
                "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"a\",\"cwd\":\"{huge}\"}}}}}}\n"
            ),
        )
        .unwrap();
        assert!(peek_head_json_lines(&path, false, 8).is_empty());
        assert_eq!(identify_head("codex", &path), None);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// minimax: runtime sqlite rows are the only workspace→session link; a
    /// row without a transcript on disk (GUI-side delete leaves the CLI's
    /// row behind) must drop out instead of resurrecting.
    #[test]
    fn discover_minimax_links_runtime_rows_to_transcripts() {
        let home = scratch_dir("discover-minimax");
        let data = home.join("minimax-data");
        let workspace = home.join("ws");
        let relative = "2026/09/20/17-19-21-163-session_bXZzX2Nj";
        let session_dir = data.join("v2").join("sessions").join(relative);
        std::fs::create_dir_all(&session_dir).unwrap();
        std::fs::write(session_dir.join("manifest.json"), "{}\n").unwrap();
        std::fs::write(session_dir.join("messages.jsonl"), "{}\n").unwrap();

        let db_dir = data.join("v2").join("sqlite");
        std::fs::create_dir_all(&db_dir).unwrap();
        let conn = rusqlite::Connection::open(db_dir.join("runtime-state.sqlite")).unwrap();
        let ws = workspace.to_string_lossy().replace('\'', "''");
        conn.execute_batch(&format!(
            "CREATE TABLE local_runtime_sessions (
                session_id TEXT PRIMARY KEY, workspace_dir TEXT, project_workspace_dir TEXT,
                history_relative_dir TEXT, session_kind TEXT, visibility TEXT, archived INTEGER);
            INSERT INTO local_runtime_sessions VALUES ('mvs_hit', '{ws}', '{ws}', '{relative}', 'conversation', 'visible', 0);
            INSERT INTO local_runtime_sessions VALUES ('mvs_other_workspace', '/elsewhere', '/elsewhere', '{relative}', 'conversation', 'visible', 0);
            INSERT INTO local_runtime_sessions VALUES ('mvs_task', '{ws}', '{ws}', '{relative}', 'task', 'visible', 0);
            INSERT INTO local_runtime_sessions VALUES ('mvs_archived', '{ws}', '{ws}', '{relative}', 'conversation', 'visible', 1);
            INSERT INTO local_runtime_sessions VALUES ('mvs_missing_transcript', '{ws}', '{ws}', 'gone/session', 'conversation', 'visible', 0);",
        ))
        .unwrap();

        let prev = std::env::var_os("MINIMAX_DATA_DIR");
        std::env::set_var("MINIMAX_DATA_DIR", &data);
        let found = discover_minimax(&workspace);
        match &prev {
            Some(value) => std::env::set_var("MINIMAX_DATA_DIR", value),
            None => std::env::remove_var("MINIMAX_DATA_DIR"),
        }
        assert_eq!(found.len(), 1, "only the matching visible conversation");
        assert_eq!(found[0].session_id, "mvs_hit");
        assert!(found[0].file_path.ends_with("messages.jsonl"));
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn qoder_cwd_cache_rechecks_changed_files_and_skips_unrelated_cwd() {
        let home = scratch_dir("qoder-cwd-cache");
        let frontend = home.join("前端");
        let backend = home.join("后端");
        let bucket = qoder_cli_project_slug(&frontend.to_string_lossy());
        let transcript = home.join("session.jsonl");
        let read = || {
            qoder_transcript_cwd(&transcript, &bucket, &std::fs::metadata(&transcript).unwrap())
        };
        std::fs::write(&transcript, "{}\n").unwrap();
        assert_eq!(read(), None);
        let text = [
            serde_json::json!({"cwd": "/unrelated"}),
            serde_json::json!({"cwd": backend}),
            serde_json::json!({"cwd": frontend}),
        ]
        .map(|line| line.to_string())
        .join("\n");
        std::fs::write(&transcript, text).unwrap();
        assert_eq!(read().as_deref(), backend.to_str());
        assert_eq!(read().as_deref(), backend.to_str());
        std::fs::remove_dir_all(&home).unwrap();
    }

    /// 期望值来自 qodercli 1.1.83 的编码函数：按 UTF-16 码元替换非字母数字，
    /// 超过 200 个字符时截断并追加对原路径计算的哈希。
    #[test]
    fn qoder_project_dirs_match_cli_for_astral_and_long_paths() {
        let base = Path::new("projects");
        let cases = [
            (r"C:\".to_string(), "C--".to_string()),
            ("/Users/a/🎉项目".to_string(), "-Users-a-----".to_string()),
            ("/Users/a/𠮷野家".to_string(), "-Users-a-----".to_string()),
            (
                format!("/{}", "a".repeat(199)),
                format!("-{}", "a".repeat(199)),
            ),
            (
                format!("/{}", "a".repeat(200)),
                format!("-{}-84q8za", "a".repeat(199)),
            ),
            (
                format!("/Users/foo/{}proj", "很长的目录名/".repeat(40)),
                format!("-Users-foo-{}-cxtcfr", "-".repeat(189)),
            ),
            (
                format!(r"D:\工作\{}proj", r"很长的目录名\".repeat(40)),
                format!("D{}-41qg6d", "-".repeat(199)),
            ),
        ];
        for (workspace, slug) in cases {
            let dirs = qoder_project_dirs(base, Path::new(&workspace));
            assert!(
                dirs.iter().any(|dir| dir.path == base.join(&slug)),
                "{workspace} should map to {slug}, got {dirs:?}"
            );
        }
    }
}
