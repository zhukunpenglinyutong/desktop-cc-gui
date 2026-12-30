use super::*;

#[test]
fn rewrite_lookup_requires_a_session_meta_identity_on_the_first_line() {
    let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
    let other = "01a20d5d-9999-7000-8000-000000000099";
    let real = format!(
        "{}\n",
        serde_json::json!({"type":"session_meta","payload":{"id":other}})
    );
    for (tag, prefix) in [
        ("blank", "\n".to_string()),
        ("object", "{}\n".to_string()),
        (
            "missing-id",
            "{\"type\":\"session_meta\",\"payload\":{}}\n".to_string(),
        ),
    ] {
        let home = scratch(&format!("strict-header-{tag}"));
        let day = home.join("sessions/2026/01/02");
        std::fs::create_dir_all(&day).unwrap();
        let path = day.join(format!("rollout-2026-01-02T03-04-05-{thread}.jsonl"));
        std::fs::write(&path, format!("{prefix}{real}")).unwrap();
        {
            let conn = rusqlite::Connection::open(home.join("state_7.sqlite")).unwrap();
            conn.execute(
                "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO threads (id, rollout_path) VALUES (?1, ?2)",
                rusqlite::params![thread, path.to_string_lossy()],
            )
            .unwrap();
        }

        assert_eq!(rollout_path(&home, thread), Some(path.clone()));
        assert_eq!(rollout_path_for_rewrite(&home, thread), None, "{tag}");
        std::fs::remove_dir_all(home).ok();
    }
}

#[test]
fn rewrite_lookup_keeps_the_revert_version_when_a_home_is_copied() {
    let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
    let rollout_id = "01a20d5d-9999-7000-8000-000000000001";
    let home_a = scratch("copy-version-a");
    let home_b = scratch("copy-version-b");
    let make = |home: &Path| {
        let day = home.join("sessions/2026/01/02");
        std::fs::create_dir_all(&day).unwrap();
        let ordinary = day.join(format!("rollout-2026-01-02T03-04-05-{thread}.jsonl"));
        let reverted = day.join(format!(
            "rollout-2026-01-02T03-05-00-{thread}_{rollout_id}.jsonl"
        ));
        let meta = format!(
            "{}\n",
            serde_json::json!({"type":"session_meta","payload":{"id":thread}})
        );
        std::fs::write(&ordinary, &meta).unwrap();
        std::fs::write(&reverted, &meta).unwrap();
        (ordinary, reverted)
    };
    let (_ordinary_a, reverted_a) = make(&home_a);
    let (ordinary_b, reverted_b) = make(&home_b);
    {
        let conn = rusqlite::Connection::open(home_b.join("state_7.sqlite")).unwrap();
        conn.execute(
            "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO threads (id, rollout_path) VALUES (?1, ?2)",
            rusqlite::params![thread, reverted_a.to_string_lossy()],
        )
        .unwrap();
    }

    assert_eq!(
        rollout_path_for_rewrite(&home_b, thread),
        Some(reverted_b.clone())
    );
    std::fs::remove_file(&reverted_b).unwrap();
    assert_eq!(
        rollout_path_for_rewrite(&home_b, thread),
        None,
        "a stale revert pointer must not fall back to the pre-revert rollout"
    );
    assert!(ordinary_b.exists());
    std::fs::remove_dir_all(home_a).ok();
    std::fs::remove_dir_all(home_b).ok();
}

#[test]
fn ambiguous_versions_and_unreadable_headers_block_rewrites() {
    let home = scratch("ambiguous");
    let name = format!("rollout-2026-01-02T03-04-05-{T1}.jsonl");
    let live = home.join("sessions").join(&name);
    let archived = home.join("archived_sessions").join(&name);
    let header = serde_json::json!({"type":"session_meta","payload":{"id":T1}});
    for path in [&live, &archived] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, header.to_string()).unwrap();
    }
    assert_eq!(rollout_path(&home, T1), Some(live.clone()));
    assert_eq!(rollout_path_for_rewrite(&home, T1), None);
    std::fs::remove_file(archived).unwrap();
    assert_eq!(rollout_path_for_rewrite(&home, T1), Some(live.clone()));
    std::fs::write(live, [0xff, b'\n']).unwrap();
    assert_eq!(rollout_path(&home, T1), None);
    assert_eq!(rollout_path_for_rewrite(&home, T1), None);
    std::fs::remove_dir_all(home).unwrap();
}
