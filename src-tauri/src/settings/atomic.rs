/// Write-then-rename so a crash mid-write never leaves a truncated file that
/// the next read would reject as corrupt.
///
/// Callers rewrite other CLIs' credential files (`~/.codex/auth.json`,
/// `~/.claude.json`) and our own secret-bearing files, so the result is
/// always owner-only (0600; an owner execute bit is kept) — never the umask
/// default, and a file an older build widened to 0644 is narrowed back. Every
/// caller writes user-private config or state; none is meant to be shared.
/// A symlink (dotfile managers) is written through instead of replaced with
/// a plain file, and staging uses a unique name so neither a real
/// `<stem>.tmp` sibling nor a concurrent writer is clobbered.
pub(crate) fn atomic_write(path: &std::path::Path, content: &str) -> Result<(), String> {
    let target = write_target(path)?;
    atomic_replace(&target, content)
}

pub(crate) fn atomic_replace(target: &std::path::Path, content: &str) -> Result<(), String> {
    publish_staged(target, content, |tmp| {
        std::fs::rename(tmp, target).map_err(|e| format!("rename {}: {e}", target.display()))
    })
}

/// Stage private bytes before the caller's final conflict check and rename.
/// The callback consumes the staged file on success.
pub(crate) fn publish_staged(
    target: &std::path::Path,
    content: &str,
    publish: impl FnOnce(&std::path::Path) -> Result<(), String>,
) -> Result<(), String> {
    let dir = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dir.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4().simple()));
    let result = write_staged(&tmp, target, content).and_then(|()| publish(&tmp));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// The file a write to `path` should land in: the symlink's target when
/// `path` is a link (even a dangling one), else `path` itself.
fn write_target(path: &std::path::Path) -> Result<std::path::PathBuf, String> {
    let is_link = std::fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false);
    if !is_link {
        return Ok(path.to_path_buf());
    }
    if let Ok(resolved) = std::fs::canonicalize(path) {
        return Ok(resolved);
    }
    let link =
        std::fs::read_link(path).map_err(|e| format!("read link {}: {e}", path.display()))?;
    Ok(match path.parent() {
        Some(parent) if link.is_relative() => parent.join(link),
        _ => link,
    })
}

fn write_staged(
    tmp: &std::path::Path,
    target: &std::path::Path,
    content: &str,
) -> Result<(), String> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(tmp)
        .map_err(|e| format!("write {}: {e}", tmp.display()))?;
    #[cfg(unix)]
    {
        // Set explicitly: a mode passed to open() is narrowed by the umask.
        use std::os::unix::fs::PermissionsExt;
        let owner_exec = std::fs::metadata(target)
            .map(|meta| meta.permissions().mode() & 0o100)
            .unwrap_or(0);
        let mode = 0o600 | owner_exec;
        file.set_permissions(std::fs::Permissions::from_mode(mode))
            .map_err(|e| format!("chmod {}: {e}", tmp.display()))?;
    }
    #[cfg(not(unix))]
    let _ = target;
    file.write_all(content.as_bytes())
        .map_err(|e| format!("write {}: {e}", tmp.display()))
}
