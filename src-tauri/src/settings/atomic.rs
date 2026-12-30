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
#[derive(Clone, Copy)]
enum StagedPermissions {
    /// Owner-only (0600, preserving owner execute bit) for config/credential files.
    Private,
    /// Use OS umask defaults for new user-facing documents.
    PreserveOrDefault,
}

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
    use std::io::Write;
    publish_staged_with(
        target,
        StagedPermissions::Private,
        |file| file.write_all(content.as_bytes()),
        publish,
    )
}

/// Atomic write for user-facing documents (e.g. Markdown export): writes through
/// symlinks without replacing the link itself, preserves existing file permissions
/// (or OS default umask for new files), and leaves the destination untouched on
/// mid-write or rename errors.
pub(crate) fn atomic_write_document(path: &std::path::Path, content: &str) -> Result<(), String> {
    use std::io::Write;
    atomic_write_document_with(path, |file| file.write_all(content.as_bytes()))
}

pub(crate) fn atomic_write_document_with<F>(
    path: &std::path::Path,
    write_fn: F,
) -> Result<(), String>
where
    F: FnOnce(&mut std::fs::File) -> std::io::Result<()>,
{
    let target = write_target(path)?;
    match std::fs::metadata(&target) {
        Ok(original) => {
            let target = std::fs::canonicalize(&target).map_err(|err| err.to_string())?;
            return crate::history::edit::stage_existing(&target, &original, None, |file| {
                write_fn(file).map_err(|err| format!("write {}: {err}", target.display()))
            });
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(format!("inspect {}: {err}", target.display())),
    }
    publish_staged_with(
        &target,
        StagedPermissions::PreserveOrDefault,
        write_fn,
        |tmp| std::fs::rename(tmp, &target).map_err(|e| format!("rename {}: {e}", target.display())),
    )
}

fn publish_staged_with<F>(
    target: &std::path::Path,
    permissions: StagedPermissions,
    write_fn: F,
    publish: impl FnOnce(&std::path::Path) -> Result<(), String>,
) -> Result<(), String>
where
    F: FnOnce(&mut std::fs::File) -> std::io::Result<()>,
{
    let dir = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dir.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4().simple()));
    let result = write_staged_with(&tmp, target, permissions, write_fn).and_then(|()| publish(&tmp));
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

fn write_staged_with<F>(
    tmp: &std::path::Path,
    target: &std::path::Path,
    permissions: StagedPermissions,
    write_fn: F,
) -> Result<(), String>
where
    F: FnOnce(&mut std::fs::File) -> std::io::Result<()>,
{
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(tmp)
        .map_err(|e| format!("write {}: {e}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match permissions {
            StagedPermissions::Private => {
                // Set explicitly: a mode passed to open() is narrowed by the umask.
                let owner_exec = std::fs::metadata(target)
                    .map(|meta| meta.permissions().mode() & 0o100)
                    .unwrap_or(0);
                let mode = 0o600 | owner_exec;
                file.set_permissions(std::fs::Permissions::from_mode(mode))
                    .map_err(|e| format!("chmod {}: {e}", tmp.display()))?;
            }
            StagedPermissions::PreserveOrDefault => {}
        }
    }
    #[cfg(not(unix))]
    let _ = (target, permissions);
    write_fn(&mut file).map_err(|e| format!("write {}: {e}", tmp.display()))
}
