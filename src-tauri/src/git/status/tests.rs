use super::super::tests::{commit_file, Scratch};
use super::super::tree::exact_repository_summary;
use super::*;

#[test]
fn untracked_line_count_rejects_over_budget_single_line() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    std::fs::write(scratch.0.join("long.txt"), vec![b'x'; 1024 * 1024 + 1]).unwrap();
    assert_eq!(count_untracked_lines(&repo, "long.txt"), None);
}

#[test]
fn untracked_line_count_accepts_exact_byte_budget() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    let mut content = vec![b'x'; 1024 * 1024];
    std::fs::write(scratch.0.join("exact.txt"), &content).unwrap();
    assert_eq!(count_untracked_lines(&repo, "exact.txt"), Some((1, 0)));
    *content.last_mut().unwrap() = b'\n';
    std::fs::write(scratch.0.join("exact.txt"), content).unwrap();
    assert_eq!(count_untracked_lines(&repo, "exact.txt"), Some((1, 0)));
}

#[test]
fn untracked_line_count_preserves_text_and_newline_semantics() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    for (content, expected) in [
        ("", 0),
        ("中文🙂", 1),
        ("第一行\n第二行", 2),
        ("第一行\n第二行\n", 2),
        ("\n", 1),
        ("\n\n", 2),
        ("one\r\ntwo\r\n", 2),
    ] {
        std::fs::write(scratch.0.join("text.txt"), content).unwrap();
        assert_eq!(
            count_untracked_lines(&repo, "text.txt"),
            Some((expected, 0)),
            "{content:?}"
        );
    }
}

#[test]
fn untracked_line_count_rejects_binary_even_after_first_chunk() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    let mut content = vec![b'x'; 20 * 1024];
    content.push(0);
    std::fs::write(scratch.0.join("binary.dat"), content).unwrap();
    assert_eq!(count_untracked_lines(&repo, "binary.dat"), None);
}

#[test]
fn untracked_line_count_does_not_report_a_truncated_line_total() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    for (content, expected) in [
        ("\n".repeat(100_000), Some((100_000, 0))),
        ("\n".repeat(100_001), None),
        (format!("{}tail", "\n".repeat(100_000)), None),
    ] {
        std::fs::write(scratch.0.join("lines.txt"), content).unwrap();
        assert_eq!(count_untracked_lines(&repo, "lines.txt"), expected);
    }
}

#[cfg(unix)]
#[test]
fn untracked_line_count_rejects_non_regular_targets() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    std::os::unix::fs::symlink("/dev/null", scratch.0.join("device")).unwrap();
    assert_eq!(count_untracked_lines(&repo, "device"), None);
    std::fs::create_dir(scratch.0.join("directory")).unwrap();
    assert_eq!(count_untracked_lines(&repo, "directory"), None);
}

#[test]
fn untracked_line_count_stops_when_file_grows_during_read() {
    use std::io::{Read, Write};

    struct GrowingFile {
        reader: std::fs::File,
        writer: Option<std::fs::File>,
        bytes_read: usize,
    }

    impl Read for GrowingFile {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            let read = self.reader.read(buffer)?;
            self.bytes_read += read;
            if let Some(mut writer) = self.writer.take() {
                writer.write_all(&vec![b'x'; 1024 * 1024])?;
            }
            Ok(read)
        }
    }

    let scratch = Scratch::new();
    let path = scratch.0.join("growing.txt");
    std::fs::write(&path, vec![b'x'; 16 * 1024]).unwrap();
    let mut reader = GrowingFile {
        reader: std::fs::File::open(&path).unwrap(),
        writer: Some(
            std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap(),
        ),
        bytes_read: 0,
    };
    assert_eq!(reader.reader.metadata().unwrap().len(), 16 * 1024);
    assert_eq!(
        count_untracked_reader(&mut reader),
        None,
        "read {} bytes",
        reader.bytes_read
    );
    assert_eq!(reader.bytes_read, 1024 * 1024 + 1);
    assert!(std::fs::metadata(path).unwrap().len() > 1024 * 1024);
}

#[cfg(unix)]
#[test]
fn untracked_line_count_rejects_fifo_without_opening_it() {
    use std::os::unix::ffi::OsStrExt;

    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    let path = std::ffi::CString::new(scratch.0.join("pipe").as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    assert_eq!(count_untracked_lines(&repo, "pipe"), None);
}

#[test]
fn untracked_line_count_leaves_optional_stats_unknown_when_skipped() {
    let scratch = Scratch::new();
    Repository::init(&scratch.0).unwrap();
    std::fs::write(scratch.0.join("large.txt"), vec![b'x'; 1024 * 1024 + 1]).unwrap();
    std::fs::write(scratch.0.join("binary.dat"), b"binary\0data").unwrap();
    std::fs::write(scratch.0.join("empty.txt"), b"").unwrap();
    let status = git_status_blocking(scratch.0.to_str().unwrap()).unwrap();
    assert_eq!(status.untracked.len(), 3);
    for entry in status.untracked {
        let expected = if entry.path == "empty.txt" {
            Some(0)
        } else {
            None
        };
        assert_eq!(entry.additions, expected, "{}", entry.path);
        assert_eq!(entry.deletions, expected, "{}", entry.path);
    }
}

#[test]
fn status_ignores_skip_worktree_paths() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    commit_file(&repo, "sparse.txt", "index only\n");

    // Sparse checkout state: tracked in the index, marked skip-worktree,
    // absent from the working tree. Not a user edit.
    std::fs::remove_file(scratch.0.join("sparse.txt")).unwrap();
    let mut index = repo.index().unwrap();
    let mut entry = index.get_path(Path::new("sparse.txt"), 0).unwrap();
    entry.flags_extended |= INDEX_ENTRY_SKIP_WORKTREE;
    index.add(&entry).unwrap();
    index.write().unwrap();

    let status = git_status_blocking(scratch.0.to_str().unwrap()).unwrap();
    assert!(status.staged.is_empty(), "status={status:?}");
    assert!(status.unstaged.is_empty(), "status={status:?}");
    assert!(status.untracked.is_empty(), "status={status:?}");

    // The file tree's repo summary and colors share the same snapshot.
    let summary = exact_repository_summary(&scratch.0).unwrap();
    assert_eq!(summary.changed, 0);
}

#[test]
fn status_still_reports_a_real_worktree_deletion() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    commit_file(&repo, "gone.txt", "deleted for real\n");
    std::fs::remove_file(scratch.0.join("gone.txt")).unwrap();

    let status = git_status_blocking(scratch.0.to_str().unwrap()).unwrap();
    assert_eq!(status.unstaged.len(), 1, "status={status:?}");
    assert_eq!(status.unstaged[0].path, "gone.txt");
    assert_eq!(status.unstaged[0].deletions, Some(1));
}

#[test]
fn status_reports_ahead_behind_vs_upstream() {
    let scratch = Scratch::new();
    let origin_path = scratch.0.join("origin");
    let origin = Repository::init(&origin_path).unwrap();
    commit_file(&origin, "a.txt", "a\n");

    let local_path = scratch.0.join("local");
    let local = Repository::clone(origin_path.to_str().unwrap(), &local_path).unwrap();

    // One local-only commit → ahead 1; one origin-only commit → behind 1
    // once the local repo has fetched it.
    commit_file(&local, "b.txt", "b\n");
    commit_file(&origin, "c.txt", "c\n");
    local
        .find_remote("origin")
        .unwrap()
        .fetch(&["refs/heads/*:refs/remotes/origin/*"], None, None)
        .unwrap();

    let status = git_status_blocking(local_path.to_str().unwrap()).unwrap();
    assert_eq!(status.ahead, Some(1), "status={status:?}");
    assert_eq!(status.behind, Some(1), "status={status:?}");
}

#[test]
fn status_omits_ahead_behind_without_upstream() {
    let scratch = Scratch::new();
    let repo_path = scratch.0.join("plain");
    let repo = Repository::init(&repo_path).unwrap();
    commit_file(&repo, "a.txt", "a\n");

    let status = git_status_blocking(repo_path.to_str().unwrap()).unwrap();
    assert_eq!(status.ahead, None, "status={status:?}");
    assert_eq!(status.behind, None, "status={status:?}");
}

#[test]
fn cached_removal_reports_both_staged_deletion_and_untracked_file() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    commit_file(&repo, "README.md", "keep");
    let mut index = repo.index().unwrap();
    index.remove_path(Path::new("README.md")).unwrap();
    index.write().unwrap();

    let status = git_status_blocking(scratch.0.to_str().unwrap()).unwrap();
    assert_eq!(status.staged.len(), 1);
    assert_eq!(status.staged[0].status, "deleted");
    assert_eq!(status.untracked.len(), 1);
    assert_eq!(status.untracked[0].status, "added");
    assert_eq!(status.staged[0].path, status.untracked[0].path);
}

#[test]
fn nested_repositories_are_not_discardable() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    commit_file(&repo, "tracked", "base");
    std::fs::remove_file(scratch.0.join("tracked")).unwrap();
    for dir in ["embedded", "tracked"] {
        let child = scratch.0.join(dir);
        Repository::init(&child).unwrap();
        std::fs::write(child.join("notes"), "keep").unwrap();
    }
    std::fs::write(scratch.0.join("ordinary"), "new").unwrap();
    let status = git_status_blocking(scratch.0.to_str().unwrap()).unwrap();
    assert!(status
        .untracked
        .iter()
        .any(|f| f.path == "ordinary" && f.discardable));
    assert!(status
        .untracked
        .iter()
        .any(|f| f.path.starts_with("embedded")));
    for f in status
        .untracked
        .iter()
        .chain(&status.unstaged)
        .filter(|f| f.path != "ordinary")
    {
        assert!(!f.discardable, "unexpected discard action for {f:?}");
    }
}
