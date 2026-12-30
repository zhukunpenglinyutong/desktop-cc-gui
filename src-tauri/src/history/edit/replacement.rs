use super::*;
use std::io::{Seek, SeekFrom};
#[derive(Debug)]
pub(crate) struct ReplaceExistingError {
    pub error: std::io::Error,
    pub preserved_path: Option<PathBuf>,
}
impl std::fmt::Display for ReplaceExistingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(f)
    }
}
impl std::error::Error for ReplaceExistingError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}
fn replacement_error(error: std::io::Error, preserved_path: Option<&Path>) -> ReplaceExistingError {
    ReplaceExistingError {
        error,
        preserved_path: preserved_path.map(Path::to_path_buf),
    }
}

/// The open handle and digest for an export stage stay together until
/// publication has been verified.  The digest is computed from the requested
/// export bytes before the stage is created, so a mutable stage cannot redefine
/// what a successful publication means.
pub(crate) struct StagedExport {
    file: File,
    permissions: ExportPermissions,
    pub(crate) sha256: String,
    #[cfg(windows)]
    original_identity: Option<(u32, u32, u32)>,
}

impl StagedExport {
    /// Freeze the source policy (or freshly secured private defaults) before
    /// writing any transcript bytes or invoking the final selection callback.
    pub(crate) fn prepare(
        path: &Path,
        writer: &File,
        source: Option<&File>,
        sha256: String,
    ) -> Result<Self, String> {
        let permissions = ExportPermissions::read(source.unwrap_or(writer))
            .map_err(|e| format!("read export security metadata: {e}"))?;
        Ok(Self {
            file: pin_export_file(path, writer).map_err(|e| format!("pin staged export: {e}"))?,
            permissions,
            sha256,
            #[cfg(windows)]
            original_identity: source
                .map(windows_file_identity)
                .transpose()
                .map_err(|e| format!("inspect original export identity: {e}"))?,
        })
    }

    pub(crate) fn verify_permissions(&self, file: &File) -> Result<(), String> {
        self.permissions
            .verify(file)
            .map_err(|e| format!("verify staged permissions: {e}"))
    }
}

#[cfg(windows)]
pub(crate) fn preserve_export_windows_dacl(source: &File, staged: &File) -> Result<(), String> {
    set_windows_dacl(source, staged, false)
}

pub(crate) fn pin_export_file(_path: &Path, writer: &File) -> std::io::Result<File> {
    #[cfg(windows)]
    {
        // The exclusive writer prevents renames. Keep a zero-access handle
        // to the same ID once it closes: ReplaceFileW requires exclusive data access.
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        let pin = OpenOptions::new()
            .access_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(_path)?;
        if windows_file_identity(&pin)? != windows_file_identity(writer)? {
            return Err(std::io::Error::other("export file changed during writing"));
        }
        Ok(pin)
    }
    #[cfg(not(windows))]
    writer.try_clone()
}

#[cfg(windows)]
pub(crate) fn windows_file_identity(file: &File) -> std::io::Result<(u32, u32, u32)> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };

    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: file owns the handle throughout this call and info is writable.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(std::io::Error::other)?;
    Ok((
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
    ))
}

pub(crate) fn same_export_file(path: &Path, file: &File) -> std::io::Result<bool> {
    let current = std::fs::symlink_metadata(path)?;
    if !current.is_file() || crate::paths::is_link_or_reparse_point(&current) {
        return Ok(false);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let original = file.metadata()?;
        Ok(original.dev() == current.dev() && original.ino() == current.ino())
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        let current = OpenOptions::new()
            .access_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(path)?;
        Ok(windows_file_identity(file)? == windows_file_identity(&current)?)
    }
    #[cfg(not(any(unix, windows)))]
    {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "cannot verify export identity",
        ))
    }
}

fn hash_file(file: &File) -> std::io::Result<String> {
    let mut copy = file;
    copy.seek(SeekFrom::Start(0))?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = copy.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

pub(crate) fn same_open_file(a: &File, b: &File) -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let (a, b) = (a.metadata()?, b.metadata()?);
        Ok(a.dev() == b.dev() && a.ino() == b.ino())
    }
    #[cfg(windows)]
    {
        Ok(windows_file_identity(a)? == windows_file_identity(b)?)
    }
    #[cfg(not(any(unix, windows)))]
    Err(std::io::Error::other("cannot verify export identity"))
}

#[cfg(windows)]
pub(crate) fn delete_export_handle(file: &File) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        FileDispositionInfo, SetFileInformationByHandle, FILE_DISPOSITION_INFO,
    };
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: the exclusive handle and disposition remain live throughout.
    unsafe {
        SetFileInformationByHandle(
            HANDLE(file.as_raw_handle()),
            FileDispositionInfo,
            std::ptr::from_ref(&disposition).cast(),
            std::mem::size_of_val(&disposition) as u32,
        )
    }
    .map_err(std::io::Error::other)
}

#[cfg(windows)]
pub(crate) fn remove_verified_export(
    path: &Path,
    verify: impl FnOnce(&File) -> std::io::Result<()>,
) -> std::io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
    };
    // Hold the name against writes and renames, then delete by this very
    // handle. The zero-access identity pin stays live during both operations.
    let file = OpenOptions::new()
        .access_mode((FILE_GENERIC_READ | DELETE).0)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    verify(&file)?;
    delete_export_handle(&file)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn remove_verified_export(
    path: &Path,
    verify: impl FnOnce(&File) -> std::io::Result<()>,
) -> std::io::Result<()> {
    use rustix::fs::{
        mkdirat, openat, renameat_with, unlinkat, AtFlags, Mode, OFlags, RenameFlags,
    };
    use std::io::Error;
    use std::os::unix::fs::MetadataExt;
    // POSIX has no conditional unlink by inode. Claim the name in a private,
    // pinned directory before verifying it. Never unlink the public pathname.
    let parent = path
        .parent()
        .ok_or_else(|| Error::other("missing export directory"))?;
    let name = path
        .file_name()
        .ok_or_else(|| Error::other("missing export file name"))?;
    let dir = File::open(parent)?;
    let private = format!(".ccgui-cleanup-{}", uuid::Uuid::new_v4().simple());
    mkdirat(&dir, private.as_str(), Mode::RWXU)?;
    let result = (|| -> std::io::Result<()> {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
        let claim: File = openat(
            &dir,
            private.as_str(),
            flags | OFlags::DIRECTORY,
            Mode::empty(),
        )?
        .into();
        let meta = claim.metadata()?;
        if meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & 0o077 != 0 {
            return Err(Error::other("export cleanup directory is not private"));
        }
        #[cfg(target_os = "macos")]
        secure_private_unix(&claim, 0o700).map_err(Error::other)?;
        renameat_with(&dir, name, &claim, name, RenameFlags::NOREPLACE)?;
        let remove = || -> std::io::Result<()> {
            let file: File = openat(&claim, name, flags, Mode::empty())?.into();
            verify(&file)?;
            Ok(unlinkat(&claim, name, AtFlags::empty())?)
        };
        if let Err(error) = remove() {
            if let Err(restore) = renameat_with(&claim, name, &dir, name, RenameFlags::NOREPLACE) {
                return Err(Error::other(format!(
                    "{error}; cannot restore name ({restore}), preserved at {}",
                    parent.join(&private).join(name).display()
                )));
            }
            return Err(error);
        }
        Ok(())
    })();
    let cleanup = unlinkat(&dir, private.as_str(), AtFlags::REMOVEDIR);
    result?;
    Ok(cleanup?)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub(crate) fn remove_verified_export(
    _path: &Path,
    _verify: impl FnOnce(&File) -> std::io::Result<()>,
) -> std::io::Result<()> {
    Err(std::io::Error::other("cannot safely remove export file"))
}

fn staged_export_io_matches(path: &Path, staged: &StagedExport) -> std::io::Result<bool> {
    // Hash the pinned object. Check the name last so a replacement
    // during hashing (even one with identical bytes) also fails verification.
    #[cfg(windows)]
    let reader = {
        // ReplaceFileW requires exclusive data access. Keep a zero-access
        // identity handle and open a short-lived reader for each verification.
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        let reader = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(path)?;
        if windows_file_identity(&reader)? != windows_file_identity(&staged.file)? {
            return Ok(false);
        }
        reader
    };
    #[cfg(windows)]
    let reader = &reader;
    #[cfg(not(windows))]
    let reader = &staged.file;
    if hash_file(reader)? != staged.sha256 {
        return Ok(false);
    }
    staged.permissions.verify(reader)?;
    same_export_file(path, &staged.file)
}

/// Verify that the pathname still refers to the retained staging handle and
/// that its bytes are the bytes selected for export.  This is intentionally
/// public to the settings export coordinator, which runs it immediately after
/// the save-dialog check and before any publication syscall.
pub(crate) fn verify_staged_export(path: &Path, staged: &StagedExport) -> Result<(), String> {
    match staged_export_io_matches(path, staged) {
        Ok(true) => Ok(()),
        Ok(false) => Err("The staged export changed before publication".into()),
        Err(error) => Err(format!(
            "The staged export changed before publication: {error}"
        )),
    }
}

pub(crate) fn remove_staged_export(path: &Path, staged: &StagedExport) -> Result<(), String> {
    verify_staged_export(path, staged)?;
    remove_verified_export(path, |file| {
        if !same_open_file(&staged.file, file)? || hash_file(file)? != staged.sha256 {
            return Err(std::io::Error::other(
                "staged export changed during cleanup",
            ));
        }
        staged.permissions.verify(file)
    })
    .map_err(|e| format!("remove staged export: {e}"))
}

pub(crate) fn verify_published_export(path: &Path, staged: &StagedExport) -> std::io::Result<()> {
    #[cfg(test)]
    EXPORT_AFTER_EXCHANGE_HOOK.with(|hook| {
        if let Some(callback) = hook.borrow_mut().take() {
            callback();
        }
    });
    if !staged_export_io_matches(path, staged)? {
        return Err(std::io::Error::other(
            "published target identity or bytes differ from staged export",
        ));
    }
    Ok(())
}

fn published_verification_error(
    detail: impl std::fmt::Display,
    preserved_path: Option<&Path>,
) -> ReplaceExistingError {
    replacement_error(
        std::io::Error::other(format!("Published export verification failed: {detail}")),
        preserved_path,
    )
}

#[cfg(test)]
thread_local! {
    pub(crate) static EXPORT_AFTER_EXCHANGE_HOOK:
        std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

fn staged_content_matches(path: &Path, expected_hash: &str) -> std::io::Result<bool> {
    Ok(hash_file(&File::open(path)?)? == expected_hash)
}

fn verify_rolled_back_stage(
    temp: &Path,
    target: &Path,
    staged_hash: &str,
) -> Result<(), ReplaceExistingError> {
    let preserved = |detail: String| {
        replacement_error(
        std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!(
                "export conflict; rollback succeeded but {} no longer contains the unmodified staged export (target {}); both paths preserved ({detail})",
                temp.display(), target.display()
            ),
        ),
        Some(temp),
    )
    };
    match staged_content_matches(temp, staged_hash) {
        Ok(true) => Ok(()),
        Ok(false) => Err(preserved("staged export hash differs".into())),
        Err(error) => Err(preserved(format!("cannot verify staged export: {error}"))),
    }
}

pub(crate) fn finish_swapped_replacement(
    temp: &Path,
    target: &Path,
    matched: std::io::Result<bool>,
    staged_hash: Option<&str>,
    rollback: impl FnOnce() -> std::io::Result<()>,
) -> Result<(), ReplaceExistingError> {
    if matches!(&matched, Ok(true)) {
        return std::fs::remove_file(temp).map_err(|e| replacement_error(e, Some(temp)));
    }
    if let Err(rollback_error) = rollback() {
        return Err(replacement_error(
            std::io::Error::other(format!(
                "export conflict; rollback failed, original file preserved at {}: {rollback_error}",
                temp.display()
            )),
            Some(temp),
        ));
    }
    if let Some(staged_hash) = staged_hash {
        verify_rolled_back_stage(temp, target, staged_hash)?;
    }
    match matched {
        // A metadata or hash read failure leaves the state unverifiable. Keep
        // the staged pathname and recovery record for manual inspection.
        Err(error) => Err(replacement_error(error, Some(temp))),
        Ok(false) => Err(replacement_error(
            std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "The export target changed after selection",
            ),
            None,
        )),
        Ok(true) => unreachable!(),
    }
}

fn rollback_after_publication_failure(
    temp: &Path,
    target: &Path,
    detail: impl std::fmt::Display,
    staged_hash: &str,
    rollback: impl FnOnce() -> std::io::Result<()>,
) -> Result<(), ReplaceExistingError> {
    let detail = detail.to_string();
    if let Err(rollback_error) = rollback() {
        return Err(published_verification_error(
            format!(
                "{detail}; rollback failed, inspect {} and {}: {rollback_error}",
                export_displaced_path(temp).display(),
                target.display()
            ),
            Some(&export_displaced_path(temp)),
        ));
    }
    match verify_rolled_back_stage(temp, target, staged_hash) {
        Ok(()) => Err(published_verification_error(detail, Some(temp))),
        Err(preserved) => Err(published_verification_error(
            format!("{detail}; {}", preserved.error),
            Some(temp),
        )),
    }
}

#[cfg(test)]
#[test]
fn failed_rollback_reports_and_preserves_original_bytes_at_temp_path() {
    let dir = std::env::temp_dir().join(format!("ccgui-replace-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let target = dir.join("target");
    let temp = dir.join("stage.tmp");
    let original = b"original bytes\0\xff";
    std::fs::write(&target, b"staged export").unwrap();
    std::fs::write(&temp, original).unwrap(); // state after the atomic swap
    let result = finish_swapped_replacement(&temp, &target, Ok(false), None, || {
        // Simulate an external writer occupying the target and a failed rollback.
        std::fs::write(&target, b"external change").unwrap();
        Err(std::io::Error::other("simulated rollback failure"))
    });
    let error = result.unwrap_err();
    assert_eq!(error.preserved_path.as_deref(), Some(temp.as_path()));
    assert!(error.to_string().contains(&temp.display().to_string()));
    assert_eq!(std::fs::read(&temp).unwrap(), original);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Determine the original's possible recovery location before replacement so
/// the export caller can durably record it before any original is displaced.
pub(crate) fn export_displaced_path(temp: &Path) -> PathBuf {
    #[cfg(windows)]
    return temp.with_extension("original");
    #[cfg(not(windows))]
    return temp.to_path_buf();
}

/// Atomically exchange a staged export with the selected file, then verify the
/// displaced object. A writer that wins after the final path check is put back
/// byte-for-byte and the staged export is discarded as a conflict.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn replace_existing_if_unchanged(
    temp: &Path,
    path: &Path,
    expected: &Metadata,
    expected_hash: &str,
    staged: &StagedExport,
) -> Result<(), ReplaceExistingError> {
    use rustix::fs::{renameat_with, RenameFlags, CWD};
    // renameat2(RENAME_EXCHANGE) on Linux, renameatx_np(RENAME_SWAP) on macOS.
    let exchange = || -> std::io::Result<()> {
        Ok(renameat_with(CWD, temp, CWD, path, RenameFlags::EXCHANGE)?)
    };
    verify_staged_export(temp, staged)
        .map_err(|error| replacement_error(std::io::Error::other(error), Some(temp)))?;
    exchange().map_err(|e| replacement_error(e, None))?;
    let rollback = || {
        if !same_export_file(path, &staged.file)? {
            return Err(std::io::Error::other(
                "published target replaced by another writer",
            ));
        }
        exchange()
    };
    if let Err(error) = verify_published_export(path, staged) {
        return rollback_after_publication_failure(temp, path, error, &staged.sha256, rollback);
    }
    let matched = destination_matches(temp, expected, expected_hash, staged);
    finish_swapped_replacement(temp, path, matched, Some(&staged.sha256), rollback)
}

#[cfg(windows)]
fn check_export_backup_name(path: &Path) -> std::io::Result<()> {
    // ReplaceFileW silently overwrites its backup argument. An occupied
    // recovery name belongs to another writer, even if it is a broken link.
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(_) => Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("Export backup already exists: {}", path.display()),
        )),
    }
}

#[cfg(windows)]
pub(crate) fn replace_existing_if_unchanged(
    temp: &Path,
    path: &Path,
    expected: &Metadata,
    expected_hash: &str,
    staged: &StagedExport,
) -> Result<(), ReplaceExistingError> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn ReplaceFileW(
            replaced: *const u16,
            replacement: *const u16,
            backup: *const u16,
            flags: u32,
            exclude: *mut std::ffi::c_void,
            reserved: *mut std::ffi::c_void,
        ) -> i32;
    }
    let displaced = export_displaced_path(temp);
    verify_staged_export(temp, staged)
        .map_err(|error| replacement_error(std::io::Error::other(error), Some(temp)))?;
    let wide = |p: &Path| {
        p.as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>()
    };
    let target_w = wide(path);
    let staged_w = wide(temp);
    let backup_w = wide(&displaced);
    check_export_backup_name(&displaced).map_err(|e| replacement_error(e, None))?;
    if unsafe {
        ReplaceFileW(
            target_w.as_ptr(),
            staged_w.as_ptr(),
            backup_w.as_ptr(),
            1,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        let error = std::io::Error::last_os_error();
        // ReplaceFileW can fail after moving the original into its backup.
        // Preserve the recovery record unless that backup is definitely absent.
        let preserved = !matches!(std::fs::symlink_metadata(&displaced),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound);
        return Err(replacement_error(
            error,
            preserved.then_some(displaced.as_path()),
        ));
    }
    // The forward replacement consumes temp. Both rollback paths need its
    // name again, and neither may overwrite a file created there since.
    let rollback = || {
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::MoveFileW;
        if !same_export_file(path, &staged.file)? {
            return Err(std::io::Error::other(
                "published target replaced by another writer",
            ));
        }
        // A reverse ReplaceFileW would merge the possibly compromised DACL
        // into the original. Neither move may overwrite a competing name.
        // Both recovery locations are already recorded if either move fails.
        // SAFETY: all three buffers are live NUL-terminated paths.
        unsafe {
            MoveFileW(PCWSTR(target_w.as_ptr()), PCWSTR(staged_w.as_ptr()))
                .and_then(|()| MoveFileW(PCWSTR(backup_w.as_ptr()), PCWSTR(target_w.as_ptr())))
        }
        .map_err(std::io::Error::other)
    };
    if let Err(error) = verify_published_export(path, staged) {
        return rollback_after_publication_failure(temp, path, error, &staged.sha256, rollback);
    }
    let matched =
        destination_matches(&displaced, expected, expected_hash, staged).and_then(|matches| {
            if !matches {
                return Ok(false);
            }
            use std::os::windows::fs::OpenOptionsExt;
            let original = OpenOptions::new().access_mode(0).open(&displaced)?;
            Ok(Some(windows_file_identity(&original)?) == staged.original_identity)
        });
    if matches!(&matched, Ok(true)) {
        std::fs::remove_file(&displaced).map_err(|e| replacement_error(e, Some(&displaced)))
    } else {
        if let Err(error) = rollback() {
            return Err(replacement_error(
                std::io::Error::other(format!(
                    "export conflict; displaced target preserved at {}: {error}",
                    displaced.display()
                )),
                Some(&displaced),
            ));
        }
        verify_rolled_back_stage(temp, path, &staged.sha256)?;
        match matched {
            Err(error) => Err(replacement_error(error, Some(temp))),
            Ok(false) => Err(replacement_error(
                std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "The export target changed after selection",
                ),
                None,
            )),
            Ok(true) => unreachable!(),
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(crate) fn replace_existing_if_unchanged(
    _temp: &Path,
    _path: &Path,
    _expected: &Metadata,
    _expected_hash: &str,
    _staged: &StagedExport,
) -> Result<(), ReplaceExistingError> {
    Err(replacement_error(
        std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "atomic conflict-safe replacement is unavailable",
        ),
        None,
    ))
}

fn destination_matches(
    path: &Path,
    expected: &Metadata,
    expected_hash: &str,
    staged: &StagedExport,
) -> std::io::Result<bool> {
    let current = std::fs::symlink_metadata(path)?;
    if !current.is_file() || crate::paths::is_link_or_reparse_point(&current) {
        return Ok(false);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // The exchange itself can update ctime on the displaced inode. The
        // pre-exchange check in markdown_export::same_target still checks it.
        if current.dev() != expected.dev()
            || current.ino() != expected.ino()
            || current.uid() != expected.uid()
            || current.gid() != expected.gid()
            || current.mode() != expected.mode()
        {
            return Ok(false);
        }
    }
    if current.len() != expected.len()
        || current.modified().ok() != expected.modified().ok()
        || current.created().ok() != expected.created().ok()
    {
        return Ok(false);
    }
    let file = File::open(path)?;
    Ok(hash_file(&file)? == expected_hash
        && ExportPermissions::read(&file)? == staged.permissions
        && same_export_file(path, &file)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::test_support::Scratch;
    use crate::settings::atomic_export_checked;

    #[test]
    fn cleanup_cannot_unlink_a_writer_arriving_during_verification() {
        let scratch = Scratch::new();
        let path = scratch.path("record.json");
        std::fs::write(&path, "original").unwrap();
        remove_verified_export(&path, |claimed| {
            assert_eq!(
                hash_file(claimed)?,
                format!("{:x}", Sha256::digest(b"original"))
            );
            #[cfg(windows)]
            {
                // The deleting handle excludes both renames and writers.
                assert!(std::fs::rename(&path, scratch.path("moved")).is_err());
                assert!(File::create_new(&path).is_err());
            }
            #[cfg(unix)]
            {
                // A writer can reuse the public name once it has been claimed.
                File::create_new(&path)?.write_all(b"competing")?;
            }
            Ok(())
        })
        .unwrap();
        #[cfg(windows)]
        assert!(!path.exists());
        #[cfg(unix)]
        assert_eq!(std::fs::read(&path).unwrap(), b"competing");
    }

    #[cfg(windows)]
    fn make_private(path: &Path) {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::{FILE_GENERIC_READ, WRITE_DAC};
        let file = OpenOptions::new()
            .access_mode((FILE_GENERIC_READ | WRITE_DAC).0)
            .open(path)
            .unwrap();
        secure_private_file(&file).unwrap();
    }

    #[test]
    fn new_report_is_private_and_overwrite_preserves_the_entire_policy() {
        let scratch = Scratch::new();
        let target = scratch.path("report.md");
        atomic_export_checked(&target, "private", None, || Ok(())).unwrap();
        let private = ExportPermissions::read(&File::open(&target).unwrap()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let metadata = std::fs::metadata(&target).unwrap();
            assert_eq!(metadata.mode() & 0o7777, 0o600);
            assert_eq!(metadata.uid(), rustix::process::geteuid().as_raw());
            #[cfg(target_os = "linux")]
            assert!(linux_access_acl(&File::open(&target).unwrap())
                .unwrap()
                .is_none());
            #[cfg(target_os = "macos")]
            assert!(macos_acl_snapshot_path(&target).unwrap().is_none());
        }
        #[cfg(windows)]
        {
            // Compare against a freshly applied owner-only protected DACL.
            make_private(&target);
            private.verify(&File::open(&target).unwrap()).unwrap();
        }
        let selected = std::fs::metadata(&target).unwrap();
        atomic_export_checked(&target, "updated", Some(&selected), || Ok(())).unwrap();
        private.verify(&File::open(&target).unwrap()).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"updated");
        assert_eq!(std::fs::read_dir(&scratch.0).unwrap().count(), 1);
    }

    #[cfg(target_os = "linux")]
    fn add_access_acl(path: &Path) {
        use std::os::fd::AsRawFd;
        // Linux POSIX ACL xattr v2. Add a named user, retaining the original
        // 0600 mask, so mode comparison alone cannot detect this change.
        let file = File::open(path).unwrap();
        let mut bytes = 2u32.to_le_bytes().to_vec();
        for (tag, perms, id) in [
            (1u16, 6u16, u32::MAX),
            (2, 4, 65534),
            (4, 0, u32::MAX),
            (16, 0, u32::MAX),
            (32, 0, u32::MAX),
        ] {
            bytes.extend(tag.to_le_bytes());
            bytes.extend(perms.to_le_bytes());
            bytes.extend(id.to_le_bytes());
        }
        // SAFETY: the fd, name and data buffer are live throughout the call.
        let status = unsafe {
            libc::fsetxattr(
                file.as_raw_fd(),
                c"system.posix_acl_access".as_ptr(),
                bytes.as_ptr().cast(),
                bytes.len(),
                0,
            )
        };
        assert_eq!(status, 0, "{}", std::io::Error::last_os_error());
        assert_eq!(linux_access_acl(&file).unwrap(), Some(bytes));
    }

    #[cfg(any(target_os = "linux", windows))]
    #[test]
    fn overwrite_keeps_the_source_access_acl() {
        let scratch = Scratch::new();
        let target = scratch.path("report.md");
        std::fs::write(&target, b"old").unwrap();
        #[cfg(target_os = "linux")]
        add_access_acl(&target);
        let before = ExportPermissions::read(&File::open(&target).unwrap()).unwrap();
        let selected = std::fs::metadata(&target).unwrap();
        atomic_export_checked(&target, "new", Some(&selected), || Ok(())).unwrap();
        before.verify(&File::open(&target).unwrap()).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(&scratch.0).unwrap().count(), 1);
    }

    #[cfg(any(target_os = "linux", windows))]
    #[test]
    fn acl_only_changes_rejected_on_stage_and_published_handle() {
        for published in [false, true] {
            let scratch = Scratch::new();
            let target = scratch.path("report.md");
            std::fs::write(&target, "original").unwrap();
            #[cfg(target_os = "linux")]
            secure_private_file(&File::open(&target).unwrap()).unwrap();
            let original = ExportPermissions::read(&File::open(&target).unwrap()).unwrap();
            let selected = std::fs::metadata(&target).unwrap();
            #[cfg(target_os = "linux")]
            let change = add_access_acl;
            #[cfg(windows)]
            let change = make_private;
            let error = atomic_export_checked(&target, "export", Some(&selected), || {
                if published {
                    let path = target.clone();
                    EXPORT_AFTER_EXCHANGE_HOOK.with(|hook| {
                        *hook.borrow_mut() = Some(Box::new(move || change(&path)));
                    });
                } else {
                    let stage = std::fs::read_dir(&scratch.0)
                        .unwrap()
                        .map(|e| e.unwrap().path())
                        .find(|p| p.extension().is_some_and(|ext| ext == "tmp"))
                        .unwrap();
                    change(&stage);
                }
                Ok(())
            })
            .unwrap_err();
            assert!(error.contains("permissions or ACL changed"), "{error}");
            let record = error.split_once("recovery record retained at ").unwrap().1;
            let data: serde_json::Value =
                serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap();
            let stage = data["staged"].as_str().unwrap();
            assert_eq!(std::fs::read(stage).unwrap(), b"export");
            assert_eq!(std::fs::read(&target).unwrap(), b"original");
            original.verify(&File::open(&target).unwrap()).unwrap();
            assert!(original.verify(&File::open(stage).unwrap()).is_err());
            #[cfg(target_os = "linux")]
            {
                use std::os::unix::fs::MetadataExt;
                assert_eq!(std::fs::metadata(stage).unwrap().mode(), selected.mode());
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn pinned_permissions_reject_owner_and_group_changes_when_permitted() {
        use std::os::unix::fs::{chown, MetadataExt};
        let scratch = Scratch::new();
        let path = scratch.path("stage");
        std::fs::write(&path, "unchanged").unwrap();
        let file = File::open(&path).unwrap();
        let metadata = file.metadata().unwrap();
        let staged = StagedExport::prepare(
            &path,
            &file,
            None,
            format!("{:x}", Sha256::digest(b"unchanged")),
        )
        .unwrap();
        let group = rustix::process::getgroups()
            .unwrap()
            .into_iter()
            .map(|g| g.as_raw())
            .find(|gid| *gid != metadata.gid());
        if let Some(gid) = group.or_else(|| (metadata.uid() == 0).then_some(metadata.gid() ^ 1)) {
            chown(&path, None, Some(gid)).unwrap();
            assert!(verify_staged_export(&path, &staged).is_err());
            chown(&path, None, Some(metadata.gid())).unwrap();
            verify_staged_export(&path, &staged).unwrap();
        }
        if metadata.uid() == 0 {
            chown(&path, Some(1), None).unwrap();
            assert!(verify_published_export(&path, &staged).is_err());
        }
    }
}
