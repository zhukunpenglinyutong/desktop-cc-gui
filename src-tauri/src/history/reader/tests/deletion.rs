use super::*;
use crate::history::fixtures::HomeGuard;

fn write_codebuddy_copy(
    config_dir: &Path,
    project: &str,
    file_name: &str,
    session_id: &str,
) -> PathBuf {
    let project_dir = config_dir.join("projects").join(project);
    std::fs::create_dir_all(&project_dir).unwrap();
    let path = project_dir.join(file_name);
    let line = serde_json::json!({
        "type": "message",
        "role": "user",
        "content": [],
        "sessionId": session_id,
        "cwd": "/ws",
    });
    std::fs::write(&path, format!("{line}\n")).unwrap();
    path
}

#[test]
fn delete_session_preserves_database_errors() {
    let scratch = Scratch::new();
    let db = scratch.db();
    db.0.lock().execute("DROP TABLE sessions", []).unwrap();

    let error = delete_session_blocking(&db, "codex", "missing").unwrap_err();
    assert!(error.contains("lookup session codex/missing"), "{error}");
    assert!(error.contains("no such table"), "{error}");
    assert!(!error.contains("session not found"));
}

#[test]
fn delete_session_keeps_records_when_disk_removal_fails() {
    let scratch = Scratch::new();
    let _home = crate::history::scanner::tests::HomeGuard::set(&scratch.0);
    // remove_file on a directory fails on both Unix and Windows.
    let path = scratch.0.join(".claude/projects/project/failed.jsonl");
    std::fs::create_dir_all(&path).unwrap();
    let db = scratch.db();
    for engine in ["claude", "codex"] {
        db.0.lock().execute(
            "INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms) VALUES(?1,'failed','/ws',?2,0,0)",
            rusqlite::params![engine, path.to_string_lossy().as_ref()],
        ).unwrap();
        db.remember_session_model(engine, "failed", "model", 1)
            .unwrap();
        db.remember_session_effort(engine, "failed", "high", 1)
            .unwrap();
        db.remember_session_provider(engine, "failed", "provider", 1)
            .unwrap();
        let session = SessionMeta {
            engine: engine.into(),
            session_id: "failed".into(),
            workspace_path: "/ws".into(),
            ..archived_fixture()
        };
        archive_session_in(&db, &session).unwrap();
        db.record_accepted_internal_frame_hash(engine, "failed", &"a".repeat(64), "/ws")
            .unwrap();

        let error = delete_session_blocking(&db, engine, "failed").unwrap_err();
        assert!(error.contains("remove "), "{error}");
        assert!(path.is_dir());
        for table in [
            "accepted_internal_frames",
            "sessions",
            "session_models",
            "session_efforts",
            "session_providers",
            "session_archives",
        ] {
            let count: i64 =
                db.0.lock()
                    .query_row(
                        &format!(
                            "SELECT COUNT(*) FROM {table} WHERE engine=?1 AND session_id='failed'"
                        ),
                        [engine],
                        |r| r.get(0),
                    )
                    .unwrap();
            assert_eq!(count, 1, "{engine}: {table}");
        }
    }
}

#[test]
fn delete_codebuddy_missing_recorded_copy_removes_all_duplicates() {
    let scratch = Scratch::new();
    let config_dir = scratch.0.join("codebuddy-config");
    let _guard = HomeGuard::set_var("CODEBUDDY_CONFIG_DIR", &config_dir);
    let recorded = write_codebuddy_copy(&config_dir, "newest", "dup.jsonl", "dup");
    let older = write_codebuddy_copy(&config_dir, "older", "older.jsonl", "dup");
    let damaged = config_dir
        .join("projects")
        .join("damaged")
        .join("dup.jsonl");
    std::fs::create_dir_all(damaged.parent().unwrap()).unwrap();
    std::fs::write(&damaged, "not json\n").unwrap();
    let unrelated = write_codebuddy_copy(&config_dir, "other", "other.jsonl", "other");
    std::fs::remove_file(&recorded).unwrap();

    delete_codebuddy_session_disk(&recorded).unwrap();

    assert!(!recorded.exists());
    assert!(!older.exists());
    assert!(!damaged.exists());
    assert!(unrelated.exists());
    // A repeated delete still sees the desired disk state: everything is gone.
    delete_codebuddy_session_disk(&recorded).unwrap();
}

#[test]
fn delete_codebuddy_damaged_recorded_copy_uses_stem() {
    let scratch = Scratch::new();
    let config_dir = scratch.0.join("codebuddy-config");
    let _guard = HomeGuard::set_var("CODEBUDDY_CONFIG_DIR", &config_dir);
    let recorded = config_dir
        .join("projects")
        .join("recorded")
        .join("dup.jsonl");
    std::fs::create_dir_all(recorded.parent().unwrap()).unwrap();
    std::fs::write(&recorded, "not json\n").unwrap();
    let sibling = write_codebuddy_copy(&config_dir, "sibling", "copy.jsonl", "dup");

    delete_codebuddy_session_disk(&recorded).unwrap();

    assert!(!recorded.exists());
    assert!(!sibling.exists());
}

#[test]
fn delete_codebuddy_skips_unreadable_same_stem_with_different_id() {
    let scratch = Scratch::new();
    let config_dir = scratch.0.join("codebuddy-config");
    let _guard = HomeGuard::set_var("CODEBUDDY_CONFIG_DIR", &config_dir);
    let recorded = write_codebuddy_copy(&config_dir, "recorded", "a.jsonl", "a");
    let confirmed = write_codebuddy_copy(&config_dir, "confirmed", "copy.jsonl", "a");
    let unreadable = write_codebuddy_copy(&config_dir, "uncertain", "a.jsonl", "B");
    std::fs::remove_file(&recorded).unwrap();
    crate::history::discovery::inject_codebuddy_head_io_error(&unreadable);

    delete_codebuddy_session_disk(&recorded).unwrap();

    assert!(!confirmed.exists());
    assert!(unreadable.is_file());
    // The one-shot failure is gone; the untouched file really belongs to B.
    assert_eq!(
        crate::history::discovery::codebuddy_session_id(&unreadable).unwrap(),
        Some("B".to_string())
    );
}

#[test]
fn delete_codebuddy_returns_real_io_errors() {
    let scratch = Scratch::new();
    let config_dir = scratch.0.join("codebuddy-config");
    let _guard = HomeGuard::set_var("CODEBUDDY_CONFIG_DIR", &config_dir);
    // remove_file on a directory fails on both Unix and Windows.
    let recorded = scratch.0.join("not-a-transcript.jsonl");
    std::fs::create_dir(&recorded).unwrap();

    let error = delete_codebuddy_session_disk(&recorded).unwrap_err();

    assert!(error.contains("remove "), "{error}");
    assert!(recorded.is_dir());
}

/// qoder sessions are a single jsonl — the plain remove_file arm.
#[test]
fn delete_qoder_removes_single_file() {
    let scratch = Scratch::new();
    let path = scratch.0.join("sess-1.jsonl");
    std::fs::write(&path, "{}\n").unwrap();
    delete_session_disk("qoder", &path).unwrap();
    assert!(!path.exists());
}

/// opencode spreads a session over session/message/part; deleting the
/// metadata file must take the message dir and its part dirs, and leave
/// other sessions' trees alone.
#[test]
fn delete_opencode_removes_storage_tree() {
    let scratch = Scratch::new();
    let storage = scratch.0.join("data").join("storage");
    let meta = storage.join("session").join("proj1").join("ses_x.json");
    std::fs::create_dir_all(meta.parent().unwrap()).unwrap();
    std::fs::write(&meta, "{}").unwrap();
    let msg_dir = storage.join("message").join("ses_x");
    std::fs::create_dir_all(&msg_dir).unwrap();
    std::fs::write(msg_dir.join("msg_1.json"), "{}").unwrap();
    let part_dir = storage.join("part").join("msg_1");
    std::fs::create_dir_all(&part_dir).unwrap();
    std::fs::write(part_dir.join("prt_1.json"), "{}").unwrap();
    let other_part_dir = storage.join("part").join("msg_other");
    std::fs::create_dir_all(&other_part_dir).unwrap();
    std::fs::write(other_part_dir.join("prt_9.json"), "{}").unwrap();

    delete_session_disk("opencode", &meta).unwrap();
    assert!(!meta.exists());
    assert!(!msg_dir.exists());
    assert!(!part_dir.exists());
    assert!(other_part_dir.exists());
}

/// A path outside the storage/session layout is refused (db corruption
/// must never aim remove_dir_all at an arbitrary tree).
#[test]
fn delete_opencode_refuses_unexpected_layout() {
    let scratch = Scratch::new();
    let stray = scratch.0.join("random").join("ses_x.json");
    std::fs::create_dir_all(stray.parent().unwrap()).unwrap();
    std::fs::write(&stray, "{}").unwrap();
    delete_session_disk("opencode", &stray).unwrap();
    assert!(stray.exists());
}

/// OpenCode ≥1.18: one SQLite db holds every session. The virtual address
/// deletes just this session's row, and the schema's cascades take its
/// message/part rows — other sessions survive.
#[test]
fn delete_opencode_db_removes_session_and_children() {
    let scratch = Scratch::new();
    let db = scratch.0.join("opencode.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TABLE session(id TEXT PRIMARY KEY);
         CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT NOT NULL
            REFERENCES session(id) ON DELETE CASCADE);
         CREATE TABLE part(id TEXT PRIMARY KEY, message_id TEXT NOT NULL
            REFERENCES message(id) ON DELETE CASCADE);",
    )
    .unwrap();
    conn.execute_batch(
        "INSERT INTO session VALUES('ses_doomed');
         INSERT INTO session VALUES('ses_keep');
         INSERT INTO message VALUES('msg_a','ses_doomed');
         INSERT INTO message VALUES('msg_b','ses_keep');
         INSERT INTO part VALUES('prt_a','msg_a');
         INSERT INTO part VALUES('prt_b','msg_b');
         CREATE TABLE session_v2(id TEXT PRIMARY KEY);
         INSERT INTO session_v2 VALUES('ses_keep');",
    )
    .unwrap();
    drop(conn);

    let address = crate::history::opencode_db_session_path(&db, "ses_doomed");
    delete_session_disk("opencode", &address).unwrap();
    let migrated = crate::history::opencode_v2_db_session_path(&db, "ses_keep");
    assert!(matches!(
        delete_session_disk("opencode", &migrated).unwrap(),
        crate::history::reader::deletion::DeleteOutcome::Refused
    ));

    let conn = rusqlite::Connection::open(&db).unwrap();
    let count = |table: &str| -> i64 {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(count("session"), 1);
    assert_eq!(count("message"), 1);
    assert_eq!(count("part"), 1);
    let remaining: String = conn
        .query_row("SELECT id FROM session", [], |r| r.get(0))
        .unwrap();
    assert_eq!(remaining, "ses_keep");
}
/// dsh sessions live in a per-session dir (`<home>/sessions/<cwd>/<dir>/
/// session*.jsonl.zstd`) with subagent logs alongside — deleting takes
/// the whole dir. Regression: dsh used to fall into the kimi/grok
/// fallback arm, whose `.grok` anchor always rejected the delete, so the
/// transcript survived and the next scan resurrected the session.
#[test]
fn delete_dsh_removes_session_dir() {
    let scratch = Scratch::new();
    let root = scratch.0.join("dsh").join("sessions");
    let dir = root.join("-home-dev-ws").join("sess-1");
    std::fs::create_dir_all(&dir).unwrap();
    let log = dir.join("session.v1.jsonl.zstd");
    std::fs::write(&log, b"zstd-bytes").unwrap();
    std::fs::write(dir.join("subagent.log"), b"x").unwrap();

    delete_dir_session_disk_anchored("dsh", &log, &[root]).unwrap();
    assert!(!dir.exists());
}

/// A dsh dir outside every anchor root is refused (stale db rows must
/// never aim remove_dir_all at an arbitrary tree).
#[test]
fn delete_dsh_refuses_outside_anchor() {
    let scratch = Scratch::new();
    let root = scratch.0.join("dsh").join("sessions");
    let dir = root.join("-home-dev-ws").join("sess-1");
    std::fs::create_dir_all(&dir).unwrap();
    let log = dir.join("session.jsonl.zstd");
    std::fs::write(&log, b"zstd-bytes").unwrap();

    let elsewhere = scratch.0.join("other-home");
    delete_dir_session_disk_anchored("dsh", &log, &[elsewhere]).unwrap();
    assert!(log.exists());
}

/// A non-generation file name is not a dsh transcript — refuse.
#[test]
fn delete_dsh_refuses_non_generation_name() {
    let scratch = Scratch::new();
    let root = scratch.0.join("dsh").join("sessions");
    let dir = root.join("-home-dev-ws").join("sess-1");
    std::fs::create_dir_all(&dir).unwrap();
    let log = dir.join("session.jsonl");
    std::fs::write(&log, b"{}").unwrap();

    delete_dir_session_disk_anchored("dsh", &log, &[root]).unwrap();
    assert!(log.exists());
}

/// kimi discovery spans the current home plus legacy/provider homes; the
/// delete anchor must accept every root discovery scans, or sessions
/// from a legacy home delete-then-resurrect.
#[test]
fn delete_kimi_anchors_every_discovery_root() {
    let scratch = Scratch::new();
    let primary = scratch.0.join(".kimi-code");
    let legacy = scratch.0.join(".kimi");
    let dir = legacy.join("sess-9");
    let wire = dir.join("agents").join("main").join("wire.jsonl");
    std::fs::create_dir_all(wire.parent().unwrap()).unwrap();
    std::fs::write(&wire, b"{}").unwrap();

    // 只锚定主 home(旧行为):legacy home 的会话被拒删。
    delete_dir_session_disk_anchored("kimi", &wire, &[primary.clone()]).unwrap();
    assert!(wire.exists());
    // 锚定根与发现同源:删除成功。
    delete_dir_session_disk_anchored("kimi", &wire, &[primary, legacy]).unwrap();
    assert!(!dir.exists());
}

/// Deleting a session must not leave its full transcript behind in the
/// editor's previous-version backup; a refused delete keeps it.
#[test]
fn deleting_a_session_removes_its_editor_backups() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let transcript = scratch.0.join("2026-10-29_sid-one.jsonl");
    let backup = scratch.0.join("2026-10-29_sid-one.jsonl.ccgui-backup");
    std::fs::write(&transcript, "{}\n").unwrap();
    std::fs::write(&backup, "previous transcript").unwrap();
    register_history_source(&db, "omp", "sid-one", &transcript);
    delete_session_blocking(&db, "omp", "sid-one").unwrap();
    assert!(!transcript.exists());
    assert!(!backup.exists());

    // OpenCode tree: hidden metadata and aggregate backups beside the session.
    let project = scratch.0.join("storage/session/proj");
    std::fs::create_dir_all(&project).unwrap();
    let meta = project.join("ses_gone.json");
    std::fs::write(&meta, json!({"id":"ses_gone"}).to_string()).unwrap();
    let hidden = [
        project.join(".ses_gone.json.ccgui-backup"),
        project.join(".ses_gone.ccgui-session.json.ccgui-backup"),
    ];
    for path in &hidden {
        std::fs::write(path, "previous").unwrap();
    }
    let unrelated = project.join(".ses_other.ccgui-session.json.ccgui-backup");
    std::fs::write(&unrelated, "other session").unwrap();
    delete_session_disk("opencode", &meta).unwrap();
    delete_session_backups("opencode", &meta).unwrap();
    assert!(hidden.iter().all(|path| !path.exists()));
    assert!(unrelated.exists());

    // OpenCode SQLite: the JSON aggregate beside opencode.db.
    let address =
        crate::history::opencode_db_session_path(&scratch.0.join("opencode.db"), "ses_db");
    let aggregate = scratch.0.join("opencode.db.ses_db.json.ccgui-backup");
    std::fs::write(&aggregate, "previous").unwrap();
    delete_session_backups("opencode", &address).unwrap();
    assert!(!aggregate.exists());

    // A delete the layout guard refused leaves the source, so the backup stays.
    let kept = scratch.0.join("kept.jsonl");
    let kept_backup = scratch.0.join("kept.jsonl.ccgui-backup");
    std::fs::write(&kept, "{}\n").unwrap();
    std::fs::write(&kept_backup, "previous").unwrap();
    delete_session_backups("omp", &kept).unwrap();
    assert!(kept_backup.exists());

    // Codex's native archive moves only the rollout. Image-original
    // sidecars stay in the original sessions tree and must still be found
    // by the rollout's stable filename when CCGUI deletes the archived row.
    let codex_home = scratch.0.join("codex-home");
    let active_dir = codex_home.join("sessions/2026/11/24");
    std::fs::create_dir_all(&active_dir).unwrap();
    let rollout =
        active_dir.join("rollout-2026-11-24T13-21-15-01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b.jsonl");
    let sidecar = active_dir.join(format!(
        "{}.ccgui-originals-test",
        rollout.file_name().unwrap().to_string_lossy()
    ));
    std::fs::write(&rollout, "{}\n").unwrap();
    std::fs::write(&sidecar, "original image").unwrap();
    let archived_dir = codex_home.join("archived_sessions");
    std::fs::create_dir_all(&archived_dir).unwrap();
    let archived = archived_dir.join(rollout.file_name().unwrap());
    std::fs::rename(&rollout, &archived).unwrap();
    delete_session_disk("codex", &archived).unwrap();
    delete_session_backups("codex", &archived).unwrap();
    assert!(!sidecar.exists());
}

#[test]
fn codex_zst_delete_refuses_transitions_then_cleans_original_backups() {
    use crate::history::scanner::tests::write_zstd_jsonl;
    let scratch = Scratch::new();
    let db = scratch.db();
    let dir = scratch.0.join("sessions");
    let plain = dir.join("rollout-abc.jsonl");
    let packed = dir.join("rollout-abc.jsonl.zst");
    let backup = dir.join("rollout-abc.jsonl.ccgui-backup");
    let images = dir.join("rollout-abc.jsonl.ccgui-originals-test");
    let unrelated = dir.join("rollout-other.jsonl.ccgui-originals-test");
    let meta = r#"{"type":"session_meta","payload":{"id":"abc","cwd":"/ws"}}"#;
    write_zstd_jsonl(&packed, &[meta]);
    std::fs::write(&plain, meta).unwrap();
    for path in [&backup, &images, &unrelated] {
        std::fs::write(path, "private backup").unwrap();
    }
    register_history_source(&db, "codex", "abc", &plain);
    let refuse = || {
        assert_eq!(
            delete_session_blocking(&db, "codex", "abc").unwrap_err(),
            "CCGUI_SESSION_DELETE_REFUSED"
        );
        assert!(session_meta_by_id(&db, "codex", "abc").unwrap().is_some());
        assert!(backup.exists() && images.exists() && unrelated.exists());
    };
    refuse();
    assert!(plain.exists() && packed.exists());
    std::fs::remove_file(&plain).unwrap();
    refuse();
    assert!(packed.exists());
    db.0.lock()
        .execute(
            "UPDATE sessions SET file_path=?1",
            [packed.to_string_lossy()],
        )
        .unwrap();
    std::fs::write(&plain, meta).unwrap();
    refuse();
    std::fs::remove_file(&plain).unwrap();
    write_zstd_jsonl(&packed, &[&meta.replace("abc", "other")]);
    refuse();
    write_zstd_jsonl(&packed, &[meta]);
    delete_session_blocking(&db, "codex", "abc").unwrap();
    assert!(!packed.exists() && !backup.exists() && !images.exists());
    assert!(unrelated.exists());
}

#[test]
fn deleting_a_reverted_codex_session_removes_only_its_own_backups() {
    let scratch = Scratch::new();
    let home = scratch.0.join("codex-home");
    let day = home.join("sessions/2026/11/24");
    std::fs::create_dir_all(&day).unwrap();
    let parent_id = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
    let child_id = "01a20d5d-1111-7000-8000-000000000011";
    let parent = day.join(format!("rollout-2026-11-24T13-21-15-{parent_id}.jsonl"));
    let parent_meta = json!({"type":"session_meta","payload":{"id":parent_id}}).to_string() + "\n";
    std::fs::write(&parent, &parent_meta).unwrap();
    let child = day.join(format!(
        "rollout-2026-11-24T13-22-00-{child_id}_01a20d5d-9999-7000-8000-000000000012.jsonl"
    ));
    let child_meta = json!({
        "type":"session_meta",
        "payload":{
            "id":child_id,
            "history_base":{
                "thread_id":parent_id,
                "end_ordinal_exclusive":1,
                "end_byte_offset":parent_meta.len(),
            }
        }
    })
    .to_string()
        + "\n";
    std::fs::write(&child, child_meta).unwrap();
    let parent_backup = day.join(format!(
        "{}.ccgui-originals-parent",
        parent.file_name().unwrap().to_string_lossy()
    ));
    let child_backup = day.join(format!(
        "{}.ccgui-originals-child",
        child.file_name().unwrap().to_string_lossy()
    ));
    std::fs::write(&parent_backup, "parent original").unwrap();
    std::fs::write(&child_backup, "child original").unwrap();

    delete_session_with_backups(&scratch.db(), "codex", child_id, &child).unwrap();

    assert!(!child.exists());
    assert!(!child_backup.exists());
    assert!(parent.exists());
    assert!(
        parent_backup.exists(),
        "another thread's backup was removed"
    );
}

/// Unknown engines fail loudly instead of silently skipping the disk
/// delete (the silent path is how deleted sessions resurrect).
#[test]
fn delete_unknown_engine_errors() {
    let scratch = Scratch::new();
    let path = scratch.0.join("sess.jsonl");
    std::fs::write(&path, "{}").unwrap();
    assert!(delete_session_disk("future-engine", &path).is_err());
    assert!(path.exists());
}

#[test]
fn opencode_delete_blocking_refusal_keeps_source_and_both_backups() {
    let scratch = Scratch::new();
    let app_db = scratch.db();
    let stray = scratch.0.join("random").join("ses_blocked.json");
    std::fs::create_dir_all(stray.parent().unwrap()).unwrap();
    std::fs::write(&stray, "{\"id\":\"ses_blocked\"}").unwrap();
    let backups = [
        stray.with_file_name(".ses_blocked.json.ccgui-backup"),
        stray.with_file_name(".ses_blocked.ccgui-session.json.ccgui-backup"),
    ];
    for backup in &backups {
        std::fs::write(backup, "previous transcript").unwrap();
    }
    register_history_source(&app_db, "opencode", "ses_blocked", &stray);

    assert_eq!(
        delete_session_blocking(&app_db, "opencode", "ses_blocked").unwrap_err(),
        "CCGUI_SESSION_DELETE_REFUSED"
    );
    assert!(find_session_file_path(&app_db, "opencode", "ses_blocked")
        .unwrap()
        .is_some());

    assert!(stray.exists(), "refused delete removed the source");
    for backup in &backups {
        assert!(
            backup.exists(),
            "refused delete removed {}",
            backup.display()
        );
    }
}

#[test]
fn opencode_delete_blocking_removes_tree_and_sqlite_backups_only_after_delete() {
    let scratch = Scratch::new();
    let app_db = scratch.db();
    let storage = scratch.0.join("data/storage");
    let meta = storage.join("session/proj/ses_ok.json");
    std::fs::create_dir_all(meta.parent().unwrap()).unwrap();
    std::fs::write(&meta, "{\"id\":\"ses_ok\"}").unwrap();
    let tree_backups = [
        meta.with_file_name(".ses_ok.json.ccgui-backup"),
        meta.with_file_name(".ses_ok.ccgui-session.json.ccgui-backup"),
    ];
    for backup in &tree_backups {
        std::fs::write(backup, "previous").unwrap();
    }
    register_history_source(&app_db, "opencode", "ses_ok", &meta);

    delete_session_blocking(&app_db, "opencode", "ses_ok").unwrap();

    assert!(!meta.exists());
    assert!(tree_backups.iter().all(|backup| !backup.exists()));

    let db_path = scratch.0.join("opencode.db");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE session(id TEXT PRIMARY KEY);
         INSERT INTO session VALUES('ses_db');
         INSERT INTO session VALUES('bad');",
    )
    .unwrap();
    drop(conn);
    let address = crate::history::opencode_db_session_path(&db_path, "ses_db");
    let aggregate = db_path.with_file_name("opencode.db.ses_db.json.ccgui-backup");
    std::fs::write(&aggregate, "previous").unwrap();
    register_history_source(&app_db, "opencode", "ses_db", &address);

    delete_session_blocking(&app_db, "opencode", "ses_db").unwrap();

    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let remaining: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM session WHERE id='ses_db'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(remaining, 0);
    assert!(!aggregate.exists());

    let refused = crate::history::opencode_db_session_path(&db_path, "bad");
    let refused_backup = db_path.with_file_name("opencode.db.bad.json.ccgui-backup");
    std::fs::write(&refused_backup, "previous").unwrap();
    register_history_source(&app_db, "opencode", "bad", &refused);

    assert_eq!(
        delete_session_blocking(&app_db, "opencode", "bad").unwrap_err(),
        "CCGUI_SESSION_DELETE_REFUSED"
    );
    assert!(find_session_file_path(&app_db, "opencode", "bad")
        .unwrap()
        .is_some());

    assert!(db_path.exists());
    assert!(refused_backup.exists(), "SQLite refusal removed its backup");
}

#[test]
fn opencode_v2_delete_rolls_back_then_removes_only_v2_and_its_backup() {
    let scratch = Scratch::new();
    let app = scratch.db();
    let file = scratch.path("opencode.db");
    let conn = rusqlite::Connection::open(&file).unwrap();
    conn.execute_batch("CREATE TABLE session(id TEXT PRIMARY KEY);
        INSERT INTO session VALUES('ses_one');
        CREATE TABLE session_v2(id TEXT PRIMARY KEY);
        INSERT INTO session_v2 VALUES('ses_one'),('ses_keep');
        CREATE TABLE session_message(id TEXT PRIMARY KEY,session_id TEXT);
        INSERT INTO session_message VALUES('msg_one','ses_one'),('msg_keep','ses_keep');
        CREATE TABLE session_part(message_id TEXT,session_id TEXT);
        INSERT INTO session_part VALUES('msg_one','ses_one'),('msg_keep','ses_keep');
        CREATE TABLE session_inbox(session_id TEXT REFERENCES session_v2(id) ON DELETE CASCADE);
        INSERT INTO session_inbox VALUES('ses_one'),('ses_keep');
        CREATE TRIGGER fail_delete BEFORE DELETE ON session_v2 BEGIN SELECT RAISE(ABORT,'fail'); END;").unwrap();
    let address = crate::history::opencode_v2_db_session_path(&file, "ses_one");
    register_history_source(&app, "opencode", "ses_one", &address);
    let backup = scratch.path("opencode.db.v2.ses_one.json.ccgui-backup");
    let legacy = scratch.path("opencode.db.ses_one.json.ccgui-backup");
    std::fs::write(&backup, "v2").unwrap();
    std::fs::write(&legacy, "v1").unwrap();
    let delete = || delete_session_blocking(&app, "opencode", "ses_one");
    let count = |table: &str| {
        conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap()
    };
    assert!(delete().is_err());
    assert!(backup.exists());
    assert_eq!(count("session_message"), 2);
    assert_eq!(count("session_part"), 2);
    conn.execute_batch("DROP TRIGGER fail_delete;").unwrap();
    delete().unwrap();
    assert!(!backup.exists());
    assert!(legacy.exists());
    for table in [
        "session",
        "session_v2",
        "session_message",
        "session_part",
        "session_inbox",
    ] {
        assert_eq!(count(table), 1, "{table}");
    }
    assert_eq!(
        conn.query_row("SELECT id FROM session_v2", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "ses_keep"
    );
    assert!(matches!(
        delete_session_disk("opencode", &address).unwrap(),
        DeleteOutcome::AlreadyAbsent
    ));
    assert_eq!(count("session"), 1);
}

#[test]
fn opencode_v2_delete_hides_frozen_copies_across_scans_until_v1_resumes() {
    let scratch = Scratch::new();
    let _guard = HomeGuard::set(&scratch.0);
    let workspace = scratch.path("project");
    let root = workspace.join(".opencode");
    let tree = root.join("storage/session/project");
    std::fs::create_dir_all(&tree).unwrap();
    let file = root.join("opencode.db");
    let conn = rusqlite::Connection::open(&file).unwrap();
    conn.execute_batch(
        "CREATE TABLE session_v2(id TEXT PRIMARY KEY, directory TEXT, parent_id TEXT, time_archived INTEGER, time_updated INTEGER);
         CREATE TABLE session_message(id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER, time_created INTEGER, data TEXT);
         CREATE TABLE session(id TEXT PRIMARY KEY, directory TEXT, time_updated INTEGER);
         CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
         CREATE TABLE part(id TEXT PRIMARY KEY, message_id TEXT, time_created INTEGER, data TEXT);"
    ).unwrap();
    let ws = workspace.to_str().unwrap();
    for id in ["ses_mixed", "ses_tree"] {
        conn.execute(
            "INSERT INTO session_v2 VALUES(?1,?2,NULL,NULL,20)",
            [id, ws],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_message VALUES(?1,?1,'user',1,20,?2)",
            [id, r#"{"text":"new"}"#],
        )
        .unwrap();
        std::fs::write(
            tree.join(format!("{id}.json")),
            serde_json::json!({"id":id,"directory":ws,"time":{"updated":5}}).to_string(),
        )
        .unwrap();
    }
    for id in ["ses_mixed", "ses_keep"] {
        conn.execute("INSERT INTO session VALUES(?1,?2,10)", [id, ws])
            .unwrap();
        conn.execute(
            "INSERT INTO message VALUES(?1,?1,10,?2)",
            [id, r#"{"role":"user"}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES(?1,?1,10,?2)",
            [id, r#"{"type":"text","text":"old"}"#],
        )
        .unwrap();
    }
    let app = scratch.db();
    app.0
        .lock()
        .execute(
            "INSERT INTO workspaces(id,path,name) VALUES('w',?1,'project')",
            [ws],
        )
        .unwrap();
    let scan = |app: &crate::db::Db| crate::history::scanner::scan_with(app, || {}).unwrap();
    scan(&app);
    app.0.lock().execute_batch(
        "CREATE TRIGGER reject_marker BEFORE INSERT ON meta WHEN NEW.key GLOB 'opencode-v2-deleted:*'
         BEGIN SELECT RAISE(ABORT, 'marker failure'); END;",
    ).unwrap();
    assert!(delete_session_blocking(&app, "opencode", "ses_mixed")
        .unwrap_err()
        .contains("marker failure"));
    assert_eq!(
        conn.query_row(
            "SELECT count(*) FROM session_message WHERE session_id='ses_mixed'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    app.0
        .lock()
        .execute_batch("DROP TRIGGER reject_marker")
        .unwrap();
    // 模拟原生提交后备份清理失败。重试时只允许清理对应的备份。
    let backup = root.join("opencode.db.v2.ses_mixed.json.ccgui-backup");
    std::fs::create_dir(&backup).unwrap();
    assert!(delete_session_blocking(&app, "opencode", "ses_mixed")
        .unwrap_err()
        .contains("remove session backup"));
    std::fs::remove_dir(&backup).unwrap();
    std::fs::write(&backup, "retry").unwrap();
    for id in ["ses_mixed", "ses_tree"] {
        assert!(crate::history::is_opencode_v2_address(
            &session_file_path(&app, "opencode", id).unwrap()
        ));
        delete_session_blocking(&app, "opencode", id).unwrap();
    }
    assert!(!backup.exists());
    // 模拟进程在原生提交和本地索引清理之间退出。
    register_history_source(
        &app,
        "opencode",
        "ses_mixed",
        &crate::history::opencode_v2_db_session_path(&file, "ses_mixed"),
    );
    drop(app);
    let app = scratch.db();
    for _ in 0..2 {
        scan(&app);
        assert!(find_session_file_path(&app, "opencode", "ses_mixed")
            .unwrap()
            .is_none());
        assert!(find_session_file_path(&app, "opencode", "ses_tree")
            .unwrap()
            .is_none());
        assert!(session_file_path(&app, "opencode", "ses_keep").is_ok());
    }
    assert!(tree.join("ses_tree.json").exists());
    conn.execute(
        "INSERT INTO session_v2 VALUES('ses_tree',?1,NULL,NULL,30)",
        [ws],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO session_message VALUES('restored','ses_tree','user',1,30,?1)",
        [r#"{"text":"restored"}"#],
    )
    .unwrap();
    scan(&app);
    assert!(crate::history::is_opencode_v2_address(
        &session_file_path(&app, "opencode", "ses_tree").unwrap()
    ));
    assert!(find_session_file_path(&app, "opencode", "ses_mixed")
        .unwrap()
        .is_none());
    assert_eq!(
        conn.execute(
            "UPDATE session SET time_updated=11 WHERE id='ses_mixed'",
            []
        )
        .unwrap(),
        1
    );
    scan(&app);
    assert_eq!(
        session_file_path(&app, "opencode", "ses_mixed").unwrap(),
        crate::history::opencode_db_session_path(&file, "ses_mixed")
    );
}

#[test]
fn opencode_confirmed_source_and_export_cannot_follow_a_migration() {
    let scratch = Scratch::new();
    let app = scratch.db();
    let file = scratch.path("opencode.db");
    let conn = rusqlite::Connection::open(&file).unwrap();
    conn.execute_batch(r#"CREATE TABLE session(id TEXT,directory TEXT,time_updated INTEGER);
        INSERT INTO session VALUES('ses_x','/ws',1);
        CREATE TABLE session_v2(id TEXT PRIMARY KEY,directory TEXT);
        INSERT INTO session_v2 VALUES('ses_x','/other');
        CREATE TABLE session_message(id TEXT,session_id TEXT,type TEXT,seq INTEGER,time_created INTEGER,data TEXT);
        INSERT INTO session_message VALUES('m','ses_x','user',1,1,'{"text":"secret"}');"#).unwrap();
    let old = crate::history::opencode_db_session_path(&file, "ses_x");
    let new = crate::history::opencode_v2_db_session_path(&file, "ses_x");
    register_history_source(&app, "opencode", "ses_x", &old);
    let export = |p: &Path| {
        load_all_session_messages_blocking(&app, "opencode", "ses_x", "/ws", &p.to_string_lossy())
    };
    assert_eq!(export(&old).unwrap_err(), "export_source_mismatch");
    app.0
        .lock()
        .execute("UPDATE sessions SET file_path=?1", [new.to_str().unwrap()])
        .unwrap();
    assert_eq!(export(&new).unwrap_err(), "export_source_mismatch");
    let backup = scratch.path("opencode.db.v2.ses_x.json.ccgui-backup");
    std::fs::write(&backup, "saved").unwrap();
    for (ws, path) in [("/ws", &old), ("/other", &new)] {
        let target =
            serde_json::from_value(serde_json::json!({"workspacePath":ws,"filePath":path}))
                .unwrap();
        assert_eq!(
            delete_confirmed_session(&app, "opencode", "ses_x", Some(target)).unwrap_err(),
            "CCGUI_SESSION_DELETE_REFUSED"
        );
    }
    assert!(backup.exists());
    assert_eq!(
        conn.query_row("SELECT count(*) FROM session,session_v2", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    conn.execute("DELETE FROM session_v2", []).unwrap();
    assert!(delete_session_blocking(&app, "opencode", "ses_x").is_err());
    assert!(backup.exists());
}

#[test]
fn opencode_v2_delete_checks_descendants_and_shared_media() {
    let scratch = Scratch::new();
    let file = scratch.path("opencode.db");
    let conn = rusqlite::Connection::open(&file).unwrap();
    conn.execute_batch("CREATE TABLE session_v2(id TEXT PRIMARY KEY,parent_id TEXT,time_busy INTEGER,time_idle INTEGER);
        INSERT INTO session_v2 VALUES('ses_x',NULL,1,2),('ses_c','ses_x',3,2),('ses_g','ses_c',NULL,NULL),('ses_y',NULL,NULL,NULL);
        CREATE TABLE session_message(id TEXT,session_id TEXT);
        INSERT INTO session_message VALUES('m','ses_c'),('g','ses_g');
        CREATE TABLE blob(hash TEXT PRIMARY KEY);
        CREATE TABLE blob_ref(session_id TEXT,message_id TEXT,hash TEXT);
        INSERT INTO blob VALUES('private'),('shared');
        INSERT INTO blob_ref VALUES('ses_c','m','private'),('ses_g','g','shared'),('ses_y','y','shared');").unwrap();
    let path = crate::history::opencode_v2_db_session_path(&file, "ses_x");
    let delete = || delete_session_disk("opencode", &path);
    assert!(delete().is_err());
    let count = |table: &str| {
        conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap()
    };
    assert_eq!(count("session_v2"), 4);
    assert_eq!(count("blob_ref"), 3);
    conn.execute("UPDATE session_v2 SET time_idle=4", [])
        .unwrap();
    assert!(matches!(delete().unwrap(), DeleteOutcome::Deleted));
    assert_eq!(count("session_v2"), 1);
    assert_eq!(count("session_message"), 0);
    assert_eq!(count("blob_ref"), 1);
    assert_eq!(
        conn.query_row("SELECT hash FROM blob", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "shared"
    );
    assert_eq!(count("blob"), 1);
}
