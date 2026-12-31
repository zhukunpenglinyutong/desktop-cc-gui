//! Keep the app's private runtime out of the shared CLI search path. In
//! particular, the bundled Node and other tools must not shadow user tools.
use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};

fn desktop_root(local: &Path) -> PathBuf {
    local.join("OpenAI").join("Codex").join("bin")
}

fn in_desktop(path: &Path, root: &Path) -> bool {
    // Windows PATH entries can mix both separators and letter cases.
    #[cfg(windows)]
    let normalized = super::strip_verbatim(path.to_owned());
    #[cfg(windows)]
    let path = normalized.as_path();
    let mut parts = path.components();
    root.components().all(|expected| {
        parts
            .next()
            .is_some_and(|part| part.as_os_str().eq_ignore_ascii_case(expected.as_os_str()))
    })
}

#[cfg(windows)]
pub(super) fn is_bundled(path: &Path) -> bool {
    std::env::var_os("LOCALAPPDATA")
        .is_some_and(|local| in_desktop(path, &desktop_root(Path::new(&local))))
}

// Never follow a link out of the app's private runtime while discovering an
// executable. A junction isn't necessarily reported as a symlink on Windows.
fn regular_metadata(path: &Path) -> Option<Metadata> {
    let meta = fs::symlink_metadata(path).ok()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return None;
        }
    }
    (!meta.is_symlink()).then_some(meta)
}

/// These are content hashes, not ordered versions. Re-read this one directory
/// on every fallback, even when the ordinary search path cache is warm. The
/// executable's timestamp wins over hash order or changes to sibling files.
fn desktop_binary(root: &Path) -> Option<PathBuf> {
    // Check OpenAI / Codex / bin from the outside in, before reading entries.
    let components: Vec<_> = root.ancestors().take(3).collect();
    for dir in components.into_iter().rev() {
        if !regular_metadata(dir)?.is_dir() {
            return None;
        }
    }
    let versions = fs::read_dir(root).ok()?.flatten().filter_map(|entry| {
        let name = entry.file_name();
        let hash = name.to_str()?;
        if !(16..=64).contains(&hash.len()) || !hash.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let dir = entry.path();
        regular_metadata(&dir)?.is_dir().then_some(dir)
    });
    std::iter::once(root.to_owned())
        .chain(versions)
        .filter_map(|dir| {
            let path = dir.join("codex.exe");
            let meta = regular_metadata(&path)?;
            (meta.is_file() && meta.len() > 0)
                .then(|| (meta.modified().ok(), meta.created().ok(), path))
        })
        .max()
        .map(|(_, _, path)| path)
}

pub(super) fn find(
    local: Option<&Path>,
    dirs: impl IntoIterator<Item = PathBuf>,
) -> Option<PathBuf> {
    let root = local.filter(|dir| dir.is_absolute()).map(desktop_root);
    // A previous desktop version may itself be on PATH. Defer that entire
    // tree until all standalone candidates, including process PATH, miss.
    for dir in dirs {
        if !dir.is_absolute() || root.as_ref().is_some_and(|r| in_desktop(&dir, r)) {
            continue;
        }
        let bin = super::prefer_windows_executable_variant(dir.join("codex"));
        if bin.extension().is_some() && bin.is_file() {
            return Some(bin);
        }
    }
    desktop_binary(root.as_deref()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, File};
    use std::time::{Duration, UNIX_EPOCH};

    struct Install(PathBuf);

    impl Install {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("ccgui codex {}", uuid::Uuid::new_v4())))
        }

        fn bin(&self) -> PathBuf {
            self.0.join("OpenAI").join("Codex").join("bin")
        }

        fn write(&self, relative: &str, age: u64) -> PathBuf {
            let file = self.bin().join(relative);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, "fixture").unwrap();
            File::options()
                .write(true)
                .open(&file)
                .unwrap()
                .set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000 + age))
                .unwrap();
            file
        }
    }

    impl Drop for Install {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn desktop_path_comparison_respects_windows_case_and_directory_boundaries() {
        #[cfg(windows)]
        assert!(in_desktop(
            Path::new(r"\\?\C:\Local\OPENAI\Codex\bin\abc"),
            Path::new(r"C:\Local\OpenAI\Codex\bin")
        ));
        let root = desktop_root(Path::new("Local"));
        assert!(in_desktop(
            Path::new("local/OPENAI/Codex/bin/d4f3af0af09861c7/codex.exe"),
            &root
        ));
        assert!(!in_desktop(
            Path::new("Local/OpenAI/Codex/bin2/codex.exe"),
            &root
        ));
    }

    #[test]
    fn follows_updated_hash_without_caching_or_enumeration_order() {
        let app = Install::new();
        let find_now = || find(Some(&app.0), []);
        assert_eq!(find_now(), None);
        let old = app.write("d4f3af0af09861c7/codex.exe", 0);
        assert_eq!(find_now(), Some(old.clone()));
        let new = app.write("0123456789abcdef/codex.exe", 10);
        assert_eq!(find_now(), Some(new.clone()));
        fs::remove_file(new).unwrap();
        assert_eq!(find_now(), Some(old.clone()));
        fs::remove_file(old).unwrap();
        assert_eq!(find_now(), None);
    }

    #[test]
    fn standalone_shim_or_exe_wins_even_if_desktop_is_on_path_first() {
        let app = Install::new();
        let desktop = app.write("d4f3af0af09861c7/codex.exe", 10);
        let path = app.0.join("custom path");
        fs::create_dir_all(&path).unwrap();
        let dirs = [desktop.parent().unwrap().to_owned(), path.clone()];
        let find_now = || find(Some(&app.0), dirs.clone());
        for name in ["codex.cmd", "codex.exe"] {
            let binary = path.join(name);
            fs::write(&binary, "standalone").unwrap();
            assert_eq!(find_now(), Some(binary.clone()));
            fs::remove_file(&binary).unwrap();
        }
        assert_eq!(find_now(), Some(desktop));
    }

    #[test]
    fn only_flat_or_immediate_hash_executables_qualify() {
        let app = Install::new();
        app.write("random/codex.exe", 1);
        app.write("d4f3af0af09861c7/tmp/codex.exe", 1);
        app.write("d4f3af0af09861c7/codex.cmd", 1);
        fs::create_dir_all(app.bin().join("d4f3af0af09861c7/codex.exe")).unwrap();
        assert_eq!(find(Some(&app.0), []), None);
        let flat = app.write("codex.exe", 2);
        assert_eq!(find(Some(&app.0), []), Some(flat));
        assert_eq!(find(None, []), None);
    }

    #[test]
    fn installed_after_first_lookup_wins_without_making_desktop_a_shared_search_dir() {
        let app = Install::new();
        let desktop = app.write("d4f3af0af09861c7/codex.exe", 5);
        let extra =
            super::super::build_windows_extra_search_paths(None, None, Some(&app.0), None, None);
        assert!(!extra.iter().any(|dir| dir.starts_with(app.bin())));
        let find_now = || find(Some(&app.0), extra.clone());
        assert_eq!(find_now(), Some(desktop.clone()));
        let standalone = app.0.join("Programs/OpenAI/Codex/bin/codex.exe");
        fs::create_dir_all(standalone.parent().unwrap()).unwrap();
        fs::write(&standalone, "CLI").unwrap();
        assert_eq!(find_now(), Some(standalone.clone()));
        fs::remove_file(standalone).unwrap();
        let partial = app.write("abcdef1234567890/codex.exe", 20);
        fs::write(partial, "").unwrap();
        assert_eq!(find_now(), Some(desktop));
    }

    #[cfg(unix)]
    #[test]
    fn ignores_symlinked_versions_and_executables() {
        use std::os::unix::fs::symlink;
        let app = Install::new();
        let file = app.write("unrelated/codex.exe", 1);
        symlink(file.parent().unwrap(), app.bin().join("d4f3af0af09861c7")).unwrap();
        symlink(file, app.bin().join("codex.exe")).unwrap();
        assert_eq!(find(Some(&app.0), []), None);
    }
}
