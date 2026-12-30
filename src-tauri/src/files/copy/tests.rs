use super::super::tests::Scratch;
use super::*;

#[test]
fn clipboard_paste_copies_what_it_can_and_names_the_rest() {
    let source = Scratch::new();
    let destination = Scratch::new();
    let notes = source.0.join("notes.md");
    std::fs::write(&notes, b"hi").unwrap();
    std::fs::create_dir_all(source.0.join("assets")).unwrap();
    std::fs::write(source.0.join("assets").join("a.txt"), b"a").unwrap();
    let sources = vec![
        notes.to_string_lossy().to_string(),
        source.0.join("gone.md").to_string_lossy().to_string(),
        source.0.join("assets").to_string_lossy().to_string(),
    ];

    let result = copy_clipboard_items_into(&sources, &destination.0);
    assert_eq!(result.created.len(), 2);
    assert_eq!(result.failed.len(), 1);
    assert!(result.failed[0].contains("gone.md"));
    assert_eq!(
        std::fs::read(destination.0.join("notes.md")).unwrap(),
        b"hi"
    );
    assert!(destination.0.join("assets").join("a.txt").is_file());

    // Pasting the same item twice keeps the first copy intact.
    let again = copy_clipboard_items_into(&sources[..1], &destination.0);
    assert_eq!(again.created.len(), 1);
    assert!(again.created[0].path.ends_with("notes copy.md"));
    assert_eq!(
        std::fs::read(destination.0.join("notes.md")).unwrap(),
        b"hi"
    );
}

/// Regression: duplicate/paste must preserve permission bits — an
/// executable script's copy has to stay executable (io::copy alone only
/// moves bytes).
#[cfg(unix)]
#[test]
fn copy_preserves_executable_bit() {
    use std::os::unix::fs::PermissionsExt;

    let source = Scratch::new();
    let destination = Scratch::new();
    let script = source.0.join("deploy.sh");
    std::fs::write(&script, b"#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o750)).unwrap();

    let copied = copy_item_into_dir(&script, false, &destination.0, true).unwrap();
    let mode = std::fs::metadata(&copied).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o750);
}

#[test]
fn failed_directory_copy_leaves_no_destination_and_retry_keeps_its_name() {
    let source = Scratch::new();
    let destination = Scratch::new();
    let directory = source.0.join("assets");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("a.txt"), b"a").unwrap();
    std::fs::write(directory.join("b.txt"), b"b").unwrap();

    let mut copies = 0;
    let copied = copy_item_into_dir_with(
        &directory,
        true,
        &destination.0,
        true,
        &mut |source, destination| {
            copies += 1;
            if copies == 2 {
                Err("injected copy failure after a completed file".to_string())
            } else {
                std::fs::copy(source, destination).map_err(|error| error.to_string())
            }
        },
    );
    assert_eq!(copies, 2, "the failure must happen after a real file copy");
    assert!(copied.unwrap_err().contains("injected copy failure"));
    assert!(!destination.0.join("assets").exists());
    assert_eq!(std::fs::read_dir(&destination.0).unwrap().count(), 0);

    let retry = copy_item_into_dir(&directory, true, &destination.0, true).unwrap();
    assert_eq!(retry, destination.0.join("assets"));
    assert_eq!(std::fs::read(retry.join("a.txt")).unwrap(), b"a");
    assert_eq!(std::fs::read(retry.join("b.txt")).unwrap(), b"b");
}

#[test]
fn a_file_created_during_copy_is_never_replaced() {
    let source = Scratch::new();
    let destination = Scratch::new();
    let file = source.0.join("notes.md");
    std::fs::write(&file, b"new copy").unwrap();
    let mut competing_file = None;

    let copied = copy_item_into_dir_with(
        &file,
        false,
        &destination.0,
        true,
        &mut |source, temporary| {
            let result = std::fs::copy(source, temporary).map_err(|error| error.to_string());
            let competing = destination.0.join("notes.md");
            std::fs::write(&competing, b"external").unwrap();
            competing_file = Some(competing);
            result
        },
    );

    assert!(copied.unwrap_err().contains("rename"));
    assert_eq!(std::fs::read(competing_file.unwrap()).unwrap(), b"external");
    assert_eq!(std::fs::read_dir(&destination.0).unwrap().count(), 1);
}

#[test]
fn a_directory_created_during_copy_is_never_replaced() {
    let source = Scratch::new();
    let destination = Scratch::new();
    let directory = source.0.join("assets");
    std::fs::create_dir(&directory).unwrap();
    std::fs::write(directory.join("copy.txt"), b"copy").unwrap();

    let copied = copy_item_into_dir_with(
        &directory,
        true,
        &destination.0,
        true,
        &mut |source, temporary| {
            let result = std::fs::copy(source, temporary).map_err(|error| error.to_string());
            std::fs::create_dir(destination.0.join("assets")).unwrap();
            std::fs::write(
                destination.0.join("assets").join("external.txt"),
                b"external",
            )
            .unwrap();
            result
        },
    );

    assert!(copied.unwrap_err().contains("rename"));
    assert_eq!(
        std::fs::read(destination.0.join("assets").join("external.txt")).unwrap(),
        b"external"
    );
    assert!(!destination.0.join("assets").join("copy.txt").exists());
    assert_eq!(std::fs::read_dir(&destination.0).unwrap().count(), 1);
}
#[test]
fn cleanup_failure_reports_the_staged_item_path() {
    let scratch = Scratch::new();
    let directory = scratch.0.join("incomplete");
    std::fs::create_dir(&directory).unwrap();

    let error = remove_partial_copy(&directory, false, "copy failed".to_string());

    assert!(error.starts_with("copy failed"));
    assert!(error.contains("partial copy remains at"));
    assert!(error.contains(&directory.to_string_lossy().to_string()));
    assert!(directory.is_dir());
}

#[cfg(unix)]
#[test]
fn clipboard_paste_rejects_top_level_file_and_directory_symlinks() {
    use std::os::unix::fs::symlink;

    let source = Scratch::new();
    let destination = Scratch::new();
    std::fs::write(source.0.join("target.txt"), b"target").unwrap();
    std::fs::create_dir(source.0.join("target-dir")).unwrap();
    symlink(source.0.join("target.txt"), source.0.join("file-link")).unwrap();
    symlink(source.0.join("target-dir"), source.0.join("dir-link")).unwrap();
    let sources =
        ["file-link", "dir-link"].map(|name| source.0.join(name).to_string_lossy().into_owned());

    let result = copy_clipboard_items_into(&sources, &destination.0);

    assert!(result.created.is_empty());
    assert_eq!(result.failed.len(), 2);
    assert!(result.failed.iter().all(|error| error.contains("symlink")));
    assert_eq!(std::fs::read_dir(&destination.0).unwrap().count(), 0);
}

/// exFAT on macOS answers `RENAME_EXCL` with ENOTSUP: the copy must
/// still publish, and still refuse to replace an existing destination.
#[cfg(unix)]
#[test]
fn unsupported_exclusive_rename_falls_back_without_replacing() {
    let scratch = Scratch::new();
    let unsupported = |_: &Path, _: &Path| Err(std::io::Error::from_raw_os_error(libc::ENOTSUP));
    let staged = scratch.0.join(".staged");
    let destination = scratch.0.join("notes.md");
    std::fs::write(&staged, b"copy").unwrap();

    publish_copy_with(&staged, &destination, unsupported).unwrap();
    assert_eq!(std::fs::read(&destination).unwrap(), b"copy");
    assert!(!staged.exists());

    std::fs::write(&staged, b"second").unwrap();
    let error = publish_copy_with(&staged, &destination, unsupported).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&destination).unwrap(), b"copy");
    assert_eq!(std::fs::read(&staged).unwrap(), b"second");
}

#[cfg(unix)]
#[test]
fn other_exclusive_rename_errors_do_not_fall_back() {
    let scratch = Scratch::new();
    let staged = scratch.0.join(".staged");
    let destination = scratch.0.join("notes.md");
    std::fs::write(&staged, b"copy").unwrap();

    let error = publish_copy_with(&staged, &destination, |_, _| {
        Err(std::io::Error::from_raw_os_error(libc::EACCES))
    })
    .unwrap_err();
    assert_eq!(error.raw_os_error(), Some(libc::EACCES));
    assert!(!destination.exists());
    assert!(staged.exists());
}

/// The staged name must not grow with the source name: a 213-character
/// name fits the 255 limit, its staged sibling must too. On Windows the
/// temp dir alone makes the full path pass `MAX_PATH`, so this also pins
/// that the publication rename handles long paths like `std::fs` does.
#[test]
fn long_names_paste_and_duplicate() {
    let source = Scratch::new();
    let destination = Scratch::new();
    let name = format!("{}.md", "a".repeat(210));
    let file = source.0.join(&name);
    std::fs::write(&file, b"hi").unwrap();

    let pasted = copy_item_into_dir(&file, false, &destination.0, true).unwrap();
    assert_eq!(pasted, destination.0.join(&name));
    let duplicated = copy_item_into_dir(&file, false, &source.0, false).unwrap();
    assert_eq!(std::fs::read(duplicated).unwrap(), b"hi");
}

/// Duplicate/paste keep the modification time like a file-manager copy
/// (APFS clone / copyfile on macOS, CopyFileEx on Windows).
#[cfg(any(target_os = "macos", windows))]
#[test]
fn copy_keeps_the_source_modification_time() {
    let source = Scratch::new();
    let destination = Scratch::new();
    let file = source.0.join("photo.txt");
    std::fs::write(&file, b"data").unwrap();
    let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_577_880_000);
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(old)
        .unwrap();

    let copied = copy_item_into_dir(&file, false, &destination.0, true).unwrap();
    assert_eq!(std::fs::metadata(copied).unwrap().modified().unwrap(), old);
}
