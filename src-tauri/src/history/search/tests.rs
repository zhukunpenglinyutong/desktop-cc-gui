use super::*;

pub(super) struct Scratch(pub(super) std::path::PathBuf);
impl Scratch {
    pub(super) fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("ccgui-search-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(super) fn claude_user_line(text: &str) -> String {
    serde_json::json!({
        "type": "user",
        "timestamp": "2026-09-20T10:00:00.000Z",
        "message": {"role": "user", "content": [{"type": "text", "text": text}]}
    })
    .to_string()
}

pub(super) fn claude_assistant_line(text: &str) -> String {
    serde_json::json!({
        "type": "assistant",
        "timestamp": "2026-09-20T10:00:01.000Z",
        "message": {"role": "assistant", "content": [{"type": "text", "text": text}]}
    })
    .to_string()
}

pub(super) fn write_session_file(
    scratch: &Scratch,
    name: &str,
    lines: &[String],
) -> std::path::PathBuf {
    let path = scratch.0.join(name);
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
    path
}

pub(super) fn register_file_session(db: &crate::db::Db, session_id: &str, path: &std::path::Path) {
    let (size, mtime_ms) = crate::history::stat_signature(path).unwrap();
    db.0
            .lock()
            .execute(
                "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, message_count)
                 VALUES('claude', ?1, '/ws', ?2, ?3, ?4, 1)
                 ON CONFLICT(engine, session_id) DO UPDATE SET file_path=excluded.file_path,
                    file_size=excluded.file_size, file_mtime_ms=excluded.file_mtime_ms",
                rusqlite::params![session_id, path.to_string_lossy().as_ref(), size, mtime_ms],
            )
            .unwrap();
}

fn marked_text(hit: &MessageSearchHit) -> String {
    hit.snippet
        .iter()
        .filter(|p| p.marked)
        .map(|p| p.text.as_str())
        .collect()
}

mod query;
mod upgrades;
