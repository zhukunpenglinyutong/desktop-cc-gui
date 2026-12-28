use super::*;

#[test]
#[cfg(windows)]
fn windows_agy_keeps_previous_project_when_latest_conversation_changes() {
    let home = scratch_dir("agy-cache-advance");
    let _guard = HomeGuard::set(&home);
    let agy = crate::engine::agy::agy_home();
    let cache = agy.join("cache/last_conversations.json");
    std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
    std::fs::create_dir_all(agy.join("conversations")).unwrap();
    let index = rusqlite::Connection::open(agy.join("conversation_summaries.db")).unwrap();
    index
        .execute_batch(
            "CREATE TABLE conversation_summaries(conversation_id TEXT, workspace_uris TEXT);",
        )
        .unwrap();
    let db_path = home.join("app.db");
    let db = crate::db::Db::open_at(&db_path).unwrap();
    let project = r"D:\Projects\demo";
    let extra = r"E:\Docs";
    register_workspace(&db, "project", Path::new(project));
    register_workspace(&db, "docs", Path::new(extra));
    let add = |id: &str| {
        index
            .execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2)",
                [
                    id,
                    r#"["file:///E:/Docs/manual","file:///D:/Projects/demo"]"#,
                ],
            )
            .unwrap();
        let file = agy.join("conversations").join(format!("{id}.db"));
        rusqlite::Connection::open(file)
            .unwrap()
            .execute_batch(
                "CREATE TABLE steps(idx INTEGER, step_type INTEGER, step_payload BLOB);
                 INSERT INTO steps VALUES (0, 14, X'0A0A120870726F6A65637421');",
            )
            .unwrap();
        std::fs::write(&cache, serde_json::json!({(project):id}).to_string()).unwrap();
    };
    let owners = |db: &crate::db::Db| {
        let conn = db.read();
        let mut stmt = conn.prepare(
                "SELECT workspace_path FROM sessions WHERE engine='agy' AND message_count=1 ORDER BY session_id",
            ).unwrap();
        let rows = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap();
        rows.collect::<rusqlite::Result<Vec<_>>>().unwrap()
    };
    add("a");
    scan_with(&db, || {}).unwrap();
    assert_eq!(owners(&db), [project]);
    drop(db);
    add("b");
    let db = crate::db::Db::open_at(&db_path).unwrap();
    scan_with(&db, || {}).unwrap();
    assert_eq!(owners(&db), [project, project]);

    // Reproduce an older install with a real, but incorrect, cached owner.
    std::fs::write(
        &cache,
        serde_json::json!({(extra):"a", (project):"b"}).to_string(),
    )
    .unwrap();
    scan_with(&db, || {}).unwrap();
    assert_eq!(owners(&db), [extra, project]);
    std::fs::write(&cache, serde_json::json!({(project):"b"}).to_string()).unwrap();
    db.add_granted_root(r"E:\Docs\manual").unwrap();
    db.add_granted_root(r"D:\").unwrap();
    scan_with(&db, || {}).unwrap();
    assert_eq!(owners(&db), [project, project]);
    assert_eq!(scan_with(&db, || {}).unwrap().reparsed, 0);

    // The first GUI launch wins over conflicting summaries and later cache entries.
    db.remember_agy_workspace("a", project).unwrap();
    db.remember_agy_workspace("a", extra).unwrap();
    drop(db);
    std::fs::write(&cache, serde_json::json!({(extra):"a"}).to_string()).unwrap();
    let db = crate::db::Db::open_at(&db_path).unwrap();
    scan_with(&db, || {}).unwrap();
    assert_eq!(owners(&db), [project, project]);
    crate::history::reader::delete_session_blocking(&db, "agy", "a").unwrap();
    assert_eq!(owners(&db), [project]);
    let count: i64 = db
        .read()
        .query_row("SELECT COUNT(*) FROM session_workspaces", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0);
    drop(index);
    drop(db);
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
#[cfg(windows)]
fn windows_agy_owner_changes_scan_signature_without_file_changes() {
    let home = scratch_dir("windows-agy-signature");
    let path = home.join("session.db");
    std::fs::write(&path, b"fixture").unwrap();
    let workspaces = vec![r"D:\".to_string(), r"D:\Projects\demo".to_string()];
    let mut candidate = Candidate {
        engine: "agy",
        path,
        known_id: Some("session".to_string()),
        known_workspace: Some(workspaces[0].clone()),
    };

    let (old_stats, old_signature) = stat_all(&workspaces, std::slice::from_ref(&candidate), "");
    candidate.known_workspace = Some(workspaces[1].clone());
    let (new_stats, new_signature) = stat_all(&workspaces, &[candidate], "");

    assert_eq!(old_stats, new_stats);
    assert_ne!(old_signature, new_signature);
    std::fs::remove_dir_all(home).unwrap();
}
