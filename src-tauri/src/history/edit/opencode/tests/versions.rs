use super::*;

#[test]
fn opencode_rejects_missing_corrupt_and_oversized_documents() {
    let scratch = Scratch::new();
    let path = tree_fixture(&scratch);
    assert!(read(&scratch.0.join("missing.json"), "ses_one").is_err());
    assert!(write(&path, "ses_one", &" ".repeat(MAX_BYTES + 1), "unused").is_err());
    std::fs::write(
        scratch.0.join("storage/part/msg_one/prt_one.json"),
        "not json",
    )
    .unwrap();
    assert!(read(&path, "ses_one").is_err());
    let missing =
        crate::history::opencode_db_session_path(&scratch.0.join("missing/opencode.db"), "ses_one");
    assert!(read(&missing, "ses_one").is_err());
    assert!(!scratch.0.join("missing/opencode.db").exists());
}

#[test]
fn opencode_sqlite_consecutive_saves_use_committed_native_columns() {
    let scratch = Scratch::new();
    let path = db_fixture(&scratch);
    let conn = rusqlite::Connection::open(scratch.0.join("opencode.db")).unwrap();
    conn.execute_batch("CREATE TRIGGER native_part_timestamp AFTER UPDATE OF data ON part BEGIN UPDATE part SET time_created=time_created+1 WHERE id=NEW.id; END;").unwrap();
    let (text, version) = read(&path, "ses_one").unwrap();
    let mut first: Value = serde_json::from_str(&text).unwrap();
    first["messages"][0]["parts"][0]["data"]["text"] = json!("first native edit");
    let (canonical, version) = write(&path, "ses_one", &first.to_string(), &version).unwrap();
    let mut second: Value = serde_json::from_str(&canonical).unwrap();
    assert_eq!(
        second["messages"][0]["parts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|part| part["id"] == "prt_one")
            .unwrap()["time_created"],
        2
    );
    second["messages"][0]["parts"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|part| part["id"] == "prt_one")
        .unwrap()["data"]["text"] = json!("second native edit");
    let (canonical, _) = write(&path, "ses_one", &second.to_string(), &version).unwrap();
    let saved: Value = serde_json::from_str(&canonical).unwrap();
    assert_eq!(
        saved["messages"][0]["parts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|part| part["id"] == "prt_one")
            .unwrap()["time_created"],
        3
    );
    let data: String = conn
        .query_row("SELECT data FROM part WHERE id='prt_one'", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&data).unwrap()["text"],
        "second native edit"
    );
    assert_eq!(
        conn.query_row("SELECT data FROM part WHERE id='prt_other'", [], |row| {
            row.get::<_, String>(0)
        })
        .unwrap(),
        "{\"type\":\"text\",\"text\":\"unrelated\"}"
    );
}

#[test]
fn opencode_tree_stale_views_reject_native_additions_edits_and_deletions() {
    for mutation in 0..6 {
        let scratch = Scratch::new();
        let path = tree_fixture(&scratch);
        let (text, version) = read(&path, "ses_one").unwrap();
        let storage = scratch.0.join("storage");
        match mutation {
            0 => std::fs::write(storage.join("message/ses_one/msg_new.json"), r#"{"id":"msg_new","sessionID":"ses_one","role":"assistant"}"#).unwrap(),
            1 => std::fs::write(storage.join("part/msg_one/prt_new.json"), r#"{"id":"prt_new","messageID":"msg_one","sessionID":"ses_one","text":"new"}"#).unwrap(),
            2 => std::fs::write(storage.join("message/ses_one/msg_one.json"), r#"{"id":"msg_one","sessionID":"ses_one","role":"assistant"}"#).unwrap(),
            3 => std::fs::write(storage.join("part/msg_one/prt_one.json"), r#"{"id":"prt_one","messageID":"msg_one","sessionID":"ses_one","text":"native update"}"#).unwrap(),
            4 => std::fs::remove_file(storage.join("part/msg_one/prt_two.json")).unwrap(),
            _ => std::fs::remove_file(storage.join("message/ses_one/msg_one.json")).unwrap(),
        }
        let current = read(&path, "ses_one").unwrap();
        assert_eq!(
            write(&path, "ses_one", &text, &version).unwrap_err(),
            crate::history::edit::SESSION_EDIT_CONFLICT
        );
        assert_eq!(read(&path, "ses_one").unwrap(), current);
        assert!(!tree_backup_path(&path.with_extension("ccgui-session.json")).exists());
    }
}

#[test]
fn opencode_sqlite_stale_views_reject_changes_even_without_timestamp_updates() {
    for mutation in [
        "INSERT INTO message VALUES('msg_new','ses_one',3,'{}','new')",
        "INSERT INTO part VALUES('prt_new','msg_one','ses_one',3,'{}',X'00')",
        "UPDATE message SET data='{\"role\":\"assistant\"}' WHERE id='msg_one'",
        "UPDATE part SET data='{\"text\":\"native update\"}' WHERE id='prt_one'",
        "DELETE FROM part WHERE id='prt_two'",
        "DELETE FROM part WHERE message_id='msg_one'; DELETE FROM message WHERE id='msg_one'",
        "UPDATE session SET time_updated=2 WHERE id='ses_one'",
    ] {
        let scratch = Scratch::new();
        let path = db_fixture(&scratch);
        let db = scratch.0.join("opencode.db");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("ALTER TABLE session ADD COLUMN time_updated INTEGER DEFAULT 1")
            .unwrap();
        let (text, version) = read(&path, "ses_one").unwrap();
        conn.execute_batch(mutation).unwrap();
        let current = read(&path, "ses_one").unwrap();
        assert_eq!(
            write(&path, "ses_one", &text, &version).unwrap_err(),
            crate::history::edit::SESSION_EDIT_CONFLICT,
            "{mutation}"
        );
        assert_eq!(read(&path, "ses_one").unwrap(), current);
        assert!(!db_backup_path(&db_backup_source(&db, "ses_one")).exists());
    }
}

#[test]
fn opencode_other_session_changes_do_not_conflict_and_saves_return_current_versions() {
    let scratch = Scratch::new();
    let tree = tree_fixture(&scratch);
    let database = db_fixture(&scratch);
    for path in [&tree, &database] {
        let (text, version) = read(path, "ses_one").unwrap();
        let mut view: Value = serde_json::from_str(&text).unwrap();
        let other = if path == &tree {
            scratch.0.join("storage/session/proj/ses_other.json")
        } else {
            crate::history::opencode_db_session_path(&scratch.0.join("opencode.db"), "ses_other")
        };
        let (other_text, other_version) = read(&other, "ses_other").unwrap();
        let mut other_view: Value = serde_json::from_str(&other_text).unwrap();
        other_view["session"]["title"] = json!("independent edit");
        let other_saved =
            write(&other, "ses_other", &other_view.to_string(), &other_version).unwrap();
        view["session"]["title"] = json!("first");
        let (saved, new_version) = write(path, "ses_one", &view.to_string(), &version).unwrap();
        assert_ne!(version, new_version);
        assert_eq!(
            read(path, "ses_one").unwrap(),
            (saved.clone(), new_version.clone())
        );
        let mut second: Value = serde_json::from_str(&saved).unwrap();
        second["session"]["title"] = json!("second");
        write(path, "ses_one", &second.to_string(), &new_version).unwrap();
        assert_eq!(read(&other, "ses_other").unwrap(), other_saved);
        assert_eq!(
            write(path, "ses_one", &text, "").unwrap_err(),
            crate::history::edit::SESSION_EDIT_CONFLICT
        );
    }
}
