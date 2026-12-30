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
    pub(crate) file: File,
    pub(crate) sha256: String,
    #[cfg(windows)]
    pub(crate) original_identity: Option<(u32, u32, u32)>,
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

fn staged_export_io_matches(path: &Path, staged: &StagedExport) -> std::io::Result<bool> {
    // Hash the pinned object. Check the name last so a replacement
    // during hashing (even one with identical bytes) also fails verification.
    #[cfg(windows)]
    let digest = {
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
        hash_file(&reader)?
    };
    #[cfg(not(windows))]
    let digest = hash_file(&staged.file)?;
    Ok(digest == staged.sha256 && same_export_file(path, &staged.file)?)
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
#[cfg(target_os = "linux")]
pub(crate) fn replace_existing_if_unchanged(
    temp: &Path,
    path: &Path,
    expected: &Metadata,
    expected_hash: &str,
    staged: &StagedExport,
) -> Result<(), ReplaceExistingError> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    verify_staged_export(temp, staged)
        .map_err(|error| replacement_error(std::io::Error::other(error), Some(temp)))?;
    let from = CString::new(temp.as_os_str().as_bytes())
        .map_err(|_| replacement_error(std::io::Error::other("NUL in staged path"), None))?;
    let to = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| replacement_error(std::io::Error::other("NUL in target path"), None))?;
    if unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    } != 0
    {
        return Err(replacement_error(std::io::Error::last_os_error(), None));
    }
    if let Err(error) = verify_published_export(path, staged) {
        return rollback_after_publication_failure(temp, path, error, &staged.sha256, || {
            if unsafe {
                libc::renameat2(
                    libc::AT_FDCWD,
                    from.as_ptr(),
                    libc::AT_FDCWD,
                    to.as_ptr(),
                    libc::RENAME_EXCHANGE,
                )
            } != 0
            {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    let matched = destination_matches(temp, expected, expected_hash);
    finish_swapped_replacement(temp, path, matched, Some(&staged.sha256), || {
        if unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                from.as_ptr(),
                libc::AT_FDCWD,
                to.as_ptr(),
                libc::RENAME_EXCHANGE,
            )
        } != 0
        {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    })
}

#[cfg(target_os = "macos")]
pub(crate) fn replace_existing_if_unchanged(
    temp: &Path,
    path: &Path,
    expected: &Metadata,
    expected_hash: &str,
    staged: &StagedExport,
) -> Result<(), ReplaceExistingError> {
    replace_existing_if_unchanged_macos(temp, path, expected, expected_hash, staged, None)
}

#[cfg(target_os = "macos")]
pub(crate) fn replace_existing_if_unchanged_macos(
    temp: &Path,
    path: &Path,
    expected: &Metadata,
    expected_hash: &str,
    staged: &StagedExport,
    expected_acl: Option<Option<&str>>,
) -> Result<(), ReplaceExistingError> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    verify_staged_export(temp, staged)
        .map_err(|error| replacement_error(std::io::Error::other(error), Some(temp)))?;
    let from = CString::new(temp.as_os_str().as_bytes())
        .map_err(|_| replacement_error(std::io::Error::other("NUL in staged path"), None))?;
    let to = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| replacement_error(std::io::Error::other("NUL in target path"), None))?;
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_SWAP) } != 0 {
        return Err(replacement_error(std::io::Error::last_os_error(), None));
    }
    if let Err(error) = verify_published_export(path, staged) {
        return rollback_after_publication_failure(temp, path, error, &staged.sha256, || {
            if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_SWAP) } != 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    let matched = destination_matches(temp, expected, expected_hash).and_then(|ok| {
        if !ok {
            return Ok(false);
        }
        if let Some(expected_acl) = expected_acl {
            let displaced_acl = macos_acl_snapshot_path(temp)?;
            return Ok(displaced_acl.as_deref() == expected_acl);
        }
        Ok(true)
    });
    finish_swapped_replacement(temp, path, matched, Some(&staged.sha256), || {
        if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_SWAP) } != 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    })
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
        check_export_backup_name(temp)?;
        if unsafe {
            ReplaceFileW(
                target_w.as_ptr(),
                backup_w.as_ptr(),
                staged_w.as_ptr(),
                1,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        } == 0
        {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    };
    if let Err(error) = verify_published_export(path, staged) {
        return rollback_after_publication_failure(temp, path, error, &staged.sha256, rollback);
    }
    let matched = destination_matches(&displaced, expected, expected_hash).and_then(|matches| {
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
    staged_content_matches(path, expected_hash)
}
