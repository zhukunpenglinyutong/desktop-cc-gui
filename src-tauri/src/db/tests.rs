use super::legacy::import_legacy_workspaces_from;
use super::*;

mod preferences;

#[test]
fn workspace_pin_migration_defaults_to_unpinned() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE workspaces(id TEXT PRIMARY KEY, path TEXT UNIQUE NOT NULL, name TEXT NOT NULL, last_opened_at INTEGER);
         INSERT INTO workspaces(id, path, name) VALUES('w1', '/ws', 'ws');",
    )
    .unwrap();
    migrate(&conn).unwrap();
    let pinned: i64 = conn
        .query_row("SELECT pinned FROM workspaces WHERE id='w1'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(pinned, 0);
    conn.execute("UPDATE workspaces SET pinned=1 WHERE id='w1'", [])
        .unwrap();
    migrate(&conn).unwrap();
    let pinned: i64 = conn
        .query_row("SELECT pinned FROM workspaces WHERE id='w1'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(pinned, 1);
}

#[test]
fn partial_title_upgrade_invalidates_the_scan_only_once() {
    let conn = Connection::open_in_memory().unwrap();
    migrate(&conn).unwrap();
    conn.execute_batch(
        "DROP INDEX idx_sessions_recency;
         ALTER TABLE sessions DROP COLUMN native_title_signature;
         INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size,
             file_mtime_ms, native_title) VALUES('claude', 's', '/ws', '', 1, 2, 'kept');
         INSERT INTO meta VALUES('stat_signature', 'old');",
    )
    .unwrap();
    migrate(&conn).unwrap();
    let snapshot = || {
        conn.query_row(
            "SELECT native_title, native_title_signature,
                (SELECT value FROM meta WHERE key='stat_signature')
         FROM sessions INDEXED BY idx_sessions_recency",
            [],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .unwrap()
    };
    assert_eq!(snapshot(), ("kept".into(), String::new(), None));
    conn.execute("INSERT INTO meta VALUES('stat_signature', 'new')", [])
        .unwrap();
    migrate(&conn).unwrap();
    assert_eq!(
        snapshot(),
        ("kept".into(), String::new(), Some("new".into()))
    );
}

struct Scratch(std::path::PathBuf);
impl Scratch {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("ccgui-next-db-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn path(&self, name: &str) -> std::path::PathBuf {
        self.0.join(name)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn web_device_needs_approval_before_the_gate_lets_it_through() {
    let scratch = Scratch::new();
    let db = Db::open_at(&scratch.path("app.db")).unwrap();

    db.web_device_touch("d1", "iPhone Safari", 1_000).unwrap();
    let pending = db.web_device_get("d1").unwrap().unwrap();
    assert!(pending.approved_at.is_none(), "a fresh device is pending");
    assert_eq!(pending.user_agent, "iPhone Safari");

    assert!(db.web_device_approve("d1", 2_000).unwrap());
    let approved = db.web_device_get("d1").unwrap().unwrap();
    assert_eq!(approved.approved_at, Some(2_000));
    assert_eq!(
        approved.created_at, 1_000,
        "approval keeps the first-seen time"
    );

    assert!(db.web_device_revoke("d1").unwrap());
    assert!(
        db.web_device_get("d1").unwrap().is_none(),
        "revoked = forgotten"
    );
}

#[test]
fn web_device_touch_keeps_approval_and_lists_approved_first() {
    let scratch = Scratch::new();
    let db = Db::open_at(&scratch.path("app.db")).unwrap();

    db.web_device_touch("old", "ua", 1).unwrap();
    db.web_device_approve("old", 2).unwrap();
    db.web_device_touch("new", "ua", 3).unwrap();

    // Polling again must not lose the approval, blank the UA, or reset
    // first-seen — the waiting page reloads every 2.5s.
    db.web_device_touch("old", "", 4).unwrap();
    let old = db.web_device_get("old").unwrap().unwrap();
    assert_eq!(old.approved_at, Some(2));
    assert_eq!(old.user_agent, "ua");
    assert_eq!(old.last_seen_at, 4);

    let listed = db.web_devices().unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].id, "old", "approved devices list first");
    assert_eq!(listed[1].id, "new");
}

fn list(db: &Db) -> Vec<(String, String, Option<i64>)> {
    let conn = db.0.lock();
    let mut stmt = conn
        .prepare(
            "SELECT id, path, sort_order FROM workspaces
             ORDER BY sort_order IS NULL, sort_order",
        )
        .unwrap();
    stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<i64>>(2)?,
        ))
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

#[test]
fn legacy_import_rolls_back_rows_when_the_completion_marker_cannot_be_written() {
    let scratch = Scratch::new();
    let db = Db::open_at(&scratch.path("app.db")).unwrap();
    let path = scratch.path("workspaces.json");
    std::fs::write(&path, r#"[{"id":"first","path":"/first"}]"#).unwrap();
    db.0.lock()
        .execute_batch(
            "CREATE TRIGGER refuse_marker BEFORE INSERT ON meta
         WHEN NEW.key = 'legacy_workspaces_import_v1'
         BEGIN SELECT RAISE(ABORT, 'marker failure'); END;",
        )
        .unwrap();
    let err = import_legacy_workspaces_from(&db, &path).unwrap_err();
    assert!(err.contains("marker failure"), "{err}");
    assert!(list(&db).is_empty(), "partial import committed");
    drop(db);

    let db = Db::open_at(&scratch.path("app.db")).unwrap();
    db.0.lock()
        .execute_batch("DROP TRIGGER refuse_marker")
        .unwrap();
    std::fs::write(&path, r#"[{"id":"second","path":"/second"}]"#).unwrap();
    import_legacy_workspaces_from(&db, &path).unwrap();
    assert_eq!(list(&db).len(), 1);
    assert_eq!(list(&db)[0].0, "second");
    std::fs::write(&path, "broken json after success").unwrap();
    import_legacy_workspaces_from(&db, &path).unwrap();
}

#[test]
fn legacy_import_merges_order_and_runs_once() {
    let scratch = Scratch::new();
    let db = Db::open_at(&scratch.path("app.db")).unwrap();
    // Pre-existing registrations: one path shared with the legacy list
    // (keeps its new-app id), one the legacy list doesn't know.
    {
        let conn = db.0.lock();
        conn.execute(
            "INSERT INTO workspaces(id, path, name, last_opened_at, sort_order)
             VALUES('new-id-shared', '/ws/shared', 'shared-new-name', 100, 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO workspaces(id, path, name, last_opened_at, sort_order)
             VALUES('new-id-extra', '/ws/extra', 'extra', 200, 1)",
            [],
        )
        .unwrap();
    }
    // Worktree children need real directories to survive the staleness
    // check: one valid, one orphaned (parent never imports).
    let child_dir = scratch.path("wt-child");
    let orphan_dir = scratch.path("wt-orphan");
    std::fs::create_dir_all(&child_dir).unwrap();
    std::fs::create_dir_all(&orphan_dir).unwrap();
    // Backslashes in a Windows path are invalid JSON escapes; serialize
    // the paths the way the legacy settings writer did so the fixture
    // parses on every platform.
    let json_path =
        |p: &std::path::Path| serde_json::to_string(&p.display().to_string()).expect("json string");
    let legacy = format!(
        r#"[
        {{"id":"legacy-grouped","name":"grouped-ws","path":"/ws/shared","kind":"main",
         "parentId":null,"settings":{{"sortOrder":2,"groupId":"g1"}}}},
        {{"id":"legacy-ungrouped","name":"ungrouped-ws","path":"/ws/ungrouped","kind":"main",
         "parentId":null,"settings":{{"sortOrder":null,"groupId":null}}}},
        {{"id":"legacy-child","name":"worktree-child","path":{child},"kind":"worktree",
         "parentId":"legacy-grouped","settings":{{"sortOrder":null,"groupId":null}}}},
        {{"id":"legacy-stale","name":"stale-child","path":"/ws/gone","kind":"worktree",
         "parentId":"legacy-grouped","settings":{{"sortOrder":null,"groupId":null}}}},
        {{"id":"legacy-orphan","name":"orphan-child","path":{orphan},"kind":"worktree",
         "parentId":"missing-parent","settings":{{"sortOrder":null,"groupId":null}}}}
    ]"#,
        child = json_path(&child_dir),
        orphan = json_path(&orphan_dir),
    );
    let legacy_path = scratch.path("workspaces.json");
    std::fs::write(&legacy_path, legacy).unwrap();

    import_legacy_workspaces_from(&db, &legacy_path).unwrap();
    let rows = list(&db);
    // Ungrouped first, then grouped, then the imported worktree child,
    // then new-app-only rows. Stale (dir gone) and orphan (parent
    // missing) children are skipped.
    assert_eq!(
        rows,
        vec![
            (
                "legacy-ungrouped".to_string(),
                "/ws/ungrouped".to_string(),
                Some(0)
            ),
            (
                "new-id-shared".to_string(),
                "/ws/shared".to_string(),
                Some(1)
            ),
            (
                "legacy-child".to_string(),
                child_dir.display().to_string(),
                Some(2)
            ),
            ("new-id-extra".to_string(), "/ws/extra".to_string(), Some(3)),
        ]
    );
    // The child hangs under the parent's *db* id — the parent's legacy id
    // lost the ON CONFLICT keep to the pre-existing new-app row.
    {
        let conn = db.0.lock();
        let (kind, parent_id): (Option<String>, Option<String>) = conn
            .query_row(
                "SELECT kind, parent_id FROM workspaces WHERE id='legacy-child'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(kind.as_deref(), Some("worktree"));
        assert_eq!(parent_id.as_deref(), Some("new-id-shared"));
    }

    // Second run is a no-op: a removal in the new app is not resurrected.
    {
        let conn = db.0.lock();
        conn.execute("DELETE FROM workspaces WHERE id='legacy-ungrouped'", [])
            .unwrap();
    }
    import_legacy_workspaces_from(&db, &legacy_path).unwrap();
    assert_eq!(list(&db).len(), 3);
}

#[test]
fn legacy_import_without_legacy_file_only_sets_flag() {
    let scratch = Scratch::new();
    let db = Db::open_at(&scratch.path("app.db")).unwrap();
    import_legacy_workspaces_from(&db, &scratch.path("missing.json")).unwrap();
    assert!(list(&db).is_empty());
    let conn = db.0.lock();
    let flag: String = conn
        .query_row(
            "SELECT value FROM meta WHERE key='legacy_workspaces_import_v1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(flag, "1");
}
#[test]
fn plugin_kv_roundtrip_and_wipe() {
    let scratch = Scratch::new();
    let db = Db::open_at(&scratch.path("app.db")).unwrap();
    assert_eq!(db.plugin_kv_get("p1", "k").unwrap(), None);

    db.plugin_kv_set("p1", "k", &serde_json::json!({"n": 1}))
        .unwrap();
    db.plugin_kv_set("p1", "other", &serde_json::json!("s"))
        .unwrap();
    db.plugin_kv_set("p2", "k", &serde_json::json!(true))
        .unwrap();
    // Same key under another plugin is an independent row; overwrite wins.
    db.plugin_kv_set("p1", "k", &serde_json::json!({"n": 2}))
        .unwrap();
    assert_eq!(
        db.plugin_kv_get("p1", "k").unwrap(),
        Some(serde_json::json!({"n": 2}))
    );
    assert_eq!(
        db.plugin_kv_get("p2", "k").unwrap(),
        Some(serde_json::json!(true))
    );

    db.plugin_kv_delete("p1", "other").unwrap();
    assert_eq!(db.plugin_kv_get("p1", "other").unwrap(), None);

    db.plugin_kv_delete_all("p1").unwrap();
    assert_eq!(db.plugin_kv_get("p1", "k").unwrap(), None);
    assert_eq!(
        db.plugin_kv_get("p2", "k").unwrap(),
        Some(serde_json::json!(true))
    );
}

#[test]
fn record_accepted_internal_frame_hash_invalidates_fts_stamp() {
    // The FTS stamp tracks only file stat + INDEX_VERSION; a newly
    // recorded identity must re-pend the session so frame text ingested
    // before the record is re-indexed hidden.
    let scratch = Scratch::new();
    let db = Db::open_at(&scratch.path("app.db")).unwrap();
    db.0.lock()
        .execute(
            "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title)
             VALUES('claude', 's1', '/ws', 'f.jsonl', 10, 20, 'first message')",
            [],
        )
        .unwrap();
    db.0.lock()
        .execute(
            "INSERT INTO fts_state(engine, session_id, file_size, file_mtime_ms, version, indexed_at)
             VALUES('claude', 's1', 10, 20, '1', 30)",
            [],
        )
        .unwrap();
    assert!(db
        .record_accepted_internal_frame_hash("claude", "s1", &"a".repeat(64), "C:/repo")
        .unwrap());
    let remaining: i64 =
        db.0.lock()
            .query_row(
                "SELECT COUNT(*) FROM fts_state WHERE engine='claude' AND session_id='s1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
    assert_eq!(remaining, 0);
    // A duplicate record changes nothing and must leave stamps alone.
    db.0.lock()
        .execute(
            "INSERT INTO fts_state(engine, session_id, file_size, file_mtime_ms, version, indexed_at)
             VALUES('claude', 's1', 10, 20, '1', 30)",
            [],
        )
        .unwrap();
    assert!(!db
        .record_accepted_internal_frame_hash("claude", "s1", &"a".repeat(64), "C:/repo")
        .unwrap());
    let remaining: i64 =
        db.0.lock()
            .query_row(
                "SELECT COUNT(*) FROM fts_state WHERE engine='claude' AND session_id='s1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
    assert_eq!(remaining, 1);
    // A write failure between registration and invalidation must not
    // leave a new identity paired with a stale "current" stamp.
    db.0.lock()
        .execute_batch(
            "CREATE TEMP TRIGGER block_invalidation BEFORE DELETE ON fts_state
         BEGIN SELECT RAISE(ABORT, 'simulated stamp failure'); END;",
        )
        .unwrap();
    let next = "b".repeat(64);
    assert!(db
        .record_accepted_internal_frame_hash("claude", "s1", &next, "C:/repo")
        .is_err());
    assert!(!db
        .accepted_internal_frames("claude", "s1")
        .unwrap()
        .0
        .contains(&next));
    db.0.lock()
        .execute_batch("DROP TRIGGER block_invalidation;")
        .unwrap();
    assert!(db
        .record_accepted_internal_frame_hash("claude", "s1", &next, "C:/repo")
        .unwrap());
}

#[test]
fn accepted_internal_frames_are_deduplicated_and_signed_per_session() {
    let scratch = Scratch::new();
    let db = Db::open_at(&scratch.path("app.db")).unwrap();
    let first = "a".repeat(64);
    let second = "b".repeat(64);

    assert!(db
        .record_accepted_internal_frame_hash("claude", "s1", &first, "C:/repo")
        .unwrap());
    assert!(!db
        .record_accepted_internal_frame_hash("claude", "s1", &first, "C:/repo")
        .unwrap());
    assert!(db
        .record_accepted_internal_frame_hash("claude", "s1", &second, "C:/repo")
        .unwrap());

    let (hashes, signature) = db.accepted_internal_frames("claude", "s1").unwrap();
    assert_eq!(hashes, HashSet::from([first, second]));
    assert_eq!(signature, accepted_frame_set_signature(&hashes));

    // The scanner-facing index carries the same members and the same
    // per-session signature, so a reuse decision and a parse agree.
    let (index, table_signature) = db.accepted_internal_frame_index().unwrap();
    let indexed = index
        .get("claude")
        .and_then(|sessions| sessions.get("s1"))
        .expect("indexed session");
    assert_eq!(indexed.hashes, hashes);
    assert_eq!(indexed.signature, signature);
    assert!(!table_signature.is_empty());
    assert!(index.get("codex").is_none());
}

#[test]
fn workspace_metadata_reuses_registered_uuid() {
    let scratch = Scratch::new();
    let db = Db::open_at(&scratch.path("app.db")).unwrap();
    {
        let conn = db.0.lock();
        conn.execute(
            "INSERT INTO workspaces(id, path, name) VALUES('persistent-id', '/ws/project', 'project')",
            [],
        )
        .unwrap();
    }
    assert_eq!(
        db.workspace_metadata("/ws/project").unwrap(),
        Some(WorkspaceMetadata {
            id: "persistent-id".into(),
            path: "/ws/project".into(),
            name: Some("project".into()),
            git_branch: None,
            git_head: None,
            dirty: None,
        })
    );
    assert_eq!(db.workspace_metadata("/ws/missing").unwrap(), None);
}

#[test]
fn workspace_metadata_includes_repository_facts_only_for_repositories() {
    let scratch = Scratch::new();
    let db = Db::open_at(&scratch.path("app.db")).unwrap();
    let repo_path = scratch.path("repo");
    let repo = git2::Repository::init(&repo_path).unwrap();
    std::fs::write(repo_path.join("tracked.txt"), "clean\n").unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(std::path::Path::new("tracked.txt")).unwrap();
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    let signature = git2::Signature::now("test", "test@example.com").unwrap();
    let head = repo
        .commit(Some("HEAD"), &signature, &signature, "init", &tree, &[])
        .unwrap();
    let plain_path = scratch.path("plain");
    std::fs::create_dir(&plain_path).unwrap();
    {
        let conn = db.0.lock();
        conn.execute(
            "INSERT INTO workspaces(id, path, name) VALUES(?1, ?2, ?3)",
            rusqlite::params!["repo-id", repo_path.to_string_lossy(), "repo"],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO workspaces(id, path, name) VALUES(?1, ?2, ?3)",
            rusqlite::params!["plain-id", plain_path.to_string_lossy(), "plain"],
        )
        .unwrap();
    }

    let repository = serde_json::to_value(
        db.workspace_metadata(&repo_path.to_string_lossy())
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        repository["gitBranch"],
        repo.head().unwrap().shorthand().unwrap()
    );
    assert_eq!(repository["gitHead"], head.to_string());
    assert_eq!(repository["dirty"], false);

    let plain = serde_json::to_value(
        db.workspace_metadata(&plain_path.to_string_lossy())
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert!(plain.get("gitBranch").is_none());
    assert!(plain.get("gitHead").is_none());
    assert!(plain.get("dirty").is_none());
}

#[tokio::test]
async fn workspace_metadata_skips_local_git_probe_for_remote_workspaces() {
    let scratch = Scratch::new();
    let db = Db::open_at(&scratch.path("app.db")).unwrap();
    let repo_path = scratch.path("repo");
    let repo = git2::Repository::init(&repo_path).unwrap();
    std::fs::write(repo_path.join("tracked.txt"), "clean\n").unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(std::path::Path::new("tracked.txt")).unwrap();
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    let signature = git2::Signature::now("test", "test@example.com").unwrap();
    repo.commit(Some("HEAD"), &signature, &signature, "init", &tree, &[])
        .unwrap();

    {
        let conn = db.0.lock();
        conn.execute(
            "INSERT INTO workspaces(id, path, name, meta) VALUES(?1, ?2, ?3, ?4)",
            rusqlite::params![
                "remote-id",
                repo_path.to_string_lossy(),
                "remote",
                r#"{"wsl":{"distro":"Ubuntu"}}"#
            ],
        )
        .unwrap();
    }

    let remote = db
        .workspace_metadata(&repo_path.to_string_lossy())
        .unwrap()
        .unwrap();
    assert_eq!(remote.id, "remote-id");
    assert_eq!(remote.git_branch, None);
    assert_eq!(remote.git_head, None);
    assert_eq!(remote.dirty, None);

    let metadata = workspace_metadata_async(
        std::sync::Arc::new(db),
        "test-plugin".into(),
        repo_path.to_string_lossy().into_owned(),
        |_| Ok((true, false, vec!["workspace.metadata.read".into()])),
    )
    .await
    .unwrap();
    assert_eq!(metadata, remote);
}

#[tokio::test]
async fn workspace_metadata_reader_timeout_fails_closed_and_recovers() {
    use std::sync::Arc;
    use std::time::Duration;

    let scratch = Scratch::new();
    let db = Arc::new(Db::open_at(&scratch.path("app.db")).unwrap());
    db.0.lock()
        .execute(
            "INSERT INTO workspaces(id, path, name) VALUES('test-id', '/ws/project', 'project')",
            [],
        )
        .unwrap();

    let (ready, locked) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let other = Arc::clone(&db);
    let holder = tokio::task::spawn_blocking(move || {
        let _reader = other.read();
        ready.send(()).unwrap();
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    locked.await.unwrap();
    let lookup = |budget| {
        workspace_registration(
            Arc::clone(&db),
            "test-plugin".into(),
            "/ws/project".into(),
            |_| Ok((true, false, vec!["workspace.metadata.read".into()])),
            budget,
        )
    };
    let result = lookup(Duration::from_millis(30)).await;
    release.send(()).unwrap();
    holder.await.unwrap();
    assert_eq!(result.unwrap_err(), WORKSPACE_REGISTRATION_TIMEOUT);

    let (metadata, remote) = lookup(Duration::from_secs(1)).await.unwrap();
    assert_eq!(metadata.id, "test-id");
    assert!(!remote);
}

#[tokio::test]
async fn workspace_metadata_does_not_wait_for_a_stalled_permission_read() {
    use std::time::Duration;

    // The permission worker may finish after this test returns.
    let db = std::sync::Arc::new(Db(
        Mutex::new(Connection::open_in_memory().unwrap()),
        Mutex::new(Connection::open_in_memory().unwrap()),
    ));
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let lookup = workspace_registration(
        db,
        "test-plugin".into(),
        "/ws/project".into(),
        move |_| {
            let _ = wait.recv_timeout(Duration::from_secs(5));
            Ok((true, false, vec!["workspace.metadata.read".into()]))
        },
        Duration::from_millis(30),
    );
    let result = tokio::time::timeout(Duration::from_secs(2), lookup).await;
    drop(release);
    assert_eq!(
        result
            .expect("permission read outlived beforeTurn")
            .unwrap_err(),
        WORKSPACE_REGISTRATION_TIMEOUT
    );
}

#[tokio::test]
async fn workspace_metadata_async_runs_off_caller_thread_and_enforces_permissions() {
    let scratch = Scratch::new();
    let db = std::sync::Arc::new(Db::open_at(&scratch.path("app.db")).unwrap());
    let repo_path = scratch.path("repo");
    let repo = git2::Repository::init(&repo_path).unwrap();
    std::fs::write(repo_path.join("tracked.txt"), "clean\n").unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(std::path::Path::new("tracked.txt")).unwrap();
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    let signature = git2::Signature::now("test", "test@example.com").unwrap();
    let head = repo
        .commit(Some("HEAD"), &signature, &signature, "init", &tree, &[])
        .unwrap();

    {
        let conn = db.0.lock();
        conn.execute(
            "INSERT INTO workspaces(id, path, name) VALUES(?1, ?2, ?3)",
            rusqlite::params!["repo-id", repo_path.to_string_lossy(), "repo"],
        )
        .unwrap();
    }

    let caller_thread = std::thread::current().id();
    let checked_on_worker = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let worker_flag = std::sync::Arc::clone(&checked_on_worker);

    let meta = workspace_metadata_async(
        std::sync::Arc::clone(&db),
        "test-plugin".into(),
        format!("  {}  ", repo_path.to_string_lossy()),
        move |_| {
            worker_flag.store(
                std::thread::current().id() != caller_thread,
                std::sync::atomic::Ordering::SeqCst,
            );
            Ok((true, false, vec!["workspace.metadata.read".into()]))
        },
    )
    .await
    .unwrap();

    assert!(
        checked_on_worker.load(std::sync::atomic::Ordering::SeqCst),
        "workspace_metadata must run on a blocking worker, not the caller/UI thread"
    );
    assert_eq!(meta.id, "repo-id");
    assert_eq!(meta.git_head.as_deref(), Some(head.to_string().as_str()));
    assert_eq!(meta.dirty, Some(false));

    // Second call exercises the cached hot path and returns the same metadata.
    let cached = workspace_metadata_async(
        std::sync::Arc::clone(&db),
        "test-plugin".into(),
        repo_path.to_string_lossy().into_owned(),
        |_| Ok((true, false, vec!["workspace.metadata.read".into()])),
    )
    .await
    .unwrap();
    assert_eq!(cached, meta);

    // Permission / quarantine / disabled / unregistered rejections still fail cleanly.
    let missing_perm = workspace_metadata_async(
        std::sync::Arc::clone(&db),
        "no-perm".into(),
        repo_path.to_string_lossy().into_owned(),
        |_| Ok((true, false, vec![])),
    )
    .await
    .unwrap_err();
    assert!(missing_perm.contains("missing workspace.metadata.read permission"));

    let disabled = workspace_metadata_async(
        std::sync::Arc::clone(&db),
        "off".into(),
        repo_path.to_string_lossy().into_owned(),
        |_| Ok((false, false, vec!["workspace.metadata.read".into()])),
    )
    .await
    .unwrap_err();
    assert!(disabled.contains("plugin is disabled"));

    let quarantined = workspace_metadata_async(
        std::sync::Arc::clone(&db),
        "bad".into(),
        repo_path.to_string_lossy().into_owned(),
        |_| Ok((true, true, vec!["workspace.metadata.read".into()])),
    )
    .await
    .unwrap_err();
    assert!(quarantined.contains("plugin is quarantined"));

    let unregistered = workspace_metadata_async(
        std::sync::Arc::clone(&db),
        "test-plugin".into(),
        scratch.path("missing").to_string_lossy().into_owned(),
        |_| Ok((true, false, vec!["workspace.metadata.read".into()])),
    )
    .await
    .unwrap_err();
    assert!(unregistered.contains("workspace is not registered"));
}

#[test]
fn next_write_stamp_is_strictly_monotonic_and_wal_checkpoint_succeeds() {
    let s1 = next_write_stamp();
    let s2 = next_write_stamp();
    let s3 = next_write_stamp();
    assert!(
        s1 < s2 && s2 < s3,
        "stamps must strictly increase: {s1}, {s2}, {s3}"
    );

    let scratch = Scratch::new();
    let db = Db::open_at(&scratch.path("app.db")).unwrap();
    db.plugin_kv_set("p1", "k", &serde_json::json!(1)).unwrap();
    let (_log, _checkpointed) = db.wal_checkpoint_passive().unwrap();
}
#[test]
fn retired_usage_ledger_is_renamed_not_dropped() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE usage_ledger(id INTEGER PRIMARY KEY, ts INTEGER NOT NULL);
         CREATE INDEX idx_usage_ledger_ts ON usage_ledger(ts);
         INSERT INTO usage_ledger(ts) VALUES (1), (2);",
    )
    .unwrap();
    super::migration::retire_usage_ledger(&conn).unwrap();
    super::migration::retire_usage_ledger(&conn).unwrap(); // idempotent
    let kept: i64 = conn
        .query_row("SELECT COUNT(*) FROM usage_ledger_legacy", [], |r| r.get(0))
        .unwrap();
    assert_eq!(kept, 2, "legacy rows stay recoverable");
    let old: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name IN ('usage_ledger', 'idx_usage_ledger_ts')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(old, 0);
}

#[test]
fn legacy_import_does_not_mark_an_unreadable_source_as_complete() {
    let scratch = Scratch::new();
    let db = Db::open_at(&scratch.path("app.db")).unwrap();
    let path = scratch.path("workspaces.json");
    std::fs::create_dir(&path).unwrap();
    assert!(import_legacy_workspaces_from(&db, &path).is_err());
    std::fs::remove_dir(&path).unwrap();
    std::fs::write(&path, r#"[{"id":"retried","path":"/ok"}]"#).unwrap();
    import_legacy_workspaces_from(&db, &path).unwrap();
    assert_eq!(list(&db)[0].0, "retried");
}
