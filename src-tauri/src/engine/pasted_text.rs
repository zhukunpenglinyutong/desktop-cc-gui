use crate::paths::is_link_or_reparse_point;
#[cfg(unix)]
use rustix::fs::{self as at, AtFlags, Dir, FileType, Mode, OFlags};
use std::ffi::{OsStr, OsString};
#[cfg(windows)]
use std::fs::OpenOptions;
use std::fs::{self, File, Metadata};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const DIRECTORY: &str = "pasted-texts";
const MAX_BYTES: usize = 2 * 1024 * 1024;
const MAX_FILES: usize = 128;
const MAX_AGE: Duration = Duration::from_secs(14 * 24 * 60 * 60);

fn check_directory(path: &Path, metadata: &Metadata) -> io::Result<()> {
    if !metadata.is_dir() || is_link_or_reparse_point(metadata) {
        return Err(io::Error::other(format!(
            "not a plain directory: {}",
            path.display()
        )));
    }
    Ok(())
}

// Windows permits replacing a directory with a junction. Keep both directories
// open without sharing writes or deletes until their path-based operations finish.
#[cfg(windows)]
fn pin_directory(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ,
    };
    let directory = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    check_directory(path, &directory.metadata()?)?;
    Ok(directory)
}

fn owned_file(name: &OsStr) -> bool {
    name.to_str()
        .and_then(|name| name.strip_prefix("paste-"))
        .and_then(|name| name.strip_suffix(".txt"))
        .and_then(|id| uuid::Uuid::parse_str(id).ok())
        .is_some()
}

/// Anchor every operation to the private directory. Unix can address names
/// relative to an open directory, while Windows pins the verified paths.
struct PasteDirectory {
    path: PathBuf,
    #[cfg(unix)]
    anchor: std::os::fd::OwnedFd,
    #[cfg(windows)]
    _home: File,
    #[cfg(windows)]
    _directory: File,
}

impl PasteDirectory {
    fn open(home: &Path) -> io::Result<Self> {
        check_directory(home, &fs::symlink_metadata(home)?)?;
        let home = home.canonicalize()?;
        let path = home.join(DIRECTORY);

        #[cfg(unix)]
        let anchor = {
            let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let home = at::open(&home, flags, Mode::empty())?;
            match at::mkdirat(&home, DIRECTORY, Mode::RWXU) {
                Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                Err(error) => return Err(error.into()),
            }
            at::openat(&home, DIRECTORY, flags, Mode::empty())?
        };

        #[cfg(windows)]
        let (_home, _directory) = {
            let parent = pin_directory(&home)?;
            match fs::create_dir(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            (parent, pin_directory(&path)?)
        };

        let directory = Self {
            path,
            #[cfg(unix)]
            anchor,
            #[cfg(windows)]
            _home,
            #[cfg(windows)]
            _directory,
        };
        directory.verify_path()?;
        Ok(directory)
    }

    fn verify_path(&self) -> io::Result<()> {
        if self.path.canonicalize()? != self.path {
            return Err(io::Error::other(
                "pasted-texts resolves outside its expected path",
            ));
        }
        #[cfg(unix)]
        {
            let current = at::statat(at::CWD, &self.path, AtFlags::SYMLINK_NOFOLLOW)?;
            let anchored = at::fstat(&self.anchor)?;
            if (current.st_dev, current.st_ino) != (anchored.st_dev, anchored.st_ino) {
                return Err(io::Error::other("pasted-texts changed during the write"));
            }
        }
        Ok(())
    }

    fn open_file(&self, name: &OsStr, exclusive: bool) -> io::Result<File> {
        #[cfg(unix)]
        {
            let mut flags = OFlags::RDWR
                | OFlags::CREATE
                | OFlags::NOFOLLOW
                | OFlags::CLOEXEC
                | OFlags::NONBLOCK;
            if exclusive {
                flags |= OFlags::EXCL;
            }
            Ok(at::openat(&self.anchor, name, flags, Mode::RUSR | Mode::WUSR)?.into())
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(!exclusive)
                .create_new(exclusive)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
                .open(self.path.join(name))
        }
    }

    fn remove_file(&self, name: &OsStr) -> io::Result<()> {
        #[cfg(unix)]
        {
            Ok(at::unlinkat(&self.anchor, name, AtFlags::empty())?)
        }
        #[cfg(windows)]
        {
            fs::remove_file(self.path.join(name))
        }
    }

    fn owned_files(&self) -> io::Result<Vec<(SystemTime, OsString)>> {
        let mut files = Vec::new();
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            for entry in Dir::read_from(&self.anchor)? {
                let entry = entry?;
                let name = OsStr::from_bytes(entry.file_name().to_bytes());
                if !owned_file(name) {
                    continue;
                }
                let stat = at::statat(&self.anchor, name, AtFlags::SYMLINK_NOFOLLOW)?;
                if FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile {
                    let modified = SystemTime::UNIX_EPOCH
                        + Duration::new(stat.st_mtime.max(0) as u64, stat.st_mtime_nsec as u32);
                    files.push((modified, name.to_owned()));
                }
            }
        }
        #[cfg(windows)]
        for entry in fs::read_dir(&self.path)? {
            let entry = entry?;
            let name = entry.file_name();
            if !owned_file(&name) {
                continue;
            }
            let metadata = fs::symlink_metadata(entry.path())?;
            if metadata.is_file() && !is_link_or_reparse_point(&metadata) {
                files.push((metadata.modified()?, name));
            }
        }
        Ok(files)
    }

    fn prune(&self, now: SystemTime) -> io::Result<()> {
        let mut retained = Vec::new();
        for (modified, name) in self.owned_files()? {
            if now.duration_since(modified).is_ok_and(|age| age > MAX_AGE) {
                self.remove_file(&name)?;
            } else {
                retained.push((modified, name));
            }
        }
        // Make room before writing so a cleanup failure cannot increase the cap.
        let excess = retained.len().saturating_sub(MAX_FILES - 1);
        if excess != 0 {
            retained.sort_unstable();
            for (_, name) in retained.into_iter().take(excess) {
                self.remove_file(&name)?;
            }
        }
        Ok(())
    }
}

fn store_text(home: &Path, text: &str, now: SystemTime) -> io::Result<PathBuf> {
    if text.is_empty() || text.len() > MAX_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "pasted text must be between 1 byte and 2 MiB",
        ));
    }
    let directory = PasteDirectory::open(home)?;
    let lock = directory.open_file(OsStr::new(".retention.lock"), false)?;
    let metadata = lock.metadata()?;
    if !metadata.is_file() || is_link_or_reparse_point(&metadata) {
        return Err(io::Error::other(
            "pasted-texts retention lock is not a regular file",
        ));
    }
    // Serialize pruning with the write even across two app processes.
    fs2::FileExt::lock_exclusive(&lock)?;
    directory.prune(now)?;

    let name = format!("paste-{}.txt", uuid::Uuid::new_v4());
    let name = OsStr::new(&name);
    let mut file = directory.open_file(name, true)?;
    let written = file.write_all(text.as_bytes());
    drop(file);
    if let Err(error) = written.and_then(|()| directory.verify_path()) {
        let _ = directory.remove_file(name);
        return Err(error);
    }
    Ok(directory.path.join(name))
}

#[tauri::command]
pub async fn save_pasted_text(text: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let path = store_text(&crate::paths::app_home(), &text, SystemTime::now())
            .map_err(|error| format!("save pasted text: {error}"))?;
        path.into_os_string()
            .into_string()
            .map_err(|_| "pasted text path is not UTF-8".to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("ccgui-pasted-text-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn old_file(dir: &Path, modified: SystemTime) -> PathBuf {
        let path = dir.join(format!("paste-{}.txt", uuid::Uuid::new_v4()));
        let file = File::create(&path).unwrap();
        file.set_modified(modified).unwrap();
        path
    }

    #[test]
    fn stores_exact_utf8_with_distinct_names() {
        let home = Scratch::new();
        let text = "你好 😀 한국어\r\n\tsecond line\n";
        let first = store_text(&home.0, text, SystemTime::now()).unwrap();
        let second = store_text(&home.0, text, SystemTime::now()).unwrap();
        assert_eq!(
            first.parent(),
            Some(home.0.canonicalize().unwrap().join(DIRECTORY).as_path())
        );
        assert!(owned_file(first.file_name().unwrap()));
        assert_ne!(first, second);
        assert_eq!(fs::read(&first).unwrap(), text.as_bytes());
    }

    #[test]
    fn validates_byte_size_before_touching_storage() {
        let home = Scratch::new();
        let now = SystemTime::now();
        let large = "🙂".repeat(MAX_BYTES / 4);
        for invalid in ["", &format!("{large}x")] {
            assert_eq!(
                store_text(&home.0, invalid, now).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
        assert!(!home.0.join(DIRECTORY).exists());
        let exact = store_text(&home.0, &large, now).unwrap();
        assert_eq!(fs::metadata(exact).unwrap().len(), MAX_BYTES as u64);
    }

    #[test]
    fn prunes_expired_and_oldest_files_and_leaves_unrelated_entries() {
        let home = Scratch::new();
        let dir = home.0.join(DIRECTORY);
        fs::create_dir(&dir).unwrap();
        let now = SystemTime::now();
        let expired = old_file(&dir, now - MAX_AGE - Duration::from_secs(10));
        let oldest = old_file(&dir, now - Duration::from_secs(120));
        let kept: Vec<_> = (0..MAX_FILES - 1)
            .map(|_| old_file(&dir, now - Duration::from_secs(10)))
            .collect();
        let unrelated = dir.join("keep.txt");
        fs::write(&unrelated, "leave this alone").unwrap();

        let latest = store_text(&home.0, "new", now).unwrap();
        assert!(!expired.exists());
        assert!(!oldest.exists());
        assert!(kept.iter().all(|path| path.is_file()));
        assert!(latest.is_file());
        assert_eq!(fs::read_to_string(unrelated).unwrap(), "leave this alone");
        assert_eq!(
            PasteDirectory::open(&home.0)
                .unwrap()
                .owned_files()
                .unwrap()
                .len(),
            MAX_FILES
        );
    }

    #[test]
    fn refuses_a_regular_file_in_place_of_the_directory() {
        let home = Scratch::new();
        let dir = home.0.join(DIRECTORY);
        fs::write(&dir, "keep").unwrap();
        assert!(store_text(&home.0, "new", SystemTime::now()).is_err());
        assert_eq!(fs::read_to_string(dir).unwrap(), "keep");
    }

    #[test]
    fn refuses_linked_directory_inside_or_outside_home() {
        let home = Scratch::new();
        let outside = Scratch::new();
        let inside = home.0.join("target");
        fs::create_dir(&inside).unwrap();
        let link = home.0.join(DIRECTORY);
        for target in [&inside, &outside.0] {
            assert!(crate::plugins::test_support::create_dir_link(&link, target));
            assert!(store_text(&home.0, "new", SystemTime::now()).is_err());
            assert_eq!(fs::read_dir(target).unwrap().count(), 0);
            #[cfg(windows)]
            fs::remove_dir(&link).unwrap();
            #[cfg(unix)]
            fs::remove_file(&link).unwrap();
        }
    }

    #[test]
    fn concurrent_writes_stay_inside_the_retention_cap() {
        let home = Scratch::new();
        let dir = home.0.join(DIRECTORY);
        fs::create_dir(&dir).unwrap();
        for _ in 0..MAX_FILES {
            old_file(&dir, SystemTime::now() - Duration::from_secs(30));
        }
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| store_text(&home.0, "parallel", SystemTime::now()).unwrap())
                })
                .collect();
            for handle in handles {
                assert!(handle.join().unwrap().is_file());
            }
        });
        assert_eq!(
            PasteDirectory::open(&home.0)
                .unwrap()
                .owned_files()
                .unwrap()
                .len(),
            MAX_FILES
        );
    }
}
