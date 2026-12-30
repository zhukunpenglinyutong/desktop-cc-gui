use super::*;

#[test]
fn session_effort_record_round_trips_and_takes_the_newest() {
    let scratch = Scratch::new();
    let db = Db::open_at(&scratch.path("app.db")).unwrap();
    db.0.lock()
        .execute(
            "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title)
             VALUES('omp', 's1', '/ws', 'f.jsonl', 1, 1, 'first message')",
            [],
        )
        .unwrap();
    // The join list_sessions runs: a session with no record has no effort.
    let read = || -> Option<String> {
        let conn = db.0.lock();
        conn.query_row(
            "SELECT e.effort FROM sessions s
             LEFT JOIN session_efforts e ON e.engine = s.engine AND e.session_id = s.session_id
             WHERE s.engine='omp' AND s.session_id='s1'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(read(), None, "no record yet");

    db.remember_session_effort("omp", "s1", "xhigh", 10)
        .unwrap();
    assert_eq!(read().as_deref(), Some("xhigh"), "the level survives");

    db.remember_session_effort("omp", "s1", "low", 20).unwrap();
    assert_eq!(read().as_deref(), Some("low"), "newest wins");

    // Out-of-order older write (e.g. a slower blocking task from an earlier
    // plugin/IPC call) must not clobber the newer choice.
    db.remember_session_effort("omp", "s1", "high", 15).unwrap();
    assert_eq!(read().as_deref(), Some("low"), "stale stamp is ignored");
}

#[test]
fn session_provider_record_round_trips_and_takes_the_newest() {
    let scratch = Scratch::new();
    let db = Db::open_at(&scratch.path("app.db")).unwrap();
    db.0.lock()
        .execute(
            "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title)
             VALUES('claude', 's1', '/ws', 'f.jsonl', 1, 1, 'first message')",
            [],
        )
        .unwrap();
    let read = || -> Option<String> {
        let conn = db.0.lock();
        conn.query_row(
            "SELECT p.provider_id FROM sessions s
             LEFT JOIN session_providers p ON p.engine = s.engine AND p.session_id = s.session_id
             WHERE s.engine='claude' AND s.session_id='s1'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(read(), None, "no record yet");

    db.remember_session_provider("claude", "s1", "chan-a", 10)
        .unwrap();
    assert_eq!(read().as_deref(), Some("chan-a"), "the channel survives");

    db.remember_session_provider("claude", "s1", "__local_settings_json__", 20)
        .unwrap();
    assert_eq!(
        read().as_deref(),
        Some("__local_settings_json__"),
        "newest wins"
    );

    db.remember_session_provider("claude", "s1", "stale-chan", 12)
        .unwrap();
    assert_eq!(
        read().as_deref(),
        Some("__local_settings_json__"),
        "stale stamp is ignored"
    );
}

#[test]
fn session_model_record_round_trips_and_takes_the_newest() {
    let scratch = Scratch::new();
    let db = Db::open_at(&scratch.path("app.db")).unwrap();
    db.0.lock()
        .execute(
            "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title)
             VALUES('omp', 's1', '/ws', 'f.jsonl', 1, 1, 'first message')",
            [],
        )
        .unwrap();
    // The join list_sessions runs: a session with no record has no model.
    let read = || -> Option<String> {
        let conn = db.0.lock();
        conn.query_row(
            "SELECT m.model FROM sessions s
             LEFT JOIN session_models m ON m.engine = s.engine AND m.session_id = s.session_id
             WHERE s.engine='omp' AND s.session_id='s1'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(read(), None, "no record yet");

    db.remember_session_model("omp", "s1", "agentrouter qunyou/deepseek-v4-flash", 10)
        .unwrap();
    assert_eq!(
        read().as_deref(),
        Some("agentrouter qunyou/deepseek-v4-flash"),
        "the provider-qualified id is what survives"
    );

    db.remember_session_model("omp", "s1", "薄荷/claude-opus-5", 20)
        .unwrap();
    assert_eq!(read().as_deref(), Some("薄荷/claude-opus-5"), "newest wins");

    db.remember_session_model("omp", "s1", "stale/model", 15)
        .unwrap();
    assert_eq!(
        read().as_deref(),
        Some("薄荷/claude-opus-5"),
        "stale stamp is ignored"
    );
}

#[test]
fn session_model_survives_reopen_per_engine_and_session_in_any_write_order() {
    let scratch = Scratch::new();
    let path = scratch.path("app.db");
    let db = Db::open_at(&path).unwrap();
    // Three engines share one session id. OMP changes models, Claude
    // picks one explicitly, and Codex has no request-side model record.
    let writes = [
        ("omp", "old", 10),
        ("omp", "薄荷", 30),
        ("claude", "flash-code", 20),
    ];
    let orders = [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ];
    for (i, order) in orders.iter().enumerate() {
        let id = format!("s{i}");
        for engine in ["omp", "claude", "codex"] {
            db.0.lock()
                .execute(
                    "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms)
                     VALUES(?1, ?2, '/ws', 'f.jsonl', 1, 1)",
                    [engine, &id],
                )
                .unwrap();
        }
        for &index in order {
            let (engine, model, stamp) = writes[index];
            db.remember_session_model(engine, &id, &format!("relay{i}/{model}"), stamp)
                .unwrap();
        }
    }
    drop(db);

    let db = Db::open_at(&path).unwrap();
    for (i, order) in orders.iter().enumerate() {
        let id = format!("s{i}");
        for (engine, expected) in [
            ("omp", Some(format!("relay{i}/薄荷"))),
            ("claude", Some(format!("relay{i}/flash-code"))),
            ("codex", None),
        ] {
            let session = crate::history::reader::session_meta_by_id(&db, engine, &id)
                .unwrap()
                .unwrap();
            assert_eq!(session.model, expected, "{engine}/{id}, order {order:?}");
        }
    }
}

/// The stamp counter restarts with the process. A row stamped while the
/// wall clock ran ahead must not make every later choice look stale once
/// the clock is corrected and the app reopens the database.
#[test]
fn write_stamps_resume_above_stamps_already_on_disk() {
    let scratch = Scratch::new();
    let path = scratch.path("app.db");
    let read = |db: &Db| -> Option<String> {
        db.read()
            .query_row(
                "SELECT model FROM session_models WHERE engine='omp' AND session_id='s1'",
                [],
                |r| r.get(0),
            )
            .optional()
            .unwrap()
    };
    {
        let db = Db::open_at(&path).unwrap();
        let clock_ran_an_hour_ahead = next_write_stamp() + 3_600_000_000;
        db.remember_session_model("omp", "s1", "fast-clock/model", clock_ran_an_hour_ahead)
            .unwrap();
        assert_eq!(read(&db).as_deref(), Some("fast-clock/model"));
    }

    let db = Db::open_at(&path).unwrap();
    db.remember_session_model("omp", "s1", "after-restart/model", next_write_stamp())
        .unwrap();
    assert_eq!(
        read(&db).as_deref(),
        Some("after-restart/model"),
        "a choice made after reopening wins over the fast-clock row"
    );
}
