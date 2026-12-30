use super::*;

#[test]
fn minimax_pages_keep_source_usage_and_do_not_stamp_tool_only_replies() {
    let home = scratch_dir("minimax-usage-pages");
    let file = home.join("messages.jsonl");
    let lines = [
        json!({"type":"message","message":{"role":"user","content":[{"type":"text","text":"first"}]}}),
        json!({"type":"message","message":{"role":"assistant","content":[{"type":"text","text":"reply"}],"usage":{"input":80,"output":20,"cacheRead":20,"totalTokens":120}}}),
        json!({"type":"message","message":{"role":"user","content":[{"type":"text","text":"next"}]}}),
        json!({"type":"message","message":{"role":"assistant","content":[{"type":"toolCall","id":"call","name":"search","arguments":{}}],"usage":{"input":10,"output":5,"cacheRead":90,"totalTokens":105}}}),
    ];
    std::fs::write(&file, lines.iter().map(serde_json::Value::to_string).collect::<Vec<_>>().join("\n")).unwrap();
    let parsed = parse_session_file("minimax", &file, &HashSet::new()).unwrap();
    let fold = subagent_fold(&parsed.messages);
    let cached = CachedSession { parsed, fold, footprint: 0 };
    let latest = page_from_cached(&cached, Some(2), None);
    assert!(latest.messages.iter().all(|message| message.usage.is_none()));
    assert_eq!(latest.latest_usage.as_ref().unwrap()["cache_read"], 20);
    let older = page_from_cached(&cached, Some(2), latest.next_before);
    let reply = older.messages.iter().find(|message| message.role == "assistant").unwrap();
    assert_eq!(reply.usage.as_ref().unwrap()["input_tokens"], 80);
    assert_eq!(reply.usage.as_ref().unwrap()["cache_read"], 20);
    assert!(older.latest_usage.is_none());
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
#[cfg(windows)]
fn removing_old_windows_agy_workspace_preserves_reassigned_frames() {
    let home = crate::history::scanner::tests::scratch_dir("agy-frame-workspace");
    let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
    db.0.lock().execute_batch(
        r"INSERT INTO workspaces(id,path,name) VALUES
            ('root','D:\','root'), ('project','D:\Projects\demo','project');
          INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms) VALUES
            ('agy','moved','D:\Projects\demo','',0,0), ('agy','old','D:\','',0,0),
            ('omp','other','D:\Projects\demo','',0,0);
          INSERT INTO accepted_internal_frames(engine,session_id,workspace_path,frame_hash) VALUES
            ('agy','moved','D:\','moved'), ('agy','old','D:\','old'),
            ('agy','unindexed','D:\','unindexed'), ('omp','other','D:\','other');",
    ).unwrap();

    remove_workspace_blocking(&db, "root").unwrap();
    let (frames, _) = db.accepted_internal_frame_index().unwrap();
    assert_eq!(frames["agy"].len(), 1);
    assert!(frames["agy"]["moved"].hashes.contains("moved"));
    assert!(!frames.contains_key("omp"));

    remove_workspace_blocking(&db, "project").unwrap();
    assert!(db.accepted_internal_frame_index().unwrap().0.is_empty());
    drop(db);
    std::fs::remove_dir_all(home).unwrap();
}

/// Removing a workspace reclaims every identity accepted in it. A remote
/// session never gets a `sessions` row, so the stored workspace is the only
/// key that can reach its rows: without it they accumulate until the global
/// cap makes every later record fail and hidden frames reappear app-wide.
#[test]
fn removing_a_workspace_reclaims_remote_session_frame_identities() {
    let home = scratch_dir("workspace-frames");
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
    let ws_path = workspace.to_string_lossy().to_string();
    {
        let conn = db.0.lock();
        conn.execute(
            "INSERT INTO workspaces(id, path, name) VALUES('w1', ?1, 'ws')",
            rusqlite::params![ws_path],
        )
        .unwrap();
    }
    // Deliberately no `sessions` row: this is the remote shape, the one the
    // old `sessions`-only purge could never reach.
    db.record_accepted_internal_frame_hash("codex", "remote-1", &"a".repeat(64), &ws_path)
        .unwrap();
    db.record_accepted_internal_frame_hash("codex", "elsewhere", &"b".repeat(64), "C:/other")
        .unwrap();

    remove_workspace_blocking(&db, "w1").unwrap();

    assert!(db
        .accepted_internal_frames("codex", "remote-1")
        .unwrap()
        .0
        .is_empty());
    assert_eq!(
        db.accepted_internal_frames("codex", "elsewhere")
            .unwrap()
            .0
            .len(),
        1
    );

    drop(db);
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn workspace_removal_retires_slash_commands_only_after_commit() {
    let home = scratch_dir("slash-removal");
    let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
    let path = home.to_str().unwrap();
    db.0.lock()
        .execute(
            "INSERT INTO workspaces(id,path,name) VALUES('w',?1,'test')",
            [path],
        )
        .unwrap();
    let catalog = crate::slash_commands::snapshot::open(&db, path, &home).unwrap();
    catalog.record(vec!["loop".into()]);
    catalog.persist();
    let files = || {
        std::fs::read_dir(home.join("slash-commands"))
            .unwrap()
            .count()
    };
    assert_eq!(files(), 1);
    db.0.lock()
        .execute_batch(
            "CREATE TEMP TRIGGER reject_removal BEFORE DELETE ON workspaces
         BEGIN SELECT RAISE(ABORT, 'rollback'); END;",
        )
        .unwrap();
    assert!(remove_workspace_blocking(&db, "w").is_err());
    assert_eq!(catalog.names(), ["loop"]);
    assert_eq!(files(), 1);

    db.0.lock()
        .execute_batch("DROP TRIGGER reject_removal")
        .unwrap();
    remove_workspace_blocking(&db, "w").unwrap();
    assert!(catalog.names().is_empty());
    assert_eq!(files(), 0);
    db.0.lock()
        .execute(
            "INSERT INTO workspaces(id,path,name) VALUES('new',?1,'test')",
            [path],
        )
        .unwrap();
    catalog.record(vec!["late".into()]);
    catalog.persist();
    assert_eq!(files(), 0);
    let new = crate::slash_commands::snapshot::open(&db, path, &home).unwrap();
    assert!(new.names().is_empty());
    crate::slash_commands::snapshot::forget(&db, "new");
    drop(db);
    std::fs::remove_dir_all(&home).unwrap();
}

#[test]
fn workspace_pin_only_applies_to_top_level_rows() {
    let home = scratch_dir("workspace-pin");
    let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
    {
        let conn = db.0.lock();
        conn.execute_batch(
            "INSERT INTO workspaces(id, path, name) VALUES('p', '/ws/p', 'p');
             INSERT INTO workspaces(id, path, name, kind, parent_id)
               VALUES('c', '/ws/p-wt', 'c', 'worktree', 'p');",
        )
        .unwrap();
    }
    set_workspace_pinned_blocking(&db, "p", true).unwrap();
    // Writing the same value again still matches the row.
    set_workspace_pinned_blocking(&db, "p", true).unwrap();
    assert!(set_workspace_pinned_blocking(&db, "c", true).is_err());
    assert!(set_workspace_pinned_blocking(&db, "missing", true).is_err());
    let rows = list_workspaces_from(&db).unwrap();
    assert!(rows.iter().find(|w| w.id == "p").unwrap().pinned);
    assert!(!rows.iter().find(|w| w.id == "c").unwrap().pinned);

    set_workspace_pinned_blocking(&db, "p", false).unwrap();
    let rows = list_workspaces_from(&db).unwrap();
    assert!(!rows.iter().find(|w| w.id == "p").unwrap().pinned);
    drop(db);
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn workspace_removal_and_reorder_commit_atomically() {
    let home = scratch_dir("workspace-atomic");
    let ws1 = home.join("ws1");
    let ws2 = home.join("ws2");
    std::fs::create_dir_all(&ws1).unwrap();
    std::fs::create_dir_all(&ws2).unwrap();
    let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
    let ws1_path = ws1.to_string_lossy().to_string();
    let ws2_path = ws2.to_string_lossy().to_string();
    {
        let conn = db.0.lock();
        conn.execute(
            "INSERT INTO workspaces(id, path, name, sort_order) VALUES('w1', ?1, 'ws1', 0)",
            rusqlite::params![ws1_path],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO workspaces(id, path, name, sort_order) VALUES('w2', ?1, 'ws2', 1)",
            rusqlite::params![ws2_path],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title)
             VALUES('omp', 's1', ?1, 's1.jsonl', 1, 1, 'session in ws1')",
            rusqlite::params![ws1_path],
        )
        .unwrap();
        conn.execute(
            "CREATE TEMP TRIGGER abort_session_delete
             BEFORE DELETE ON sessions
             BEGIN
                 SELECT RAISE(ABORT, 'stop mid workspace removal');
             END;",
            [],
        )
        .unwrap();
    }
    db.record_accepted_internal_frame_hash("omp", "s1", &"a".repeat(64), &ws1_path)
        .unwrap();

    assert!(remove_workspace_blocking(&db, "w1").is_err());
    // Reader snapshot must never see the workspace gone while its sessions
    // and accepted frame identities remain.
    assert_eq!(list_workspaces_from(&db).unwrap().len(), 2);
    assert_eq!(list_sessions_from(&db).unwrap().len(), 1);
    assert_eq!(db.accepted_internal_frames("omp", "s1").unwrap().0.len(), 1);

    {
        let conn = db.0.lock();
        conn.execute("DROP TRIGGER abort_session_delete", [])
            .unwrap();
        conn.execute(
            "CREATE TEMP TRIGGER abort_second_workspace_reorder
             BEFORE UPDATE OF sort_order ON workspaces
             WHEN NEW.id = 'w1' AND NEW.sort_order = 1
             BEGIN
                 SELECT RAISE(ABORT, 'stop mid workspace reorder');
             END;",
            [],
        )
        .unwrap();
    }

    assert!(reorder_workspaces_blocking(&db, &["w2".to_string(), "w1".to_string()]).is_err());
    let order: Vec<(String, Option<i64>)> = list_workspaces_from(&db)
        .unwrap()
        .into_iter()
        .map(|w| (w.id, w.sort_order))
        .collect();
    assert_eq!(
        order,
        vec![("w1".to_string(), Some(0)), ("w2".to_string(), Some(1))]
    );

    {
        let conn = db.0.lock();
        conn.execute("DROP TRIGGER abort_second_workspace_reorder", [])
            .unwrap();
    }
    reorder_workspaces_blocking(&db, &["w2".to_string(), "w1".to_string()]).unwrap();
    let reordered: Vec<String> = list_workspaces_from(&db)
        .unwrap()
        .into_iter()
        .map(|w| w.id)
        .collect();
    assert_eq!(reordered, vec!["w2".to_string(), "w1".to_string()]);

    remove_workspace_blocking(&db, "w1").unwrap();
    assert_eq!(list_workspaces_from(&db).unwrap().len(), 1);
    assert!(list_sessions_from(&db).unwrap().is_empty());

    drop(db);
    std::fs::remove_dir_all(&home).ok();
}

fn visible_session_count(db: &crate::db::Db) -> i64 {
    db.0.lock()
        .query_row(
            "SELECT COUNT(*) FROM sessions s WHERE NOT EXISTS (
               SELECT 1 FROM session_archives a
               WHERE a.engine=s.engine AND a.session_id=s.session_id
             )",
            [],
            |r| r.get(0),
        )
        .unwrap()
}

#[test]
fn archive_hides_across_scans_and_restore_reveals() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let session = archived_fixture();
    db.0.lock().execute(
        "INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms,title,preview,created_at,updated_at,message_count)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
        rusqlite::params![
            session.engine,
            session.session_id,
            session.workspace_path,
            session.file_path,
            session.file_size,
            session.file_mtime_ms,
            session.title,
            session.preview,
            session.created_at,
            session.updated_at,
            session.message_count,
        ],
    ).unwrap();

    assert_eq!(visible_session_count(&db), 1);
    archive_session_in(&db, &session).unwrap();
    assert_eq!(visible_session_count(&db), 0);
    assert_eq!(
        list_archived_sessions_from(&db).unwrap()[0].session_id,
        "archived-1"
    );

    // A scanner update never touches the independent archive marker.
    db.0.lock()
        .execute(
            "UPDATE sessions SET updated_at=99 WHERE engine='codex' AND session_id='archived-1'",
            [],
        )
        .unwrap();
    assert_eq!(visible_session_count(&db), 0);

    restore_session_in(&db, "codex", "archived-1").unwrap();
    assert_eq!(visible_session_count(&db), 1);
    assert!(list_archived_sessions_from(&db).unwrap().is_empty());
}

#[test]
fn archive_snapshot_preserves_remote_delete_route() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let mut session = archived_fixture();
    session.engine = "dsh".into();
    session.file_path.clear();
    session.remote = Some(true);
    session.remote_path =
        Some("/home/dev/.dsh/sessions/-ws-demo/archived-1/session.jsonl.zstd".into());

    archive_session_in(&db, &session).unwrap();
    let archived = list_archived_sessions_from(&db).unwrap();
    assert_eq!(archived[0].remote, Some(true));
    assert_eq!(archived[0].remote_path, session.remote_path);
}
