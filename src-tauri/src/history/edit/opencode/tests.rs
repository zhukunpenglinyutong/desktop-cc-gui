use super::*;
use serde_json::json;

pub(super) struct Scratch(pub(super) PathBuf);
impl Scratch {
    pub(super) fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("ccgui-opencode-edit-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(std::fs::canonicalize(path).unwrap())
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn tree_fixture(scratch: &Scratch) -> PathBuf {
    let storage = scratch.0.join("storage");
    for (name, value) in [
        (
            "session/proj/ses_one.json",
            json!({"id":"ses_one","projectID":"proj","directory":"/ws","title":"original","unknown":{"flag":true}}),
        ),
        (
            "message/ses_one/msg_one.json",
            json!({"id":"msg_one","sessionID":"ses_one","role":"user","unknown":17}),
        ),
        (
            "part/msg_one/prt_one.json",
            json!({"id":"prt_one","sessionID":"ses_one","messageID":"msg_one","type":"text","text":"before","unknown":{"nested":"keep"}}),
        ),
        (
            "part/msg_one/prt_two.json",
            json!({"id":"prt_two","sessionID":"ses_one","messageID":"msg_one","type":"text","text":"delete me"}),
        ),
        (
            "session/proj/ses_other.json",
            json!({"id":"ses_other","projectID":"proj","directory":"/ws"}),
        ),
        (
            "message/ses_other/msg_other.json",
            json!({"id":"msg_other","sessionID":"ses_other","role":"user"}),
        ),
        (
            "part/msg_other/prt_other.json",
            json!({"id":"prt_other","sessionID":"ses_other","messageID":"msg_other","type":"text","text":"unrelated"}),
        ),
    ] {
        let path = storage.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, value.to_string()).unwrap();
    }
    storage.join("session/proj/ses_one.json")
}

fn db_fixture(scratch: &Scratch) -> PathBuf {
    let path = scratch.0.join("opencode.db");
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch("PRAGMA foreign_keys=ON;
        CREATE TABLE session(id TEXT PRIMARY KEY, directory TEXT NOT NULL, title TEXT, unknown BLOB);
        CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES session(id), time_created INTEGER, data TEXT NOT NULL, unknown TEXT);
        CREATE TABLE part(id TEXT PRIMARY KEY, message_id TEXT NOT NULL REFERENCES message(id), session_id TEXT NOT NULL REFERENCES session(id), time_created INTEGER, data TEXT NOT NULL, unknown BLOB);
        INSERT INTO session VALUES('ses_one','/ws','original',X'0102'),('ses_other','/ws','other',X'0304');
        INSERT INTO message VALUES('msg_one','ses_one',1,'{\"role\":\"user\",\"unknown\":42}','keep'),('msg_other','ses_other',2,'{\"role\":\"user\"}','unrelated');
        INSERT INTO part VALUES('prt_one','msg_one','ses_one',1,'{\"type\":\"text\",\"text\":\"before\",\"unknown\":{\"key\":true}}',X'FF00'),('prt_two','msg_one','ses_one',2,'{\"type\":\"text\",\"text\":\"delete me\"}',X'01'),('prt_other','msg_other','ses_other',3,'{\"type\":\"text\",\"text\":\"unrelated\"}',X'02');").unwrap();
    crate::history::opencode_db_session_path(&path, "ses_one")
}

mod backups;
mod records;
mod versions;
