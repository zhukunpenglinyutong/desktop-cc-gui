use super::*;
use crate::history::scanner::tests::scratch_dir;

#[test]
fn windows_agy_revoked_project_is_not_new_evidence_for_an_old_session() {
    let home = scratch_dir("agy-revoked-project");
    let db_path = home.join("app.db");
    // Upgrade an existing workspaces table, then reopen after revoking.
    rusqlite::Connection::open(&db_path).unwrap().execute_batch(
            "CREATE TABLE workspaces(id TEXT PRIMARY KEY, path TEXT UNIQUE NOT NULL,
                name TEXT NOT NULL, last_opened_at INTEGER);
             INSERT INTO workspaces(id,path,name) VALUES('p','D:/Projects/demo','demo'),('e','E:/Docs','docs');"
        ).unwrap();
    let db = crate::db::Db::open_at(&db_path).unwrap();
    let project = PathBuf::from("D:/Projects/demo");
    let docs = PathBuf::from("E:/Docs");
    let src = project.join("src");
    let owner = |path: &Path| [&project, &docs].into_iter().find(|w| path.starts_with(w));
    db.0.lock().execute_batch(
            "INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms,created_at)
             VALUES('agy','old','D:/Projects/demo','a.db',1,1,1);"
        ).unwrap();
    db.add_granted_root(&src.to_string_lossy()).unwrap();
    let grant = r"e:\DOCS\";
    db.add_granted_root(grant).unwrap();
    let owner_for = |db: &crate::db::Db, id: &str| {
        let hints = AgyWorkspaces::load(db).unwrap();
        hints.summary_owner(id, [src.clone(), docs.clone()].into_iter(), owner)
    };
    assert_eq!(owner_for(&db, "old"), Some(&project));
    db.remove_granted_root(grant).unwrap();
    drop(db);
    let db = crate::db::Db::open_at(&db_path).unwrap();
    assert_eq!(owner_for(&db, "old"), Some(&project));
    assert_eq!(db.granted_roots().unwrap(), [src.to_string_lossy()]);
    // The new session has no such grant. Keep correcting an incorrect
    // ancestor-only index using its single direct project.
    db.0.lock().execute_batch(
            "INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms,created_at)
             SELECT 'agy','new','D:/Projects/demo','b.db',1,agy_revoked_at+1,agy_revoked_at+1
             FROM workspaces WHERE id='e';"
        ).unwrap();
    assert_eq!(owner_for(&db, "new"), Some(&docs));
    assert_eq!(owner_for(&db, "unindexed"), Some(&docs));
    db.add_granted_root(r"\\?\D:\PROJECTS\demo\").unwrap();
    let hints = AgyWorkspaces::load(&db).unwrap();
    let manual = docs.join("manual");
    for paths in [[&manual, &project], [&project, &manual]] {
        assert_eq!(
            hints.summary_owner("unindexed", paths.into_iter().cloned(), owner),
            Some(&project),
        );
    }
    drop(db);
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn windows_agy_skips_invalid_workspace_rows_and_keeps_valid_bindings() {
    let home = scratch_dir("agy-invalid-workspace");
    let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
    db.0.lock().execute_batch(
            "INSERT INTO workspaces(id,path,name) VALUES('p','D:/demo','demo');
             INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms) VALUES
                ('agy','bad',X'ff','bad.db',1,1), ('agy','good','D:/demo','good.db',1,1);
             INSERT INTO session_workspaces(engine,session_id,workspace_path) VALUES('agy',X'ff','D:/demo');"
        ).unwrap();
    db.remember_agy_workspace("good", r"\\?\d:\DEMO\").unwrap();
    let hints = AgyWorkspaces::load(&db).unwrap();
    assert_eq!(hints.launched.len(), 1);
    assert_eq!(hints.launched["good"], PathBuf::from("D:/demo"));
    assert_eq!(hints.indexed.len(), 1);
    assert!(hints.indexed.contains_key("good"));
    drop(db);
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn windows_agy_grant_changes_do_not_move_an_indexed_project() {
    let project = PathBuf::from(r"D:\Projects\demo");
    let docs = PathBuf::from(r"E:\Docs");
    let manual = docs.join("manual");
    let src = project.join("src");
    let mut hints = AgyWorkspaces::default();
    hints
        .indexed
        .insert("a".into(), (agy_path_key(&project), 1));
    let owner = |path: &Path| [&project, &docs].into_iter().find(|w| path.starts_with(w));
    for cwd in [&project, &src] {
        for grants in [vec![cwd, &manual], vec![cwd], vec![], vec![&manual]] {
            hints.granted = grants.into_iter().map(|p| agy_path_key(p)).collect();
            for paths in [[cwd, &manual], [&manual, cwd]] {
                assert_eq!(
                    hints.summary_owner("a", paths.into_iter().cloned(), owner),
                    Some(&project),
                    "cwd={cwd:?}, grants={:?}",
                    hints.granted
                );
            }
        }
    }
}

#[test]
fn windows_agy_discovers_bound_files_before_the_first_summary() {
    let home = scratch_dir("agy-bound-only");
    let conversations = home.join("conversations");
    std::fs::create_dir_all(&conversations).unwrap();
    let project = PathBuf::from(r"D:\Projects\demo");
    let mut hints = AgyWorkspaces::default();
    for id in ["a", "missing", "../outside"] {
        hints.launched.insert(id.into(), project.clone());
    }
    hints
        .launched
        .insert("removed".into(), project.join("removed"));
    for name in ["a.db", "missing.db-wal", "../outside.db", "removed.db"] {
        std::fs::File::create(conversations.join(name)).unwrap();
    }
    let files = discover_agy_in(&home, std::slice::from_ref(&project), Some(&hints));
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].session_id, "a");
    assert_eq!(files[0].file_path, conversations.join("a.db"));
    assert_eq!(Path::new(&files[0].workspace_path), project);
    hints
        .launched
        .insert("a".into(), PathBuf::from(r"\\?\d:\projects\DEMO\"));
    let files = discover_agy_in(&home, std::slice::from_ref(&project), Some(&hints));
    assert_eq!(files.len(), 1);
    assert_eq!(Path::new(&files[0].workspace_path), project);
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
#[cfg(windows)]
fn windows_agy_discovers_drive_uris_and_prefers_the_cached_project() {
    let home = scratch_dir("windows-agy-discovery");
    let conversations = home.join("conversations");
    std::fs::create_dir_all(&conversations).unwrap();
    std::fs::create_dir_all(home.join("cache")).unwrap();
    let root = PathBuf::from(r"D:\");
    let project = PathBuf::from(r"D:\Projects\中文 demo");
    let extra = PathBuf::from(r"E:\shared");
    let conn = rusqlite::Connection::open(home.join("conversation_summaries.db")).unwrap();
    conn.execute(
        "CREATE TABLE conversation_summaries (conversation_id TEXT, workspace_uris TEXT)",
        [],
    )
    .unwrap();
    let project_uri = "file:///D:/Projects/%E4%B8%AD%E6%96%87%20demo";
    for (id, uris) in [
        ("uri-only", vec![project_uri]),
        ("cached", vec!["file:///E:/shared", project_uri]),
        ("missing", vec![project_uri]),
    ] {
        conn.execute(
            "INSERT INTO conversation_summaries VALUES (?1, ?2)",
            rusqlite::params![id, serde_json::to_string(&uris).unwrap()],
        )
        .unwrap();
    }
    drop(conn);
    for file in ["uri-only.db", "cached.db", "fallback.db", "missing.db-wal"] {
        std::fs::File::create(conversations.join(file)).unwrap();
    }
    let cwd = project.to_string_lossy();
    let cached = serde_json::json!({
        (cwd.as_ref()): "cached",
        "D:\\Projects\\中文 demo\\src": "fallback",
    });
    std::fs::write(
        home.join("cache").join("last_conversations.json"),
        cached.to_string(),
    )
    .unwrap();

    for workspaces in [
        [root.clone(), extra.clone(), project.clone()],
        [project.clone(), extra.clone(), root],
    ] {
        let files = discover_agy_in(&home, &workspaces, Some(&AgyWorkspaces::default()));
        let mut ids: Vec<_> = files.iter().map(|file| file.session_id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, ["cached", "fallback", "uri-only"]);
        assert!(files
            .iter()
            .all(|file| Path::new(&file.workspace_path) == project));
    }
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
#[cfg(not(windows))]
fn agy_file_uri_retains_posix_root() {
    assert_eq!(
        file_uri_path("file:///tmp/a%20b"),
        Some(PathBuf::from("/tmp/a b"))
    );
    assert_eq!(
        file_uri_path("file:///D:/Projects/demo"),
        Some(PathBuf::from("/D:/Projects/demo"))
    );
}

#[test]
fn unreadable_agy_summary_preserves_cached_owner_and_skips_missing_transcript() {
    let home = scratch_dir("agy-summary-fallback");
    let root = home.join("project");
    let subdir = root.join("subdir");
    std::fs::create_dir_all(home.join("cache")).unwrap();
    std::fs::create_dir_all(home.join("conversations")).unwrap();
    std::fs::write(home.join("conversation_summaries.db"), b"malformed").unwrap();
    std::fs::write(home.join("conversations/session.db"), b"").unwrap();
    let cache = serde_json::json!({
        (root.to_str().unwrap()): "missing",
        (subdir.to_str().unwrap()): "session",
    });
    std::fs::write(
        home.join("cache/last_conversations.json"),
        cache.to_string(),
    )
    .unwrap();
    let sessions = discover_agy_in(&home, &[root, subdir.clone()], None);
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].session_id, "session");
    assert_eq!(sessions[0].workspace_path, subdir.to_string_lossy());
    std::fs::remove_dir_all(&home).unwrap();
}
