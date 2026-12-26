//! Codex keeps append handles open. Renaming a staged rollout over the real
//! file would strand new turns on the old inode. Instead publish a durable
//! undo log before overwriting *any* byte, then sync the same file before
//! retiring the log. Recovery never truncates a concurrently appended tail.
//!
//! The log contains only the changed ranges, in bounded chunks. Recording
//! both images lets recovery refuse to roll back unrelated external edits.
//! The destination always comes from the caller, never from journal contents.

use super::*;
use parking_lot::{RwLock, RwLockReadGuard};
use std::io::{self, Error, Result as IoResult};

pub(super) const RECOVERY_FAILED: &str = "CCGUI_CODEX_HISTORY_RECOVERY_FAILED";

// Bounded even for many threads. Unrelated sessions can scan in parallel.
static LOCKS: [RwLock<()>; 64] = [const { RwLock::new(()) }; 64];

fn key(path: &Path) -> sha2::digest::Output<Sha256> {
    let mut hash = Sha256::new();
    // Native archiving moves the rollout, retaining its filename and identity.
    if let Some(home) = codex_home_for_rollout(path) {
        hash.update(home.as_os_str().as_encoded_bytes());
    }
    hash.update([0]);
    hash.update(path.file_name().unwrap_or_default().as_encoded_bytes());
    hash.finalize()
}

pub(super) fn pending_path(path: &Path) -> PathBuf {
    // Keep recovery data outside the transcript tree. No workspace sidecar
    // can instruct the app to write data into a file it happens to parse.
    #[cfg(not(test))]
    let root = crate::paths::app_home();
    // Unit tests use independent scratch trees while other tests steer HOME.
    #[cfg(test)]
    let root = codex_home_for_rollout(path).unwrap_or_else(|| path.parent().unwrap().to_owned());
    let name = format!("{:x}", key(path));
    root.join(format!("codex-image-{name}.pending"))
}

// Only enumerate native rollouts after a crash left a published journal.
// Staging files were never committed and cannot be needed for rollback.
pub(super) fn recover_home(home: &Path, thread: Option<&str>) -> Result<(), String> {
    #[cfg(not(test))]
    let root = crate::paths::app_home();
    #[cfg(test)]
    let root = home;
    let mut pending = HashSet::new();
    for entry in std::fs::read_dir(root).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        let Some((id, ext)) = name
            .to_str()
            .and_then(|s| s.strip_prefix("codex-image-"))
            .and_then(|s| s.split_once('.'))
        else {
            continue;
        };
        if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        match ext {
            "pending" => {
                pending.insert(entry.path());
            }
            "staging" if thread.is_none() => {
                if let Err(e) = std::fs::remove_file(entry.path()) {
                    eprintln!("[codex-image-budget] discard unpublished log: {e}");
                }
            }
            _ => {}
        }
    }
    if pending.is_empty() {
        return Ok(());
    }
    crate::engine::codex_usage::visit_rollouts(home, true, |path, owner, _| {
        if thread.is_none_or(|id| id == owner) && pending.contains(&pending_path(&path)) {
            drop(read_guard(&path)?);
        }
        Ok(())
    })
}

fn lock(path: &Path) -> &'static RwLock<()> {
    &LOCKS[key(path)[0] as usize % LOCKS.len()]
}

#[cfg(unix)]
fn identity(file: &File) -> IoResult<[u64; 2]> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata()?;
    Ok([m.dev() as u64, m.ino()])
}

#[cfg(windows)]
fn identity(file: &File) -> IoResult<[u64; 2]> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: file owns the open handle for this call and info is writable.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(Error::other)?;
    let id = ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64;
    if id == 0 {
        return Err(Error::other("no stable rollout identity"));
    }
    Ok([info.dwVolumeSerialNumber as u64, id])
}

fn sync_parent(path: &Path) -> IoResult<()> {
    #[cfg(unix)]
    File::open(path.parent().unwrap())?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub(super) struct Patch<'a> {
    source: &'a mut File,
    log: File,
    hash: Sha256,
}

impl Patch<'_> {
    fn record(&mut self, bytes: &[u8]) -> IoResult<()> {
        self.hash.update(bytes);
        self.log.write_all(bytes)
    }

    pub(super) fn replace_checked(
        &mut self,
        offset: u64,
        original: &[u8],
        replacement: &[u8],
    ) -> Result<(), String> {
        if original.len() != replacement.len() {
            return Err("Codex line length changed".into());
        }
        self.stage(offset, original.len() as u64, replacement, Some(original))
            .map_err(|e| e.to_string())
    }

    pub(super) fn replace(&mut self, offset: u64, len: u64, new: impl Read) -> IoResult<()> {
        self.stage(offset, len, new, None)
    }

    fn stage(
        &mut self,
        offset: u64,
        len: u64,
        mut new: impl Read,
        expected: Option<&[u8]>,
    ) -> IoResult<()> {
        self.source.seek(SeekFrom::Start(offset))?;
        let mut old = vec![0; STREAM_CHUNK_BYTES];
        let mut replacement = vec![0; STREAM_CHUNK_BYTES];
        let mut pos = offset;
        let end = offset
            .checked_add(len)
            .ok_or_else(|| Error::other("invalid patch range"))?;
        while pos < end {
            let n = (end - pos).min(STREAM_CHUNK_BYTES as u64) as usize;
            self.source.read_exact(&mut old[..n])?;
            if let Some(bytes) = expected {
                let start = (pos - offset) as usize;
                if old[..n] != bytes[start..start + n] {
                    return Err(Error::other(
                        "Codex rollout changed while preparing image rewrite",
                    ));
                }
            }
            new.read_exact(&mut replacement[..n])?;
            if old[..n] != replacement[..n] {
                self.record(&pos.to_le_bytes())?;
                self.record(&(n as u64).to_le_bytes())?;
                self.record(&old[..n])?;
                self.record(&replacement[..n])?;
            }
            pos += n as u64;
        }
        Ok(())
    }
}

fn read_u64(file: &mut File) -> IoResult<u64> {
    let mut bytes = [0; 8];
    file.read_exact(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}

// Validate the entire log and every target range before the first write.
// An interrupted apply OR rollback can leave a mixture of before/after bytes.
fn apply(source: &mut File, pending: &Path, rollback: bool) -> IoResult<()> {
    if !pending.symlink_metadata()?.is_file() {
        return Err(Error::other("invalid image journal"));
    }
    let mut log = File::open(pending)?;
    let end = log
        .metadata()?
        .len()
        .checked_sub(32)
        .ok_or_else(|| Error::other("short image journal"))?;
    let mut hash = Sha256::new();
    io::copy(&mut (&mut log).take(end), &mut hash)?;
    let mut expected = [0; 32];
    log.read_exact(&mut expected)?;
    if <[u8; 32]>::from(hash.finalize()) != expected {
        return Err(Error::other("damaged image journal"));
    }
    log.rewind()?;
    if [read_u64(&mut log)?, read_u64(&mut log)?] != identity(source)? {
        return Err(Error::other("rollout was replaced"));
    }
    let mut old = vec![0; STREAM_CHUNK_BYTES];
    let mut new = vec![0; STREAM_CHUNK_BYTES];
    let mut current = vec![0; STREAM_CHUNK_BYTES];
    for write in [false, true] {
        log.seek(SeekFrom::Start(16))?;
        let mut previous_end = 0;
        while log.stream_position()? < end {
            let offset = read_u64(&mut log)?;
            let len = read_u64(&mut log)?;
            if offset < previous_end || len == 0 || len > STREAM_CHUNK_BYTES as u64 {
                return Err(Error::other("invalid image patch"));
            }
            previous_end = offset
                .checked_add(len)
                .ok_or_else(|| Error::other("invalid offset"))?;
            let n = len as usize;
            log.read_exact(&mut old[..n])?;
            log.read_exact(&mut new[..n])?;
            source.seek(SeekFrom::Start(offset))?;
            source.read_exact(&mut current[..n])?;
            if current[..n] != old[..n]
                && (!rollback || (0..n).any(|i| current[i] != old[i] && current[i] != new[i]))
            {
                return Err(Error::other("rollout changed outside the image rewrite"));
            }
            if write {
                source.seek(SeekFrom::Start(offset))?;
                let bytes = if rollback { &old[..n] } else { &new[..n] };
                #[cfg(test)]
                if !rollback {
                    tests::inject_fault(source, bytes)?;
                }
                source.write_all(bytes)?;
            }
        }
        if log.stream_position()? != end {
            return Err(Error::other("truncated image patch"));
        }
    }
    source.sync_data()?;
    drop(log);
    std::fs::remove_file(pending)?;
    sync_parent(pending)
}

fn recover_locked(path: &Path, pending: &Path) -> IoResult<()> {
    if !pending.try_exists()? {
        return Ok(());
    }
    validate_rewrite_target(path).map_err(Error::other)?;
    let mut source = OpenOptions::new().read(true).write(true).open(path)?;
    apply(&mut source, pending, true)
}

fn unsafe_history(error: io::Error) -> String {
    eprintln!("[codex-image-budget] cannot recover interrupted write: {error}");
    RECOVERY_FAILED.into()
}

/// Keep the guard for the actual read, not just the check for a pending log.
pub(crate) fn read_guard(path: &Path) -> Result<RwLockReadGuard<'static, ()>, String> {
    let pending = pending_path(path);
    let guard = lock(path).read();
    if !pending.try_exists().map_err(unsafe_history)? {
        return Ok(guard);
    }
    drop(guard);
    let exclusive = lock(path).write();
    recover_locked(path, &pending).map_err(unsafe_history)?;
    Ok(parking_lot::RwLockWriteGuard::downgrade(exclusive))
}

pub(super) fn rewrite(
    path: &Path,
    build: impl FnOnce(&mut Patch<'_>) -> Result<(), String>,
) -> Result<(), String> {
    let _exclusive = lock(path).write();
    let pending = pending_path(path);
    recover_locked(path, &pending).map_err(unsafe_history)?;
    let temp = pending.with_extension("staging");
    // A crash before publication never touches the source.
    if temp.try_exists().map_err(|e| e.to_string())? {
        std::fs::remove_file(&temp).map_err(|e| e.to_string())?;
    }
    validate_rewrite_target(path)?;
    let mut source = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| e.to_string())?;
    let log = crate::history::edit::create_private_backup_file(&temp)?;
    let staged = (|| {
        let id = identity(&source).map_err(|e| e.to_string())?;
        let mut patch = Patch {
            source: &mut source,
            log,
            hash: Sha256::new(),
        };
        for part in id {
            patch
                .record(&part.to_le_bytes())
                .map_err(|e| e.to_string())?;
        }
        build(&mut patch)?;
        patch
            .log
            .write_all(&patch.hash.finalize())
            .map_err(|e| e.to_string())?;
        patch.log.sync_all().map_err(|e| e.to_string())?;
        drop(patch.log);
        std::fs::rename(&temp, &pending).map_err(|e| e.to_string())
    })();
    if let Err(error) = staged {
        let _ = std::fs::remove_file(temp);
        return Err(format!("stage image rewrite: {error}"));
    }
    if let Err(error) = sync_parent(&pending).and_then(|_| apply(&mut source, &pending, false)) {
        recover_locked(path, &pending).map_err(unsafe_history)?;
        return Err(format!("commit image rewrite: {error}"));
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn exit_during_next_write() {
    tests::EXIT.set(true);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    thread_local! {
        pub(super) static EXIT: Cell<bool> = const { Cell::new(false) };
        static FAULT: Cell<Option<bool>> = const { Cell::new(None) };
    }

    pub(super) fn inject_fault(file: &mut File, bytes: &[u8]) -> IoResult<()> {
        if EXIT.take() {
            file.write_all(&bytes[..bytes.len() / 2])?;
            std::process::exit(77);
        }
        if let Some(crash) = FAULT.take() {
            file.write_all(&bytes[..bytes.len() / 2])?;
            if crash {
                panic!("simulate abrupt termination");
            }
            return Err(Error::other("injected short write"));
        }
        Ok(())
    }

    #[test]
    fn short_write_rolls_back_before_returning() {
        let dir = super::super::tests::scratch("short-write");
        let source = dir.join("rollout.jsonl");
        let original = b"{\"text\":\"prior\"}\n";
        std::fs::write(&source, original).unwrap();
        FAULT.set(Some(false));
        let err = rewrite(&source, |patch| {
            patch.replace_checked(0, original, b"{\"text\":\"later\"}\n")
        })
        .unwrap_err();
        assert!(err.contains("injected short write"));
        assert_eq!(std::fs::read(&source).unwrap(), original);
        assert!(!pending_path(&source).exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn interrupted_rewrite_does_not_undo_unrelated_changes_or_trust_corrupt_log() {
        let dir = super::super::tests::scratch("external-change");
        let source = dir.join("rollout.jsonl");
        let original = b"abcdef";
        std::fs::write(&source, original).unwrap();
        FAULT.set(Some(true));
        let result = std::panic::catch_unwind(|| {
            rewrite(&source, |patch| {
                patch.replace_checked(0, original, b"123456")
            })
            .unwrap();
        });
        assert!(result.is_err());
        let log = pending_path(&source);
        assert_eq!(std::fs::read(&source).unwrap(), b"123def");
        std::fs::write(&source, b"123XYZ").unwrap();
        assert_eq!(read_guard(&source).unwrap_err(), RECOVERY_FAILED);
        assert_eq!(std::fs::read(&source).unwrap(), b"123XYZ");
        assert!(log.exists());
        std::fs::write(&source, b"123def").unwrap();
        let saved = std::fs::read(&log).unwrap();
        std::fs::write(&log, &saved[..saved.len() - 1]).unwrap();
        assert_eq!(read_guard(&source).unwrap_err(), RECOVERY_FAILED);
        assert_eq!(std::fs::read(&source).unwrap(), b"123def");
        std::fs::write(&log, saved).unwrap();
        std::fs::rename(&source, dir.join("prior")).unwrap();
        std::fs::write(&source, b"123def").unwrap();
        assert_eq!(read_guard(&source).unwrap_err(), RECOVERY_FAILED);
        assert_eq!(std::fs::read(&source).unwrap(), b"123def");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
