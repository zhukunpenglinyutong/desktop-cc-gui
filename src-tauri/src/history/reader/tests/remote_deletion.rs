use super::*;

// Unix runs the actual production script. Windows CI still exercises the
// async deletion/identity gate above without depending on an installed sh.
#[cfg(unix)]
fn run_remote_delete_script(engine: &str, path: &Path) -> Result<std::process::Output, String> {
    let path = path.to_str().unwrap();
    let script = if engine == "codex" {
        let snapshot = std::process::Command::new("/bin/bash")
            .args(["-c", &codex_delete::snapshot_script(path).unwrap()])
            .output()
            .unwrap();
        if !snapshot.status.success() {
            return Ok(snapshot);
        }
        let raw = String::from_utf8(snapshot.stdout).unwrap();
        codex_delete::verified_script(path, SESSION_A, &raw)?
    } else {
        remote_session_delete_script(engine, path).unwrap()
    };
    std::process::Command::new("/bin/bash")
        .args(["-c", &script])
        .output()
        .map_err(|e| e.to_string())
}

#[cfg(unix)]
#[test]
fn remote_codex_delete_refuses_mismatched_or_unreadable_sources_and_backups() {
    let scratch = Scratch::new();
    let dir = scratch.0.join("archived_sessions");
    std::fs::create_dir_all(&dir).unwrap();
    for suffix in ["", ".zst"] {
        let path = dir.join(format!("rollout-test.jsonl{suffix}"));
        let backup = dir.join("rollout-test.jsonl.ccgui-backup");
        let original = codex_rollout(SESSION_A, "original");
        for bad in [
            b"corrupt".as_slice(),
            br#"{"type":"session_meta","payload":{"id":"other"}}"#,
        ] {
            let bytes = if suffix.is_empty() || bad == b"corrupt" {
                bad.to_vec()
            } else {
                zstd::encode_all(bad, 1).unwrap()
            };
            std::fs::write(&path, &bytes).unwrap();
            std::fs::write(&backup, &original).unwrap();
            assert_eq!(
                run_remote_delete_script("codex", &path).unwrap_err(),
                "CCGUI_SESSION_DELETE_REFUSED"
            );
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
            assert_eq!(std::fs::read(&backup).unwrap(), original);
        }
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&backup, &path).unwrap();
        assert!(!run_remote_delete_script("codex", &path)
            .unwrap()
            .status
            .success());
        assert!(path.is_symlink());
        assert_eq!(std::fs::read(&backup).unwrap(), original);
        std::fs::remove_file(&path).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn remote_codex_delete_rechecks_files_and_restores_a_replaced_backup() {
    let scratch = Scratch::new();
    let dir = scratch.0.join("sessions");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("rollout-a.jsonl");
    let backup = dir.join("rollout-a.jsonl.ccgui-backup");
    let source = codex_rollout(SESSION_A, "first");
    let other = codex_rollout("other", "second");
    for replaced in [&path, &backup] {
        std::fs::write(&path, &source).unwrap();
        std::fs::write(&backup, &source).unwrap();
        let name = path.to_str().unwrap();
        let snapshot = std::process::Command::new("/bin/bash")
            .args(["-c", &codex_delete::snapshot_script(name).unwrap()])
            .output()
            .unwrap();
        assert!(snapshot.status.success());
        let script = codex_delete::verified_script(
            name,
            SESSION_A,
            std::str::from_utf8(&snapshot.stdout).unwrap(),
        )
        .unwrap();
        std::fs::write(replaced, &other).unwrap();
        assert!(!std::process::Command::new("/bin/bash")
            .args(["-c", &script])
            .output()
            .unwrap()
            .status
            .success());
        assert!(path.exists() && backup.exists());
        assert_eq!(std::fs::read(replaced).unwrap(), other);
        assert_eq!(
            run_remote_delete_script("codex", &path).unwrap_err(),
            "CCGUI_SESSION_DELETE_REFUSED"
        );
        assert!(path.exists() && backup.exists());
    }
    std::fs::remove_file(&backup).unwrap();
    assert!(run_remote_delete_script("codex", &path)
        .unwrap()
        .status
        .success());
    assert!(!path.exists());
}

#[cfg(unix)]
#[test]
fn codex_zst_remote_delete_refuses_ambiguous_siblings() {
    let scratch = Scratch::new();
    let dir = scratch.0.join("remote user's data/sessions");
    std::fs::create_dir_all(&dir).unwrap();
    let plain = dir.join("rollout-abc.jsonl");
    let packed = dir.join("rollout-abc.jsonl.zst");
    let backup = dir.join("rollout-abc.jsonl.ccgui-backup");
    let source = codex_rollout(SESSION_A, "private");
    std::fs::write(&plain, &source).unwrap();
    std::fs::write(&packed, zstd_rollout(&source)).unwrap();
    std::fs::write(&backup, &source).unwrap();
    for path in [&plain, &packed] {
        assert!(!run_remote_delete_script("codex", path)
            .unwrap()
            .status
            .success());
        assert!(plain.exists() && packed.exists() && backup.exists());
    }
    std::fs::remove_file(&plain).unwrap();
    assert!(!run_remote_delete_script("codex", &plain)
        .unwrap()
        .status
        .success());
    assert!(run_remote_delete_script("codex", &packed)
        .unwrap()
        .status
        .success());
    assert!(!packed.exists() && !backup.exists());
}

#[cfg(unix)]
#[test]
fn remote_dsh_delete_propagates_primary_transcript_failure() {
    let scratch = Scratch::new();
    let dir = scratch.0.join("sessions").join("session-1");
    let transcript = dir.join("session.v2.jsonl.zstd");
    // rm -f cannot remove a directory, even when tests run as root.
    std::fs::create_dir_all(&transcript).unwrap();
    let old = dir.join("session.v1.jsonl.zstd");
    std::fs::write(&old, "old transcript").unwrap();

    let output = run_remote_delete_script("dsh", &transcript).unwrap();

    assert!(!output.status.success());
    assert!(transcript.is_dir());
    assert_eq!(std::fs::read_to_string(old).unwrap(), "old transcript");
}

#[cfg(unix)]
#[test]
fn remote_dsh_delete_propagates_old_generation_failure() {
    let scratch = Scratch::new();
    let dir = scratch.0.join("sessions").join("session-1");
    let old = dir.join("session.v1.jsonl.zstd");
    std::fs::create_dir_all(&old).unwrap();
    let transcript = dir.join("session.v2.jsonl.zstd");
    std::fs::write(&transcript, "current transcript").unwrap();

    let output = run_remote_delete_script("dsh", &transcript).unwrap();

    assert!(!output.status.success());
    assert!(!transcript.exists());
    assert!(old.is_dir());
}

#[cfg(unix)]
#[test]
fn remote_dsh_delete_removes_generations_but_preserves_unrelated_files() {
    let scratch = Scratch::new();
    let dir = scratch.0.join("sessions").join("session 'one");
    std::fs::create_dir_all(&dir).unwrap();
    let generations = [
        "session.jsonl.zstd",
        "session.v1.jsonl.zstd",
        "session.v2.jsonl.zstd",
    ];
    for name in generations {
        std::fs::write(dir.join(name), "transcript").unwrap();
    }
    let unrelated = dir.join("notes.txt");
    std::fs::write(&unrelated, "keep").unwrap();
    let sibling = scratch.0.join("sessions").join("session-two");
    std::fs::create_dir_all(&sibling).unwrap();
    let sibling_transcript = sibling.join("session.jsonl.zstd");
    std::fs::write(&sibling_transcript, "other session").unwrap();

    for name in [
        "session.v2.jsonl.zstd.ccgui-backup",
        "session.v1.jsonl.zstd.ccgui-backup",
    ] {
        std::fs::write(dir.join(name), "previous transcript").unwrap();
    }

    let output = run_remote_delete_script("dsh", &dir.join("session.v2.jsonl.zstd")).unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    for name in generations {
        assert!(!dir.join(name).exists(), "generation remains: {name}");
        assert!(
            !dir.join(format!("{name}.ccgui-backup")).exists(),
            "backup remains: {name}"
        );
    }
    // Nonempty-directory cleanup is best effort, not a transcript failure.
    assert_eq!(std::fs::read_to_string(unrelated).unwrap(), "keep");
    assert_eq!(
        std::fs::read_to_string(sibling_transcript).unwrap(),
        "other session"
    );
}

/// dsh 远程转录本是 zstd 压缩:同 /sessions/ 形态下放行 .jsonl.zstd。
#[test]
fn remote_dsh_zstd_path_shape() {
    assert!(is_plausible_remote_session_path(
        "dsh",
        "/home/dev/.dsh/sessions/-home-dev-ws/sess-1/session.v2.jsonl.zstd"
    ));
    // 其它引擎不认 zstd 后缀;dsh 的 zstd 也得落在会话目录形态内。
    assert!(!is_plausible_remote_session_path(
        "claude",
        "/home/dev/.claude/projects/p/session.jsonl.zstd"
    ));
    assert!(!is_plausible_remote_session_path(
        "dsh",
        "/home/dev/notes/session.jsonl.zstd"
    ));
}
