use super::*;

fn claude_index_fixture(
    tag: &str,
) -> (
    Scratch,
    crate::history::scanner::tests::HomeGuard,
    crate::db::Db,
    PathBuf,
) {
    let scratch = Scratch::new();
    let guard = crate::history::scanner::tests::HomeGuard::set(&scratch.0);
    let workspace = scratch.0.join(tag);
    std::fs::create_dir_all(&workspace).unwrap();
    let path = scratch
        .0
        .join(".claude/projects")
        .join(crate::history::claude_encode_project_path(
            &workspace.to_string_lossy(),
        ))
        .join("sid.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        "{\"type\":\"user\",\"message\":{\"content\":\"first\"}}\n",
    )
    .unwrap();
    let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
    db.0.lock()
        .execute(
            "INSERT INTO workspaces(id,path,name) VALUES('w',?1,'ws')",
            [workspace.to_string_lossy().as_ref()],
        )
        .unwrap();
    (scratch, guard, db, path)
}

#[cfg(unix)]
#[test]
fn claude_unreadable_unindexed_transcript_keeps_scan_cache() {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    let (_scratch, _guard, db, path) = claude_index_fixture("unreadable-unindexed");
    let bad = path.with_file_name("bad.jsonl");
    std::fs::write(
        &bad,
        "{\"type\":\"user\",\"message\":{\"content\":\"bad\"}}\n",
    )
    .unwrap();
    let permissions = std::fs::metadata(&bad).unwrap().permissions();
    std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o000)).unwrap();
    assert!(std::fs::File::open(&bad).is_err(), "夹具必须确实不可读");

    let reparsed: Vec<_> = (0..3)
        .map(|_| {
            crate::history::scanner::scan_with(&db, || {})
                .unwrap()
                .reparsed
        })
        .collect();
    let version: Option<String> =
        db.0.lock()
            .query_row(
                "SELECT value FROM meta WHERE key='title_version'",
                [],
                |row| row.get(0),
            )
            .optional()
            .unwrap();
    let signature: Option<String> =
        db.0.lock()
            .query_row(
                "SELECT value FROM meta WHERE key='stat_signature'",
                [],
                |row| row.get(0),
            )
            .optional()
            .unwrap();
    std::fs::set_permissions(&bad, permissions).unwrap();

    assert_eq!(
        reparsed,
        vec![1, 0, 0],
        "未入库文件失败不能让健康会话反复重解析"
    );
    assert_eq!(
        version.as_deref(),
        Some(crate::history::scanner::TITLE_VERSION)
    );
    assert!(signature.is_some_and(|value| !value.is_empty()));
    assert_eq!(list_sessions_from(&db).unwrap().len(), 1);
    // 文件可读且内容变化后仍能入库，不把跳过状态永久固化。
    std::fs::OpenOptions::new()
        .append(true)
        .open(&bad)
        .unwrap()
        .write_all(b"\n")
        .unwrap();
    assert_eq!(
        crate::history::scanner::scan_with(&db, || {})
            .unwrap()
            .reparsed,
        1
    );
    assert_eq!(list_sessions_from(&db).unwrap().len(), 2);
    assert_eq!(
        crate::history::scanner::scan_with(&db, || {})
            .unwrap()
            .reparsed,
        0
    );
}

#[cfg(unix)]
#[test]
fn claude_unreadable_stale_transcript_retries_migration() {
    use std::os::unix::fs::PermissionsExt;

    let (_scratch, _guard, db, path) = claude_index_fixture("unreadable-stale");
    crate::history::scanner::scan_with(&db, || {}).unwrap();
    db.0.lock()
        .execute("UPDATE sessions SET custom_title='保留名称'", [])
        .unwrap();
    db.0.lock()
        .execute("UPDATE meta SET value='11' WHERE key='title_version'", [])
        .unwrap();
    let permissions = std::fs::metadata(&path).unwrap().permissions();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    assert!(std::fs::File::open(&path).is_err(), "夹具必须确实不可读");

    let first = crate::history::scanner::scan_with(&db, || {}).unwrap();
    let second = crate::history::scanner::scan_with(&db, || {}).unwrap();
    let pending: String =
        db.0.lock()
            .query_row(
                "SELECT value FROM meta WHERE key='title_version'",
                [],
                |row| row.get(0),
            )
            .unwrap();
    std::fs::set_permissions(&path, permissions).unwrap();

    assert_eq!((first.reparsed, second.reparsed), (0, 0));
    assert_eq!(pending, "11", "已入库的过期会话读取失败时仍需阻止迁移完成");
    assert_eq!(
        list_sessions_from(&db).unwrap()[0].custom_title.as_deref(),
        Some("保留名称")
    );
    assert_eq!(
        crate::history::scanner::scan_with(&db, || {})
            .unwrap()
            .reparsed,
        1
    );
    let completed: String =
        db.0.lock()
            .query_row(
                "SELECT value FROM meta WHERE key='title_version'",
                [],
                |row| row.get(0),
            )
            .unwrap();
    assert_eq!(completed, crate::history::scanner::TITLE_VERSION);
    assert_eq!(
        list_sessions_from(&db).unwrap()[0].custom_title.as_deref(),
        Some("保留名称")
    );
    assert_eq!(
        crate::history::scanner::scan_with(&db, || {})
            .unwrap()
            .reparsed,
        0
    );
}

#[test]
fn claude_old_database_migration_preserves_local_name_until_native_name_changes() {
    let (scratch, _guard, db, path) = claude_index_fixture("migration");
    crate::history::scanner::scan_with(&db, || {}).unwrap();
    db.0.lock()
        .execute("UPDATE sessions SET custom_title='legacy GUI title'", [])
        .unwrap();
    // 模拟旧数据库，保留已有会话与本地名称；重开必须幂等补列。
    db.0.lock().execute_batch("ALTER TABLE sessions DROP COLUMN native_title; ALTER TABLE sessions DROP COLUMN native_title_signature;").unwrap();
    drop(db);
    crate::history::claude_sessions::append_title(&path, "old native title").unwrap();
    let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
    crate::history::scanner::scan_with(&db, || {}).unwrap();
    assert_eq!(
        list_sessions_from(&db).unwrap()[0].custom_title.as_deref(),
        Some("legacy GUI title")
    );
    crate::history::claude_sessions::append_title(&path, "new CLI title").unwrap();
    crate::history::scanner::scan_with(&db, || {}).unwrap();
    assert_eq!(
        list_sessions_from(&db).unwrap()[0].custom_title.as_deref(),
        Some("new CLI title")
    );
    let signature: String =
        db.0.lock()
            .query_row("SELECT accepted_frames_signature FROM sessions", [], |r| {
                r.get(0)
            })
            .unwrap();
    assert_eq!(signature, "", "原生标题不得污染消息帧身份签名");
}

#[test]
fn claude_first_cli_rename_after_observing_no_native_title_replaces_legacy_gui_name() {
    let (scratch, _guard, db, path) = claude_index_fixture("first-cli-rename");
    crate::history::scanner::scan_with(&db, || {}).unwrap();
    db.0.lock()
        .execute("UPDATE sessions SET custom_title='legacy GUI title'", [])
        .unwrap();
    db.0.lock().execute_batch("ALTER TABLE sessions DROP COLUMN native_title; ALTER TABLE sessions DROP COLUMN native_title_signature;").unwrap();
    drop(db);
    let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
    // 首次迁移观测到没有原生标题，也应记录为已观测状态。
    crate::history::scanner::scan_with(&db, || {}).unwrap();
    assert_eq!(
        list_sessions_from(&db).unwrap()[0].custom_title.as_deref(),
        Some("legacy GUI title")
    );
    crate::history::claude_sessions::append_title(&path, "first CLI title").unwrap();
    crate::history::scanner::scan_with(&db, || {}).unwrap();
    assert_eq!(
        list_sessions_from(&db).unwrap()[0].custom_title.as_deref(),
        Some("first CLI title")
    );
}

#[test]
fn claude_sidecar_removal_clears_imported_title_without_changing_messages() {
    let (_scratch, _guard, db, path) = claude_index_fixture("sidecar-removal");
    let title_path = path.with_extension("").join("custom-title.json");
    std::fs::create_dir_all(title_path.parent().unwrap()).unwrap();
    std::fs::write(&title_path, r#"{"customTitle":"CLI title"}"#).unwrap();
    crate::history::scanner::scan_with(&db, || {}).unwrap();
    assert_eq!(
        list_sessions_from(&db).unwrap()[0].custom_title.as_deref(),
        Some("CLI title")
    );
    assert_eq!(crate::history::search::index_pending(&db).unwrap(), 1);
    let hits = crate::history::search::search(&db, "first", None, None)
        .unwrap()
        .hits;
    assert_eq!(hits[0].custom_title.as_deref(), Some("CLI title"));
    std::fs::remove_file(&title_path).unwrap();
    crate::history::scanner::scan_with(&db, || {}).unwrap();
    let sessions = list_sessions_from(&db).unwrap();
    assert_eq!(sessions[0].custom_title, None);
    assert_eq!(sessions[0].message_count, 1);
    assert_eq!(sessions[0].title, "first");
    assert_eq!(
        crate::history::scanner::scan_with(&db, || {})
            .unwrap()
            .reparsed,
        0
    );
    assert_eq!(
        crate::history::search::index_pending(&db).unwrap(),
        0,
        "标题副本变化不重建正文搜索索引"
    );
    let hits = crate::history::search::search(&db, "first", None, None)
        .unwrap()
        .hits;
    assert_eq!(hits[0].custom_title, None);
    delete_session_blocking(&db, "claude", "sid").unwrap();
    assert!(crate::history::search::search(&db, "first", None, None)
        .unwrap()
        .hits
        .is_empty());
}

#[cfg(unix)]
#[test]
fn claude_failed_title_read_retries_even_when_repaired_stat_is_identical() {
    let (_scratch, _guard, db, path) = claude_index_fixture("retry");
    crate::history::scanner::scan_with(&db, || {}).unwrap();
    let title_path = path.with_extension("").join("custom-title.json");
    std::fs::create_dir_all(&title_path).unwrap();
    let metadata = std::fs::metadata(&title_path).unwrap();
    let signature = crate::history::claude_sessions::title_signature(&path);
    assert_eq!(
        crate::history::scanner::scan_with(&db, || {})
            .unwrap()
            .reparsed,
        1
    );
    assert_eq!(
        list_sessions_from(&db).unwrap()[0].message_count,
        1,
        "可选标题损坏不能阻断正文索引"
    );
    std::fs::remove_dir(&title_path).unwrap();
    let mut title = r#"{"customTitle":"retry"}"#.to_string();
    assert!(metadata.len() >= title.len() as u64);
    title.push_str(&" ".repeat(metadata.len() as usize - title.len()));
    std::fs::write(&title_path, title).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&title_path)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(metadata.modified().unwrap()))
        .unwrap();
    assert_eq!(
        crate::history::claude_sessions::title_signature(&path),
        signature
    );
    assert_eq!(
        crate::history::scanner::scan_with(&db, || {})
            .unwrap()
            .reparsed,
        1
    );
    assert_eq!(
        list_sessions_from(&db).unwrap()[0].custom_title.as_deref(),
        Some("retry")
    );
}

#[test]
fn claude_corrupt_optional_title_preserves_name_and_updates_messages_without_global_reparse() {
    let (_scratch, _guard, db, path) = claude_index_fixture("optional-metadata");
    let title_path = path.with_extension("").join("custom-title.json");
    std::fs::create_dir_all(title_path.parent().unwrap()).unwrap();
    std::fs::write(&title_path, r#"{"customTitle":"old title"}"#).unwrap();
    crate::history::scanner::scan_with(&db, || {}).unwrap();
    std::fs::write(&title_path, "invalid JSON").unwrap();
    use std::io::Write;
    writeln!(
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap(),
        "{{\"type\":\"assistant\",\"message\":{{\"content\":\"new reply\"}}}}"
    )
    .unwrap();
    // 同时模拟升级：可选标题失败不应让其他会话每轮全量重扫。
    db.0.lock()
        .execute("DELETE FROM meta WHERE key='title_version'", [])
        .unwrap();
    let other = path.with_file_name("other.jsonl");
    std::fs::write(
        &other,
        "{\"type\":\"user\",\"message\":{\"content\":\"other\"}}\n",
    )
    .unwrap();
    assert_eq!(
        crate::history::scanner::scan_with(&db, || {})
            .unwrap()
            .reparsed,
        2
    );
    let sessions = list_sessions_from(&db).unwrap();
    let current = sessions.iter().find(|s| s.session_id == "sid").unwrap();
    assert_eq!(current.custom_title.as_deref(), Some("old title"));
    assert_eq!(current.message_count, 2);
    assert_eq!(
        crate::history::scanner::scan_with(&db, || {})
            .unwrap()
            .reparsed,
        1
    );
    std::fs::write(&title_path, r#"{"customTitle":"repaired title"}"#).unwrap();
    crate::history::scanner::scan_with(&db, || {}).unwrap();
    let sessions = list_sessions_from(&db).unwrap();
    assert_eq!(
        sessions
            .iter()
            .find(|s| s.session_id == "sid")
            .unwrap()
            .custom_title
            .as_deref(),
        Some("repaired title")
    );
    assert_eq!(
        crate::history::scanner::scan_with(&db, || {})
            .unwrap()
            .reparsed,
        0
    );
}

#[test]
fn claude_wrong_file_identity_is_rejected_and_database_failure_is_explicit() {
    let (_scratch, _guard, db, path) = claude_index_fixture("identity");
    crate::history::scanner::scan_with(&db, || {}).unwrap();
    db.0.lock()
        .execute("UPDATE sessions SET session_id='wrong'", [])
        .unwrap();
    assert!(rename_session_in(&db, "claude", "wrong", "new").is_err());
    assert!(delete_session_blocking(&db, "claude", "wrong").is_err());
    assert!(path.exists());
    db.0.lock()
        .execute("UPDATE sessions SET session_id='sid'", [])
        .unwrap();
    rename_session_in(&db, "claude", "sid", "old").unwrap();
    db.0.lock().execute_batch("CREATE TRIGGER fail_title_update BEFORE UPDATE ON sessions BEGIN SELECT RAISE(ABORT, 'injected database failure'); END;").unwrap();
    let error = rename_session_in(&db, "claude", "sid", "committed native title").unwrap_err();
    assert!(error.starts_with("CCGUI_SESSION_TITLE_INDEX_FAILED:"));
    assert_eq!(
        crate::history::claude_sessions::read_title(&path)
            .unwrap()
            .as_deref(),
        Some("committed native title")
    );
    db.0.lock()
        .execute_batch("DROP TRIGGER fail_title_update;")
        .unwrap();
    crate::history::scanner::scan_with(&db, || {}).unwrap();
    assert_eq!(
        list_sessions_from(&db).unwrap()[0].custom_title.as_deref(),
        Some("committed native title")
    );
}

#[test]
fn claude_native_mutation_excludes_running_launching_and_other_saves() {
    let processes = crate::engine::ProcessRegistry::default();
    let entry = crate::engine::ChildEntry {
        child: None,
        pid: 0,
        run_id: "run".into(),
        killed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        reader_abort: Arc::new(std::sync::OnceLock::new()),
        stdin: None,
        questions: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        plans: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
    };
    processes.insert("sid".into(), entry);
    let called = std::cell::Cell::new(false);
    let result = with_native_session_mutation(&processes, "claude", "sid", || {
        called.set(true);
        Ok(())
    });
    assert!(result
        .unwrap_err()
        .starts_with("CCGUI_SESSION_NATIVE_BUSY:"));
    assert!(!called.get());
    assert!(with_native_session_mutation(&processes, "pi", "sid", || Ok(())).is_ok());
    processes.remove_run_if_pid("run", 0);
    let edit = processes.begin_session_edit("sid").unwrap();
    assert!(with_native_session_mutation(&processes, "claude", "sid", || Ok(())).is_err());
    drop(edit);
    with_native_session_mutation(&processes, "claude", "sid", || {
        assert!(processes.ensure_session_not_editing(Some("sid")).is_err());
        Ok(())
    })
    .unwrap();
    assert!(processes.ensure_session_not_editing(Some("sid")).is_ok());
}
