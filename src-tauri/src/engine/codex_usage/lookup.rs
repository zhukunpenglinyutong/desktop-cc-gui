//! Select the live rollout and enumerate rewrite candidates.

use super::ownership::{
    rollout_belongs_to_home, rollout_owner_matches, rollout_rewrite_owner_matches,
};
use super::state::{rewrite_record, state_db_rollout_path};
use super::{rollout_file_ids, rollout_version_from_filename, RolloutVersion};
use std::path::{Path, PathBuf};

/// Private replay versions are addressable by history_base, never by thread.
pub(crate) const REPLAY_DIR: &str = ".ccgui-replay";

/// Rollout file of `thread_id` under a codex home: `sessions/**` first, then
/// the archived tree (`codex exec resume` keeps the original file where it
/// was written, whatever day that was).
pub(crate) fn rollout_path(home: &Path, thread_id: &str) -> Option<PathBuf> {
    // Codex thread ids are UUIDs. Requiring the complete id, including the
    // separator before it, prevents a truncated id from matching another
    // rollout whose filename merely ends with the same characters.
    uuid::Uuid::parse_str(thread_id).ok()?;
    if let Some(path) = state_db_rollout_path(home, thread_id).filter(|path| {
        rollout_belongs_to_home(path, home) && rollout_owner_matches(path, thread_id)
    }) {
        return Some(path);
    }
    let suffix = format!("-{thread_id}.jsonl");
    ["sessions", "archived_sessions"]
        .into_iter()
        .find_map(|root| first_live_rollout(home.join(root), &suffix, thread_id))
}

// The live tail is best-effort. Only the strict rewrite walk fails the
// entire lookup on a missing directory entry or an unsupported file type.
fn first_live_rollout(root: PathBuf, suffix: &str, thread_id: &str) -> Option<PathBuf> {
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                if entry.file_name() != REPLAY_DIR {
                    stack.push(path);
                }
                continue;
            }
            let matches = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("rollout-") && name.ends_with(suffix));
            if matches && rollout_owner_matches(&path, thread_id) {
                return Some(path);
            }
        }
    }
    None
}

/// Strict lookup for callers that may rewrite a rollout. Unlike usage tailing,
/// an ambiguous or stale identity must skip the rewrite instead of guessing.
pub(crate) fn rollout_path_for_rewrite(home: &Path, thread_id: &str) -> Option<PathBuf> {
    uuid::Uuid::parse_str(thread_id).ok()?;
    if let Some(recorded) = rewrite_record(home, thread_id).ok()? {
        let version = recorded
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| rollout_version_from_filename(name, thread_id))?;
        if recorded
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|dir| dir == REPLAY_DIR)
        {
            return None;
        }
        if rollout_belongs_to_home(&recorded, home) {
            return match std::fs::symlink_metadata(&recorded) {
                Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => {
                    rollout_rewrite_owner_matches(&recorded, thread_id).then_some(recorded)
                }
                Ok(_) => None,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    find_unique_rewrite_rollout(home, thread_id, Some(&version))
                }
                Err(_) => None,
            };
        }
        // A copied home can keep a database pointer into the old absolute
        // directory. Resolve only the same rollout version inside this home.
        return find_unique_rewrite_rollout(home, thread_id, Some(&version));
    }
    find_unique_rewrite_rollout(home, thread_id, None)
}

fn find_unique_rewrite_rollout(
    home: &Path,
    thread_id: &str,
    wanted: Option<&RolloutVersion>,
) -> Option<PathBuf> {
    let mut found = None;
    visit_rollouts(home, false, |path, thread, version| {
        if thread != thread_id {
            return Ok(());
        }
        let version = if thread == version {
            RolloutVersion::Initial
        } else {
            RolloutVersion::Rollout(version)
        };
        if wanted.is_some_and(|wanted| wanted != &version) {
            return Ok(());
        }
        if found.is_some() || !rollout_rewrite_owner_matches(&path, thread_id) {
            return Err("unverified or ambiguous Codex rollout".into());
        }
        found = Some(path);
        Ok(())
    })
    .ok()?;
    found
}

/// All lookups used for writes must agree about the files in scope. A
/// partial directory listing cannot prove uniqueness or absence of readers.
pub(crate) fn visit_rollouts(
    home: &Path,
    include_prefixes: bool,
    mut visit: impl FnMut(PathBuf, String, String) -> Result<(), String>,
) -> Result<(), String> {
    for root in [home.join("sessions"), home.join("archived_sessions")] {
        match root.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Ok(m) if m.is_dir() => {}
            _ => return Err("unverified Codex history directory".into()),
        }
        let mut stack = vec![root];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).map_err(|e| format!("list Codex history: {e}"))? {
                let entry = entry.map_err(|e| e.to_string())?;
                visit_entry(&entry, include_prefixes, &mut stack, &mut visit)?;
            }
        }
    }
    Ok(())
}

fn visit_entry(
    entry: &std::fs::DirEntry,
    include_prefixes: bool,
    stack: &mut Vec<PathBuf>,
    visit: &mut impl FnMut(PathBuf, String, String) -> Result<(), String>,
) -> Result<(), String> {
    let kind = entry.file_type().map_err(|e| e.to_string())?;
    if kind.is_symlink() {
        return Err("symlink in Codex history".into());
    }
    if kind.is_dir() {
        if include_prefixes || entry.file_name() != REPLAY_DIR {
            stack.push(entry.path());
        }
        return Ok(());
    }
    let Some((thread, version)) = rollout_file_ids(&entry.file_name().to_string_lossy()) else {
        return Ok(());
    };
    if !kind.is_file() {
        return Err("unverified Codex history path".into());
    }
    visit(entry.path(), thread, version)
}
