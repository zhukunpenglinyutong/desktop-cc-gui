use super::*;

#[test]
fn the_rollout_is_found_by_thread_id_in_any_day() {
    let dir = scratch("lookup");
    let day = dir.join("sessions").join("2026").join("01").join("02");
    std::fs::create_dir_all(&day).unwrap();
    let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
    let wanted = day.join(format!("rollout-2026-01-02T03-04-05-{thread}.jsonl"));
    std::fs::write(&wanted, "").unwrap();
    std::fs::write(day.join("rollout-2026-01-02T03-04-05-other.jsonl"), "").unwrap();
    assert_eq!(rollout_path(&dir, thread), Some(wanted));
    assert_eq!(rollout_path(&dir, &thread[..8]), None);
    assert_eq!(rollout_path(&dir, "missing"), None);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn reverted_thread_uses_the_state_db_selected_rollout() {
    let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
    let mut homes = Vec::new();
    let mut selected = Vec::new();
    for tag in ["home-a", "home-b"] {
        let home = scratch(tag);
        let day = home.join("sessions/2026/01/02");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::write(
            day.join(format!("rollout-2026-01-02T03-04-05-{thread}.jsonl")),
            "{}\n",
        )
        .unwrap();
        let reverted = day.join(format!(
            "rollout-2026-01-02T03-05-00-{thread}_01a20d5d-9999-7000-8000-000000000001.jsonl"
        ));
        std::fs::write(&reverted, "{}\n").unwrap();
        {
            let conn = rusqlite::Connection::open(home.join("state_7.sqlite")).unwrap();
            conn.execute(
                "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO threads (id, rollout_path) VALUES (?1, ?2)",
                rusqlite::params![thread, reverted.to_string_lossy()],
            )
            .unwrap();
        }
        selected.push(reverted);
        homes.push(home);
    }
    for (home, expected) in homes.iter().zip(&selected) {
        assert_eq!(rollout_path(home, thread).as_ref(), Some(expected));
    }
    for home in homes {
        std::fs::remove_dir_all(home).ok();
    }
}

#[test]
fn stale_cross_home_state_pointer_does_not_escape_the_selected_home() {
    let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
    let home_a = scratch("stale-a");
    let home_b = scratch("stale-b");
    let make = |home: &Path| {
        let day = home.join("sessions/2026/01/02");
        std::fs::create_dir_all(&day).unwrap();
        let path = day.join(format!("rollout-2026-01-02T03-04-05-{thread}.jsonl"));
        std::fs::write(
            &path,
            format!(
                "{}\n",
                serde_json::json!({"type":"session_meta","payload":{"id":thread}})
            ),
        )
        .unwrap();
        path
    };
    let path_a = make(&home_a);
    let path_b = make(&home_b);
    {
        let conn = rusqlite::Connection::open(home_b.join("state_7.sqlite")).unwrap();
        conn.execute(
            "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO threads (id, rollout_path) VALUES (?1, ?2)",
            rusqlite::params![thread, path_a.to_string_lossy()],
        )
        .unwrap();
    }
    assert_eq!(rollout_path(&home_b, thread), Some(path_b));
    std::fs::remove_dir_all(home_a).ok();
    std::fs::remove_dir_all(home_b).ok();
}

#[test]
fn state_pointer_with_a_mismatched_file_header_is_rejected() {
    let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
    let other = "01a20d5d-9999-7000-8000-000000000099";
    let home = scratch("wrong-header");
    let day = home.join("sessions/2026/01/02");
    std::fs::create_dir_all(&day).unwrap();
    let path = day.join(format!("rollout-2026-01-02T03-04-05-{thread}.jsonl"));
    std::fs::write(
        &path,
        format!(
            "{}\n",
            serde_json::json!({"type":"session_meta","payload":{"id":other}})
        ),
    )
    .unwrap();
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
    assert_eq!(rollout_path(&home, thread), None);
    std::fs::remove_dir_all(home).ok();
}

#[test]
fn a_plain_rollout_shadows_only_a_compressed_sibling() {
    let home = scratch("siblings");
    let name = format!("rollout-2026-01-02T03-04-05-{T1}.jsonl");
    let plain = home.join("sessions").join(&name);
    let sibling = plain.with_extension("jsonl.zst");
    let archived = home.join("archived_sessions").join(format!("{name}.zst"));
    for path in [&sibling, &archived] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "not seekable").unwrap();
    }
    assert_eq!(rollout_path(&home, T1), None);
    std::fs::write(&plain, "").unwrap();
    let mut paths = vec![sibling, archived.clone(), plain.clone()];
    prefer_plain_rollouts(&mut paths, |path| path);
    assert_eq!(paths, [archived, plain.clone()]);
    assert_eq!(rollout_path(&home, T1), Some(plain));
    std::fs::remove_dir_all(home).unwrap();
}
