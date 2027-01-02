use super::*;

fn fixture(scratch: &Scratch) -> (PathBuf, Connection) {
    db_fixture(scratch);
    let file = scratch.path("opencode.db");
    let conn = Connection::open(&file).unwrap();
    conn.execute_batch(r#"CREATE TABLE session_v2(id TEXT PRIMARY KEY, title TEXT, directory TEXT);
        CREATE TABLE session_message(id TEXT PRIMARY KEY, session_id TEXT REFERENCES session_v2(id) ON DELETE CASCADE,
            type TEXT, seq INTEGER, time_created INTEGER, data TEXT);
        INSERT INTO session_v2 VALUES('ses_one','title','/ws'),('ses_other','other','/ws');
        INSERT INTO session_message VALUES
            ('msg_one','ses_one','user',1,20,'{"text":"before","unknown":42}'),
            ('msg_reply','ses_one','assistant',2,10,'{"content":[{"type":"text","text":"answer"}]}'),
            ('msg_other','ses_other','user',1,20,'{"text":"other"}');"#).unwrap();
    (
        crate::history::opencode_v2_db_session_path(&file, "ses_one"),
        conn,
    )
}

fn split(conn: &Connection) {
    conn.execute_batch(r#"CREATE TABLE session_part(message_id TEXT REFERENCES session_message(id) ON DELETE CASCADE,
        session_id TEXT, ordinal INTEGER, data TEXT, PRIMARY KEY(message_id,ordinal));
        UPDATE session_message SET data='{"content":[]}' WHERE id='msg_reply';
        INSERT INTO session_part VALUES
            ('msg_reply','ses_one',3,'{"type":"text","text":"last"}'),
            ('msg_reply','ses_one',0,'{"type":"tool","id":"call_1","name":"read"}');"#).unwrap();
}

#[test]
fn opencode_v2_inline_roundtrip_backup_conflict_and_v1_isolation() {
    let scratch = Scratch::new();
    let (path, conn) = fixture(&scratch);
    let (text, version) = read(&path, "ses_one").unwrap();
    let mut view: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(view["messages"][0]["message"]["id"], "msg_one");
    view["session"]["title"] = json!("新标题");
    view["messages"][0]["message"]["data"]["text"] = json!("新问题");
    view["messages"][1]["message"]["data"]["content"][0]["text"] = json!("新回答😀");
    let saved = write(&path, "ses_one", &view.to_string(), &version).unwrap();
    assert_eq!(read(&path, "ses_one").unwrap(), saved);
    let parsed =
        crate::history::parse_session_file("opencode", &path, &Default::default()).unwrap();
    assert_eq!(parsed.messages[1].text, "新回答😀");
    assert_eq!(parsed.messages[0].text, "新问题");
    assert!(write(&path, "ses_one", &text, &version).is_err());
    assert_eq!(
        std::fs::read_to_string(&backup_files(&path)[0]).unwrap(),
        text
    );
    assert_eq!(
        conn.query_row("SELECT title FROM session WHERE id='ses_one'", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap(),
        "original"
    );
    assert_eq!(
        conn.query_row("SELECT data FROM message WHERE id='msg_one'", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap(),
        r#"{"role":"user","unknown":42}"#
    );
    write(&path, "ses_one", &text, &saved.1).unwrap();
    assert_eq!(read(&path, "ses_one").unwrap().0, text);
}

#[test]
fn opencode_v2_split_updates_removals_and_rollback() {
    let scratch = Scratch::new();
    let (path, conn) = fixture(&scratch);
    split(&conn);
    let (text, version) = read(&path, "ses_one").unwrap();
    let mut view: Value = serde_json::from_str(&text).unwrap();
    view["session"]["title"] = json!("edited");
    view["messages"][1]["parts"][1]["data"]["text"] = json!("changed");
    let mut invalid = view.clone();
    invalid["messages"][1]["parts"][0]["session_id"] = json!("ses_other");
    assert!(write(&path, "ses_one", &invalid.to_string(), &version).is_err());
    assert!(!backup_files(&path)[0].exists());
    conn.execute_batch("CREATE TRIGGER fail_save BEFORE UPDATE ON session_part BEGIN SELECT RAISE(ABORT,'failed'); END;").unwrap();
    assert!(write(&path, "ses_one", &view.to_string(), &version).is_err());
    assert_eq!(read(&path, "ses_one").unwrap().0, text);
    conn.execute_batch("DROP TRIGGER fail_save;").unwrap();
    view["messages"][1]["parts"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    let (_, next) = write(&path, "ses_one", &view.to_string(), &version).unwrap();
    let parsed =
        crate::history::parse_session_file("opencode", &path, &Default::default()).unwrap();
    assert_eq!(parsed.messages[1].text, "changed");
    view["messages"].as_array_mut().unwrap().pop();
    write(&path, "ses_one", &view.to_string(), &next).unwrap();
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM session_part", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn opencode_v2_locks_structural_fields_restores_null_and_releases_message_media() {
    let scratch = Scratch::new();
    let (path, conn) = fixture(&scratch);
    split(&conn);
    conn.execute_batch(r#"UPDATE session_v2 SET title=NULL;
        UPDATE session_message SET data='{"time":{"created":20},"text":"before"}' WHERE id='msg_one';
        UPDATE session_message SET data='{"content":[{"type":"text","text":"tail"}]}' WHERE id='msg_reply';
        CREATE TABLE blob(hash TEXT PRIMARY KEY);
        CREATE TABLE blob_ref(session_id TEXT,message_id TEXT,hash TEXT);
        INSERT INTO blob VALUES('private'),('shared');
        INSERT INTO blob_ref VALUES('ses_one','msg_one','private'),('ses_one','msg_one','shared'),('ses_other','msg_other','shared');"#).unwrap();
    let (text, version) = read(&path, "ses_one").unwrap();
    let mut doc: Value = serde_json::from_str(&text).unwrap();
    let mut bad = doc.clone();
    bad["messages"][0]["message"]["data"]
        .as_object_mut()
        .unwrap()
        .remove("time");
    assert!(write(&path, "ses_one", &bad.to_string(), &version).is_err());
    assert!(!backup_files(&path)[0].exists());
    assert_eq!(read(&path, "ses_one").unwrap().0, text);
    doc["session"]["title"] = json!("title");
    doc["messages"][1]["message"]["data"]["content"][0]["text"] = json!("edited");
    let (_, next) = write(&path, "ses_one", &doc.to_string(), &version).unwrap();
    let parsed =
        crate::history::parse_session_file("opencode", &path, &Default::default()).unwrap();
    assert_eq!(parsed.messages.last().unwrap().text, "lastedited");
    let (_, restored) = write(&path, "ses_one", &text, &next).unwrap();
    assert_eq!(read(&path, "ses_one").unwrap().0, text);
    doc["messages"].as_array_mut().unwrap().remove(0);
    write(&path, "ses_one", &doc.to_string(), &restored).unwrap();
    assert_eq!(
        conn.query_row("SELECT group_concat(hash) FROM blob", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "shared"
    );
    assert_eq!(
        conn.query_row("SELECT count(*) FROM blob_ref", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
}
