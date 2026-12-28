use super::super::scan_with;
use super::super::tests::{
    codex_gc_fixture, scratch_dir, session_count, write_codex_rollout, HomeGuard,
};
use super::*;

/// A custom codex home must not prune sessions indexed from a v0.9
/// managed provider home — they live outside every codex home by design.
#[test]
fn prune_codex_outside_home_keeps_provider_home_sessions() -> Result<(), String> {
    let home = scratch_dir("prune-codex-legacy");
    let _guard = HomeGuard::set(&home);
    let legacy_dir = home
        .join(".ccgui")
        .join("codex-provider-homes")
        .join("p1")
        .join("sessions");
    let other_dir = home.join("elsewhere");
    std::fs::create_dir_all(&legacy_dir).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&other_dir).map_err(|e| e.to_string())?;
    let legacy_file = legacy_dir.join("rollout-old.jsonl");
    let other_file = other_dir.join("rollout-stray.jsonl");
    std::fs::write(&legacy_file, "").map_err(|e| e.to_string())?;
    std::fs::write(&other_file, "").map_err(|e| e.to_string())?;

    let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
    {
        let conn = db.0.lock();
        for (id, path) in [("keep", &legacy_file), ("drop", &other_file)] {
            conn.execute(
                    "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title) VALUES('codex', ?1, '/ws', ?2, 0, 0, 't')",
                    rusqlite::params![id, path.to_string_lossy().to_string()],
                )
                .map_err(|e| e.to_string())?;
        }
    }
    let removed = prune_codex_sessions_outside_home(&db)?;
    assert!(removed);
    let remaining: Vec<String> = {
        let conn = db.0.lock();
        let mut stmt = conn
            .prepare("SELECT session_id FROM sessions ORDER BY session_id")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| r.get(0))
            .map_err(|e| e.to_string())?
            .collect::<rusqlite::Result<Vec<String>>>()
            .map_err(|e| e.to_string())?;
        rows
    };
    assert_eq!(remaining, ["keep"]);

    drop(db);
    std::fs::remove_dir_all(&home).ok();
    Ok(())
}

#[test]
fn default_codex_home_keeps_indexed_sessions() -> Result<(), String> {
    let home = scratch_dir("scan-codex-default-keep");
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
    let rollout = home
        .join(".codex")
        .join("sessions")
        .join("rollout-keep.jsonl");
    std::fs::create_dir_all(rollout.parent().unwrap()).map_err(|e| e.to_string())?;
    // The transcript must actually exist: this test verifies the default
    // home is not pruned by path prefix, and a real session has a real
    // file (missing files are now reclaimed by the file-existence GC).
    std::fs::write(&rollout, "{}\n").map_err(|e| e.to_string())?;
    let _guard = HomeGuard::set(&home);
    let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
    {
        let conn = db.0.lock();
        conn.execute(
            "INSERT INTO workspaces(id, path, name) VALUES('w1', ?1, 'ws')",
            [workspace.to_string_lossy().to_string()],
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
                "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title) VALUES('codex', 'keep', ?1, ?2, 1, 1, '默认目录')",
                rusqlite::params![
                    workspace.to_string_lossy().to_string(),
                    rollout.to_string_lossy().to_string()
                ],
            )
            .map_err(|e| e.to_string())?;
    }
    scan_with(&db, || {})?;
    let count: i64 = {
        let conn = db.0.lock();
        conn.query_row(
            "SELECT COUNT(*) FROM sessions WHERE engine='codex' AND session_id='keep'",
            [],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?
    };
    assert_eq!(count, 1);
    drop(db);
    std::fs::remove_dir_all(&home).ok();
    Ok(())
}

#[test]
fn scan_prunes_codex_rows_from_another_home() -> Result<(), String> {
    let home = scratch_dir("scan-codex-wrong-home");
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
    let _guard = HomeGuard::set(&home);
    let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
    {
        let conn = db.0.lock();
        conn.execute(
            "INSERT INTO workspaces(id, path, name) VALUES('w1', ?1, 'ws')",
            [workspace.to_string_lossy().to_string()],
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
                "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title) VALUES('codex', 'old', ?1, '/Users/demo/.codex/sessions/old.jsonl', 1, 1, '旧目录')",
                [workspace.to_string_lossy().to_string()],
            )
            .map_err(|e| e.to_string())?;
    }
    scan_with(&db, || {})?;
    let count: i64 = {
        let conn = db.0.lock();
        conn.query_row(
            "SELECT COUNT(*) FROM sessions WHERE engine='codex'",
            [],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?
    };
    assert_eq!(count, 0);
    drop(db);
    std::fs::remove_dir_all(&home).ok();
    Ok(())
}

#[test]
fn scan_prunes_transcripts_deleted_outside_the_app() -> Result<(), String> {
    // A transcript deleted outside the app (CLI cleanup, home migration)
    // must not stay listed forever (upstream #1083 / #1086 / #1103).
    let home = scratch_dir(&format!("gc-external-{}", uuid::Uuid::new_v4()));
    let _guard = HomeGuard::set(&home);
    struct HomeEnv(Option<std::ffi::OsString>);
    impl Drop for HomeEnv {
        fn drop(&mut self) {
            match &self.0 {
                Some(value) => std::env::set_var("CODEX_HOME", value),
                None => std::env::remove_var("CODEX_HOME"),
            }
        }
    }
    let _env = HomeEnv(std::env::var_os("CODEX_HOME"));
    std::env::set_var("CODEX_HOME", home.join(".codex"));
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
    let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
    db.0.lock()
        .execute(
            "INSERT INTO workspaces(id, path, name) VALUES('w1', ?1, 'ws')",
            [workspace.to_string_lossy().to_string()],
        )
        .map_err(|e| e.to_string())?;
    let rollout = |id: &str| -> Result<PathBuf, String> {
        let path = home
            .join(".codex")
            .join("sessions")
            .join("2026")
            .join("10")
            .join("26")
            .join(format!("rollout-2026-10-26T00-00-00-{id}.jsonl"));
        std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
        let text = serde_json::json!({"type": "session_meta", "payload": {
            "id": id, "cwd": workspace.to_string_lossy()
        }})
        .to_string()
            + "\n";
        std::fs::write(&path, text).map_err(|e| e.to_string())?;
        Ok(path)
    };
    rollout("keep")?;
    let gone = rollout("gone")?;
    scan_with(&db, || {})?;
    assert_eq!(session_count(&db, "codex", "keep"), 1);
    assert_eq!(session_count(&db, "codex", "gone"), 1);
    // Delete outside the app: the next scan drops the dead row and keeps
    // the unchanged (reused) one.
    std::fs::remove_file(&gone).map_err(|e| e.to_string())?;
    scan_with(&db, || {})?;
    assert_eq!(session_count(&db, "codex", "gone"), 0);
    assert_eq!(session_count(&db, "codex", "keep"), 1);
    // Deleting again (already gone) is harmless.
    scan_with(&db, || {})?;
    assert_eq!(session_count(&db, "codex", "keep"), 1);
    drop(db);
    std::fs::remove_dir_all(&home).ok();
    Ok(())
}

#[test]
fn file_gc_skips_remote_and_synthetic_paths() -> Result<(), String> {
    let home = scratch_dir(&format!("gc-shapes-{}", uuid::Uuid::new_v4()));
    let _guard = HomeGuard::set(&home);
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
    let db = crate::db::Db::open_at(&home.join("app.db")).map_err(|e| e.to_string())?;
    let live_file = home.join("live.jsonl");
    std::fs::write(&live_file, "{}\n").map_err(|e| e.to_string())?;
    let ghost_file = home.join("ghost.jsonl"); // never created
    let synthetic = crate::history::opencode_db_session_path(&home.join("opencode.db"), "abc123");
    {
        let conn = db.0.lock();
        for (engine, id, path) in [
            ("claude", "live", live_file.to_string_lossy().into_owned()),
            ("claude", "ghost", ghost_file.to_string_lossy().into_owned()),
            (
                "claude",
                "unc",
                "\\\\server\\share\\ghost.jsonl".to_string(),
            ),
            (
                "claude",
                "extended",
                "\\\\?\\UNC\\server\\share\\x.jsonl".to_string(),
            ),
            (
                "claude",
                "extended-local",
                format!("\\\\?\\{}", ghost_file.to_string_lossy()),
            ),
            (
                "opencode",
                "synthetic",
                synthetic.to_string_lossy().into_owned(),
            ),
        ] {
            conn.execute(
                    "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title) VALUES(?1, ?2, ?3, ?4, 1, 1, 't')",
                    rusqlite::params![engine, id, workspace.to_string_lossy(), path],
                )
                .map_err(|e| e.to_string())?;
        }
    }
    let candidates = vec![Candidate {
        engine: "claude",
        path: live_file.clone(),
        known_id: Some("live".into()),
        known_workspace: Some(workspace.to_string_lossy().into_owned()),
    }];
    assert!(prune_missing_file_sessions(&db, &candidates)?);
    // Local ghost row removed; live, UNC, extended-UNC and OpenCode's
    // synthetic db#session-id address must survive.
    assert_eq!(session_count(&db, "claude", "ghost"), 0);
    assert_eq!(session_count(&db, "claude", "live"), 1);
    assert_eq!(session_count(&db, "claude", "unc"), 1);
    assert_eq!(session_count(&db, "claude", "extended"), 1);
    // `\\?\C:\...` is a LOCAL extended-length path: still GC-eligible.
    assert_eq!(session_count(&db, "claude", "extended-local"), 0);
    assert_eq!(session_count(&db, "opencode", "synthetic"), 1);
    // Idempotent: nothing left to prune.
    assert!(!prune_missing_file_sessions(&db, &candidates)?);
    drop(db);
    std::fs::remove_dir_all(&home).ok();
    Ok(())
}

#[test]
fn file_gc_runs_even_when_disk_is_unchanged() -> Result<(), String> {
    // A dead row left by an older version: its file vanished before this
    // build ever scanned, so no stat signature change will announce it.
    let home = scratch_dir(&format!("gc-unchanged-{}", uuid::Uuid::new_v4()));
    let codex_home = home.join(".codex");
    let (_guard, _env, workspace, db) = codex_gc_fixture(&home, &codex_home)?;
    let keep = write_codex_rollout(&codex_home, &workspace, "keep")?;
    scan_with(&db, || {})?;
    let ghost = keep.with_file_name("rollout-2026-10-26T00-00-00-old.jsonl");
    db.0.lock()
            .execute(
                "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title) VALUES('codex', 'old', ?1, ?2, 1, 1, 'ghost')",
                rusqlite::params![workspace.to_string_lossy(), ghost.to_string_lossy()],
            )
            .map_err(|e| e.to_string())?;
    let changed = std::cell::Cell::new(false);
    let report = scan_with(&db, || changed.set(true))?;
    assert_eq!(
        report.reparsed, 0,
        "the disk did not change: tier-1 short-circuit"
    );
    assert_eq!(session_count(&db, "codex", "old"), 0);
    assert_eq!(session_count(&db, "codex", "keep"), 1);
    assert!(changed.get(), "the sidebar must refresh after the GC");
    drop(db);
    std::fs::remove_dir_all(&home).ok();
    Ok(())
}

#[cfg(unix)]
#[test]
fn file_gc_keeps_rows_on_detached_storage() -> Result<(), String> {
    // The codex home is a symlink onto a disk that later detaches: every
    // transcript reads NotFound, yet nothing was deleted. The rows, with
    // the user's pin and title, must outlive the outage.
    let home = scratch_dir(&format!("gc-detached-{}", uuid::Uuid::new_v4()));
    let disk = home.join("disk");
    std::fs::create_dir_all(disk.join("codex")).map_err(|e| e.to_string())?;
    let codex_home = home.join(".codex");
    std::os::unix::fs::symlink(disk.join("codex"), &codex_home).map_err(|e| e.to_string())?;
    let (_guard, _env, workspace, db) = codex_gc_fixture(&home, &codex_home)?;
    let rollout = write_codex_rollout(&codex_home, &workspace, "pinned")?;
    scan_with(&db, || {})?;
    db.0.lock()
            .execute(
                "UPDATE sessions SET pinned=1, custom_title='my name' WHERE engine='codex' AND session_id='pinned'",
                [],
            )
            .map_err(|e| e.to_string())?;
    let user_fields = |db: &crate::db::Db| -> Result<(i64, Option<String>), String> {
        db.0.lock()
                .query_row(
                    "SELECT pinned, custom_title FROM sessions WHERE engine='codex' AND session_id='pinned'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .map_err(|e| e.to_string())
    };
    let parked = home.join("disk-parked");
    std::fs::rename(&disk, &parked).map_err(|e| e.to_string())?;
    scan_with(&db, || {})?;
    assert_eq!(
        session_count(&db, "codex", "pinned"),
        1,
        "detached is not deleted"
    );
    std::fs::rename(&parked, &disk).map_err(|e| e.to_string())?;
    scan_with(&db, || {})?;
    assert_eq!(user_fields(&db)?, (1, Some("my name".to_string())));
    // Re-attached, a real deletion through the same link is reclaimed.
    std::fs::remove_file(&rollout).map_err(|e| e.to_string())?;
    scan_with(&db, || {})?;
    assert_eq!(session_count(&db, "codex", "pinned"), 0);
    drop(db);
    std::fs::remove_dir_all(&home).ok();
    Ok(())
}

#[test]
fn storage_probe_separates_deleted_from_detached() {
    for dir in [
        "/Volumes",
        "/Volumes/Backup",
        "/mnt",
        "/mnt/nas",
        "/media/alice",
        "/run/media",
        "/run/media/alice",
    ] {
        assert!(is_mount_container(Path::new(dir)), "{dir}");
    }
    for dir in [
        "/",
        "/Users/alice",
        "/Volumes/Backup/.codex",
        "/mnt/nas/codex",
        "/home/alice/.claude",
    ] {
        assert!(!is_mount_container(Path::new(dir)), "{dir}");
    }
    let home = scratch_dir(&format!("gc-probe-{}", uuid::Uuid::new_v4()));
    let mut verdicts = HashMap::new();
    // Missing directories under an existing one: attached storage, so a
    // NotFound there is a real deletion (a whole kimi/grok session dir).
    assert!(storage_attached(
        &home.join("gone").join("deeper"),
        &mut verdicts
    ));
    assert!(storage_attached(&home, &mut verdicts));
    #[cfg(unix)]
    {
        let link = home.join("linked-home");
        std::os::unix::fs::symlink(home.join("detached-disk"), &link).unwrap();
        assert!(!storage_attached(&link.join("sessions"), &mut verdicts));
    }
    #[cfg(target_os = "macos")]
    {
        // An unmounted volume leaves only /Volumes behind.
        let volume = format!("/Volumes/ccgui-missing-{}", uuid::Uuid::new_v4());
        let sessions = Path::new(&volume).join(".codex").join("sessions");
        assert!(!storage_attached(&sessions, &mut verdicts));
    }
    #[cfg(windows)]
    {
        // A drive letter that is not attached fails at its root.
        if let Some(letter) = ('D'..='Z').find(|c| std::fs::metadata(format!("{c}:\\")).is_err()) {
            let sessions = PathBuf::from(format!("{letter}:\\ccgui\\sessions"));
            assert!(!storage_attached(&sessions, &mut verdicts));
        }
    }
    std::fs::remove_dir_all(&home).ok();
}
