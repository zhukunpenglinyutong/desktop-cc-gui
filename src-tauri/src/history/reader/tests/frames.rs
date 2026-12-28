use super::*;

/// The page a restored conversation renders hides exactly the frames a live
/// capture validator accepted, and recording a new identity re-derives the
/// page instead of serving the parse cached under the older identity set.
#[test]
fn session_page_hides_only_recorded_internal_frames() {
    let home = scratch_dir("page-frames");
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let file = home.join("s.jsonl");
    let recorded = "<CCGUI_INTERNAL_abcdefgh>{\"pluginId\":\"bridge\"}</CCGUI_INTERNAL_abcdefgh>";
    let unrecorded = "<CCGUI_INTERNAL_zzzzzzzz>{\"pluginId\":\"other\"}</CCGUI_INTERNAL_zzzzzzzz>";
    write_session(
        &file,
        &workspace,
        &format!("answer {recorded} tail {unrecorded}"),
    );

    let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
    {
        let conn = db.0.lock();
        conn.execute(
            "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms)
             VALUES('omp', 'sid-1', ?1, ?2, 1, 1)",
            rusqlite::params![
                workspace.to_string_lossy(),
                file.to_string_lossy(),
            ],
        )
        .unwrap();
    }

    // Nothing recorded yet: both frames are ordinary model output.
    let page = load_session_page_blocking(&db, "omp", "sid-1", None, None, false).unwrap();
    let assistant = |page: &SessionPage| {
        page.messages
            .iter()
            .find(|m| m.role == "assistant")
            .expect("assistant row")
            .text
            .clone()
    };
    assert_eq!(
        assistant(&page),
        format!("answer {recorded} tail {unrecorded}")
    );

    // Recording one identity hides that frame only. The first page was
    // cached under the empty identity set, so a cache keyed on file stat
    // alone would still serve the stale text here.
    db.record_accepted_internal_frame_hash(
        "omp",
        "sid-1",
        &crate::history::internal_frame_hash(recorded),
        &workspace.to_string_lossy(),
    )
    .unwrap();
    let page = load_session_page_blocking(&db, "omp", "sid-1", None, None, false).unwrap();
    assert_eq!(assistant(&page), format!("answer  tail {unrecorded}"));

    drop(db);
    std::fs::remove_dir_all(&home).ok();
}

/// A remote workspace's turn records accepted frame identities exactly like
/// a local one — `record_accepted_internal_frame` scopes them by
/// `(engine, session_id)` and never consults the `sessions` table — so the
/// remote page must consult the same table. Parsing a remote transcript with
/// an empty set re-reveals the whole handoff payload the capture validator
/// hid from the live transcript. Note there is deliberately no `sessions`
/// row here: a remote session has none, which is what made the empty-set
/// resolution look defensible.
#[test]
fn remote_session_page_hides_recorded_internal_frames() {
    let home = scratch_dir("remote-frames");
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let cache = home.join("remote-cache.jsonl");
    let recorded = "<CCGUI_INTERNAL_abcdefgh>{\"pluginId\":\"bridge\"}</CCGUI_INTERNAL_abcdefgh>";
    let unrecorded = "<CCGUI_INTERNAL_zzzzzzzz>{\"pluginId\":\"other\"}</CCGUI_INTERNAL_zzzzzzzz>";
    write_session(
        &cache,
        &workspace,
        &format!("answer {recorded} tail {unrecorded}"),
    );

    let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
    let assistant = |page: &SessionPage| {
        page.messages
            .iter()
            .find(|m| m.role == "assistant")
            .expect("assistant row")
            .text
            .clone()
    };

    db.record_accepted_internal_frame_hash(
        "omp",
        "sid-1",
        &crate::history::internal_frame_hash(recorded),
        &workspace.to_string_lossy(),
    )
    .unwrap();

    let page =
        remote_session_page_blocking(&db, "omp", "sid-1", &cache, None, None, false).unwrap();
    assert_eq!(assistant(&page), format!("answer  tail {unrecorded}"));

    drop(db);
    std::fs::remove_dir_all(&home).ok();
}

/// The scope one identity is stored under is bounded: only engines this app
/// runs, and only ids short enough to be native session ids. Without both,
/// the table becomes arbitrary storage that taxes every later scan.
#[test]
fn recorded_frame_scope_rejects_unknown_engines_and_oversized_ids() {
    assert_eq!(
        recordable_frame_scope(" omp ", " sid-1 ").unwrap(),
        ("omp".to_string(), "sid-1".to_string())
    );
    assert!(recordable_frame_scope("not-an-engine", "sid-1").is_err());
    assert!(recordable_frame_scope("omp", "").is_err());
    assert!(recordable_frame_scope("omp", &"x".repeat(MAX_RECORDED_SESSION_ID_LEN + 1)).is_err());
}

/// Deleting a conversation drops the identities scoped to it. They can never
/// match another session's frames again, and every scan re-reads and hashes
/// the whole table, so orphans are a permanent tax.
#[test]
fn deleting_a_session_drops_its_recorded_frame_identities() {
    let home = scratch_dir("delete-frames");
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let file = home.join("s.jsonl");
    write_session(&file, &workspace, "answer");
    let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
    {
        let conn = db.0.lock();
        conn.execute(
            "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms)
             VALUES('omp', 'sid-1', ?1, ?2, 1, 1)",
            rusqlite::params![workspace.to_string_lossy(), file.to_string_lossy()],
        )
        .unwrap();
    }
    db.record_accepted_internal_frame_hash(
        "omp",
        "sid-1",
        &"a".repeat(64),
        &workspace.to_string_lossy(),
    )
    .unwrap();
    db.record_accepted_internal_frame_hash(
        "omp",
        "kept",
        &"b".repeat(64),
        &workspace.to_string_lossy(),
    )
    .unwrap();
    for session_id in ["sid-1", "kept"] {
        db.remember_session_provider("omp", session_id, "provider", 1)
            .unwrap();
        let session = SessionMeta {
            engine: "omp".into(),
            session_id: session_id.into(),
            workspace_path: workspace.to_string_lossy().into_owned(),
            ..archived_fixture()
        };
        archive_session_in(&db, &session).unwrap();
    }

    delete_session_blocking(&db, "omp", "sid-1").unwrap();

    assert!(db
        .accepted_internal_frames("omp", "sid-1")
        .unwrap()
        .0
        .is_empty());
    assert_eq!(
        db.accepted_internal_frames("omp", "kept").unwrap().0.len(),
        1
    );
    let archived = list_archived_sessions_from(&db).unwrap();
    assert_eq!(archived.len(), 1);
    assert_eq!(archived[0].session_id, "kept");
    let providers: Vec<String> =
        db.0.lock()
            .prepare("SELECT session_id FROM session_providers WHERE engine='omp'")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
    assert_eq!(providers, ["kept"]);

    drop(db);
    std::fs::remove_dir_all(&home).ok();
}

#[tokio::test]
async fn remote_delete_failure_preserves_all_frame_identities() {
    let scratch = Scratch::new();
    let db = Arc::new(crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap());
    for (engine, session_id, hash) in [
        ("dsh", "remote-1", "a"),
        ("dsh", "kept", "b"),
        ("omp", "remote-1", "c"),
    ] {
        db.record_accepted_internal_frame_hash(engine, session_id, &hash.repeat(64), "/remote/ws")
            .unwrap();
    }
    let before = (
        db.accepted_internal_frames("dsh", "remote-1").unwrap(),
        db.accepted_internal_frames("dsh", "kept").unwrap(),
        db.accepted_internal_frames("omp", "remote-1").unwrap(),
    );

    let result = delete_remote_session_and_frames(
        Arc::clone(&db),
        "dsh".to_string(),
        "remote-1".to_string(),
        async { Err("remote transcript removal failed".to_string()) },
    )
    .await;

    assert_eq!(result, Err("remote transcript removal failed".to_string()));
    assert_eq!(
        (
            db.accepted_internal_frames("dsh", "remote-1").unwrap(),
            db.accepted_internal_frames("dsh", "kept").unwrap(),
            db.accepted_internal_frames("omp", "remote-1").unwrap(),
        ),
        before
    );
}

#[tokio::test]
async fn remote_delete_success_reclaims_only_its_session_frame_identities() {
    let scratch = Scratch::new();
    let db = Arc::new(crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap());
    // Remote identities have no local sessions row to join against.
    for (engine, session_id, hash) in [
        ("dsh", "remote-1", "a"),
        ("dsh", "remote-1", "b"),
        ("dsh", "kept", "c"),
        ("omp", "remote-1", "d"),
    ] {
        db.record_accepted_internal_frame_hash(engine, session_id, &hash.repeat(64), "/remote/ws")
            .unwrap();
    }
    let before = db.accepted_internal_frames("dsh", "remote-1").unwrap();
    let same_engine = db.accepted_internal_frames("dsh", "kept").unwrap();
    let same_session_id = db.accepted_internal_frames("omp", "remote-1").unwrap();

    delete_remote_session_and_frames(
        Arc::clone(&db),
        "dsh".to_string(),
        "remote-1".to_string(),
        async {
            // Nothing can be reclaimed before the remote operation succeeds.
            assert_eq!(
                db.accepted_internal_frames("dsh", "remote-1").unwrap(),
                before
            );
            Ok(String::new())
        },
    )
    .await
    .unwrap();

    assert!(db
        .accepted_internal_frames("dsh", "remote-1")
        .unwrap()
        .0
        .is_empty());
    assert_eq!(
        db.accepted_internal_frames("dsh", "kept").unwrap(),
        same_engine
    );
    assert_eq!(
        db.accepted_internal_frames("omp", "remote-1").unwrap(),
        same_session_id
    );
}
