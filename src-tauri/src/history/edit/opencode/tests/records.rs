use super::*;

#[test]
fn opencode_tree_text_roundtrip_preserves_unknown_and_other_session() {
    let scratch = Scratch::new();
    let path = tree_fixture(&scratch);
    let other = scratch.0.join("storage/part/msg_other/prt_other.json");
    let other_bytes = std::fs::read(&other).unwrap();
    let (text, version) = read(&path, "ses_one").unwrap();
    let mut view: Value = serde_json::from_str(&text).unwrap();
    view["messages"][0]["parts"][0]["text"] = json!("after 中文 🌟");
    write(&path, "ses_one", &view.to_string(), &version).unwrap();
    let native: Value = serde_json::from_slice(
        &std::fs::read(scratch.0.join("storage/part/msg_one/prt_one.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(native["text"], "after 中文 🌟");
    assert_eq!(native["unknown"]["nested"], "keep");
    assert_eq!(std::fs::read(other).unwrap(), other_bytes);
    let reread: Value = serde_json::from_str(&read(&path, "ses_one").unwrap().0).unwrap();
    assert_eq!(reread["messages"][0]["parts"][0]["text"], native["text"]);
}

#[test]
fn opencode_tree_deletes_native_parts_and_messages() {
    let scratch = Scratch::new();
    let path = tree_fixture(&scratch);
    let (text, version) = read(&path, "ses_one").unwrap();
    let mut view: Value = serde_json::from_str(&text).unwrap();
    view["messages"][0]["parts"].as_array_mut().unwrap().pop();
    let (_, version) = write(&path, "ses_one", &view.to_string(), &version).unwrap();
    assert!(!scratch.0.join("storage/part/msg_one/prt_two.json").exists());
    view["messages"] = json!([]);
    write(&path, "ses_one", &view.to_string(), &version).unwrap();
    assert!(!scratch
        .0
        .join("storage/message/ses_one/msg_one.json")
        .exists());
    assert!(!scratch.0.join("storage/part/msg_one/prt_one.json").exists());
    assert!(scratch
        .0
        .join("storage/part/msg_other/prt_other.json")
        .exists());
}

#[test]
fn opencode_tree_rejects_identity_and_path_escape_before_writes() {
    let scratch = Scratch::new();
    let path = tree_fixture(&scratch);
    let original = std::fs::read(&path).unwrap();
    let (text, version) = read(&path, "ses_one").unwrap();
    let view: Value = serde_json::from_str(&text).unwrap();
    for pointer in [
        "/sessionId",
        "/session/id",
        "/messages/0/message/sessionID",
        "/messages/0/parts/0/messageID",
        "/messages/0/parts/0/id",
    ] {
        let mut changed = view.clone();
        *changed.pointer_mut(pointer).unwrap() = json!("../ses_other");
        assert!(
            write(&path, "ses_one", &changed.to_string(), &version).is_err(),
            "{pointer}"
        );
    }
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert!(read(&path, "ses_other").is_err());
}

#[test]
fn opencode_sqlite_text_roundtrip_preserves_native_columns_and_other_session() {
    let scratch = Scratch::new();
    let path = db_fixture(&scratch);
    let (text, version) = read(&path, "ses_one").unwrap();
    let mut view: Value = serde_json::from_str(&text).unwrap();
    view["messages"][0]["parts"][0]["data"]["text"] = json!("after 中文 🌟");
    view["session"]["title"] = json!("edited title");
    write(&path, "ses_one", &view.to_string(), &version).unwrap();
    let conn = rusqlite::Connection::open(scratch.0.join("opencode.db")).unwrap();
    let (data, blob): (String, Vec<u8>) = conn
        .query_row(
            "SELECT data,unknown FROM part WHERE id='prt_one'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let native: Value = serde_json::from_str(&data).unwrap();
    assert_eq!(native["text"], "after 中文 🌟");
    assert_eq!(native["unknown"]["key"], true);
    assert_eq!(blob, vec![255, 0]);
    assert_eq!(
        conn.query_row("SELECT data FROM part WHERE id='prt_other'", [], |r| r
            .get::<_, String>(
            0
        ))
        .unwrap(),
        "{\"type\":\"text\",\"text\":\"unrelated\"}"
    );
    assert_eq!(
        conn.query_row("SELECT unknown FROM message WHERE id='msg_one'", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap(),
        "keep"
    );
    assert_eq!(
        conn.query_row("SELECT title FROM session WHERE id='ses_one'", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap(),
        "edited title"
    );
}

#[test]
fn opencode_sqlite_deletes_actual_rows_and_rejects_reparenting() {
    let scratch = Scratch::new();
    let path = db_fixture(&scratch);
    let (text, version) = read(&path, "ses_one").unwrap();
    let mut view: Value = serde_json::from_str(&text).unwrap();
    view["messages"][0]["parts"][0]["message_id"] = json!("msg_other");
    assert!(write(&path, "ses_one", &view.to_string(), &version).is_err());
    view["messages"][0]["parts"][0]["message_id"] = json!("msg_one");
    view["messages"][0]["parts"].as_array_mut().unwrap().pop();
    let (_, version) = write(&path, "ses_one", &view.to_string(), &version).unwrap();
    view["messages"] = json!([]);
    write(&path, "ses_one", &view.to_string(), &version).unwrap();
    let conn = rusqlite::Connection::open(scratch.0.join("opencode.db")).unwrap();
    assert_eq!(
        conn.query_row(
            "SELECT count(*) FROM part WHERE session_id='ses_one'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        conn.query_row(
            "SELECT count(*) FROM message WHERE session_id='ses_one'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        conn.query_row(
            "SELECT count(*) FROM part WHERE session_id='ses_other'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
}

#[test]
fn opencode_sqlite_invalid_later_part_rolls_back_all_edits() {
    let scratch = Scratch::new();
    let path = db_fixture(&scratch);
    let (text, version) = read(&path, "ses_one").unwrap();
    let mut view: Value = serde_json::from_str(&text).unwrap();
    view["messages"][0]["parts"][0]["data"]["text"] = json!("must not persist");
    view["messages"][0]["parts"][1]["session_id"] = json!("ses_other");
    assert!(write(&path, "ses_one", &view.to_string(), &version).is_err());
    let conn = rusqlite::Connection::open(scratch.0.join("opencode.db")).unwrap();
    let raw: String = conn
        .query_row("SELECT data FROM part WHERE id='prt_one'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&raw).unwrap()["text"],
        "before"
    );
}

#[test]
fn opencode_sqlite_storage_error_rolls_back_prior_row_updates() {
    let scratch = Scratch::new();
    let path = db_fixture(&scratch);
    let conn = rusqlite::Connection::open(scratch.0.join("opencode.db")).unwrap();
    conn.execute_batch("CREATE TRIGGER reject_second_part BEFORE UPDATE ON part WHEN NEW.id='prt_two' BEGIN SELECT RAISE(ABORT,'isolated native write failure'); END;").unwrap();
    let (text, version) = read(&path, "ses_one").unwrap();
    let mut view: Value = serde_json::from_str(&text).unwrap();
    view["session"]["title"] = json!("must roll back");
    view["messages"][0]["parts"][0]["data"]["text"] = json!("must roll back");
    view["messages"][0]["parts"][1]["data"]["text"] = json!("trigger failure");
    assert!(write(&path, "ses_one", &view.to_string(), &version).is_err());
    let raw: String = conn
        .query_row("SELECT data FROM part WHERE id='prt_one'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&raw).unwrap()["text"],
        "before"
    );
    assert_eq!(
        conn.query_row("SELECT title FROM session WHERE id='ses_one'", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap(),
        "original"
    );
}

#[test]
fn opencode_native_views_roundtrip_more_than_one_mebibyte() {
    let scratch = Scratch::new();
    let tree = tree_fixture(&scratch);
    let database = db_fixture(&scratch);
    let text = "完整 transcript 🌟\n".repeat(80_000);
    assert!(text.len() > 1024 * 1024);
    for (path, pointer) in [
        (&tree, "/messages/0/parts/0/text"),
        (&database, "/messages/0/parts/0/data/text"),
    ] {
        let (document, version) = read(path, "ses_one").unwrap();
        let mut view: Value = serde_json::from_str(&document).unwrap();
        *view.pointer_mut(pointer).unwrap() = json!(text);
        write(path, "ses_one", &view.to_string(), &version).unwrap();
        let (document, _) = read(path, "ses_one").unwrap();
        assert!(document.len() > 1024 * 1024);
        let actual: Value = serde_json::from_str(&document).unwrap();
        assert_eq!(
            actual.pointer(pointer).and_then(Value::as_str),
            Some(text.as_str())
        );
    }
}

#[test]
fn opencode_sqlite_part_without_session_column_edits_and_deletes() {
    let scratch = Scratch::new();
    let path = db_fixture(&scratch);
    let conn = rusqlite::Connection::open(scratch.0.join("opencode.db")).unwrap();
    conn.execute_batch("ALTER TABLE part DROP COLUMN session_id;")
        .unwrap();
    let (text, version) = read(&path, "ses_one").unwrap();
    let mut view: Value = serde_json::from_str(&text).unwrap();
    assert!(view["messages"][0]["parts"][0].get("session_id").is_none());
    view["messages"][0]["parts"][0]["data"]["text"] = json!("native compatibility");
    view["messages"][0]["parts"].as_array_mut().unwrap().pop();
    write(&path, "ses_one", &view.to_string(), &version).unwrap();
    assert_eq!(
        conn.query_row(
            "SELECT count(*) FROM part WHERE message_id='msg_one'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    let data: String = conn
        .query_row("SELECT data FROM part WHERE id='prt_one'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&data).unwrap()["text"],
        "native compatibility"
    );
    assert_eq!(
        conn.query_row(
            "SELECT count(*) FROM part WHERE message_id='msg_other'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
}

#[test]
fn opencode_tree_deletion_preserves_unknown_non_json_files() {
    let scratch = Scratch::new();
    let path = tree_fixture(&scratch);
    let extra = scratch.0.join("storage/part/msg_one/native-extra.bin");
    std::fs::write(&extra, [1u8, 2, 3]).unwrap();
    let (text, version) = read(&path, "ses_one").unwrap();
    let mut view: Value = serde_json::from_str(&text).unwrap();
    view["messages"] = json!([]);
    write(&path, "ses_one", &view.to_string(), &version).unwrap();
    assert_eq!(std::fs::read(extra).unwrap(), vec![1, 2, 3]);
}

#[test]
fn opencode_rejects_inserted_records_and_duplicate_native_identities() {
    let scratch = Scratch::new();
    let tree = tree_fixture(&scratch);
    let database = db_fixture(&scratch);
    for path in [&tree, &database] {
        let (text, version) = read(path, "ses_one").unwrap();
        let view: Value = serde_json::from_str(&text).unwrap();
        let mut duplicate = view.clone();
        let entry = duplicate["messages"][0].clone();
        duplicate["messages"].as_array_mut().unwrap().push(entry);
        assert!(write(path, "ses_one", &duplicate.to_string(), &version).is_err());
        let mut inserted = view.clone();
        inserted["messages"][0]["message"]["id"] = json!("msg_new");
        assert!(write(path, "ses_one", &inserted.to_string(), &version).is_err());
        let mut duplicate = view.clone();
        let part = duplicate["messages"][0]["parts"][0].clone();
        duplicate["messages"][0]["parts"]
            .as_array_mut()
            .unwrap()
            .push(part);
        assert!(write(path, "ses_one", &duplicate.to_string(), &version).is_err());
    }
}
