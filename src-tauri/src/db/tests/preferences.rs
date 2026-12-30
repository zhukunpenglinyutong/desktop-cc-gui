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

    db.remember_session_provider("claude", "s1", "chan-a", 10, false)
        .unwrap();
    assert_eq!(read().as_deref(), Some("chan-a"), "the channel survives");

    db.remember_session_provider("claude", "s1", "__local_settings_json__", 20, false)
        .unwrap();
    assert_eq!(
        read().as_deref(),
        Some("__local_settings_json__"),
        "newest wins"
    );

    db.remember_session_provider("claude", "s1", "stale-chan", 12, false)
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

#[test]
fn session_provider_first_bind_is_insert_only_and_keeps_its_model() {
    let scratch = Scratch::new();
    let db = Db::open_at(&scratch.path("app.db")).unwrap();

    assert!(db
        .bind_session_provider_if_absent("claude", "s1", "chan-a", Some("chan-a/model"), 10)
        .unwrap());
    assert!(!db
        .bind_session_provider_if_absent("claude", "s1", "chan-b", Some("chan-b/model"), 20)
        .unwrap());

    let saved: (String, String, i64) = db
        .read()
        .query_row(
            "SELECT p.provider_id, m.model, m.updated_at
             FROM session_providers p
             LEFT JOIN session_models m ON m.engine=p.engine AND m.session_id=p.session_id
             WHERE p.engine='claude' AND p.session_id='s1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(saved, ("chan-a".into(), "chan-a/model".into(), 10));
}

#[test]
fn session_provider_explicit_choice_wins_before_a_stale_first_bind() {
    let scratch = Scratch::new();
    let db = Db::open_at(&scratch.path("app.db")).unwrap();

    db.remember_session_provider("claude", "s1", "chan-b", 20, false)
        .unwrap();
    db.remember_session_model("claude", "s1", "chan-b/model", 20)
        .unwrap();
    assert!(!db
        .bind_session_provider_if_absent("claude", "s1", "chan-a", Some("chan-a/model"), 10)
        .unwrap());

    let saved: (String, String) = db
        .read()
        .query_row(
            "SELECT p.provider_id, m.model
             FROM session_providers p
             LEFT JOIN session_models m ON m.engine=p.engine AND m.session_id=p.session_id
             WHERE p.engine='claude' AND p.session_id='s1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(saved, ("chan-b".into(), "chan-b/model".into()));
}

#[test]
fn session_provider_explicit_switch_can_overwrite_a_first_bind() {
    let scratch = Scratch::new();
    let db = Db::open_at(&scratch.path("app.db")).unwrap();

    assert!(db
        .bind_session_provider_if_absent("claude", "s1", "chan-a", Some("chan-a/model"), 10)
        .unwrap());
    db.remember_session_provider("claude", "s1", "chan-b", 20, true)
        .unwrap();

    let saved: (String, String, i64) = db
        .read()
        .query_row(
            "SELECT p.provider_id, m.model, m.updated_at
             FROM session_providers p
             LEFT JOIN session_models m ON m.engine=p.engine AND m.session_id=p.session_id
             WHERE p.engine='claude' AND p.session_id='s1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(saved, ("chan-b".into(), "".into(), 20));
}

#[test]
fn session_provider_late_first_bind_cannot_replace_the_winning_model() {
    let scratch = Scratch::new();
    let db = Db::open_at(&scratch.path("app.db")).unwrap();

    assert!(db
        .bind_session_provider_if_absent("omp", "s1", "chan-b", Some("chan-b/model"), 20)
        .unwrap());
    assert!(!db
        .bind_session_provider_if_absent("omp", "s1", "chan-a", Some("chan-a/model"), 30)
        .unwrap());

    let saved: (String, String, i64) = db
        .read()
        .query_row(
            "SELECT p.provider_id, m.model, m.updated_at
             FROM session_providers p
             LEFT JOIN session_models m ON m.engine=p.engine AND m.session_id=p.session_id
             WHERE p.engine='omp' AND p.session_id='s1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(saved, ("chan-b".into(), "chan-b/model".into(), 20));
}

#[test]
fn session_provider_first_bind_rolls_back_when_the_model_write_fails() {
    let scratch = Scratch::new();
    let db = Db::open_at(&scratch.path("app.db")).unwrap();
    db.0.lock()
        .execute_batch(
            "CREATE TEMP TRIGGER reject_model BEFORE INSERT ON session_models
             BEGIN SELECT RAISE(ABORT, 'model write rejected'); END;",
        )
        .unwrap();

    let error = db
        .bind_session_provider_if_absent("claude", "s1", "chan-a", Some("a-model"), 10)
        .unwrap_err();
    assert!(error.contains("model write rejected"), "{error}");

    // A failed model insert must leave the provider slot available, too.
    assert!(db
        .bind_session_provider_if_absent("claude", "s1", "chan-b", None, 20)
        .unwrap());
}

#[test]
fn session_provider_rejects_stale_writers_and_resets_even_a_later_old_model() {
    let scratch = Scratch::new();
    let path = scratch.path("app.db");
    let db = Db::open_at(&path).unwrap();
    let other = Db::open_at(&path).unwrap();
    assert!(db
        .bind_session_provider_if_absent("omp", "s", "A", None, 10)
        .unwrap());
    assert!(db
        .remember_model_for_provider("omp", "s", Some("A"), "old", 30)
        .unwrap());
    other
        .remember_session_provider("omp", "s", "B", 20, true)
        .unwrap();
    assert!(!db
        .remember_model_for_provider("omp", "s", Some("A"), "late", 40)
        .unwrap());
    assert!(!db
        .remember_model_for_provider("omp", "s", None, "unbound", 50)
        .unwrap());
    let read = || -> (String, String) {
        db.read()
            .query_row(
                "SELECT provider_id, model FROM session_providers
                 JOIN session_models USING(engine, session_id)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    };
    assert_eq!(read(), ("B".into(), "".into()));
    // A's write at 30 acquired the lock before the switch at 20.
    // B's own first pick at 25 must still beat that switch.
    assert!(other
        .remember_model_for_provider("omp", "s", Some("B"), "first-b", 25)
        .unwrap());
    assert_eq!(read(), ("B".into(), "first-b".into()));
    assert!(!other
        .remember_model_for_provider("omp", "s", Some("B"), "stale-b", 24)
        .unwrap());
    assert_eq!(read(), ("B".into(), "first-b".into()));
    assert!(other
        .remember_model_for_provider("omp", "s", Some("B"), "chosen", 60)
        .unwrap());
    other
        .0
        .lock()
        .execute_batch(
            "CREATE TEMP TRIGGER reject_reset BEFORE UPDATE ON session_models
             BEGIN SELECT RAISE(ABORT, 'reset rejected'); END;",
        )
        .unwrap();
    let error = other
        .remember_session_provider("omp", "s", "C", 70, true)
        .unwrap_err();
    assert!(error.contains("reset rejected"));
    assert_eq!(read(), ("B".into(), "chosen".into()));
}

#[test]
fn session_provider_first_bind_without_a_model_retires_the_unbound_selector() {
    let scratch = Scratch::new();
    let db = Db::open_at(&scratch.path("app.db")).unwrap();
    assert!(db
        .remember_model_for_provider("omp", "s", None, "legacy", 10)
        .unwrap());
    assert!(db
        .bind_session_provider_if_absent("omp", "s", "B", None, 20)
        .unwrap());
    let model: Option<String> = db
        .read()
        .query_row(
            "SELECT m.model FROM session_providers p
             LEFT JOIN session_models m USING(engine, session_id)
             WHERE p.engine='omp' AND p.session_id='s' AND p.provider_id='B'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(model, None);
}

fn memory_preferences() -> Db {
    let uri = format!("file:{}?mode=memory&cache=shared", uuid::Uuid::new_v4());
    let writer = Connection::open(&uri).unwrap();
    migrate(&writer).unwrap();
    Db(Mutex::new(writer), Mutex::new(Connection::open(uri).unwrap()))
}

#[test]
fn session_provider_checks_the_persisted_owner_even_when_the_client_reselects_a() {
    let db = memory_preferences();
    let saved = || -> (String, i64, String, i64) {
        db.read()
            .query_row(
                "SELECT p.provider_id, p.updated_at, m.model, m.updated_at
                 FROM session_providers p JOIN session_models m USING(engine, session_id)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap()
    };
    // A fork copies its model before recording its first provider.
    db.remember_session_model("omp", "s", "B-only", 10).unwrap();
    db.remember_session_provider("omp", "s", "B", 10, false)
        .unwrap();
    db.remember_session_provider("omp", "s", "B", 20, false)
        .unwrap();
    assert_eq!(saved(), ("B".into(), 20, "B-only".into(), 10));
    for reset in [false, true] {
        db.remember_session_provider("omp", "s", "A", 15, reset)
            .unwrap();
        assert_eq!(saved(), ("B".into(), 20, "B-only".into(), 10));
    }
    db.remember_session_provider("omp", "s", "A", 30, false)
        .unwrap();
    assert_eq!(saved(), ("A".into(), 30, "".into(), 30));
    assert!(db
        .remember_model_for_provider("omp", "s", Some("A"), "A-only", 40)
        .unwrap());
    db.remember_session_provider("omp", "s", "A", 35, true)
        .unwrap();
    assert_eq!(saved(), ("A".into(), 35, "A-only".into(), 40));
    db.remember_session_provider("omp", "s", "A", 50, true)
        .unwrap();
    assert_eq!(saved(), ("A".into(), 50, "".into(), 50));
}

#[test]
fn session_provider_implicit_reset_failure_rolls_back_the_switch() {
    let db = memory_preferences();
    db.bind_session_provider_if_absent("omp", "s", "B", Some("B-only"), 10)
        .unwrap();
    db.0.lock()
        .execute_batch(
            "CREATE TEMP TRIGGER reject_reset BEFORE UPDATE ON session_models
             BEGIN SELECT RAISE(ABORT, 'reset rejected'); END;",
        )
        .unwrap();
    let error = db
        .remember_session_provider("omp", "s", "A", 20, false)
        .unwrap_err();
    assert!(error.contains("reset rejected"));
    let saved: (String, String) = db
        .read()
        .query_row(
            "SELECT provider_id, model FROM session_providers
             JOIN session_models USING(engine, session_id)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(saved, ("B".into(), "B-only".into()));
}

#[test]
fn session_provider_concurrent_first_bind_has_one_owner_and_one_matching_model() {
    let scratch = Scratch::new();
    let path = scratch.path("app.db");
    let a = Db::open_at(&path).unwrap();
    let b = Db::open_at(&path).unwrap();
    assert_single_binding(&a, &b);
}

#[test]
fn session_provider_concurrent_first_bind_in_memory() {
    let db = memory_preferences();
    assert_single_binding(&db, &db);
}

fn assert_single_binding(a: &Db, b: &Db) {
    let barrier = std::sync::Barrier::new(2);
    let bind = |db: &Db, channel: &str| {
        barrier.wait();
        db.bind_session_provider_if_absent("omp", "s", channel, Some(channel), 10)
            .unwrap()
    };
    let (won_a, won_b) = std::thread::scope(|s| {
        let first = s.spawn(|| bind(a, "A"));
        let second = bind(b, "B");
        (first.join().unwrap(), second)
    });
    assert_ne!(won_a, won_b);
    let saved: (String, String) = a
        .read()
        .query_row(
            "SELECT provider_id, model FROM session_providers
             JOIN session_models USING(engine, session_id)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let winner = if won_a { "A" } else { "B" };
    assert_eq!(saved, (winner.into(), winner.into()));
}
