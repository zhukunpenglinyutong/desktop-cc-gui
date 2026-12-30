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
        |tmp| {
            std::fs::rename(tmp, &target).map_err(|e| format!("rename {}: {e}", target.display()))
        },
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
    let result =
        write_staged_with(&tmp, target, permissions, write_fn).and_then(|()| publish(&tmp));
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

#[cfg(windows)]
fn staged_write_failure(tmp: &std::path::Path, file: std::fs::File, error: String) -> String {
    // A failure to reopen or identify the stage must not require another
    // pathname open to clean it up. Delete only through our exclusive writer.
    let removed = crate::history::edit::delete_export_handle(&file);
    drop(file);
    match removed {
        Ok(()) => error,
        Err(e) => format!("{error}; remove partial export {}: {e}", tmp.display()),
    }
}

#[cfg(not(windows))]
fn staged_write_failure(tmp: &std::path::Path, file: std::fs::File, error: String) -> String {
    let removed = crate::history::edit::remove_verified_export(tmp, |claimed| {
        if !crate::history::edit::same_open_file(&file, claimed)? {
            return Err(std::io::Error::other("partial export identity changed"));
        }
        Ok(())
    });
    match removed {
        Ok(()) => error,
        Err(e) => format!(
            "{error}; cannot safely remove partial export {}: {e}",
            tmp.display()
        ),
    }
}

fn create_export_stage(tmp: &std::path::Path) -> Result<std::fs::File, String> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::{
            DELETE, FILE_GENERIC_READ, FILE_GENERIC_WRITE, WRITE_DAC,
        };
        options
            .share_mode(0)
            .access_mode((FILE_GENERIC_READ | FILE_GENERIC_WRITE | WRITE_DAC | DELETE).0);
    }
    options
        .open(tmp)
        .map_err(|e| format!("write {}: {e}", tmp.display()))
}

fn write_export_staged(
    tmp: &std::path::Path,
    content: &str,
    existing: Option<&std::fs::File>,
    requested_hash: String,
) -> Result<crate::history::edit::StagedExport, String> {
    use std::io::Write;
    let mut file = create_export_stage(tmp)?;
    let write = (|| {
        // Clear inherited ACLs before writing, then restore source permissions.
        crate::history::edit::secure_private_file(&file)?;
        let staged =
            crate::history::edit::StagedExport::prepare(tmp, &file, existing, requested_hash)?;
        file.write_all(content.as_bytes())
            .map_err(|e| format!("write {}: {e}", tmp.display()))?;
        if let Some(source) = existing {
            crate::history::edit::preserve_source_permissions(source, &file)?;
            #[cfg(windows)]
            crate::history::edit::preserve_export_windows_dacl(source, &file)?;
        }
        file.sync_all()
            .map_err(|e| format!("flush {}: {e}", tmp.display()))?;
        staged.verify_permissions(&file)?;
        Ok(staged)
    })();
    write.map_err(|error| staged_write_failure(tmp, file, error))
}

/// The save dialog authorizes one target state. Recheck after staging; a new
/// target is published with hard_link's atomic no-overwrite semantics.
pub(crate) fn atomic_export_checked(
    target: &std::path::Path,
    content: &str,
    existing: Option<&std::fs::Metadata>,
    check: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    atomic_export_checked_inner(
        target,
        content,
        existing,
        check,
        None::<
            fn(
                &std::path::Path,
                &std::path::Path,
                &std::fs::Metadata,
                &str,
                &crate::history::edit::StagedExport,
            ) -> Result<(), crate::history::edit::ReplaceExistingError>,
        >,
    )
}

#[cfg(test)]
fn atomic_export_checked_with_replace(
    target: &std::path::Path,
    content: &str,
    existing: Option<&std::fs::Metadata>,
    check: impl FnOnce() -> Result<(), String>,
    replace: impl FnOnce(
        &std::path::Path,
        &std::path::Path,
        &std::fs::Metadata,
        &str,
        &crate::history::edit::StagedExport,
    ) -> Result<(), crate::history::edit::ReplaceExistingError>,
) -> Result<(), String> {
    atomic_export_checked_inner(target, content, existing, check, Some(replace))
}

fn atomic_export_checked_inner(
    target: &std::path::Path,
    content: &str,
    existing: Option<&std::fs::Metadata>,
    check: impl FnOnce() -> Result<(), String>,
    replace: Option<
        impl FnOnce(
            &std::path::Path,
            &std::path::Path,
            &std::fs::Metadata,
            &str,
            &crate::history::edit::StagedExport,
        ) -> Result<(), crate::history::edit::ReplaceExistingError>,
    >,
) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    // This digest is the contract for the bytes the caller asked to publish.
    // Compute it before creating a mutable staging pathname.
    let requested_hash = format!("{:x}", Sha256::digest(content.as_bytes()));
    let expected_hash = if existing.is_some() {
        Some(export_file_hash(target).map_err(|error| {
            match std::fs::symlink_metadata(target) {
                Err(metadata_error) if metadata_error.kind() == std::io::ErrorKind::NotFound => {
                    format!("The export target changed after selection; choose the destination again: {metadata_error}")
                }
                _ => error,
            }
        })?)
    } else {
        None
    };
    let tmp = target
        .parent()
        .ok_or("Missing export directory")?
        .join(format!(
            ".ccgui-write-{}.tmp",
            uuid::Uuid::new_v4().simple()
        ));
    let mut preserved_path = None;
    let mut recovery_record = None;
    let source = existing
        .map(|_| {
            std::fs::File::open(target).map_err(|e| format!("open export security metadata: {e}"))
        })
        .transpose()?;
    let staged = write_export_staged(&tmp, content, source.as_ref(), requested_hash)?;
    // After a Windows replacement the source becomes the rollback input.
    // ReplaceFileW requires that input to have no outstanding data handles.
    drop(source);
    let mut result = check().and_then(|()| {
        let staged = &staged;
        if let Some(expected_meta) = existing {
            // Persist before the swap: recovery must not depend on another
            // successful write/rename after rollback has already failed.
            recovery_record = Some(create_export_recovery_record(target, &tmp)?);
            let expected_digest = expected_hash
                .as_deref()
                .ok_or("Missing selected export digest")?;
            let replaced = match replace {
                Some(custom) => {
                    crate::history::edit::verify_staged_export(&tmp, staged)?;
                    custom(&tmp, target, expected_meta, expected_digest, staged)
                }
                None => crate::history::edit::replace_existing_if_unchanged(
                    &tmp,
                    target,
                    expected_meta,
                    expected_digest,
                    staged,
                ),
            };
            replaced.map_err(|e| {
                preserved_path = e.preserved_path.clone();
                format!("Replace export: {e}")
            })
        } else {
            crate::history::edit::verify_staged_export(&tmp, staged)?;
            std::fs::hard_link(&tmp, target)
                .map_err(|e| format!("Create export without overwrite: {e}"))?;
            if let Err(error) = crate::history::edit::verify_published_export(target, staged) {
                preserved_path = Some(tmp.clone());
                return Err(format!("Published export verification failed: {error}"));
            }
            Ok(())
        }
    });
    // A successful replacement consumes the stage. A failed check, rollback
    // or new hard link leaves a name that we may remove only if we still own it.
    if preserved_path.is_none() && (result.is_err() || existing.is_none()) {
        let cleanup = crate::history::edit::remove_staged_export(&tmp, &staged);
        if let Err(error) = cleanup {
            preserved_path = Some(tmp.clone());
            result = Err(format!(
                "{}; {error} (target {})",
                result.err().unwrap_or_else(|| "Export written".into()),
                target.display()
            ));
        }
    }
    if let Some(path) = preserved_path {
        let error = format!(
            "{}; recoverable file preserved at {}",
            result.err().unwrap_or_else(|| "Export written".into()),
            path.display()
        );
        let record = match recovery_record {
            Some(record) => {
                if let Err(conflict) = record.verify_path() {
                    // Ownership of the original name is uncertain. Leave it
                    // alone, but keep a usable map to both surviving versions.
                    let fallback = target.with_file_name(format!(
                        ".ccgui-export-recovery-{}.json",
                        uuid::Uuid::new_v4().simple()
                    ));
                    let saved = write_recovery_record(fallback, record.bytes)
                        .map_err(|e| format!("{error}; {conflict}; {e}"))?;
                    return Err(format!(
                        "{error}; {conflict}; recovery record retained at {}",
                        saved.path.display()
                    ));
                }
                record
            }
            None => create_export_recovery_record(target, &tmp)
                .map_err(|record_error| format!("{error}; {record_error}"))?,
        };
        return Err(format!(
            "{error}; recovery record retained at {}",
            record.path.display()
        ));
    }
    if let Some(record) = recovery_record {
        if let Err(e) = record.cleanup() {
            let status = match result {
                Ok(()) => format!("Export written to {}", target.display()),
                Err(error) => format!("Export not committed: {error}"),
            };
            return Err(format!("{status}; {e}"));
        }
    }
    result
}

struct ExportRecoveryRecord {
    path: std::path::PathBuf,
    pin: std::fs::File,
    bytes: Vec<u8>,
}

impl ExportRecoveryRecord {
    fn finish_write(self, result: Result<(), String>) -> Result<Self, String> {
        if let Err(error) = result {
            return match self.cleanup() {
                Ok(()) => Err(error),
                Err(cleanup) => Err(format!("Export not committed: {error}; {cleanup}")),
            };
        }
        self.verify_path()?;
        Ok(self)
    }

    fn verify(&self, mut file: &std::fs::File) -> std::io::Result<()> {
        use std::io::{Error, Read, Seek};
        if !crate::history::edit::same_open_file(&self.pin, file)? {
            return Err(Error::other("recovery record identity changed"));
        }
        let mut actual = vec![0; self.bytes.len()];
        file.rewind()?;
        file.read_exact(&mut actual)?;
        if actual != self.bytes || file.metadata()?.len() != self.bytes.len() as u64 {
            return Err(Error::other("recovery record contents changed"));
        }
        Ok(())
    }

    fn verify_path(&self) -> Result<(), String> {
        let verify = || -> std::io::Result<()> {
            if !crate::history::edit::same_export_file(&self.path, &self.pin)? {
                return Err(std::io::Error::other("recovery record identity changed"));
            }
            let mut options = std::fs::OpenOptions::new();
            options.read(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
                options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
            }
            self.verify(&options.open(&self.path)?)
        };
        verify().map_err(|e| {
            format!(
                "cannot verify export recovery record {}: {e}",
                self.path.display()
            )
        })
    }

    fn cleanup(&self) -> Result<(), String> {
        self.verify_path()?;
        crate::history::edit::remove_verified_export(&self.path, |file| self.verify(file)).map_err(
            |e| {
                format!(
                    "cannot safely remove export recovery record {}: {e}",
                    self.path.display()
                )
            },
        )
    }
}

/// Like native edit backups, recovery metadata is discoverable beside the
/// selected file. create_new refuses to overwrite an earlier unresolved export
/// (including a symlink); no transcript bytes are copied into the record.
fn create_export_recovery_record(
    target: &std::path::Path,
    staged: &std::path::Path,
) -> Result<ExportRecoveryRecord, String> {
    #[derive(serde::Serialize)]
    struct RecoveryRecord<'a> {
        version: u8,
        target: &'a std::path::Path,
        staged: &'a std::path::Path,
        original: std::path::PathBuf,
    }
    use sha2::{Digest, Sha256};
    let target_name = target.file_name().ok_or("Missing export filename")?;
    let digest = Sha256::digest(target_name.to_string_lossy().as_bytes());
    let suffix = digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let record = target.with_file_name(format!(".ccgui-export-recovery-{suffix}.json"));
    let bytes = serde_json::to_vec_pretty(&RecoveryRecord {
        version: 1,
        target,
        staged,
        original: crate::history::edit::export_displaced_path(staged),
    })
    .map_err(|e| format!("encode export recovery record: {e}"))?;
    write_recovery_record(record, bytes)
}

fn write_recovery_record(
    record: std::path::PathBuf,
    mut bytes: Vec<u8>,
) -> Result<ExportRecoveryRecord, String> {
    use std::io::Write;
    let mut file = create_export_stage(&record).map_err(|e| {
        format!(
            "create export recovery record {}; resolve any previous recovery before retrying: {e}",
            record.display()
        )
    })?;
    let pin = match crate::history::edit::pin_export_file(&record, &file) {
        Ok(pin) => pin,
        Err(e) => {
            return Err(staged_write_failure(
                &record,
                file,
                format!("pin recovery record {}: {e}", record.display()),
            ))
        }
    };
    let mut written = 0;
    let result = (|| {
        crate::history::edit::secure_private_file(&file)?;
        // On a short write only the prefix we actually wrote is ours.
        while written < bytes.len() {
            match file.write(&bytes[written..]) {
                Ok(0) => {
                    return Err(format!(
                        "short write of recovery record {}",
                        record.display()
                    ))
                }
                Ok(count) => written += count,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    return Err(format!(
                        "write export recovery record {}: {e}",
                        record.display()
                    ))
                }
            }
        }
        file.sync_all()
            .map_err(|e| format!("flush export recovery record {}: {e}", record.display()))?;
        #[cfg(unix)]
        std::fs::File::open(record.parent().ok_or("Missing export directory")?)
            .and_then(|directory| directory.sync_all())
            .map_err(|e| format!("flush export recovery directory: {e}"))?;
        Ok(())
    })();
    drop(file);
    bytes.truncate(written);
    let record = ExportRecoveryRecord {
        path: record,
        pin,
        bytes,
    };
    record.finish_write(result)
}

fn export_file_hash(path: &std::path::Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|e| format!("Read export target: {e}"))?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|e| format!("Read export target: {e}"))?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

#[cfg(test)]
mod export_tests {
    use super::*;
    use sha2::Digest as _;
    fn write_scratch() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("ccgui-atomic-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    fn mode_of(path: &std::path::Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn staged_path(dir: &std::path::Path) -> std::path::PathBuf {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".ccgui-write-")
                    && path.extension().is_some_and(|extension| extension == "tmp")
            })
            .expect("export staging file")
    }

    #[test]
    fn failed_staged_write_removes_the_stage_still_owned_by_its_handle() {
        let dir = write_scratch();
        let tmp = dir.join(".ccgui-write-owned.tmp");
        use std::io::Write;
        let mut file = create_export_stage(&tmp).unwrap();
        file.write_all(b"partial").unwrap();
        #[cfg(windows)]
        assert!(
            std::fs::File::open(&tmp).is_err(),
            "partial content must remain exclusive"
        );
        let detail = staged_write_failure(&tmp, file, "pin staged export failed".into());
        assert_eq!(detail, "pin staged export failed");
        assert!(!tmp.exists());
        std::fs::File::create_new(&tmp).expect("staging name must be immediately reusable");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn export_never_overwrites_an_occupied_windows_backup_name() {
        let dir = write_scratch();
        let target = dir.join("report.md");
        std::fs::write(&target, "original").unwrap();
        let selected = std::fs::metadata(&target).unwrap();
        let mut backup = None;
        let result = atomic_export_checked(&target, "export", Some(&selected), || {
            let path = crate::history::edit::export_displaced_path(&staged_path(&dir));
            std::fs::write(&path, "concurrent writer").unwrap();
            backup = Some(path);
            Ok(())
        });
        assert!(result.is_err(), "occupied backup was overwritten");
        assert_eq!(std::fs::read(&target).unwrap(), b"original");
        assert_eq!(
            std::fs::read(backup.unwrap()).unwrap(),
            b"concurrent writer"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[cfg(windows)]
    fn export_rollback_keeps_the_original_when_the_stage_name_is_reused() {
        let dir = write_scratch();
        let target = dir.join("report.md");
        std::fs::write(&target, "original").unwrap();
        let selected = std::fs::metadata(&target).unwrap();
        let error = atomic_export_checked(&target, "export", Some(&selected), || {
            let temp = staged_path(&dir);
            let published = target.clone();
            crate::history::edit::EXPORT_AFTER_EXCHANGE_HOOK.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || {
                    std::fs::write(temp, "another writer").unwrap();
                    std::fs::write(published, "changed").unwrap();
                }));
            });
            Ok(())
        })
        .unwrap_err();
        assert!(error.contains("rollback failed"), "{error}");
        assert!(error.contains("recovery record retained"), "{error}");
        let temp = staged_path(&dir);
        assert_eq!(std::fs::read(&temp).unwrap(), b"another writer");
        assert_eq!(
            std::fs::read(crate::history::edit::export_displaced_path(&temp)).unwrap(),
            b"original"
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"changed");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn export_recovery_record_is_private_discoverable_and_refuses_overwrite() {
        let dir = write_scratch();
        let target = dir.join("report.md");
        let staged = dir.join(".ccgui-write-random.tmp");
        let record = create_export_recovery_record(&target, &staged).unwrap();
        assert_eq!(
            record.path,
            dir.join(format!(
                ".ccgui-export-recovery-{}.json",
                sha2::Sha256::digest(b"report.md")
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>()
            ))
        );
        let metadata: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&record.path).unwrap()).unwrap();
        assert_eq!(metadata["target"], target.to_string_lossy().as_ref());
        assert_eq!(metadata["staged"], staged.to_string_lossy().as_ref());
        assert!(create_export_recovery_record(&target, &staged).is_err());
        #[cfg(unix)]
        assert_eq!(mode_of(&record.path), 0o600);
        record.cleanup().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn export_overwrite_supports_near_limit_target_names() {
        let dir = write_scratch();
        let name = format!("{}.md", "a".repeat(251));
        assert_eq!(name.len(), 254);
        let target = dir.join(&name);
        let staged = dir.join(format!(
            ".ccgui-write-{}.tmp",
            uuid::Uuid::new_v4().simple()
        ));
        let record = create_export_recovery_record(&target, &staged).unwrap();
        for path in [
            &staged,
            &record.path,
            &crate::history::edit::export_displaced_path(&staged),
        ] {
            assert!(
                path.file_name().unwrap().to_string_lossy().len() <= 100,
                "{}",
                path.display()
            );
        }
        record.cleanup().unwrap();

        // Keep the live path comfortably below Win32 MAX_PATH. The long
        // component above is validated without creating it on disk.
        let live_name = "near-limit.md";
        let target = dir.join(live_name);
        std::fs::write(&target, "old").unwrap();
        let selected = std::fs::metadata(&target).unwrap();
        atomic_export_checked(&target, "new", Some(&selected), || Ok(())).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn export_recovery_cleanup_rejects_replaced_missing_or_rewritten_records() {
        for outcome in ["published", "rolled back", "rollback failed"] {
            for change in ["different", "identical", "missing", "rewritten"] {
                let dir = write_scratch();
                let target = dir.join("report.md");
                std::fs::write(&target, "original").unwrap();
                let selected = std::fs::metadata(&target).unwrap();
                let record = dir.join(format!(
                    ".ccgui-export-recovery-{:x}.json",
                    sha2::Sha256::digest(b"report.md")
                ));
                let moved = dir.join("moved.json");
                let path = record.clone();
                let saved = moved.clone();
                let published = target.clone();
                crate::history::edit::EXPORT_AFTER_EXCHANGE_HOOK.with(|hook| {
                    *hook.borrow_mut() = Some(Box::new(move || {
                        if outcome == "rollback failed" {
                            std::fs::rename(&published, published.with_extension("saved")).unwrap();
                            std::fs::write(published, "competing report").unwrap();
                        }
                        if change != "rewritten" {
                            std::fs::rename(&path, &saved).unwrap();
                        }
                        match change {
                            "missing" => (),
                            "identical" => {
                                std::fs::write(path, std::fs::read(saved).unwrap()).unwrap()
                            }
                            "rewritten" => {
                                let mut bytes = std::fs::read(&path).unwrap();
                                bytes[0] = b'!';
                                std::fs::write(path, bytes).unwrap();
                            }
                            _ => std::fs::write(path, "competing record").unwrap(),
                        }
                    }));
                });
                let result = atomic_export_checked_with_replace(
                    &target,
                    "export",
                    Some(&selected),
                    || Ok(()),
                    |temp, target, meta, digest, staged| {
                        // Force the real rollback path without mutating the original.
                        let expected = if outcome == "rolled back" {
                            "mismatch"
                        } else {
                            digest
                        };
                        crate::history::edit::replace_existing_if_unchanged(
                            temp, target, meta, expected, staged,
                        )
                    },
                );
                let error = result.expect_err(change);
                match outcome {
                    "published" => {
                        assert_eq!(std::fs::read(&target).unwrap(), b"export");
                        assert!(error.contains("Export written"), "{error}");
                    }
                    "rolled back" => {
                        assert_eq!(std::fs::read(&target).unwrap(), b"original");
                        assert!(error.contains("Export not committed"), "{error}");
                        assert!(error.contains("changed after selection"), "{error}");
                    }
                    _ => {
                        assert!(error.contains("rollback failed"), "{error}");
                        assert_eq!(std::fs::read(&target).unwrap(), b"competing report");
                        assert_eq!(
                            std::fs::read(target.with_extension("saved")).unwrap(),
                            b"export"
                        );
                        let recovery = error.split_once("recovery record retained at ").unwrap().1;
                        let copy: serde_json::Value =
                            serde_json::from_slice(&std::fs::read(recovery).unwrap()).unwrap();
                        let original = copy["original"].as_str().unwrap();
                        assert!(error.contains(original), "{error}");
                        assert_eq!(std::fs::read(original).unwrap(), b"original");
                    }
                }
                assert!(error.contains(&record.display().to_string()), "{error}");
                if change != "rewritten" {
                    let info: serde_json::Value =
                        serde_json::from_slice(&std::fs::read(&moved).unwrap()).unwrap();
                    assert_eq!(info["target"], target.to_string_lossy().as_ref());
                }
                match change {
                    "missing" => assert!(!record.exists()),
                    "rewritten" => assert_eq!(std::fs::read(record).unwrap()[0], b'!'),
                    "identical" => assert_eq!(
                        std::fs::read(record).unwrap(),
                        std::fs::read(moved).unwrap()
                    ),
                    _ => assert_eq!(std::fs::read(record).unwrap(), b"competing record"),
                }
                std::fs::remove_dir_all(dir).unwrap();
            }
        }
    }

    #[test]
    fn incomplete_record_cleanup_keeps_identical_competing_file() {
        let dir = write_scratch();
        let path = dir.join("partial.json");
        let mut file = create_export_stage(&path).unwrap();
        use std::io::Write;
        let bytes = b"partial".to_vec();
        crate::history::edit::secure_private_file(&file).unwrap();
        file.write_all(&bytes).unwrap();
        let pin = crate::history::edit::pin_export_file(&path, &file).unwrap();
        drop(file);
        let record = ExportRecoveryRecord {
            path: path.clone(),
            pin,
            bytes,
        };
        let saved = dir.join("saved");
        std::fs::rename(&path, &saved).unwrap();
        std::fs::write(&path, b"partial").unwrap();
        let error = record
            .finish_write(Err("partial write".into()))
            .err()
            .unwrap();
        assert!(
            error.contains("Export not committed: partial write"),
            "{error}"
        );
        assert!(error.contains("identity changed"), "{error}");
        assert_eq!(std::fs::read(&path).unwrap(), b"partial");
        assert_eq!(std::fs::read(&saved).unwrap(), b"partial");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn export_truncation_during_check_preserves_stage_and_recovery_record() {
        let dir = write_scratch();
        let target = dir.join("report.md");
        std::fs::write(&target, "original").unwrap();
        let selected = std::fs::metadata(&target).unwrap();
        let error = atomic_export_checked(&target, "new export", Some(&selected), || {
            let temp = staged_path(&dir);
            std::fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(temp)
                .unwrap();
            Ok(())
        })
        .unwrap_err();
        assert!(
            error.contains("The staged export changed before publication"),
            "{error}"
        );
        assert!(error.contains("recoverable file preserved at"), "{error}");
        assert!(error.contains("recovery record retained at"), "{error}");
        assert_eq!(std::fs::read(&target).unwrap(), b"original");
        assert_eq!(std::fs::read(staged_path(&dir)).unwrap(), b"");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn export_same_length_mutation_during_check_preserves_stage_and_original() {
        let dir = write_scratch();
        let target = dir.join("report.md");
        std::fs::write(&target, "original").unwrap();
        let selected = std::fs::metadata(&target).unwrap();
        let error = atomic_export_checked(&target, "new export", Some(&selected), || {
            let temp = staged_path(&dir);
            std::fs::write(temp, "other text").unwrap();
            Ok(())
        })
        .unwrap_err();
        assert!(
            error.contains("The staged export changed before publication"),
            "{error}"
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"original");
        assert_eq!(std::fs::read(staged_path(&dir)).unwrap(), b"other text");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn export_identical_content_replacement_during_check_fails_identity_check() {
        let dir = write_scratch();
        let target = dir.join("report.md");
        std::fs::write(&target, "original").unwrap();
        let selected = std::fs::metadata(&target).unwrap();
        let error = atomic_export_checked(&target, "new export", Some(&selected), || {
            let temp = staged_path(&dir);
            let replacement = dir.join("identical-stage");
            std::fs::write(&replacement, "new export").unwrap();
            std::fs::rename(replacement, temp).unwrap();
            Ok(())
        })
        .unwrap_err();
        assert!(
            error.contains("The staged export changed before publication"),
            "{error}"
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"original");
        assert_eq!(std::fs::read(staged_path(&dir)).unwrap(), b"new export");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn new_export_checks_the_published_identity_and_preserves_competing_files() {
        let dir = write_scratch();
        let target = dir.join("report.md");
        let other = dir.join("other");
        std::fs::write(&other, "same bytes").unwrap();
        let published = target.clone();
        crate::history::edit::EXPORT_AFTER_EXCHANGE_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || std::fs::rename(other, published).unwrap()));
        });
        let error = atomic_export_checked(&target, "same bytes", None, || Ok(())).unwrap_err();
        assert!(
            error.contains("Published export verification failed"),
            "{error}"
        );
        assert!(error.contains("recovery record retained at"), "{error}");
        let stage = staged_path(&dir);
        std::fs::write(&target, "changed").unwrap();
        assert_eq!(std::fs::read(stage).unwrap(), b"same bytes");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn export_failed_check_never_removes_an_identical_replacement_stage() {
        let dir = write_scratch();
        let target = dir.join("report.md");
        let error = atomic_export_checked(&target, "same", None, || {
            let replacement = dir.join("replacement");
            std::fs::write(&replacement, "same").unwrap();
            std::fs::rename(replacement, staged_path(&dir)).unwrap();
            Err("selection changed".into())
        })
        .unwrap_err();
        assert!(error.contains("selection changed"), "{error}");
        assert!(error.contains("recovery record retained at"), "{error}");
        assert!(!target.exists());
        assert_eq!(std::fs::read(staged_path(&dir)).unwrap(), b"same");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn export_rechecks_displaced_bytes_after_publication() {
        let scratch = crate::plugins::test_support::Scratch::new();
        let target = scratch.path("report.md");
        std::fs::write(&target, "original").unwrap();
        let selected = std::fs::metadata(&target).unwrap();
        let error = atomic_export_checked(&target, "new export", Some(&selected), || {
            let displaced = crate::history::edit::export_displaced_path(&staged_path(&scratch.0));
            crate::history::edit::EXPORT_AFTER_EXCHANGE_HOOK.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || {
                    std::fs::write(displaced, "external writer").unwrap();
                }));
            });
            Ok(())
        })
        .unwrap_err();
        assert!(error.contains("changed after selection"), "{error}");
        assert_eq!(std::fs::read(&target).unwrap(), b"external writer");
    }

    #[test]
    fn export_post_exchange_corruption_preserves_original_corrupt_stage_and_record() {
        let dir = write_scratch();
        let target = dir.join("report.md");
        std::fs::write(&target, "original").unwrap();
        let selected = std::fs::metadata(&target).unwrap();
        let target_for_hook = target.clone();
        crate::history::edit::EXPORT_AFTER_EXCHANGE_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                std::fs::write(target_for_hook, "corrupt!").unwrap();
            }));
        });
        let error =
            atomic_export_checked(&target, "new export", Some(&selected), || Ok(())).unwrap_err();
        assert!(
            error.contains("Published export verification failed"),
            "{error}"
        );
        assert!(error.contains("recoverable file preserved at"), "{error}");
        assert!(error.contains("recovery record retained at"), "{error}");
        assert_eq!(std::fs::read(&target).unwrap(), b"original");
        assert_eq!(std::fs::read(staged_path(&dir)).unwrap(), b"corrupt!");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn export_rollback_failure_keeps_preflushed_record_and_exact_original() {
        // Exercise the macOS/Linux post-exchange branch on every test host,
        // including metadata validation errors as well as a mismatching file.
        for (validation_error, original_at_stage) in
            [(false, false), (false, true), (true, false), (true, true)]
        {
            let dir = write_scratch();
            let target = dir.join("报告.md");
            let record = dir.join(format!(
                ".ccgui-export-recovery-{}.json",
                sha2::Sha256::digest("报告.md".as_bytes())
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>()
            ));
            let original = b"previous export\0\xff";
            std::fs::write(&target, original).unwrap();
            let selected = std::fs::metadata(&target).unwrap();
            let mut recorded_before_swap = Vec::new();
            let error = atomic_export_checked_with_replace(
                &target,
                "new export",
                Some(&selected),
                || Ok(()),
                |temp, target, _, _, _| {
                    recorded_before_swap = std::fs::read(&record).unwrap();
                    let metadata: serde_json::Value =
                        serde_json::from_slice(&recorded_before_swap).unwrap();
                    let native_displaced = crate::history::edit::export_displaced_path(temp);
                    assert_eq!(
                        metadata["original"],
                        native_displaced.to_string_lossy().as_ref()
                    );
                    // Force macOS's original-at-stage state even on Windows,
                    // so the shared cleanup must retain that exact temp file.
                    let displaced = if original_at_stage {
                        temp.to_path_buf()
                    } else {
                        native_displaced
                    };
                    assert_eq!(
                        std::fs::read(target).unwrap(),
                        original,
                        "record precedes displacement"
                    );
                    let holding = dir.join("simulated-swap");
                    std::fs::rename(target, &holding).unwrap();
                    std::fs::rename(temp, target).unwrap();
                    std::fs::rename(&holding, &displaced).unwrap();
                    let matched = if validation_error {
                        Err(std::io::Error::other("simulated validation error"))
                    } else {
                        Ok(false)
                    };
                    crate::history::edit::finish_swapped_replacement(
                        &displaced,
                        target,
                        matched,
                        None,
                        || {
                            std::fs::write(target, "external winner").unwrap();
                            Err(std::io::Error::other("simulated rollback failure"))
                        },
                    )
                },
            )
            .unwrap_err();
            assert!(error.contains("rollback failed"));
            assert!(error.contains(&record.display().to_string()));
            assert_eq!(std::fs::read(&record).unwrap(), recorded_before_swap);
            // Recover using only the selected filename after discarding the
            // one-shot error/token: the random staging name is in the record.
            let metadata: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
            let field = if original_at_stage {
                "staged"
            } else {
                "original"
            };
            let displaced = std::path::Path::new(metadata[field].as_str().unwrap());
            assert!(error.contains(&displaced.display().to_string()));
            assert_eq!(std::fs::read(displaced).unwrap(), original);
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "external winner");
            let current = std::fs::metadata(&target).unwrap();
            assert!(atomic_export_checked(&target, "retry", Some(&current), || Ok(())).is_err());
            assert_eq!(std::fs::read(displaced).unwrap(), original);
            assert_eq!(std::fs::read(&record).unwrap(), recorded_before_swap);
            assert_eq!(
                std::fs::read_dir(&dir).unwrap().count(),
                3,
                "no extra staged exports survive"
            );
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn export_conflict_with_successful_rollback_removes_record_and_stage() {
        let dir = write_scratch();
        let target = dir.join("report.md");
        std::fs::write(&target, "original").unwrap();
        let selected = std::fs::metadata(&target).unwrap();
        let error = atomic_export_checked_with_replace(
            &target,
            "new",
            Some(&selected),
            || Ok(()),
            |temp, target, _, _, staged| {
                let holding = dir.join("simulated-swap");
                std::fs::rename(target, &holding).unwrap();
                std::fs::rename(temp, target).unwrap();
                std::fs::rename(&holding, temp).unwrap();
                crate::history::edit::finish_swapped_replacement(
                    temp,
                    target,
                    Ok(false),
                    Some(&staged.sha256),
                    || {
                        std::fs::rename(target, &holding)?;
                        std::fs::rename(temp, target)?;
                        std::fs::rename(&holding, temp)
                    },
                )
            },
        )
        .unwrap_err();
        assert!(error.contains("changed after selection"));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "original");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn export_rollback_race_preserves_external_versions_a_and_b() {
        let dir = write_scratch();
        let target = dir.join("report.md");
        let original = b"original export!";
        let version_a = b"version A export";
        let version_b = b"version B export";
        assert_eq!(original.len(), version_a.len());
        std::fs::write(&target, original).unwrap();
        let selected = std::fs::metadata(&target).unwrap();
        let original_modified = selected.modified().unwrap();
        let record = dir.join(format!(
            ".ccgui-export-recovery-{}.json",
            sha2::Sha256::digest(b"report.md")
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        ));
        let mut staged_path = None;
        let mut recorded_before_swap = Vec::new();
        let error = atomic_export_checked_with_replace(
            &target,
            "staged export",
            Some(&selected),
            || Ok(()),
            |temp, target, _selected, expected_hash, staged| {
                staged_path = Some(temp.to_path_buf());
                recorded_before_swap = std::fs::read(&record).unwrap();
                assert_eq!(staged.sha256, export_file_hash(temp).unwrap());
                assert_eq!(
                    std::fs::read(temp).unwrap().as_slice(),
                    &b"staged export"[..]
                );

                // After the final check, an external writer replaces the target
                // with A, keeping the same size and mtime as the original.
                std::fs::write(target, version_a).unwrap();
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(target)
                    .unwrap()
                    .set_modified(original_modified)
                    .unwrap();
                assert_eq!(std::fs::metadata(target).unwrap().len(), selected.len());
                assert_eq!(
                    std::fs::metadata(target).unwrap().modified().unwrap(),
                    original_modified
                );

                // First swap exchanges the staged export with A.
                let holding = dir.join("swap1-holding");
                std::fs::rename(target, &holding).unwrap();
                std::fs::rename(temp, target).unwrap();
                std::fs::rename(&holding, temp).unwrap();
                assert_eq!(
                    std::fs::read(target).unwrap().as_slice(),
                    &b"staged export"[..]
                );
                assert_eq!(std::fs::read(temp).unwrap().as_slice(), &version_a[..]);

                // While A is being verified, another thread renames B onto target.
                let b_source = dir.join("version-b-source");
                std::fs::write(&b_source, version_b).unwrap();
                let (verification_started, wait_for_verification) = std::sync::mpsc::channel();
                let (b_installed, wait_for_b) = std::sync::mpsc::channel();
                let target_for_writer = target.to_path_buf();
                let writer = std::thread::spawn(move || {
                    wait_for_verification.recv().unwrap();
                    std::fs::rename(&b_source, &target_for_writer).unwrap();
                    b_installed.send(()).unwrap();
                });
                let a_bytes = std::fs::read(temp).unwrap();
                verification_started.send(()).unwrap();
                wait_for_b.recv().unwrap();
                writer.join().unwrap();
                assert_eq!(a_bytes.as_slice(), &version_a[..]);
                assert_eq!(std::fs::read(target).unwrap().as_slice(), &version_b[..]);
                let matched = Ok(export_file_hash(temp).unwrap() == expected_hash);

                // Rollback swaps B into temp; the staged export was displaced.
                crate::history::edit::finish_swapped_replacement(
                    temp,
                    target,
                    matched,
                    Some(&staged.sha256),
                    || {
                        let rollback_holding = dir.join("rollback-holding");
                        std::fs::rename(target, &rollback_holding)?;
                        std::fs::rename(temp, target)?;
                        std::fs::rename(&rollback_holding, temp)
                    },
                )
            },
        )
        .unwrap_err();

        let staged_path = staged_path.expect("replace was called");
        assert_eq!(
            std::fs::read(&target).unwrap().as_slice(),
            &version_a[..],
            "A stays recoverable at target"
        );
        assert_eq!(
            std::fs::read(&staged_path).unwrap().as_slice(),
            &version_b[..],
            "B stays recoverable at staged path"
        );
        assert_eq!(
            std::fs::read(&record).unwrap(),
            recorded_before_swap,
            "recovery record retained"
        );
        assert!(error.contains(&target.display().to_string()), "{error}");
        assert!(
            error.contains(&staged_path.display().to_string()),
            "{error}"
        );
        assert!(error.contains(&record.display().to_string()), "{error}");
        let leftovers = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect::<Vec<_>>();
        assert_eq!(
            leftovers.len(),
            3,
            "only target, staged path, and record remain: {leftovers:?}"
        );
        assert!(leftovers.contains(&target));
        assert!(leftovers.contains(&staged_path));
        assert!(leftovers.contains(&record));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn successful_export_replacement_removes_staging_files() {
        let dir = write_scratch();
        let target = dir.join("report.md");
        std::fs::write(&target, "old").unwrap();
        let selected = std::fs::metadata(&target).unwrap();
        atomic_export_checked(&target, "new", Some(&selected), || Ok(())).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
        let leftovers = std::fs::read_dir(&dir)
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(leftovers.len(), 1);
        assert_eq!(leftovers[0].file_name(), "report.md");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn export_staging_never_chmods_copied_security_metadata() {
        // Run on every host: Windows CI must also guard the macOS contract.
        // Behavioral ACL coverage below only runs on macOS.
        let source = include_str!("atomic.rs");
        let staging = source
            .split_once("fn write_export_staged(")
            .unwrap()
            .1
            .split_once("pub(crate) fn atomic_export_checked(")
            .unwrap()
            .0;
        assert!(
            staging.contains("crate::history::edit::preserve_source_permissions(source, &file)?;")
        );
        assert!(
            !staging.contains("set_permissions("),
            "export staging must leave mode and ACL preservation to the shared helper"
        );
    }

    #[cfg(unix)]
    #[test]
    fn export_rejects_mode_only_changes_before_and_after_exchange() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        for after_exchange in [false, true] {
            for mode in [0o644, 0o4600] {
                let dir = write_scratch();
                let target = dir.join("report.md");
                std::fs::write(&target, "original").unwrap();
                std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
                let before = std::fs::metadata(&target).unwrap();
                let error = atomic_export_checked(&target, "export", Some(&before), || {
                    let change = move |path| {
                        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
                            .unwrap();
                    };
                    if after_exchange {
                        let published = target.clone();
                        crate::history::edit::EXPORT_AFTER_EXCHANGE_HOOK.with(|hook| {
                            *hook.borrow_mut() = Some(Box::new(move || change(published)));
                        });
                    } else {
                        change(staged_path(&dir));
                    }
                    Ok(())
                })
                .unwrap_err();
                assert!(error.contains("permissions or ACL changed"), "{error}");
                assert!(error.contains("recovery record retained at"), "{error}");
                let after = std::fs::metadata(&target).unwrap();
                assert_eq!((before.dev(), before.ino()), (after.dev(), after.ino()));
                assert_eq!(after.mode() & 0o7777, 0o600);
                assert_eq!(std::fs::read(&target).unwrap(), b"original");
                let staged = staged_path(&dir);
                assert_eq!(std::fs::read(&staged).unwrap(), b"export");
                assert_eq!(std::fs::metadata(&staged).unwrap().mode() & 0o7777, mode);
                assert!(error.contains(&staged.display().to_string()), "{error}");
                assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
                std::fs::remove_dir_all(dir).unwrap();
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn export_rejects_staged_extended_acl_changes_before_and_after_exchange() {
        for after_exchange in [false, true] {
            let dir = write_scratch();
            let target = dir.join("report.md");
            std::fs::write(&target, "original").unwrap();
            macos_acl::set_path(
                &target,
                macos_acl::ACL_EXTENDED_DENY,
                macos_acl::ACL_WRITE_DATA,
                &[],
            );
            let original = macos_acl::text_for_path(&target);
            let before = std::fs::metadata(&target).unwrap();
            let error = atomic_export_checked(&target, "export", Some(&before), || {
                let change = |path: &std::path::Path| {
                    macos_acl::set_path(
                        path,
                        macos_acl::ACL_EXTENDED_ALLOW,
                        macos_acl::ACL_READ_DATA,
                        &[],
                    );
                };
                if after_exchange {
                    let published = target.clone();
                    crate::history::edit::EXPORT_AFTER_EXCHANGE_HOOK.with(|hook| {
                        *hook.borrow_mut() = Some(Box::new(move || change(&published)));
                    });
                } else {
                    change(&staged_path(&dir));
                }
                Ok(())
            })
            .unwrap_err();
            assert!(error.contains("permissions or ACL changed"), "{error}");
            assert!(error.contains("recovery record retained at"), "{error}");
            assert_eq!(std::fs::read(&target).unwrap(), b"original");
            assert_eq!(macos_acl::text_for_path(&target), original);
            assert_eq!(std::fs::read(staged_path(&dir)).unwrap(), b"export");
            assert_eq!(mode_of(&staged_path(&dir)), mode_of(&target));
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn export_overwrite_preserves_unix_ownership_and_special_mode_bits() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let dir = write_scratch();
        let target = dir.join("report.md");
        for mode in [0o600, 0o640, 0o750, 0o6750] {
            std::fs::write(&target, "old").unwrap();
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(mode)).unwrap();
            let before = std::fs::metadata(&target).unwrap();
            assert_eq!(before.mode() & 0o7777, mode, "fixture mode");
            atomic_export_checked(&target, "new export", Some(&before), || Ok(())).unwrap();
            let after = std::fs::metadata(&target).unwrap();
            assert_eq!(after.mode() & 0o7777, mode);
            assert_eq!((after.uid(), after.gid()), (before.uid(), before.gid()));
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "new export");
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(target_os = "macos")]
    mod macos_acl {
        pub(super) const ACL_TYPE_EXTENDED: libc::c_uint = 0x0000_0100;
        pub(super) const ACL_EXTENDED_ALLOW: libc::c_uint = 1;
        pub(super) const ACL_EXTENDED_DENY: libc::c_uint = 2;
        pub(super) const ACL_READ_DATA: libc::c_uint = 0x2;
        pub(super) const ACL_WRITE_DATA: libc::c_uint = 0x4;
        pub(super) const ACL_ENTRY_FILE_INHERIT: libc::c_uint = 0x20;
        pub(super) const ACL_ENTRY_DIRECTORY_INHERIT: libc::c_uint = 0x40;

        #[repr(align(4))]
        struct EveryoneUuid([u8; 16]);
        static EVERYONE_UUID: EveryoneUuid = EveryoneUuid([
            0xAB, 0xCD, 0xEF, 0xAB, 0xCD, 0xEF, 0xAB, 0xCD, 0xEF, 0xAB, 0xCD, 0xEF, 0x00, 0x00,
            0x00, 0x0C,
        ]);

        unsafe extern "C" {
            fn acl_init(count: libc::c_int) -> *mut libc::c_void;
            fn acl_create_entry(
                acl_p: *mut *mut libc::c_void,
                entry_p: *mut *mut libc::c_void,
            ) -> libc::c_int;
            fn acl_set_tag_type(entry_d: *mut libc::c_void, tag_type: libc::c_uint) -> libc::c_int;
            fn acl_set_qualifier(
                entry_d: *mut libc::c_void,
                tag_qualifier_p: *const libc::c_void,
            ) -> libc::c_int;
            fn acl_get_permset(
                entry_d: *mut libc::c_void,
                permset_p: *mut *mut libc::c_void,
            ) -> libc::c_int;
            fn acl_add_perm(permset_d: *mut libc::c_void, perm: libc::c_uint) -> libc::c_int;
            fn acl_get_flagset_np(
                obj_p: *mut libc::c_void,
                flagset_p: *mut *mut libc::c_void,
            ) -> libc::c_int;
            fn acl_add_flag_np(flagset_d: *mut libc::c_void, flag: libc::c_uint) -> libc::c_int;
            fn acl_set_file(
                path_p: *const libc::c_char,
                ty: libc::c_uint,
                acl: *mut libc::c_void,
            ) -> libc::c_int;
            fn acl_get_file(path_p: *const libc::c_char, ty: libc::c_uint) -> *mut libc::c_void;
            fn acl_get_fd(fd: libc::c_int) -> *mut libc::c_void;
            fn acl_get_entry(
                acl: *mut libc::c_void,
                entry_id: libc::c_int,
                entry: *mut *mut libc::c_void,
            ) -> libc::c_int;
            fn acl_to_text(acl: *mut libc::c_void, len_p: *mut libc::ssize_t) -> *mut libc::c_char;
            fn acl_free(obj: *mut libc::c_void) -> libc::c_int;
        }

        fn c_path(path: &std::path::Path) -> std::ffi::CString {
            std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap()
        }

        fn build(
            tag: libc::c_uint,
            perm: libc::c_uint,
            flags: &[libc::c_uint],
        ) -> *mut libc::c_void {
            let mut acl = unsafe { acl_init(1) };
            assert!(
                !acl.is_null(),
                "create ACL: {}",
                std::io::Error::last_os_error()
            );
            let mut entry: *mut libc::c_void = std::ptr::null_mut();
            assert_eq!(
                unsafe { acl_create_entry(&mut acl, &mut entry) },
                0,
                "add ACL entry: {}",
                std::io::Error::last_os_error()
            );
            assert!(!entry.is_null(), "add ACL entry did not populate entry");
            assert_eq!(
                unsafe { acl_set_tag_type(entry, tag) },
                0,
                "set ACL tag: {}",
                std::io::Error::last_os_error()
            );
            assert_eq!(
                unsafe {
                    acl_set_qualifier(entry, EVERYONE_UUID.0.as_ptr().cast::<libc::c_void>())
                },
                0,
                "set everyone ACL qualifier: {}",
                std::io::Error::last_os_error()
            );
            let mut permset: *mut libc::c_void = std::ptr::null_mut();
            assert_eq!(
                unsafe { acl_get_permset(entry, &mut permset) },
                0,
                "get ACL permset: {}",
                std::io::Error::last_os_error()
            );
            assert!(!permset.is_null(), "get ACL permset returned null");
            assert_eq!(
                unsafe { acl_add_perm(permset, perm) },
                0,
                "add ACL permission: {}",
                std::io::Error::last_os_error()
            );
            let mut flagset: *mut libc::c_void = std::ptr::null_mut();
            assert_eq!(
                unsafe { acl_get_flagset_np(entry, &mut flagset) },
                0,
                "get ACL flagset: {}",
                std::io::Error::last_os_error()
            );
            assert!(!flagset.is_null(), "get ACL flagset returned null");
            for flag in flags {
                assert_eq!(
                    unsafe { acl_add_flag_np(flagset, *flag) },
                    0,
                    "add ACL flag: {}",
                    std::io::Error::last_os_error()
                );
            }
            acl
        }

        pub(super) fn set_path(
            path: &std::path::Path,
            tag: libc::c_uint,
            perm: libc::c_uint,
            flags: &[libc::c_uint],
        ) {
            let path = c_path(path);
            let acl = build(tag, perm, flags);
            let result = unsafe { acl_set_file(path.as_ptr(), ACL_TYPE_EXTENDED, acl) };
            let err = std::io::Error::last_os_error();
            assert_eq!(
                unsafe { acl_free(acl) },
                0,
                "free ACL fixture: {}",
                std::io::Error::last_os_error()
            );
            assert_eq!(result, 0, "install ACL fixture: {err}");
        }

        fn acl_text(acl: *mut libc::c_void) -> String {
            let text = unsafe { acl_to_text(acl, std::ptr::null_mut()) };
            if text.is_null() {
                let err = std::io::Error::last_os_error();
                assert_eq!(
                    unsafe { acl_free(acl) },
                    0,
                    "free ACL handle: {}",
                    std::io::Error::last_os_error()
                );
                panic!("read ACL text: {err}");
            }
            let value = unsafe { std::ffi::CStr::from_ptr(text) }
                .to_string_lossy()
                .into_owned();
            assert_eq!(
                unsafe { acl_free(text.cast::<libc::c_void>()) },
                0,
                "free ACL text: {}",
                std::io::Error::last_os_error()
            );
            assert_eq!(
                unsafe { acl_free(acl) },
                0,
                "free ACL handle: {}",
                std::io::Error::last_os_error()
            );
            value
        }

        pub(super) fn text_for_fd(file: &std::fs::File) -> String {
            use std::os::fd::AsRawFd;
            let acl = unsafe { acl_get_fd(file.as_raw_fd()) };
            assert!(
                !acl.is_null(),
                "fixture must have an extended ACL: {}",
                std::io::Error::last_os_error()
            );
            acl_text(acl)
        }

        pub(super) fn text_for_path(path: &std::path::Path) -> String {
            let path = c_path(path);
            let acl = unsafe { acl_get_file(path.as_ptr(), ACL_TYPE_EXTENDED) };
            assert!(
                !acl.is_null(),
                "fixture must have an extended ACL: {}",
                std::io::Error::last_os_error()
            );
            acl_text(acl)
        }

        pub(super) fn assert_no_fd_acl(file: &std::fs::File) {
            use std::os::fd::AsRawFd;
            let acl = unsafe { acl_get_fd(file.as_raw_fd()) };
            if acl.is_null() {
                let err = std::io::Error::last_os_error();
                assert_eq!(
                    err.raw_os_error(),
                    Some(libc::ENOENT),
                    "unexpected error checking cleared ACL: {err}"
                );
                return;
            }
            let mut entry: *mut libc::c_void = std::ptr::null_mut();
            let result = unsafe { acl_get_entry(acl, 0, &mut entry) };
            let err = std::io::Error::last_os_error();
            assert_eq!(
                unsafe { acl_free(acl) },
                0,
                "free checked ACL: {}",
                std::io::Error::last_os_error()
            );
            assert!(
                result == -1 && err.raw_os_error() == Some(libc::EINVAL),
                "new export must have no extended ACL entries (result={result}, err={err})"
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn export_overwrite_rejects_acl_added_before_check_returns_and_preserves_it() {
        let scratch = write_scratch();
        let target = scratch.join("export.json");
        std::fs::write(&target, "old").unwrap();
        let original = std::fs::metadata(&target).unwrap();
        let mut added_acl = String::new();
        let err = atomic_export_checked(&target, "new sensitive export", Some(&original), || {
            macos_acl::set_path(
                &target,
                macos_acl::ACL_EXTENDED_DENY,
                macos_acl::ACL_WRITE_DATA,
                &[],
            );
            let file = std::fs::File::open(&target).unwrap();
            added_acl = macos_acl::text_for_fd(&file);
            assert!(
                added_acl.contains(":everyone:")
                    && added_acl.contains(":deny:")
                    && added_acl.contains("write")
            );
            Ok(())
        })
        .expect_err("ACL added after selection/staging must abort as a conflict");
        assert!(err.contains("changed after selection"), "{err}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
        let saved = std::fs::File::open(&target).unwrap();
        assert_eq!(macos_acl::text_for_fd(&saved), added_acl);
        let _ = std::fs::remove_dir_all(scratch);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn export_overwrite_preserves_everyone_deny_write_acl() {
        let scratch = write_scratch();
        let target = scratch.join("export.json");
        std::fs::write(&target, "old").unwrap();
        let source = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&target)
            .unwrap();
        macos_acl::set_path(
            &target,
            macos_acl::ACL_EXTENDED_DENY,
            macos_acl::ACL_WRITE_DATA,
            &[],
        );
        let before = macos_acl::text_for_fd(&source);
        assert!(
            before.contains(":everyone:") && before.contains(":deny:") && before.contains("write"),
            "fixture ACL: {before}"
        );
        let original = source.metadata().unwrap();
        atomic_export_checked(&target, "new sensitive export", Some(&original), || Ok(())).unwrap();
        let saved = std::fs::File::open(&target).unwrap();
        assert_eq!(
            macos_acl::text_for_fd(&saved),
            before,
            "the entire ACL must survive unchanged"
        );
        use std::os::unix::fs::MetadataExt;
        let updated = saved.metadata().unwrap();
        assert_eq!(updated.mode() & 0o7777, original.mode() & 0o7777);
        assert_eq!(
            (updated.uid(), updated.gid()),
            (original.uid(), original.gid())
        );
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "new sensitive export"
        );
        let _ = std::fs::remove_dir_all(scratch);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn new_export_clears_inherited_acl_before_publishing() {
        let scratch = write_scratch();
        let dir = scratch.join("inherited");
        std::fs::create_dir(&dir).unwrap();
        macos_acl::set_path(
            &dir,
            macos_acl::ACL_EXTENDED_ALLOW,
            macos_acl::ACL_READ_DATA,
            &[
                macos_acl::ACL_ENTRY_FILE_INHERIT,
                macos_acl::ACL_ENTRY_DIRECTORY_INHERIT,
            ],
        );
        let before = macos_acl::text_for_path(&dir);
        assert!(
            before.contains(":everyone:")
                && before.contains(":allow,")
                && before.contains("read")
                && before.contains("file_inherit")
                && before.contains("directory_inherit"),
            "fixture ACL: {before}"
        );
        let target = dir.join("new-export.json");
        atomic_export_checked(&target, "sensitive export", None, || Ok(())).unwrap();
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "sensitive export"
        );
        let file = std::fs::File::open(&target).unwrap();
        macos_acl::assert_no_fd_acl(&file);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let _ = std::fs::remove_dir_all(scratch);
    }
}
