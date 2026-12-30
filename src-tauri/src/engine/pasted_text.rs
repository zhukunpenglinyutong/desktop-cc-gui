use crate::paths::is_link_or_reparse_point;
#[cfg(unix)]
use rustix::fs::{self as at, AtFlags, Dir, FileType, Mode, OFlags};
use serde::Deserialize;
use std::collections::HashMap;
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

#[derive(Deserialize)]
pub struct PastedText {
    inserted: String,
    original: String,
}

pub type PastedTexts = HashMap<String, PastedText>;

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
                // Match history::edit's staging access so secure_private_file
                // can apply a protected owner-only DACL before writing bytes.
                .access_mode(0x8000_0000 | 0x4000_0000 | 0x0002_0000 | 0x0004_0000)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
                .open(self.path.join(name))
        }
    }

    fn open_existing(&self, name: &OsStr, writable: bool) -> io::Result<File> {
        #[cfg(unix)]
        let file: File = {
            let access = if writable {
                OFlags::RDWR
            } else {
                OFlags::RDONLY
            };
            let flags = access | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
            at::openat(&self.anchor, name, flags, Mode::empty())?.into()
        };
        #[cfg(windows)]
        let file = {
            use std::os::windows::fs::OpenOptionsExt;
            use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
            OpenOptions::new()
                .read(true)
                .write(writable)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
                .open(self.path.join(name))?
        };
        let metadata = file.metadata()?;
        if !metadata.is_file() || is_link_or_reparse_point(&metadata) {
            return Err(io::Error::other("pasted text is not a regular file"));
        }
        Ok(file)
    }

    fn lock_retention(&self) -> io::Result<File> {
        let name = OsStr::new(".retention.lock");
        // Keep one permanent inode. Normal opens must not request creation;
        // only the missing-file branch races to create it exclusively.
        let lock = match self.open_existing(name, true) {
            Ok(lock) => lock,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                match self.open_file(name, true) {
                    Ok(lock) => lock,
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => self.open_existing(name, true)?,
                    Err(error) => return Err(error),
                }
            }
            Err(error) => return Err(error),
        };
        let metadata = lock.metadata()?;
        if !metadata.is_file() || is_link_or_reparse_point(&metadata) {
            return Err(io::Error::other(
                "pasted-texts retention lock is not a regular file",
            ));
        }
        fs2::FileExt::lock_exclusive(&lock)?;
        Ok(lock)
    }

    fn write_new(&self, name: &OsStr, text: &str) -> io::Result<File> {
        let mut file = self.open_file(name, true)?;
        if let Err(error) = crate::history::edit::secure_private_file(&file)
            .map_err(io::Error::other)
            .and_then(|()| file.write_all(text.as_bytes()))
            .and_then(|()| self.verify_path())
        {
            drop(file);
            let _ = self.remove_file(name);
            return Err(error);
        }
        Ok(file)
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

    fn remove_unleased(&self, name: &OsStr) -> io::Result<bool> {
        let file = match self.open_existing(name, true) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
            Err(error) => return Err(error),
        };
        match fs2::FileExt::try_lock_exclusive(&file) {
            Ok(()) => self.remove_file(name).map(|()| true),
            Err(error) if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    fn prune(&self, now: SystemTime) -> io::Result<()> {
        let mut retained = Vec::new();
        for (modified, name) in self.owned_files()? {
            if now.duration_since(modified).is_ok_and(|age| age > MAX_AGE)
                && self.remove_unleased(&name)?
            {
                continue;
            }
            retained.push((modified, name));
        }
        // Make room before writing so a cleanup failure cannot increase the cap.
        let mut excess = retained.len().saturating_sub(MAX_FILES - 1);
        if excess != 0 {
            retained.sort_unstable();
            for (_, name) in retained {
                if self.remove_unleased(&name)? {
                    excess -= 1;
                    if excess == 0 {
                        break;
                    }
                }
            }
        }
        if excess != 0 {
            return Err(io::Error::other("pasted text files are in use"));
        }
        Ok(())
    }

    fn lease_for_send(&self, mention: &str, original: &str, now: SystemTime) -> io::Result<File> {
        let path = mention.strip_prefix('@').unwrap_or_default();
        let path = Path::new(
            path.strip_prefix('"')
                .and_then(|p| p.strip_suffix('"'))
                .unwrap_or(path),
        );
        let name = path
            .file_name()
            .filter(|name| owned_file(name))
            .ok_or_else(|| io::Error::other("invalid pasted text name"))?;
        if path != dunce::simplified(&self.path.join(name)) {
            return Err(io::Error::other("invalid pasted text path"));
        }
        validate_text(original)?;
        let mut file = match self.open_existing(name, false) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.prune(now)?;
                self.write_new(name, original)?
            }
            Err(error) => return Err(error),
        };
        self.verify_path()?;
        fs2::FileExt::try_lock_shared(&file)?;
        {
            use std::io::{Read, Seek, SeekFrom};
            file.seek(SeekFrom::Start(0))?;
            let mut actual = Vec::with_capacity(original.len().min(MAX_BYTES));
            std::io::Read::by_ref(&mut file)
                .take(MAX_BYTES as u64 + 1)
                .read_to_end(&mut actual)?;
            if actual != original.as_bytes() {
                return Err(io::Error::other("pasted text file content changed"));
            }
        }
        Ok(file)
    }
}

fn validate_text(text: &str) -> io::Result<()> {
    if text.is_empty() || text.len() > MAX_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "pasted text must be between 1 byte and 2 MiB",
        ));
    }
    Ok(())
}

fn store_text(home: &Path, text: &str, now: SystemTime) -> io::Result<PathBuf> {
    validate_text(text)?;
    let directory = PasteDirectory::open(home)?;
    // Serialize pruning with the write even across two app processes.
    let _lock = directory.lock_retention()?;
    directory.prune(now)?;

    let name = format!("paste-{}.txt", uuid::Uuid::new_v4());
    let name = OsStr::new(&name);
    directory.write_new(name, text)?;
    Ok(directory.path.join(name))
}

/// Match the composer's chip boundary. A user may have edited an unquoted
/// filename into a different reference such as @.../paste-id.txt.bak.
fn mention_offsets<'a>(prompt: &'a str, mention: &'a str) -> impl Iterator<Item = usize> + 'a {
    prompt.match_indices(mention).filter_map(move |(index, _)| {
        let tail = &prompt[index + mention.len()..];
        (mention.starts_with('@')
            && (mention.ends_with('"')
                || tail.starts_with('@')
                || tail.chars().next().is_none_or(char::is_whitespace)))
        .then_some(index)
    })
}

/// Locate every occurrence in the original prompt, including a final mention
/// whose padding was trimmed. Never interpret recovered clipboard bytes as
/// references to another paste (or expand them again in HashMap order).
fn inline_pasted_texts(prompt: String, pastes: &[(&str, &PastedText)]) -> String {
    let mut edits = Vec::new();
    for &(mention, paste) in pastes {
        for index in mention_offsets(&prompt, mention) {
            let end = index + mention.len();
            let padding = paste.inserted.trim() == mention;
            let left = padding && paste.inserted.starts_with(' ') && prompt[..index].ends_with(' ');
            let right = padding && paste.inserted.ends_with(' ') && prompt[end..].starts_with(' ');
            edits.push((index, end, left, right, paste));
        }
    }
    if edits.is_empty() {
        return prompt;
    }
    edits.sort_unstable_by_key(|&(start, end, ..)| (start, std::cmp::Reverse(end)));
    let mut out = String::new();
    let mut offset = 0;
    for (start, end, left, right, paste) in edits {
        if start < offset {
            continue;
        }
        let before = start - usize::from(left && start > offset);
        out.push_str(&prompt[offset..before]);
        out.push_str(&crate::history::normalize_text_line_endings(&paste.original));
        offset = end + usize::from(right);
    }
    out.push_str(&prompt[offset..]);
    out
}

/// A draft (including a queued one) owns the original text, so pruning while
/// it waits cannot lose data. A sending turn holds shared file locks for the
/// engine's lifetime; pruning skips those files, including in another app process.
pub(super) fn prepare_prompt(
    home: &Path,
    prompt: String,
    pastes: &PastedTexts,
    can_read_files: bool,
    now: SystemTime,
) -> (String, Vec<File>) {
    if pastes.is_empty() {
        return (prompt, Vec::new());
    }
    let directory = can_read_files.then(|| PasteDirectory::open(home).ok()).flatten();
    let locked = directory.as_ref().and_then(|dir| dir.lock_retention().ok().map(|lock| (dir, lock)));
    let mut leases = Vec::new();
    let mut inline = Vec::new();
    for (mention, paste) in pastes {
        if mention_offsets(&prompt, mention).next().is_none() {
            continue;
        }
        // A denied, changed or pruned attachment falls back to the original
        // clipboard text rather than pointing an engine at an unusable file.
        if let Some((dir, _)) = &locked {
            if let Ok(file) = dir.lease_for_send(mention, &paste.original, now) {
                leases.push(file);
                continue;
            }
        }
        inline.push((mention.as_str(), paste));
    }
    (inline_pasted_texts(prompt, &inline), leases)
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
    fn sending_a_draft_restores_its_bytes_after_another_tab_fills_retention() {
        let home = Scratch::new();
        let now = SystemTime::now();
        let original = "A 标签的原文 😀\r\n\tsecond line\n".repeat(500);
        let a = store_text(&home.0, &original, now).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&a)
            .unwrap()
            .set_modified(now - Duration::from_secs(60))
            .unwrap();
        let mention = format!("@\"{}\"", dunce::simplified(&a).display());
        let prompt = format!("Read {mention}");
        let pastes = PastedTexts::from([(
            mention.clone(),
            PastedText {
                inserted: mention,
                original: original.clone(),
            },
        )]);
        for i in 0..=MAX_FILES {
            store_text(&home.0, &format!("B 标签 {i}"), now).unwrap();
        }
        assert!(!a.exists());

        let (sent, in_use) = prepare_prompt(&home.0, prompt.clone(), &pastes, true, now);
        assert_eq!(sent, prompt);
        assert_eq!(in_use.len(), 1);
        assert_eq!(fs::read(&a).unwrap(), original.as_bytes());

        let later = now + MAX_AGE + Duration::from_secs(10);
        store_text(&home.0, "B while A's engine is reading", later).unwrap();
        assert_eq!(fs::read(&a).unwrap(), original.as_bytes());
        drop(in_use);
        store_text(&home.0, "B after A's turn", later).unwrap();
        assert!(!a.exists());
    }

    #[test]
    fn cross_engine_paste_files_match_native_permissions_and_release_after_send() {
        for (id, expected) in [
            ("claude", Some("bypass")), ("codex", Some("bypass")),
            ("pi", Some("auto")), ("omp", Some("auto")),
            ("opencode", None), ("kimi", None), ("minimax", None),
            ("qoder", None), ("grok", None), ("codebuddy", None),
            ("dsh", None), ("agy", None),
        ] {
            let engine = super::super::engine_by_id(id).unwrap();
            assert_eq!(engine.pasted_text_file_permissions(), expected.as_slice(), "{id}");
            let home = Scratch::new();
            let root = home.0.join("资料 @home");
            fs::create_dir(&root).unwrap();
            let now = SystemTime::now();
            let original = "long 😀\r\n".repeat(600);
            let path = store_text(&root, &original, now).unwrap();
            let portable = dunce::simplified(&path).to_str().unwrap().replace('\\', "/");
            let mention = format!("@\"{portable}\"");
            let prompt = format!("start {mention} end");
            let paste = PastedText { inserted: format!(" {mention} "), original: original.clone() };
            let pastes = PastedTexts::from([(mention, paste)]);
            let inline = format!("start{}end", original.replace("\r\n", "\n"));
            for mode in engine.supported_permissions() {
                let files = engine.pasted_text_file_permissions().contains(mode);
                let (sent, leases) = prepare_prompt(&root, prompt.clone(), &pastes, files, now);
                if Some(*mode) == expected {
                    assert_eq!(sent, prompt, "{id}");
                    assert_eq!(leases.len(), 1, "{id}");
                    assert_eq!(fs::read(&path).unwrap(), original.as_bytes());
                } else {
                    assert_eq!(sent, inline, "{id}");
                    assert!(leases.is_empty(), "{id}");
                }
            }
            // An old draft may now point to unrelated contents. Never send
            // those bytes or overwrite the changed file while recovering.
            fs::write(&path, "changed").unwrap();
            let (sent, leases) = prepare_prompt(&root, prompt, &pastes, expected.is_some(), now);
            assert_eq!(sent, inline, "{id}");
            assert!(leases.is_empty());
            assert_eq!(fs::read(&path).unwrap(), b"changed");
            store_text(&root, "next", now + MAX_AGE + Duration::from_secs(60)).unwrap();
            assert!(!path.exists(), "{id}");
        }
    }

    #[test]
    fn a_local_agy_turn_in_default_mode_inlines_a_previously_saved_draft() {
        let home = Scratch::new();
        let engine = super::super::engine_by_id("agy").unwrap();
        let permissions = engine.pasted_text_file_permissions();
        let can_read_files = permissions.contains(&engine.resolve_permission(None));
        assert!(!can_read_files);
        let mention = "@saved.txt";
        let pasted = PastedTexts::from([(
            mention.to_string(),
            PastedText {
                inserted: format!(" {mention} "),
                original: "示例 😀\r\n".to_string(),
            },
        )]);
        let (sent, leases) = prepare_prompt(
            &home.0,
            format!("before {mention} after"),
            &pasted,
            can_read_files,
            SystemTime::now(),
        );
        assert_eq!(sent, "before示例 😀\nafter");
        assert!(leases.is_empty());
        assert!(!home.0.join(DIRECTORY).exists());
    }

    #[test]
    fn pasted_text_respects_edited_path_boundaries() {
        let mention = "@/folder/paste-a.txt";
        let paste = PastedText { inserted: mention.into(), original: "body".into() };
        let prompt = format!("{mention}.bak {mention}/child {mention}\n{mention}");
        assert_eq!(
            inline_pasted_texts(prompt, &[(mention, &paste)]),
            format!("{mention}.bak {mention}/child body\nbody")
        );
    }

    #[test]
    fn pasted_text_inlining_is_literal_nonrecursive_and_handles_repeated_mentions() {
        let pastes = PastedTexts::from([
            ("@/a".into(), PastedText { inserted: "@/a ".into(), original: "@/b\r\n".into() }),
            ("@/b".into(), PastedText { inserted: "@/b ".into(), original: "@/a\r".into() }),
        ]);
        let (sent, _) = prepare_prompt(Path::new("."), "@/a +@/b +@/a".into(),
            &pastes, false, SystemTime::now());
        assert_eq!(sent, "@/b\n+@/a\n+@/b\n");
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
        let barrier = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        store_text(&home.0, "parallel", SystemTime::now()).unwrap()
                    })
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

    #[test]
    fn modified_pasted_file_inlines_original_and_preserves_external_bytes() {
        let home = Scratch::new();
        let now = SystemTime::now();
        let original = "x".repeat(4001);
        let modified = "y".repeat(4001);
        let path = store_text(&home.0, &original, now).unwrap();
        fs::write(&path, &modified).unwrap();

        let mention = format!("@\"{}\"", dunce::simplified(&path).display());
        let prompt = format!("Check {mention} end");
        let pastes = PastedTexts::from([(
            mention.clone(),
            PastedText {
                inserted: mention.clone(),
                original: original.clone(),
            },
        )]);

        let (prepared, leases) = prepare_prompt(&home.0, prompt, &pastes, true, now);
        assert!(leases.is_empty(), "modified file must not be leased for send");
        assert!(prepared.contains(&original), "prepared prompt must send original text");
        assert!(!prepared.contains(&mention), "prepared prompt must not reference modified path");
        assert!(!prepared.contains(&modified), "prepared prompt must not send overwritten bytes");
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            modified,
            "external modification on disk must be preserved untouched"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn pasted_text_files_clear_inherited_macos_acl_on_create_and_recovery() {
        use std::os::unix::fs::PermissionsExt;
        let home = Scratch::new();
        let dir = home.0.join(DIRECTORY);
        fs::create_dir(&dir).unwrap();
        let status = std::process::Command::new("chmod")
            .args(["+a", "everyone allow read,file_inherit,directory_inherit"])
            .arg(&dir)
            .status()
            .expect("chmod +a");
        assert!(status.success(), "chmod +a must apply inherited ACL to test dir");

        let now = SystemTime::now();
        let original = "sensitive pasted payload".repeat(20);
        let created = store_text(&home.0, &original, now).unwrap();
        let check_private = |file_path: &Path| {
            assert_eq!(
                fs::metadata(file_path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            let output = std::process::Command::new("ls")
                .args(["-le"])
                .arg(file_path)
                .output()
                .expect("ls -le");
            assert!(output.status.success());
            let listing = String::from_utf8_lossy(&output.stdout);
            assert!(
                !listing.contains("inherited") && !listing.contains("everyone allow"),
                "pasted-text file must not inherit ACL: {listing}"
            );
        };
        check_private(&created);

        // Recovery path (missing file recreated inside prepare_prompt).
        fs::remove_file(&created).unwrap();
        let mention = format!("@\"{}\"", dunce::simplified(&created).display());
        let pastes = PastedTexts::from([(
            mention.clone(),
            PastedText {
                inserted: mention.clone(),
                original: original.clone(),
            },
        )]);
        let (prepared, leases) = prepare_prompt(&home.0, format!("Use {mention}"), &pastes, true, now);
        assert_eq!(leases.len(), 1);
        assert!(prepared.contains(&mention));
        assert_eq!(fs::read_to_string(&created).unwrap(), original);
        check_private(&created);
    }
}
