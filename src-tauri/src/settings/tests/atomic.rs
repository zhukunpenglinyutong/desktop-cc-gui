use super::atomic_write;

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

/// Rewriting another CLI's credential file (auth.json, ~/.claude.json)
/// must never widen it, and a file an older build already widened to
/// 0644 is narrowed back to owner-only on the next write.
#[cfg(unix)]
#[test]
fn atomic_write_keeps_files_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let dir = write_scratch();
    for (name, before) in [
        ("auth.json", 0o600),
        ("widened.json", 0o644),
        ("group.json", 0o640),
    ] {
        let path = dir.join(name);
        std::fs::write(&path, "{}").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(before)).unwrap();
        atomic_write(&path, r#"{"token":"x"}"#).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), r#"{"token":"x"}"#);
        assert_eq!(mode_of(&path), 0o600, "{name}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[test]
fn atomic_write_creates_new_files_owner_only() {
    let dir = write_scratch();
    let path = dir.join("config.json");
    atomic_write(&path, "{}").unwrap();
    assert_eq!(mode_of(&path), 0o600);
    let _ = std::fs::remove_dir_all(dir);
}

/// Dotfile managers (stow, chezmoi) keep configs as symlinks: write
/// through to the target instead of replacing the link with a file.
#[cfg(unix)]
#[test]
fn atomic_write_writes_through_a_symlink() {
    let dir = write_scratch();
    let real = dir.join("real.json");
    let link = dir.join("link.json");
    std::fs::write(&real, "old").unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    atomic_write(&link, "new").unwrap();
    assert!(std::fs::symlink_metadata(&link)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(std::fs::read_to_string(&real).unwrap(), "new");
    let _ = std::fs::remove_dir_all(dir);
}

/// The staging file must not collide with a real sibling: the old fixed
/// `<stem>.tmp` name clobbered e.g. `auth.tmp` and raced concurrent writers.
#[test]
fn atomic_write_leaves_siblings_and_no_staging_file() {
    let dir = write_scratch();
    let path = dir.join("auth.json");
    let sibling = dir.join("auth.tmp");
    std::fs::write(&sibling, "keep").unwrap();
    atomic_write(&path, "{}").unwrap();
    assert_eq!(std::fs::read_to_string(&sibling).unwrap(), "keep");
    let mut names: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, vec!["auth.json".to_string(), "auth.tmp".to_string()]);
    let _ = std::fs::remove_dir_all(dir);
}
