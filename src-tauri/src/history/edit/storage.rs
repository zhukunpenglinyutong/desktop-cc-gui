use super::*;

pub(super) fn same_source(before: &Metadata, after: &Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if before.dev() != after.dev() || before.ino() != after.ino() {
            return false;
        }
    }
    before.len() == after.len()
        && before.modified().ok() == after.modified().ok()
        && before.created().ok() == after.created().ok()
}

/// Replaces only an existing source with a fully flushed same-directory file.
/// Windows ReplaceFile preserves the existing file's DACL, unlike a fresh rename.
pub(in crate::history) fn atomic_write_existing(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let original = regular_source(path)?;
    atomic_write_existing_checked(path, bytes, &original, None)
}

pub(super) fn atomic_write_existing_checked(
    path: &Path,
    bytes: &[u8],
    original: &Metadata,
    original_bytes: Option<&[u8]>,
) -> Result<(), String> {
    check_document_size(bytes.len() as u64)?;
    stage_existing(path, original, original_bytes, |staged| {
        staged
            .write_all(bytes)
            .map_err(|e| format!("write staged native source: {e}"))
    })
}

/// Stream a replacement through the same identity, permission and conflict
/// checks as editor saves. The caller owns the original backup policy.
pub(in crate::history) fn stage_existing(
    path: &Path,
    original: &Metadata,
    original_bytes: Option<&[u8]>,
    write: impl FnOnce(&mut File) -> Result<(), String>,
) -> Result<(), String> {
    let current = regular_source(path)?;
    if !same_source(original, &current) {
        return Err(format!(
            "{SESSION_EDIT_CONFLICT}: native source changed while preparing save"
        ));
    }
    if original.permissions().readonly() {
        return Err(format!("native source is read-only: {}", path.display()));
    }
    let source =
        File::open(path).map_err(|e| format!("open native source security metadata: {e}"))?;
    if !same_source(
        original,
        &source
            .metadata()
            .map_err(|e| format!("inspect native source: {e}"))?,
    ) {
        return Err(format!(
            "{SESSION_EDIT_CONFLICT}: native source changed before security metadata snapshot"
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| "native source has no parent directory".to_string())?;
    let temp = parent.join(format!(".ccgui-session-{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut staged = options
            .open(&temp)
            .map_err(|e| format!("stage native source: {e}"))?;
        write(&mut staged)?;
        preserve_source_permissions(&source, &staged)?;
        staged
            .sync_all()
            .map_err(|e| format!("flush staged native source: {e}"))?;
        drop(staged);
        let current = regular_source(path)?;
        if current.permissions().readonly() || !same_source(original, &current) {
            return Err(format!(
                "{SESSION_EDIT_CONFLICT}: native source changed while saving"
            ));
        }
        if let Some(original_bytes) = original_bytes {
            if read_native_bytes(path)?.0 != original_bytes {
                return Err(format!(
                    "{SESSION_EDIT_CONFLICT}: native source changed while preparing backup"
                ));
            }
            preserve_backup(path, original_bytes, BackupName::Beside)?;
            if read_native_bytes(path)?.0 != original_bytes {
                return Err(format!(
                    "{SESSION_EDIT_CONFLICT}: native source changed while backing up"
                ));
            }
        }
        replace_existing(&temp, path)
            .map_err(|e| format!("replace native source {}: {e}", path.display()))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// How the retained previous version is named beside its source.
#[derive(Clone, Copy)]
pub(in crate::history) enum BackupName {
    /// `<name>.ccgui-backup`
    Beside,
    /// `.<name>.ccgui-backup`, for directories the owning CLI enumerates as
    /// records: OpenCode ≤1.1 lists every non-hidden file under `storage/`,
    /// reads it back as `<name minus 5 chars>.json` and fails the whole listing.
    Hidden,
}

pub(in crate::history) fn backup_path(
    source: &Path,
    naming: BackupName,
) -> Result<PathBuf, String> {
    let native = source
        .file_name()
        .ok_or_else(|| "backup source has no filename".to_string())?;
    let mut name = std::ffi::OsString::new();
    if matches!(naming, BackupName::Hidden) {
        name.push(".");
    }
    name.push(native);
    name.push(".ccgui-backup");
    Ok(source.with_file_name(name))
}

/// Backups a save can leave beside a registered session source. Deleting the
/// session removes them too; backups of records inside per-session
/// directories go with those directories.
pub(in crate::history) fn session_backup_files(engine: &str, source: &Path) -> Vec<PathBuf> {
    if engine == "opencode" {
        return opencode::backup_files(source);
    }
    let mut backups = backup_path(source, BackupName::Beside)
        .into_iter()
        .collect::<Vec<_>>();
    if engine == "codex" {
        backups.extend(crate::history::codex_image_budget::original_backup_files(
            source,
        ));
    }
    backups
}

/// Retain one exact previous native version. Never follow an existing backup
/// symlink, and never mutate the source when backup staging/publication fails.
pub(in crate::history) fn preserve_backup(
    source: &Path,
    bytes: &[u8],
    naming: BackupName,
) -> Result<(), String> {
    check_document_size(bytes.len() as u64)?;
    let original = regular_source(source)?;
    let security = File::open(source).map_err(|e| format!("open backup security source: {e}"))?;
    if !same_source(
        &original,
        &security
            .metadata()
            .map_err(|e| format!("inspect backup security source: {e}"))?,
    ) {
        return Err(format!(
            "{SESSION_EDIT_CONFLICT}: native backup security source changed"
        ));
    }
    stage_backup(&backup_path(source, naming)?, bytes, |staged| {
        preserve_source_permissions(&security, staged)?;
        #[cfg(windows)]
        preserve_backup_windows_dacl(&security, staged)?;
        Ok(())
    })
}

/// An aggregate includes private constituent files, so neither session metadata
/// nor shared database access controls are authority to disclose its transcript.
pub(in crate::history) fn preserve_private_backup(
    source: &Path,
    bytes: &[u8],
    naming: BackupName,
) -> Result<(), String> {
    check_document_size(bytes.len() as u64)?;
    stage_backup(&backup_path(source, naming)?, bytes, secure_private_backup)
}

/// Create a new private file for callers that stream a backup in batches.
/// Permissions are restricted while the file is still empty, before any
/// transcript bytes are written.
pub(in crate::history) fn create_private_backup_file(path: &Path) -> Result<File, String> {
    let parent = path
        .parent()
        .ok_or_else(|| "backup source has no parent".to_string())?;
    for ancestor in parent.ancestors().filter(|p| !p.as_os_str().is_empty()) {
        let metadata = std::fs::symlink_metadata(ancestor)
            .map_err(|e| format!("inspect backup directory: {e}"))?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err("backup directory must not be a symlink".into());
        }
    }
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Ok(_) => return Err("native backup must not already exist".into()),
        Err(error) => return Err(format!("inspect native backup: {error}")),
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.access_mode(0x4000_0000 | 0x0002_0000 | 0x0004_0000);
        options.share_mode(0);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(path)
        .map_err(|e| format!("stage native backup: {e}"))?;
    if let Err(error) = secure_private_backup(&file) {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(error);
    }
    Ok(file)
}

pub(super) fn stage_backup(
    backup: &Path,
    bytes: &[u8],
    secure: impl FnOnce(&File) -> Result<(), String>,
) -> Result<(), String> {
    let parent = backup
        .parent()
        .ok_or_else(|| "backup source has no parent".to_string())?;
    for ancestor in parent.ancestors().filter(|p| !p.as_os_str().is_empty()) {
        let metadata = std::fs::symlink_metadata(ancestor)
            .map_err(|e| format!("inspect backup directory: {e}"))?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err("backup directory must not be a symlink".into());
        }
    }
    let check_destination = || -> Result<(), String> {
        match std::fs::symlink_metadata(backup) {
            Ok(metadata)
                if metadata.file_type().is_file() && !metadata.permissions().readonly() =>
            {
                Ok(())
            }
            Ok(_) => Err("native backup must be a writable regular file, not a symlink".into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("inspect native backup: {error}")),
        }
    };
    check_destination()?;
    let temp = parent.join(format!(".ccgui-backup-{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.access_mode(0x4000_0000 | 0x0002_0000 | 0x0004_0000);
            // No other process may retain a handle opened before the private
            // DACL is applied to the still-empty staging file.
            options.share_mode(0);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut staged = options
            .open(&temp)
            .map_err(|e| format!("stage native backup: {e}"))?;
        secure(&staged)?;
        staged
            .write_all(bytes)
            .map_err(|e| format!("write native backup: {e}"))?;
        staged
            .sync_all()
            .map_err(|e| format!("flush native backup: {e}"))?;
        drop(staged);
        check_destination()?;
        publish_backup(&temp, backup).map_err(|e| format!("publish native backup: {e}"))?;
        #[cfg(unix)]
        File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(|e| format!("flush native backup directory: {e}"))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

#[cfg(not(windows))]
fn publish_backup(temp: &Path, backup: &Path) -> std::io::Result<()> {
    std::fs::rename(temp, backup)
}

#[cfg(windows)]
fn publish_backup(temp: &Path, backup: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(existing: *const u16, destination: *const u16, flags: u32) -> i32;
    }
    let from: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
    let to: Vec<u16> = backup.as_os_str().encode_wide().chain(Some(0)).collect();
    // Keep the staged file's secured DACL, not a previous backup's ACL.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0x1 | 0x8) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}
