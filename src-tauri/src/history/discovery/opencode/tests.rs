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
    let found = discover_opencode(&workspace, &Default::default());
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
    let found = discover_opencode(&workspace, &Default::default());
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
    let found = discover_opencode(&workspace, &Default::default());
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
    let found = discover_opencode(&workspace, &Default::default());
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

#[test]
fn opencode_v2_discovers_and_reads_history_after_reopening_database() {
    use crate::history::{extract::export_opencode_session, parse_session_file};
    use rusqlite::{params, Connection};

    let home = scratch_dir("discover-opencode-v2");
    let _guard = HomeGuard::set(&home);
    let workspace = home.join("ws");
    let root = workspace.join(".opencode");
    std::fs::create_dir_all(&root).unwrap();
    let db = root.join("opencode.db");
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TABLE session_v2(id TEXT PRIMARY KEY, directory TEXT, parent_id TEXT,
                time_archived INTEGER, time_updated INTEGER);
         CREATE TABLE session_message(id TEXT PRIMARY KEY, session_id TEXT, type TEXT,
                seq INTEGER, time_created INTEGER, data TEXT);
         CREATE TABLE session_part(message_id TEXT, session_id TEXT, ordinal INTEGER, data TEXT);",
    )
    .unwrap();
    let ws = workspace.to_str().unwrap();
    for (id, directory, parent, archived) in [
        ("ses_v2", ws, None, None),
        ("ses_archived", ws, None, Some(1)),
        ("ses_child", ws, Some("ses_v2"), None),
        ("ses_empty", ws, None, None),
        ("ses_elsewhere", "/elsewhere", None, None),
    ] {
        conn.execute(
            "INSERT INTO session_v2 VALUES(?1,?2,?3,?4,9)",
            params![id, directory, parent, archived],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_message VALUES(?1,?2,?3,1,1700000000002,?4)",
            params![
                format!("msg_{id}"),
                id,
                if id == "ses_empty" { "idle" } else { "user" },
                r#"{"text":"你好 👋"}"#
            ],
        )
        .unwrap();
    }
    // seq is the conversation order, even when timestamps or IDs disagree.
    conn.execute_batch(
        r#"INSERT INTO session_message VALUES
            ('msg_inline','ses_v2','assistant',2,1700000000000,
             '{"model":{"id":"example"},"content":[{"type":"text","text":"内联回复"}]}'),
            ('msg_split','ses_v2','assistant',3,1700000000001,'{"content":[]}');
           INSERT INTO session_part VALUES
            ('msg_split','ses_v2',1,'{"type":"text","text":"分段回复"}'),
            ('msg_split','ses_child',0,'{"type":"text","text":"other session"}'),
            ('msg_split','ses_v2',0,'{"type":"tool","id":"call_1","name":"read",
              "state":{"input":{"path":"note.md"},"content":[{"type":"text","text":"工具结果"}]}}');"#,
    ).unwrap();
    drop(conn);

    let found = discover_opencode(&workspace, &Default::default());
    assert_eq!(
        found
            .iter()
            .map(|file| file.session_id.as_str())
            .collect::<Vec<_>>(),
        ["ses_v2"]
    );
    let path = &found[0].file_path;
    let parsed = parse_session_file("opencode", path, &Default::default()).unwrap();
    assert_eq!(
        parsed
            .messages
            .iter()
            .map(|message| (message.role.as_str(), message.text.as_str()))
            .collect::<Vec<_>>(),
        [
            ("user", "你好 👋"),
            ("assistant", "内联回复"),
            ("tool", "read"),
            ("assistant", "分段回复")
        ],
    );
    assert_eq!(parsed.messages[1].model.as_deref(), Some("example"));
    assert_eq!(parsed.messages[2].tool_call_id.as_deref(), Some("call_1"));
    assert_eq!(
        parsed.messages[2].result,
        Some(serde_json::json!("工具结果"))
    );
    let exported = export_opencode_session(path, &Default::default()).unwrap();
    assert_eq!(exported.len(), 4);

    let app_path = home.join("app.db");
    let app = crate::db::Db::open_at(&app_path).unwrap();
    app.0
        .lock()
        .execute(
            "INSERT INTO workspaces(id, path, name) VALUES('w1', ?1, 'ws')",
            [ws],
        )
        .unwrap();
    crate::history::scanner::scan_with(&app, || {}).unwrap();
    drop(app);
    let app = crate::db::Db::open_at(&app_path).unwrap();
    let page = crate::history::reader::load_session_page_blocking(
        &app, "opencode", "ses_v2", None, None, false,
    )
    .unwrap();
    assert_eq!(page.messages.first().unwrap().text, "你好 👋");
    assert_eq!(page.messages.last().unwrap().text, "分段回复");
    drop(app);

    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TABLE session(id TEXT PRIMARY KEY, directory TEXT, time_updated INTEGER);
         CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
         CREATE TABLE part(id TEXT PRIMARY KEY, message_id TEXT, time_created INTEGER, data TEXT);",
    ).unwrap();
    for id in ["ses_v1", "ses_v2", "ses_archived"] {
        conn.execute("INSERT INTO session VALUES(?1,?2,10)", params![id, ws])
            .unwrap();
        let message_id = format!("legacy_{id}");
        conn.execute(
            "INSERT INTO message VALUES(?1,?2,1,'{\"role\":\"user\"}')",
            params![message_id, id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES(?1,?1,1,'{\"type\":\"text\",\"text\":\"v1 history\"}')",
            [message_id],
        )
        .unwrap();
    }
    drop(conn);

    let found = discover_opencode(&workspace, &Default::default());
    assert_eq!(
        found
            .iter()
            .map(|file| file.session_id.as_str())
            .collect::<Vec<_>>(),
        ["ses_v1", "ses_v2"]
    );
    let legacy = parse_session_file("opencode", &found[0].file_path, &Default::default()).unwrap();
    assert_eq!(legacy.messages[0].text, "v1 history");
    let migrated =
        parse_session_file("opencode", &found[1].file_path, &Default::default()).unwrap();
    assert_eq!(migrated.messages[0].text, "你好 👋");
    let visible = opencode_db_visible_sessions(
        &db,
        &["ses_v1".into(), "ses_v2".into(), "ses_archived".into()],
        &Default::default(),
    )
    .unwrap();
    assert_eq!(
        visible,
        ["ses_v1".into(), "ses_v2".into()].into_iter().collect()
    );

    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn opencode_v2_other_workspaces_do_not_consume_the_entire_scan_budget() {
    let scratch = crate::history::fixtures::Scratch::new();
    let conn = rusqlite::Connection::open(scratch.path("opencode.db")).unwrap();
    conn.execute_batch(
        "CREATE TABLE session_v2(id TEXT PRIMARY KEY, directory TEXT, parent_id TEXT,
            time_archived INTEGER, time_updated INTEGER);
         CREATE TABLE session_message(session_id TEXT PRIMARY KEY, type TEXT);
         WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<512)
         INSERT INTO session_v2 SELECT 'ses_'||i, '/other', NULL, NULL, i FROM n;",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO session_v2 VALUES('ses_target',?1,NULL,NULL,0)",
        [scratch.0.to_str().unwrap()],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO session_message SELECT id,'user' FROM session_v2",
        [],
    )
    .unwrap();
    let mut found = Vec::new();
    discover_opencode_db(
        &scratch.0,
        &scratch.0,
        &mut Default::default(),
        &mut found,
        &Default::default(),
    );
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].session_id, "ses_target");
}

#[test]
fn opencode_v2_wal_reindexes_only_changed_session_and_preserves_migration_settings() {
    use crate::history::{fixtures::Scratch, scanner::scan_with, search::index_pending};
    let scratch = Scratch::new();
    let _guard = HomeGuard::set(&scratch.0);
    let ws = scratch.path("ws");
    let root = ws.join(".opencode");
    std::fs::create_dir_all(&root).unwrap();
    let file = root.join("opencode.db");
    let conn = rusqlite::Connection::open(&file).unwrap();
    conn.execute_batch(r#"PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
        CREATE TABLE session_v2(id TEXT PRIMARY KEY,directory TEXT,parent_id TEXT,time_archived INTEGER,time_updated INTEGER);
        CREATE TABLE session_message(id TEXT PRIMARY KEY,session_id TEXT,type TEXT,seq INTEGER,time_created INTEGER,data TEXT);
        CREATE INDEX by_session ON session_message(session_id);
        CREATE TABLE session(id TEXT PRIMARY KEY,directory TEXT,time_updated INTEGER);
        CREATE TABLE message(id TEXT PRIMARY KEY,session_id TEXT,time_created INTEGER,data TEXT);
        CREATE TABLE part(id TEXT PRIMARY KEY,message_id TEXT,time_created INTEGER,data TEXT);
        INSERT INTO message VALUES('old','ses_1',1,'{"role":"user"}');
        INSERT INTO part VALUES('old','old',1,'{"type":"text","text":"legacy"}');"#).unwrap();
    let ws = ws.to_str().unwrap();
    conn.execute("INSERT INTO session VALUES('ses_1',?1,1)", [ws])
        .unwrap();
    let app = scratch.db();
    app.0
        .lock()
        .execute(
            "INSERT INTO workspaces(id,path,name) VALUES('w',?1,'ws')",
            [ws],
        )
        .unwrap();
    let scan = || scan_with(&app, || {}).unwrap().reparsed;
    assert_eq!(scan(), 1);
    assert_eq!(index_pending(&app).unwrap(), 1);
    app.0
        .lock()
        .execute_batch(
            "UPDATE sessions SET pinned=1,custom_title='keep';
        INSERT INTO meta VALUES('opencode-v2-deleted:bad.db'||char(31)||'ses_bad','{');",
        )
        .unwrap();
    conn.execute(
        "WITH RECURSIVE nums(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM nums WHERE n<512)
        INSERT INTO session_v2 SELECT 'ses_'||n,?1,NULL,NULL,2 FROM nums",
        [ws],
    )
    .unwrap();
    scan();
    conn.execute_batch(r#"INSERT INTO session_message SELECT id,id,'user',1,2,'{"text":"first"}' FROM session_v2;"#).unwrap();
    assert_eq!(scan(), 512);
    assert_eq!(
        app.read()
            .query_row(
                "SELECT pinned,custom_title FROM sessions WHERE session_id='ses_1'",
                [],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            )
            .unwrap(),
        (1, "keep".into())
    );
    assert_eq!(index_pending(&app).unwrap(), 512);
    assert_eq!(scan(), 0);
    assert_eq!(index_pending(&app).unwrap(), 0);
    conn.execute(
        "UPDATE session_message SET data=replace(data,'first','other') WHERE id='ses_1'",
        [],
    )
    .unwrap();
    assert_eq!(scan(), 1);
    assert_eq!(index_pending(&app).unwrap(), 1);
    // 模拟同 stat 的旧来源：路径变化本身必须使全文索引失效。
    app.0
        .lock()
        .execute(
            "UPDATE sessions SET file_path=?1 WHERE session_id='ses_1'",
            [crate::history::opencode_db_session_path(&file, "ses_1")
                .to_str()
                .unwrap()],
        )
        .unwrap();
    app.0
        .lock()
        .execute("DELETE FROM meta WHERE key='stat_signature'", [])
        .unwrap();
    assert_eq!(scan(), 1);
    assert_eq!(index_pending(&app).unwrap(), 1);
}
