use super::*;

/// Compare the access policy on the open file, including ACLs which are not
/// represented by the mode (or the Windows read-only attribute).
#[derive(PartialEq, Eq)]
pub(super) struct ExportPermissions {
    #[cfg(unix)]
    owner: u32,
    #[cfg(unix)]
    group: u32,
    #[cfg(unix)]
    mode: u32,
    #[cfg(target_os = "linux")]
    acl: Option<Vec<u8>>,
    #[cfg(target_os = "macos")]
    acl: Option<String>,
    #[cfg(windows)]
    readonly: bool,
    #[cfg(windows)]
    descriptor: Vec<u8>,
}

impl ExportPermissions {
    pub(super) fn read(file: &File) -> std::io::Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        return Err(std::io::Error::other(
            "cannot verify export access controls",
        ));
        let metadata = file.metadata()?;
        Ok(Self {
            #[cfg(unix)]
            owner: metadata.uid(),
            #[cfg(unix)]
            group: metadata.gid(),
            #[cfg(unix)]
            mode: metadata.mode() & 0o7777,
            #[cfg(target_os = "linux")]
            acl: linux_access_acl(file).map_err(std::io::Error::other)?,
            #[cfg(target_os = "macos")]
            acl: macos_acl_snapshot_fd(file)?,
            #[cfg(windows)]
            readonly: metadata.permissions().readonly(),
            #[cfg(windows)]
            // OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION
            descriptor: windows_security_descriptor(file, 1 | 2 | 4)?,
        })
    }

    pub(super) fn verify(&self, file: &File) -> std::io::Result<()> {
        if *self != Self::read(file)? {
            return Err(std::io::Error::other(
                "export owner, group, permissions or ACL changed",
            ));
        }
        Ok(())
    }
}

#[cfg(windows)]
fn windows_security_descriptor(source: &File, information: u32) -> std::io::Result<Vec<u8>> {
    use std::os::windows::io::AsRawHandle;
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn GetKernelObjectSecurity(
            handle: *mut std::ffi::c_void,
            information: u32,
            descriptor: *mut std::ffi::c_void,
            length: u32,
            needed: *mut u32,
        ) -> i32;
    }
    let mut needed = 0;
    unsafe {
        GetKernelObjectSecurity(
            source.as_raw_handle(),
            information,
            std::ptr::null_mut(),
            0,
            &mut needed,
        );
    }
    if !(20..=128 * 1024).contains(&needed) {
        return Err(std::io::Error::other(format!(
            "read security descriptor size: {}",
            std::io::Error::last_os_error()
        )));
    }
    let mut descriptor = vec![0u8; needed as usize];
    if unsafe {
        GetKernelObjectSecurity(
            source.as_raw_handle(),
            information,
            descriptor.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    if needed < 20 || needed as usize > descriptor.len() {
        return Err(std::io::Error::other("invalid security descriptor length"));
    }
    descriptor.truncate(needed as usize);
    Ok(descriptor)
}

#[cfg(windows)]
pub(crate) fn preserve_backup_windows_dacl(source: &File, staged: &File) -> Result<(), String> {
    set_windows_dacl(source, staged, true)
}

#[cfg(windows)]
pub(super) fn set_windows_dacl(source: &File, staged: &File, protect: bool) -> Result<(), String> {
    use std::os::windows::io::AsRawHandle;
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn SetKernelObjectSecurity(
            handle: *mut std::ffi::c_void,
            information: u32,
            descriptor: *mut std::ffi::c_void,
        ) -> i32;
    }
    let mut descriptor =
        windows_security_descriptor(source, 4).map_err(|e| format!("read native DACL: {e}"))?;
    // The self-relative SECURITY_DESCRIPTOR header stores Control at offset 2.
    // Backups are protected. An overwrite must retain the original inheritance policy.
    const SE_DACL_AUTO_INHERIT_REQ: u16 = 0x0100;
    const SE_DACL_AUTO_INHERITED: u16 = 0x0400;
    const SE_DACL_PROTECTED: u16 = 0x1000;
    let control = u16::from_le_bytes([descriptor[2], descriptor[3]]);
    let protected = protect || control & SE_DACL_PROTECTED != 0;
    // SetKernelObjectSecurity drops AUTO_INHERITED unless the request bit
    // accompanies it. Preserve the bit on disk, including for protected ACLs.
    if !protect && control & SE_DACL_AUTO_INHERITED != 0 {
        descriptor[2..4].copy_from_slice(&(control | SE_DACL_AUTO_INHERIT_REQ).to_le_bytes());
    }
    let inheritance = if protected { 0x8000_0000 } else { 0x2000_0000 };
    if unsafe {
        SetKernelObjectSecurity(
            staged.as_raw_handle(),
            4 | inheritance,
            descriptor.as_mut_ptr().cast(),
        )
    } == 0
    {
        return Err(format!(
            "preserve native DACL: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn secure_private_file(staged: &File) -> Result<(), String> {
    secure_private_unix(staged, 0o600)
}

#[cfg(unix)]
pub(super) fn secure_private_unix(staged: &File, mode: u32) -> Result<(), String> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let metadata = staged
        .metadata()
        .map_err(|e| format!("inspect private backup owner: {e}"))?;
    if metadata.uid() != unsafe { libc::geteuid() } {
        return Err("private backup must belong to the editing user".into());
    }
    #[cfg(target_os = "linux")]
    {
        let name = b"system.posix_acl_access\0";
        if unsafe { libc::fremovexattr(staged.as_raw_fd(), name.as_ptr().cast()) } != 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ENODATA) {
                return Err(format!("remove inherited backup ACL: {error}"));
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        let acl = unsafe { acl_init(0) };
        if acl.is_null() {
            return Err(format!(
                "create private backup ACL: {}",
                std::io::Error::last_os_error()
            ));
        }
        let result = unsafe { acl_set_fd(staged.as_raw_fd(), acl) };
        let error = std::io::Error::last_os_error();
        unsafe {
            acl_free(acl);
        }
        if result != 0 {
            return Err(format!("remove inherited backup ACL: {error}"));
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    return Err("private native backups are unsupported on this platform".into());
    staged
        .set_permissions(std::fs::Permissions::from_mode(mode))
        .map_err(|e| format!("restrict private backup mode: {e}"))?;
    #[cfg(target_os = "linux")]
    if linux_access_acl(staged)?.is_some() {
        return Err("private backup still has an inherited ACL".into());
    }
    #[cfg(target_os = "macos")]
    check_private_macos_acl(staged)?;
    Ok(())
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn acl_init(count: libc::c_int) -> *mut libc::c_void;
    fn acl_set_fd(fd: libc::c_int, acl: *mut libc::c_void) -> libc::c_int;
    fn acl_get_fd(fd: libc::c_int) -> *mut libc::c_void;
    fn acl_get_entry(
        acl: *mut libc::c_void,
        entry_id: libc::c_int,
        entry: *mut *mut libc::c_void,
    ) -> libc::c_int;
    fn acl_to_text(acl: *mut libc::c_void, len_p: *mut isize) -> *mut libc::c_char;
    fn acl_free(acl: *mut libc::c_void) -> libc::c_int;
}

/// Snapshot a file's macOS extended ACL for export conflict detection.
/// Returns `Ok(None)` when the file has no extended ACL entries (`ENOENT` or
/// Darwin's empty ACL `-1/EINVAL`).
#[cfg(target_os = "macos")]
pub(crate) fn macos_acl_snapshot_fd(file: &File) -> std::io::Result<Option<String>> {
    use std::os::fd::AsRawFd;
    let acl = unsafe { acl_get_fd(file.as_raw_fd()) };
    if acl.is_null() {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENOENT) {
            return Ok(None);
        }
        return Err(error);
    }
    let mut entry = std::ptr::null_mut();
    let result = unsafe { acl_get_entry(acl, 0, &mut entry) };
    let entry_err = std::io::Error::last_os_error();
    if result == -1 && entry_err.raw_os_error() == Some(libc::EINVAL) {
        unsafe {
            acl_free(acl);
        }
        return Ok(None);
    }
    if result != 0 {
        unsafe {
            acl_free(acl);
        }
        return Err(entry_err);
    }
    let text = unsafe { acl_to_text(acl, std::ptr::null_mut()) };
    let text_err = std::io::Error::last_os_error();
    if text.is_null() {
        unsafe {
            acl_free(acl);
        }
        return Err(text_err);
    }
    let value = unsafe { std::ffi::CStr::from_ptr(text) }
        .to_string_lossy()
        .into_owned();
    unsafe {
        acl_free(text.cast::<libc::c_void>());
        acl_free(acl);
    }
    Ok(Some(value))
}

#[cfg(target_os = "macos")]
pub(crate) fn macos_acl_snapshot_path(path: &Path) -> std::io::Result<Option<String>> {
    let file = File::open(path)?;
    macos_acl_snapshot_fd(&file)
}

#[cfg(target_os = "macos")]
pub(super) fn check_private_macos_acl(staged: &File) -> Result<(), String> {
    use std::os::fd::AsRawFd;
    let acl = unsafe { acl_get_fd(staged.as_raw_fd()) };
    if acl.is_null() {
        let error = std::io::Error::last_os_error();
        // Darwin reports a file without an extended ACL (including one just set
        // to the empty ACL) as ENOENT: that is exactly the private state wanted.
        if error.raw_os_error() == Some(libc::ENOENT) {
            return Ok(());
        }
        return Err(format!("read private backup ACL: {error}"));
    }
    let mut entry = std::ptr::null_mut();
    let result = unsafe { acl_get_entry(acl, 0, &mut entry) };
    let error = std::io::Error::last_os_error();
    unsafe {
        acl_free(acl);
    }
    // Darwin returns -1/EINVAL at the end of an ACL, not POSIX's zero.
    if result == -1 && error.raw_os_error() == Some(libc::EINVAL) {
        Ok(())
    } else {
        Err("private backup ACL is not empty".into())
    }
}

#[cfg(windows)]
pub(crate) fn secure_private_file(staged: &File) -> Result<(), String> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Security::Authorization::{SetSecurityInfo, SE_FILE_OBJECT};
    use windows::Win32::Security::{
        AddAccessAllowedAce, GetTokenInformation, InitializeAcl, TokenUser, ACL, ACL_REVISION,
        DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, TOKEN_QUERY, TOKEN_USER,
    };
    use windows::Win32::Storage::FileSystem::FILE_ALL_ACCESS;
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
        .map_err(|e| format!("open editing user token: {e}"))?;
    let token = unsafe { OwnedHandle::from_raw_handle(token.0) };
    // Aligned stack buffers hold TOKEN_USER and one maximum-size Windows SID,
    // and an ACL containing just that SID. No transcript-sized allocation.
    let mut user = [0usize; 128 / std::mem::size_of::<usize>()];
    let mut needed = 0;
    unsafe {
        GetTokenInformation(
            HANDLE(token.as_raw_handle()),
            TokenUser,
            Some(user.as_mut_ptr().cast()),
            std::mem::size_of_val(&user) as u32,
            &mut needed,
        )
    }
    .map_err(|e| format!("read editing user SID: {e}"))?;
    let sid = unsafe { (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    let mut storage = [0u32; 32];
    let acl = storage.as_mut_ptr().cast::<ACL>();
    unsafe {
        InitializeAcl(acl, std::mem::size_of_val(&storage) as u32, ACL_REVISION)
            .and_then(|()| AddAccessAllowedAce(acl, ACL_REVISION, FILE_ALL_ACCESS.0, sid))
    }
    .map_err(|e| format!("create private backup DACL: {e}"))?;
    unsafe {
        SetSecurityInfo(
            HANDLE(staged.as_raw_handle()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(acl),
            None,
        )
    }
    .ok()
    .map_err(|e| format!("restrict private backup DACL: {e}"))
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn secure_private_file(_staged: &File) -> Result<(), String> {
    Err("private native backups are unsupported on this platform".into())
}

/// Preserve access-control semantics, not only mode bits (which can be an ACL
/// mask). Failure aborts before replacing the source instead of broadening access.
pub(crate) fn preserve_source_permissions(source: &File, staged: &File) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::MetadataExt;
        let original = source
            .metadata()
            .map_err(|e| format!("inspect native security metadata: {e}"))?;
        let target = staged
            .metadata()
            .map_err(|e| format!("inspect staged security metadata: {e}"))?;
        if target.uid() != original.uid() || target.gid() != original.gid() {
            if unsafe { libc::fchown(staged.as_raw_fd(), original.uid(), original.gid()) } != 0 {
                return Err(format!(
                    "preserve native ownership: {}",
                    std::io::Error::last_os_error()
                ));
            }
        }
        #[cfg(target_os = "linux")]
        {
            let acl = linux_access_acl(source)?;
            let name = b"system.posix_acl_access\0";
            let result = match &acl {
                Some(bytes) => unsafe {
                    libc::fsetxattr(
                        staged.as_raw_fd(),
                        name.as_ptr().cast(),
                        bytes.as_ptr().cast(),
                        bytes.len(),
                        0,
                    )
                },
                None => unsafe { libc::fremovexattr(staged.as_raw_fd(), name.as_ptr().cast()) },
            };
            if result != 0
                && !(acl.is_none()
                    && std::io::Error::last_os_error().raw_os_error() == Some(libc::ENODATA))
            {
                return Err(format!(
                    "preserve native access ACL: {}",
                    std::io::Error::last_os_error()
                ));
            }
            staged
                .set_permissions(original.permissions())
                .map_err(|e| format!("preserve native mode: {e}"))?;
            if linux_access_acl(staged)? != acl || linux_access_acl(source)? != acl {
                return Err("native access ACL changed or could not be preserved".into());
            }
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        {
            // fcopyfile SECURITY copies ownership/mode and the native extended
            // ACL, never the data. No chmod follows and clears its ACL mask.
            if unsafe {
                libc::fcopyfile(
                    source.as_raw_fd(),
                    staged.as_raw_fd(),
                    std::ptr::null_mut(),
                    libc::COPYFILE_SECURITY,
                )
            } != 0
            {
                return Err(format!(
                    "preserve native security metadata: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let source_acl = unsafe { acl_get_fd(source.as_raw_fd()) };
            if source_acl.is_null() {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() != Some(libc::ENOENT) {
                    return Err(format!("inspect source native ACL: {err}"));
                }
                let staged_acl = unsafe { acl_get_fd(staged.as_raw_fd()) };
                if staged_acl.is_null() {
                    let err = std::io::Error::last_os_error();
                    if err.raw_os_error() != Some(libc::ENOENT) {
                        return Err(format!("inspect staged native ACL: {err}"));
                    }
                } else {
                    unsafe {
                        acl_free(staged_acl);
                    }
                    let empty = unsafe { acl_init(0) };
                    if empty.is_null() {
                        return Err(format!(
                            "create empty native ACL: {}",
                            std::io::Error::last_os_error()
                        ));
                    }
                    let result = unsafe { acl_set_fd(staged.as_raw_fd(), empty) };
                    let error = std::io::Error::last_os_error();
                    unsafe {
                        acl_free(empty);
                    }
                    if result != 0 {
                        return Err(format!("remove inherited native ACL: {error}"));
                    }
                }
                check_private_macos_acl(staged)
                    .map_err(|e| format!("verify staged native ACL removal: {e}"))?;
            } else {
                unsafe {
                    acl_free(source_acl);
                }
            }
            return Ok(());
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        return Err("native ACL-preserving replacement is unsupported on this platform".into());
    }
    #[cfg(not(unix))]
    staged
        .set_permissions(
            source
                .metadata()
                .map_err(|e| format!("inspect native permissions: {e}"))?
                .permissions(),
        )
        .map_err(|e| format!("preserve native permissions: {e}"))
}

#[cfg(target_os = "linux")]
pub(super) fn linux_access_acl(source: &File) -> Result<Option<Vec<u8>>, String> {
    use std::os::fd::AsRawFd;
    let name = b"system.posix_acl_access\0";
    let size = unsafe {
        libc::fgetxattr(
            source.as_raw_fd(),
            name.as_ptr().cast(),
            std::ptr::null_mut(),
            0,
        )
    };
    if size < 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENODATA) {
            return Ok(None);
        }
        return Err(format!("read native access ACL: {error}"));
    }
    if size > 64 * 1024 {
        return Err("native access ACL exceeds safe metadata limit".into());
    }
    let mut bytes = vec![0; size as usize];
    let read = unsafe {
        libc::fgetxattr(
            source.as_raw_fd(),
            name.as_ptr().cast(),
            bytes.as_mut_ptr().cast(),
            bytes.len(),
        )
    };
    if read != size {
        return Err("native access ACL changed during snapshot".into());
    }
    Ok(Some(bytes))
}

#[cfg(not(windows))]
pub(crate) fn replace_existing(temp: &Path, path: &Path) -> std::io::Result<()> {
    std::fs::rename(temp, path)
}

#[cfg(windows)]
pub(crate) fn replace_existing(temp: &Path, path: &Path) -> std::io::Result<()> {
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
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "native source has no parent",
        )
    })?;
    let backup = parent.join(format!(".ccgui-original-{}.bak", uuid::Uuid::new_v4()));
    let backup_wide: Vec<u16> = backup.as_os_str().encode_wide().chain(Some(0)).collect();
    let replaced: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let replacement: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
    let succeeded = unsafe {
        ReplaceFileW(
            replaced.as_ptr(),
            replacement.as_ptr(),
            backup_wide.as_ptr(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if succeeded == 0 {
        return Err(recover_windows_replacement_failure(
            path,
            &backup,
            std::io::Error::last_os_error(),
        ));
    }
    // A retained original is safer than making a successful commit look failed
    // (which could cause the caller to retry a stale edit). Cleanup is best-effort.
    let _ = std::fs::remove_file(&backup);
    Ok(())
}

#[cfg(windows)]
pub(super) fn recover_windows_replacement_failure(
    path: &Path,
    backup: &Path,
    failure: std::io::Error,
) -> std::io::Error {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileW(existing: *const u16, destination: *const u16) -> i32;
    }
    let code = failure.raw_os_error();
    // 1177 leaves the original under the explicit backup name. Restore only
    // into an absent destination; MoveFileW never overwrites a new native file.
    // 1176 with a backup retains the original name. Other failures retain both
    // names per Win32, but still preserve any unexpected backup for recovery.
    let mut recovery = String::new();
    if std::fs::symlink_metadata(backup).is_ok() {
        match std::fs::symlink_metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let from: Vec<u16> = backup.as_os_str().encode_wide().chain(Some(0)).collect();
                let to: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
                if unsafe { MoveFileW(from.as_ptr(), to.as_ptr()) } != 0 {
                    recovery = "; original source restored".into();
                } else {
                    recovery = format!(
                        "; restoration failed: {}; original preserved at {}",
                        std::io::Error::last_os_error(),
                        backup.display()
                    );
                }
            }
            _ => {
                recovery = format!(
                    "; original preserved at {}; destination was not overwritten",
                    backup.display()
                )
            }
        }
    } else if code == Some(1177) {
        recovery = format!("; original backup could not be inspected at {}; reload/check the source before retrying", backup.display());
    }
    std::io::Error::new(
        failure.kind(),
        format!("Windows native replacement failed ({code:?}): {failure}{recovery}"),
    )
}

pub(super) fn secure_private_backup(staged: &File) -> Result<(), String> {
    secure_private_file(staged)
}
