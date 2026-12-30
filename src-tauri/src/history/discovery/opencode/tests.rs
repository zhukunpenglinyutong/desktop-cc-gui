use super::*;
use crate::history::scanner::tests::{scratch_dir, HomeGuard};

/// OpenCode session metadata jsons are matched to the workspace by their
/// `directory` field; the project dir name is a content hash.
#[test]
fn discover_opencode_matches_directory_field() {
    let home = scratch_dir("discover-opencode");
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let project = home.join(".local/share/opencode/storage/session/b8119e41");
    std::fs::create_dir_all(&project).unwrap();
    let session = |id: &str, directory: &str| {
        serde_json::json!({
            "id": id, "projectID": "b8119e41", "directory": directory,
            "title": "t", "time": {"created": 1, "updated": 2}
        })
        .to_string()
    };
    std::fs::write(
        project.join("ses_a.json"),
        session("ses_a", &workspace.to_string_lossy()),
    )
    .unwrap();
    std::fs::write(project.join("ses_b.json"), session("ses_b", "/elsewhere")).unwrap();
    std::fs::write(project.join("broken.json"), "{ not json").unwrap();

    let _guard = HomeGuard::set(&home);
    let found = discover_opencode(&workspace);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].engine, "opencode");
    assert_eq!(found[0].session_id, "ses_a");

    std::fs::remove_dir_all(&home).ok();
}

/// OpenCode ≥1.18 dropped the JSON storage tree for a single
/// `<root>/opencode.db`. Sessions attributed to the workspace by the
/// `session.directory` column must still be discovered, addressed by a
/// virtual path that round-trips to the db file + session id.
#[test]
fn discover_opencode_reads_sqlite_database() {
    let home = scratch_dir("discover-opencode-db");
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let data_root = home.join(".local/share/opencode");
    std::fs::create_dir_all(&data_root).unwrap();
    let db = data_root.join("opencode.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TABLE session(id TEXT PRIMARY KEY, directory TEXT NOT NULL,
                time_archived INTEGER, time_updated INTEGER NOT NULL);",
    )
    .unwrap();
    let insert = |id: &str, directory: &str, archived: Option<i64>, updated: i64| {
        conn.execute(
            "INSERT INTO session VALUES(?1,?2,?3,?4)",
            rusqlite::params![id, directory, archived, updated],
        )
        .unwrap();
    };
    insert("ses_live", &workspace.to_string_lossy(), None, 2);
    insert("ses_elsewhere", "/elsewhere", None, 1);
    insert("ses_archived", &workspace.to_string_lossy(), Some(9), 3);
    drop(conn);

    let _guard = HomeGuard::set(&home);
    let found = discover_opencode(&workspace);
    let ids: Vec<&str> = found.iter().map(|f| f.session_id.as_str()).collect();
    assert_eq!(ids, ["ses_live"]);
    let (db_path, session_id) =
        crate::history::split_opencode_db_path(&found[0].file_path).unwrap();
    assert_eq!(db_path, db);
    assert_eq!(session_id, "ses_live");

    std::fs::remove_dir_all(&home).ok();
}

/// Since 1.18 a spawned subagent is its own `session` row: `parent_id` set,
/// `directory` = the parent's workspace. A never-used new chat is a row
/// with no `message`. An unfiltered scan lists both next to real sessions;
/// the live turn already surfaces subagents in the subagent strip, so both
/// must be dropped here while a top-level session with a message stays.
#[test]
fn discover_opencode_db_skips_subagent_and_empty_sessions() {
    let home = scratch_dir("discover-opencode-db-filter");
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let data_root = home.join(".local/share/opencode");
    std::fs::create_dir_all(&data_root).unwrap();
    let db = data_root.join("opencode.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TABLE session(id TEXT PRIMARY KEY, directory TEXT NOT NULL,
                parent_id TEXT, time_archived INTEGER, time_updated INTEGER NOT NULL);
             CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT NOT NULL);",
    )
    .unwrap();
    let ws = workspace.to_string_lossy().to_string();
    let insert =
        |id: &str, directory: &str, parent: Option<&str>, archived: Option<i64>, updated: i64| {
            conn.execute(
                "INSERT INTO session VALUES(?1,?2,?3,?4,?5)",
                rusqlite::params![id, directory, parent, archived, updated],
            )
            .unwrap();
        };
    let message = |id: &str, session_id: &str| {
        conn.execute(
            "INSERT INTO message VALUES(?1,?2)",
            rusqlite::params![id, session_id],
        )
        .unwrap();
    };
    insert("ses_top", &ws, None, None, 5); // top-level, has message: kept
    insert("ses_subagent", &ws, Some("ses_top"), None, 4); // subagent: dropped
    insert("ses_empty", &ws, None, None, 3); // no message: dropped
    insert("ses_archived", &ws, None, Some(9), 2); // archived: dropped
    insert("ses_elsewhere", "/elsewhere", None, None, 1); // other ws: dropped
    message("msg_top", "ses_top");
    message("msg_subagent", "ses_subagent");
    message("msg_archived", "ses_archived");
    message("msg_elsewhere", "ses_elsewhere");
    drop(conn);

    let _guard = HomeGuard::set(&home);
    let found = discover_opencode(&workspace);
    let ids: Vec<&str> = found.iter().map(|f| f.session_id.as_str()).collect();
    assert_eq!(ids, ["ses_top"]);

    std::fs::remove_dir_all(&home).ok();
}

/// OpenCode 1.2+ migrates the JSON tree into opencode.db and leaves the
/// tree behind, frozen. A migrated session must resolve to its database
/// row (history and editing), and a row the database hides (archived) must
/// not resurface from the stale tree. Tree-only sessions stay visible, and
/// a tree a 1.1 binary kept updating after a 1.2 trial stays authoritative.
#[test]
fn discover_opencode_prefers_database_rows_over_frozen_tree_copies() {
    let home = scratch_dir("discover-opencode-migrated");
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let ws = workspace.to_string_lossy().to_string();
    let data_root = home.join(".local/share/opencode");
    let project = data_root.join("storage/session/b8119e41");
    std::fs::create_dir_all(&project).unwrap();
    for (id, updated) in [
        ("ses_migrated", 2),
        ("ses_archived", 1),
        ("ses_tree_only", 1),
        ("ses_downgraded", 50),
    ] {
        std::fs::write(
                project.join(format!("{id}.json")),
                serde_json::json!({"id": id, "projectID": "b8119e41", "directory": ws, "time": {"updated": updated}}).to_string(),
            )
            .unwrap();
    }
    let db = data_root.join("opencode.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TABLE session(id TEXT PRIMARY KEY, directory TEXT NOT NULL,
                time_archived INTEGER, time_updated INTEGER NOT NULL);",
    )
    .unwrap();
    conn.execute(
            "INSERT INTO session VALUES('ses_migrated',?1,NULL,2),('ses_archived',?1,9,1),('ses_downgraded',?1,NULL,10)",
            [&ws],
        )
        .unwrap();
    drop(conn);

    let _guard = HomeGuard::set(&home);
    let found = discover_opencode(&workspace);
    let mut ids: Vec<&str> = found.iter().map(|f| f.session_id.as_str()).collect();
    ids.sort();
    assert_eq!(ids, ["ses_downgraded", "ses_migrated", "ses_tree_only"]);
    let migrated = found
        .iter()
        .find(|f| f.session_id == "ses_migrated")
        .unwrap();
    assert_eq!(
        crate::history::split_opencode_db_path(&migrated.file_path),
        Some((db.clone(), "ses_migrated".to_string()))
    );
    for id in ["ses_tree_only", "ses_downgraded"] {
        let tree = found.iter().find(|f| f.session_id == id).unwrap();
        assert_eq!(tree.file_path, project.join(format!("{id}.json")));
    }

    std::fs::remove_dir_all(&home).ok();
}
