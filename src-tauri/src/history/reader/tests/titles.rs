use super::*;

#[test]
fn rename_session_requires_existing_row_and_persists_title() {
    let home = scratch_dir("rename");
    {
        let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
        assert_eq!(
            rename_session_in(&db, "qoder", "missing", "title"),
            Err("CCGUI_SESSION_NOT_FOUND".to_string())
        );
        db.0.lock().execute(
                "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms)
                 VALUES('qoder', 'sid', '/ws', '/ws/sid.jsonl', 1, 1)", [],
            ).unwrap();
        assert!(rename_session_in(&db, "claude", "sid", "wrong engine").is_err());
        rename_session_in(&db, "qoder", "sid", "  新标题  ").unwrap();
        rename_session_in(&db, "qoder", "sid", "新标题").unwrap();
        assert_eq!(
            list_sessions_from(&db).unwrap()[0].custom_title.as_deref(),
            Some("新标题")
        );
    }
    {
        let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
        assert_eq!(
            list_sessions_from(&db).unwrap()[0].custom_title.as_deref(),
            Some("新标题")
        );
        rename_session_in(&db, "qoder", "sid", "   ").unwrap();
        assert_eq!(list_sessions_from(&db).unwrap()[0].custom_title, None);
    }
    std::fs::remove_dir_all(&home).unwrap();
}

#[test]
fn codex_rename_only_retires_a_local_override_after_native_success() {
    let scratch = Scratch::new();
    let _guard = crate::history::scanner::tests::HomeGuard::set(&scratch.0);
    let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
    let home = scratch.0.join(".codex");
    let path = home.join("sessions/rollout-id.jsonl.zst");
    db.0.lock().execute(
        "INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms,title,custom_title)
         VALUES('codex','id','/ws',?1,8,10,'old','local')",
        [path.to_string_lossy()],
    ).unwrap();
    assert_eq!(
        rename_codex_in(&db, "missing", "abc", |_, _, _| unreachable!()).unwrap_err(),
        "CCGUI_SESSION_NOT_FOUND"
    );
    let rejected = rename_codex_in(&db, "id", "new", |_, _, _| Err("unsupported".into()));
    assert!(rejected
        .unwrap_err()
        .starts_with("CCGUI_CODEX_RENAME_FAILED:"));
    let current = || session_meta_by_id(&db, "codex", "id").unwrap().unwrap();
    assert_eq!(current().custom_title.as_deref(), Some("local"));
    assert_eq!(current().title, "old");
    rename_codex_in(&db, "id", "new😀", |root, id, name| {
        assert_eq!((root, id, name), (home.as_path(), "id", "new😀"));
        assert_eq!(current().title, "old");
        Ok(())
    })
    .unwrap();
    assert_eq!(current().custom_title, None);
    assert_eq!(current().title, "new😀");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("session_index.jsonl"),
        r#"{"id":"id","thread_name":"next"}"#,
    )
    .unwrap();
    assert!(crate::history::codex_titles::sync(&db).unwrap());
    assert_eq!(current().title, "next");
    db.0.lock()
        .execute("UPDATE sessions SET custom_title='legacy'", [])
        .unwrap();
    rename_session_in(&db, "codex", "id", " ").unwrap();
    assert_eq!(current().custom_title, None);
    assert_eq!(current().title, "next");
    let moved = rename_codex_in(&db, "id", "later", |_, _, _| {
        db.0.lock()
            .execute("UPDATE sessions SET file_path='other'", [])
            .unwrap();
        Ok(())
    });
    assert!(moved
        .unwrap_err()
        .starts_with("CCGUI_CODEX_TITLE_INDEX_FAILED:"));
    assert_eq!(current().title, "next");
    assert!(rename_codex_in(&db, "id", "different home", |_, _, _| unreachable!()).is_err());
}

#[test]
fn claude_rename_scan_and_delete_roundtrip() {
    let home = scratch_dir("claude-roundtrip");
    let _guard = crate::history::scanner::tests::HomeGuard::set(&home);
    std::env::set_var("CLAUDE_CONFIG_DIR", &home);
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let project = home
        .join("projects")
        .join(crate::history::claude_encode_project_path(
            &workspace.to_string_lossy(),
        ));
    std::fs::create_dir_all(&project).unwrap();
    let path = project.join("sid.jsonl");
    std::fs::write(
        &path,
        "{\"type\":\"user\",\"message\":{\"content\":\"first\"}}\n",
    )
    .unwrap();
    let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
    db.0.lock()
        .execute(
            "INSERT INTO workspaces(id,path,name) VALUES('w',?1,'ws')",
            [workspace.to_string_lossy().as_ref()],
        )
        .unwrap();
    crate::history::scanner::scan_with(&db, || {}).unwrap();
    let title_path = project.join("sid/custom-title.json");
    std::fs::create_dir_all(title_path.parent().unwrap()).unwrap();
    std::fs::write(&title_path, r#"{"customTitle":"sidecar old"}"#).unwrap();
    crate::history::scanner::scan_with(&db, || {}).unwrap();
    assert_eq!(
        list_sessions_from(&db).unwrap()[0].custom_title.as_deref(),
        Some("sidecar old")
    );
    std::fs::write(&title_path, r#"{"customTitle":"sidecar changed longer"}"#).unwrap();
    crate::history::scanner::scan_with(&db, || {}).unwrap();
    assert_eq!(
        list_sessions_from(&db).unwrap()[0].custom_title.as_deref(),
        Some("sidecar changed longer")
    );
    rename_session_in(&db, "claude", "sid", "GUI标题😀").unwrap();
    assert_eq!(
        crate::history::claude_sessions::read_title(&path)
            .unwrap()
            .as_deref(),
        Some("GUI标题😀")
    );
    // CLI 追加新标题后，扫描必须覆盖先前的 GUI 自定义标题。
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    writeln!(
        file,
        "{{\"type\":\"custom-title\",\"customTitle\":\"CLI新标题\",\"sessionId\":\"sid\"}}"
    )
    .unwrap();
    drop(file);
    crate::history::scanner::scan_with(&db, || {}).unwrap();
    assert_eq!(
        list_sessions_from(&db).unwrap()[0].custom_title.as_deref(),
        Some("CLI新标题")
    );
    assert_eq!(
        crate::history::scanner::scan_with(&db, || {})
            .unwrap()
            .reparsed,
        0
    );
    rename_session_in(&db, "claude", "sid", " ").unwrap();
    crate::history::scanner::scan_with(&db, || {}).unwrap();
    let sessions = list_sessions_from(&db).unwrap();
    assert_eq!(sessions[0].custom_title, None);
    assert_eq!(sessions[0].title, "first");
    assert_eq!(sessions[0].message_count, 1);
    delete_session_blocking(&db, "claude", "sid").unwrap();
    assert!(!path.exists());
    assert!(!project.join("sid").exists());
    crate::history::scanner::scan_with(&db, || {}).unwrap();
    assert!(list_sessions_from(&db).unwrap().is_empty());
    drop(db);
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn claude_delete_removes_sidecar_directory_and_keeps_row_on_failure() {
    let home = scratch_dir("claude-delete");
    let _guard = crate::history::scanner::tests::HomeGuard::set(&home);
    std::env::set_var("CLAUDE_CONFIG_DIR", &home);
    let project = home.join("projects/project");
    std::fs::create_dir_all(&project).unwrap();
    let path = project.join("sid.jsonl");
    std::fs::write(&path, "transcript").unwrap();
    let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
    db.0.lock().execute("INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms) VALUES('claude','sid','/ws',?1,1,1)", [path.to_string_lossy().as_ref()]).unwrap();
    std::fs::write(project.join("sid"), "invalid directory").unwrap();
    assert!(delete_session_blocking(&db, "claude", "sid").is_err());
    assert!(path.exists());
    assert_eq!(list_sessions_from(&db).unwrap().len(), 1);
    std::fs::remove_file(project.join("sid")).unwrap();
    crate::history::claude_sessions::rename(&path, "title").unwrap();
    delete_session_blocking(&db, "claude", "sid").unwrap();
    assert!(!project.join("sid").exists());
    assert!(!path.exists());
    assert!(list_sessions_from(&db).unwrap().is_empty());
    drop(db);
    std::fs::remove_dir_all(home).unwrap();
}
