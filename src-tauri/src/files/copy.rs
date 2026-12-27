use super::{canonicalize_lenient, FileOpResult, PasteClipboardResult};
use std::path::{Path, PathBuf};

/// Finder-style copy naming: `name copy`, `name copy 2`, …; files keep
/// their extension (`name copy.txt`).
fn copy_destination_name(source: &Path, is_dir: bool, counter: u32) -> Result<String, String> {
    let name = source
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("invalid source name {}", source.display()))?;
    let stem = source.file_stem().and_then(|s| s.to_str()).unwrap_or(name);
    let extension = source.extension().and_then(|e| e.to_str());
    let suffix = if counter == 0 {
        " copy".to_string()
    } else {
        format!(" copy {counter}")
    };
    Ok(match (is_dir, extension) {
        (false, Some(ext)) => format!("{stem}{suffix}.{ext}"),
        _ => format!("{stem}{suffix}"),
    })
}

fn copy_dir_recursive_with(
    src: &Path,
    dst: &Path,
    copy_file: &mut impl FnMut(&Path, &Path) -> Result<u64, String>,
) -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|e| format!("mkdir {}: {e}", dst.display()))?;
    let entries = std::fs::read_dir(src).map_err(|e| format!("read {}: {e}", src.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("read entry in {}: {e}", src.display()))?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let file_type = std::fs::symlink_metadata(&src_path)
            .map_err(|e| format!("stat {}: {e}", src_path.display()))?
            .file_type();
        if file_type.is_symlink() {
            return Err(format!("cannot copy symlink {}", src_path.display()));
        }
        if src_path.is_dir() {
            copy_dir_recursive_with(&src_path, &dst_path, copy_file)?;
        } else {
            copy_file(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

/// Copy `source` into `target_dir`, picking a collision-free destination
/// (`prefer_original_name` keeps the plain name when it is free — paste;
/// duplicates always take the " copy" suffix). Returns the destination.
fn copy_item_into_dir_with(
    source: &Path,
    is_dir: bool,
    target_dir: &Path,
    prefer_original_name: bool,
    copy_file: &mut impl FnMut(&Path, &Path) -> Result<u64, String>,
) -> Result<PathBuf, String> {
    if is_dir && target_dir.starts_with(source) {
        return Err("cannot paste a folder into itself or its descendant".to_string());
    }
    let source_name = source
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("invalid source name {}", source.display()))?;
    let mut destination = target_dir.join(source_name);
    if !prefer_original_name || destination.exists() {
        destination = (0..=999u32)
            .map(|counter| copy_destination_name(source, is_dir, counter))
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .map(|name| target_dir.join(name))
            .find(|candidate| !candidate.exists())
            .ok_or_else(|| "too many copies exist".to_string())?;
    }
    // A unique staged name isolates concurrent copies; only this operation's
    // temporary item is ever cleaned up. It does not embed the source name:
    // a long name plus the suffix would exceed the 255-unit name limit and
    // fail a copy whose real destination fits.
    let temporary = target_dir.join(format!(".ccgui-copying-{}", uuid::Uuid::new_v4()));
    if is_dir {
        std::fs::create_dir(&temporary)
            .map_err(|error| format!("mkdir {}: {error}", temporary.display()))?;
    }
    let copy_result = if is_dir {
        copy_dir_recursive_with(source, &temporary, copy_file)
    } else {
        copy_file(source, &temporary).map(|_| ())
    };
    if let Err(error) = copy_result {
        return Err(remove_partial_copy(&temporary, is_dir, error));
    }
    if let Err(error) = publish_copy(&temporary, &destination) {
        let error = format!("rename {}: {error}", destination.display());
        return Err(remove_partial_copy(&temporary, is_dir, error));
    }
    Ok(destination)
}

/// Publish a complete staged item without replacing a destination that
/// appeared while it was being copied. All staging paths are siblings of the
/// destination, so the rename stays on one filesystem.
fn publish_copy(from: &Path, to: &Path) -> std::io::Result<()> {
    publish_copy_with(from, to, rename_exclusive)
}

/// Some filesystems have no exclusive rename: exFAT on macOS answers
/// `RENAME_EXCL` with ENOTSUP, and network or FUSE mounts on Linux may reject
/// `RENAME_NOREPLACE` with EINVAL. Duplicate and paste must keep working
/// there, so the fallback checks the destination and then renames; a
/// destination created in that narrow window can still be replaced, which is
/// the best such a filesystem offers.
fn publish_copy_with(
    from: &Path,
    to: &Path,
    exclusive: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    match exclusive(from, to) {
        Err(error) if exclusive_rename_unsupported(&error) => {
            if std::fs::symlink_metadata(to).is_ok() {
                return Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists));
            }
            std::fs::rename(from, to)
        }
        result => result,
    }
}

#[cfg(unix)]
fn exclusive_rename_unsupported(error: &std::io::Error) -> bool {
    error.raw_os_error().is_some_and(|code| {
        [libc::ENOTSUP, libc::EOPNOTSUPP, libc::EINVAL, libc::ENOSYS].contains(&code)
    })
}

/// `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING` works on every Windows
/// filesystem, so there is nothing to fall back from.
#[cfg(windows)]
fn exclusive_rename_unsupported(_error: &std::io::Error) -> bool {
    false
}

/// `std`'s legacy limit for Windows paths: directory paths are capped at 248
/// UTF-16 units (260 for files) unless the `\\?\` prefix lifts the limit.
#[cfg(windows)]
const WINDOWS_LEGACY_MAX_PATH: usize = 248;

#[cfg(windows)]
pub(super) fn rename_exclusive(from: &Path, to: &Path) -> std::io::Result<()> {
    use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVE_FILE_FLAGS};

    let from = wide_path(from)?;
    let to = wide_path(to)?;
    // Without MOVEFILE_REPLACE_EXISTING, MoveFileExW refuses to replace an
    // existing file; existing directories are rejected either way.
    unsafe {
        MoveFileExW(
            windows::core::PCWSTR(from.as_ptr()),
            windows::core::PCWSTR(to.as_ptr()),
            MOVE_FILE_FLAGS(0),
        )
    }
    .map_err(win32_io_error)
}

/// `MoveFileExW` gets the raw path, so it has neither the `\\?\` prefix nor
/// the normalization `std::fs` applies before every call: a path near
/// `MAX_PATH` fails with `ERROR_PATH_NOT_FOUND` even though each `std::fs`
/// step of the same copy succeeded. Paths past the legacy limit are therefore
/// made absolute by `GetFullPathNameW` — the verbatim prefix turns off `\..`
/// expansion, so the absolute form must come from the API — and get the
/// prefix; shorter absolute paths are passed through untouched.
#[cfg(windows)]
fn wide_path(path: &Path) -> std::io::Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;

    const SEP: u16 = b'\\' as u16;
    const ALT_SEP: u16 = b'/' as u16;
    const COLON: u16 = b':' as u16;
    const DOT: u16 = b'.' as u16;
    const QUERY: u16 = b'?' as u16;
    const VERBATIM: [u16; 4] = [SEP, SEP, QUERY, SEP];
    const NT: [u16; 4] = [SEP, QUERY, QUERY, SEP];
    const UNC: [u16; 8] = [
        SEP,
        SEP,
        QUERY,
        SEP,
        b'U' as u16,
        b'N' as u16,
        b'C' as u16,
        SEP,
    ];

    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.starts_with(&VERBATIM) || wide.starts_with(&NT) {
        return Ok(nul_terminated(wide));
    }
    let short_and_absolute = matches!(
        wide.as_slice(),
        [drive, COLON, SEP | ALT_SEP, ..] if *drive != SEP && *drive != ALT_SEP
    ) || matches!(wide.as_slice(), [SEP | ALT_SEP, SEP | ALT_SEP, ..]);
    if short_and_absolute && wide.len() < WINDOWS_LEGACY_MAX_PATH {
        return Ok(nul_terminated(wide));
    }

    let mut absolute = full_path(&wide)?;
    let prefix: &[u16] = match absolute.as_slice() {
        // C:\... => \\?\C:\...
        [_, COLON, SEP, ..] => &VERBATIM,
        // \\.\... => \\?\...
        [SEP, SEP, DOT, SEP, ..] => {
            absolute.drain(..4);
            &VERBATIM
        }
        // Already verbatim.
        [SEP, SEP, QUERY, SEP, ..] | [SEP, QUERY, QUERY, SEP, ..] => &[],
        // \\server\share => \\?\UNC\server\share
        [SEP, SEP, ..] => {
            absolute.drain(..2);
            &UNC
        }
        _ => &[],
    };
    let mut wide = Vec::with_capacity(prefix.len() + absolute.len() + 1);
    wide.extend_from_slice(prefix);
    wide.extend_from_slice(&absolute);
    wide.push(0);
    Ok(wide)
}

#[cfg(windows)]
fn nul_terminated(mut wide: Vec<u16>) -> Vec<u16> {
    wide.push(0);
    wide
}

/// Absolute, Windows-normalized form of `wide` (`/` becomes `\`, `.` and `..`
/// collapse). `GetFullPathNameW` reports the needed buffer size when the one
/// handed in is too small; a successful call returns the length without NUL.
#[cfg(windows)]
fn full_path(wide: &[u16]) -> std::io::Result<Vec<u16>> {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::GetFullPathNameW;

    let input = nul_terminated(wide.to_vec());
    let mut buffer = vec![0u16; wide.len().max(WINDOWS_LEGACY_MAX_PATH)];
    loop {
        let len = unsafe { GetFullPathNameW(PCWSTR(input.as_ptr()), Some(&mut buffer[..]), None) }
            as usize;
        if len == 0 {
            return Err(std::io::Error::last_os_error());
        }
        if len < buffer.len() {
            buffer.truncate(len);
            return Ok(buffer);
        }
        buffer = vec![0u16; len];
    }
}

/// `MoveFileExW` reports Win32 failures as `HRESULT_FROM_WIN32`; unwrap them so
/// callers see the OS error code, kind and text `std::fs` would have produced.
#[cfg(windows)]
fn win32_io_error(error: windows::core::Error) -> std::io::Error {
    let code = error.code().0 as u32;
    match code & 0xFFFF_0000 {
        0x8007_0000 => std::io::Error::from_raw_os_error((code & 0xFFFF) as i32),
        _ => std::io::Error::other(error.to_string()),
    }
}

#[cfg(target_os = "macos")]
pub(super) fn rename_exclusive(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let from = CString::new(from.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::other("copy path contains a NUL byte"))?;
    let to = CString::new(to.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::other("copy path contains a NUL byte"))?;
    // SAFETY: both NUL-terminated paths are alive for the call; RENAME_EXCL
    // asks the host filesystem to reject an existing destination atomically.
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(super) fn rename_exclusive(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let from = CString::new(from.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::other("copy path contains a NUL byte"))?;
    let to = CString::new(to.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::other("copy path contains a NUL byte"))?;
    // SAFETY: AT_FDCWD resolves both relative paths against this process's
    // unchanged working directory. Absolute staging paths are used in practice.
    if unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    } == 0
    {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn remove_partial_copy(path: &Path, is_dir: bool, error: String) -> String {
    let cleanup = if is_dir {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    match cleanup {
        Ok(()) => error,
        // A copy may fail before creating its temporary file. There is no
        // partial item to report in that case.
        Err(cleanup_error) if cleanup_error.kind() == std::io::ErrorKind::NotFound => error,
        Err(cleanup_error) => format!(
            "{error}; partial copy remains at {}: {cleanup_error}",
            path.display()
        ),
    }
}

pub(super) fn copy_item_into_dir(
    source: &Path,
    is_dir: bool,
    target_dir: &Path,
    prefer_original_name: bool,
) -> Result<PathBuf, String> {
    copy_item_into_dir_with(
        source,
        is_dir,
        target_dir,
        prefer_original_name,
        // std::fs::copy is what duplicate/paste used before staging: it keeps
        // mode bits, and on macOS clones on APFS (instant, no extra space)
        // keeping timestamps and extended attributes. The staged name is
        // unique, so the only file it can overwrite is the AppleDouble
        // `._name` sidecar macOS itself just wrote on a FAT / exFAT volume.
        &mut |source, destination| {
            std::fs::copy(source, destination)
                .map_err(|e| format!("copy {}: {e}", source.display()))
        },
    )
}

/// Copy host-clipboard file references into `target_dir`.
///
/// The source paths are read from the OS clipboard **inside the host** and
/// never travel through IPC: a renderer-supplied "paste from anywhere" would
/// be an arbitrary-filesystem read once the copy lands inside a workspace
/// (where `read_file` is allowed). The destination is still confined to the
/// registered roots.
pub(super) fn copy_clipboard_items_into(
    sources: &[String],
    target_dir: &Path,
) -> PasteClipboardResult {
    let mut created = Vec::new();
    let mut failed = Vec::new();
    for raw in sources {
        let original = Path::new(raw);
        let original_meta = match std::fs::symlink_metadata(original) {
            Ok(meta) => meta,
            Err(e) => {
                failed.push(format!("stat {}: {e}", original.display()));
                continue;
            }
        };
        if original_meta.file_type().is_symlink() {
            failed.push(format!("cannot copy symlink {}", original.display()));
            continue;
        }
        let source = match canonicalize_lenient(original) {
            Ok(source) => source,
            Err(e) => {
                failed.push(e);
                continue;
            }
        };
        let is_dir = match std::fs::metadata(&source) {
            Ok(meta) => meta.is_dir(),
            Err(e) => {
                failed.push(format!("stat {}: {e}", source.display()));
                continue;
            }
        };
        match copy_item_into_dir(&source, is_dir, target_dir, true) {
            Ok(destination) => created.push(FileOpResult {
                path: destination.to_string_lossy().into_owned(),
                is_dir,
            }),
            Err(e) => failed.push(e),
        }
    }
    PasteClipboardResult { created, failed }
}

#[cfg(test)]
mod tests;
