//! 分叉的单元与集成用例（原来内联在 `fork.rs` 里，文件拆分时整体搬到这里）。

use super::*;

mod anchors;
mod claude;
mod lineage;
mod naming;
mod pi;
mod rollout;
mod transaction;

/// Claude 转录本的一行标准 user 记录。
fn claude_user_line(session_id: &str, text: &str, is_meta: bool, ts: &str) -> String {
    serde_json::json!({
        "type": "user",
        "uuid": uuid::Uuid::new_v4().to_string(),
        "parentUuid": serde_json::Value::Null,
        "sessionId": session_id,
        "timestamp": ts,
        "isMeta": is_meta,
        "message": { "role": "user", "content": [{ "type": "text", "text": text }] }
    })
    .to_string()
}

/// Claude 转录本的一行标准 assistant 记录。
fn claude_assistant_line(session_id: &str, text: &str, ts: &str) -> String {
    serde_json::json!({
        "type": "assistant",
        "uuid": uuid::Uuid::new_v4().to_string(),
        "parentUuid": serde_json::Value::Null,
        "sessionId": session_id,
        "timestamp": ts,
        "message": { "role": "assistant", "content": [{ "type": "text", "text": text }] }
    })
    .to_string()
}

/// 按切点复制前缀（`materialize_trimmed_fork` 同一条规则：取前 `keep` 行）。
fn copy_first_lines(bytes: &str, keep: usize) -> String {
    bytes
        .lines()
        .take(keep)
        .map(|line| format!("{line}\n"))
        .collect()
}

/// 把前 `keep` 行写成一份真实的分支文件，再按普通解析读回来——分支里
/// 究竟有哪几条消息，只有这么看才算数（切点是个行数，不是消息条数）。
fn parse_first_lines(bytes: &str, keep: usize) -> Vec<crate::history::Message> {
    let dir = std::env::temp_dir().join(format!("ccgui-fork-copy-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("branch.jsonl");
    let body = copy_first_lines(bytes, keep);
    std::fs::write(&path, body).unwrap();
    let parsed =
        crate::history::parse_session_file("claude", &path, &std::collections::HashSet::new())
            .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    parsed.messages
}

/// 往 `sessions` 插一行只用来定名字的会话：`custom_title` 为 `None` 时该行
/// 的有效名就是推导标题 `title`（`taken_titles` 的折法）。
fn insert_named_session(
    db: &crate::db::Db,
    engine: &str,
    session_id: &str,
    custom_title: Option<&str>,
    title: &str,
) {
    db.0.lock()
        .execute(
            "INSERT INTO sessions(engine, session_id, workspace_path, file_path,
                 file_size, file_mtime_ms, title, custom_title, preview, message_count)
             VALUES(?1, ?2, '/ws', '/ws/x.jsonl', 0, 0, ?3, ?4, '', 1)",
            rusqlite::params![engine, session_id, title, custom_title],
        )
        .unwrap();
}

/// 造一个只用于起名的临时库（无需真转录本：`next_fork_title` 只看表）。
fn naming_db(prefix: &str) -> (PathBuf, crate::db::Db) {
    let dir = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = crate::db::Db::open_at(&dir.join("app.db")).unwrap();
    (dir, db)
}

/// 一条解析后的 user 消息（seq 由调用方指定：就近消歧的期望值必须能钉死）。
fn user_message(seq: i64, text: &str) -> crate::history::Message {
    crate::history::Message {
        seq,
        role: "user".into(),
        text: text.into(),
        ts: None,
        path: None,
        compact_command_seq: None,
        tool_call_id: None,
        args: None,
        result: None,
        todos: None,
        usage: None,
        model: None,
        effort: None,
        duration_ms: None,
        images: Vec::new(),
        ..Default::default()
    }
}

/// 一个临时 home：源转录本文件 + 已登记的源会话行（分叉链路的起点）。
/// 返回 `(目录, 库, 源文件路径)`；目录由调用方自己删。
fn fork_source_fixture(
    engine: &str,
    source_id: &str,
    workspace_path: &str,
    body: &str,
) -> (PathBuf, crate::db::Db, PathBuf) {
    let dir = std::env::temp_dir().join(format!("ccgui-fork-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = crate::db::Db::open_at(&dir.join("app.db")).unwrap();
    let source_path = dir.join(format!("{source_id}.jsonl"));
    std::fs::write(&source_path, body).unwrap();
    {
        let conn = db.0.lock();
        conn.execute(
            "INSERT INTO sessions(engine, session_id, workspace_path, file_path,
                 file_size, file_mtime_ms, title, preview, message_count)
             VALUES(?1, ?2, ?3, ?4, 0, 0, '重复提问', '', 6)",
            rusqlite::params![
                engine,
                source_id,
                workspace_path,
                source_path.to_string_lossy().into_owned()
            ],
        )
        .unwrap();
    }
    (dir, db, source_path)
}

fn session_row_count(db: &crate::db::Db, engine: &str, session_id: &str) -> i64 {
    db.0.lock()
        .query_row(
            "SELECT COUNT(*) FROM sessions WHERE engine=?1 AND session_id=?2",
            rusqlite::params![engine, session_id],
            |r| r.get(0),
        )
        .unwrap()
}

fn frame_row_count(db: &crate::db::Db, engine: &str, session_id: &str) -> i64 {
    db.0.lock()
        .query_row(
            "SELECT COUNT(*) FROM accepted_internal_frames WHERE engine=?1 AND session_id=?2",
            rusqlite::params![engine, session_id],
            |r| r.get(0),
        )
        .unwrap()
}
