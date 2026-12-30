use super::*;
use crate::history::fixtures::Scratch;
mod claude_titles;
mod deletion;
mod export;
mod frames;
mod pages;
mod refresh;
mod remote;
mod remote_deletion;
mod titles;
mod workspaces;

fn scratch_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ccgui-reader-{tag}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// One omp rollout whose assistant turn carries two look-alike frames.
fn write_session(path: &Path, workspace: &Path, text: &str) {
    let lines = [
        serde_json::json!({"type": "title", "v": 1, "title": "t"}),
        serde_json::json!({
            "type": "session",
            "version": 3,
            "id": "sid-1",
            "timestamp": "2026-09-05T07:13:57.946Z",
            "cwd": workspace.to_string_lossy(),
        }),
        serde_json::json!({
            "type": "message",
            "timestamp": "2026-09-05T07:14:06.682Z",
            "message": {"role": "user", "content": [{"type": "text", "text": "hello"}]},
        }),
        serde_json::json!({
            "type": "message",
            "timestamp": "2026-09-05T07:14:07.682Z",
            "message": {"role": "assistant", "content": [{"type": "text", "text": text}]},
        }),
    ];
    let body = lines
        .iter()
        .map(|line| serde_json::to_string(line).unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(path, format!("{body}\n")).unwrap();
}

fn register_history_source(db: &crate::db::Db, engine: &str, id: &str, path: &Path) {
    db.0.lock().execute(
        "INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms)
         VALUES(?1,?2,'/ws',?3,1,1)",
        rusqlite::params![engine, id, path.to_string_lossy()],
    ).unwrap();
}

    #[test]
    fn resolve_session_reference_reuses_a_readable_native_transcript() {
        let dir = scratch_dir("session-reference-native");
        let db = crate::db::Db::open_at(&dir.join("index.db")).unwrap();
        let path = dir.join("conversation.jsonl");
        write_session(&path, &dir, "native reply");
        register_history_source(&db, "claude", "native", &path);
        let reference = resolve_session_reference_blocking(
            &db, &dir, "claude".into(), "native".into(), "", Some("Fallback title".into()), &[],
        ).unwrap();
        assert!(!reference.exported);
        assert_eq!(reference.file_path, path);
        assert_eq!(reference.session_id, "native");
        assert!(!dir.join("session-refs").exists());
    }

    #[test]
    fn resolve_session_reference_exports_indexed_history_without_a_path() {
        let dir = scratch_dir("session-reference-index");
        let db = crate::db::Db::open_at(&dir.join("index.db")).unwrap();
        let id = "../../indexed";
        register_history_source(&db, "pi", id, Path::new(""));
        {
            let conn = db.0.lock();
            conn.execute("UPDATE sessions SET custom_title='Indexed title' WHERE session_id=?1", [id]).unwrap();
            conn.execute(
                "INSERT INTO session_messages(engine, session_id, seq, role, text)
                 VALUES('pi', ?1, 2, 'assistant', 'second'), ('pi', ?1, 1, 'user', '第一条')",
                [id],
            ).unwrap();
        }
        let reference = resolve_session_reference_blocking(
            &db, &dir, "pi".into(), id.into(), "", None, &[],
        ).unwrap();
        assert!(reference.exported);
        assert_eq!(reference.session_id, id);
        assert_eq!(reference.file_path.parent(), Some(dir.join("session-refs").as_path()));
        let text = std::fs::read_to_string(&reference.file_path).unwrap();
        assert!(text.starts_with("Indexed title\nSession: pi/../../indexed"));
        assert!(text.contains("[user]\n第一条\n\n[assistant]\nsecond"));
        let again = resolve_session_reference_blocking(&db, &dir, "pi".into(), id.into(), "", None, &[]).unwrap();
        assert_eq!(again.file_path, reference.file_path);
    }

    #[test]
    fn resolve_session_reference_reads_opencode_sqlite_through_history_parser() {
        let dir = scratch_dir("session-reference-opencode");
        let db = crate::db::Db::open_at(&dir.join("index.db")).unwrap();
        let native = dir.join("opencode.db");
        rusqlite::Connection::open(&native).unwrap().execute_batch(
            "CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
             CREATE TABLE part(id TEXT PRIMARY KEY, message_id TEXT, time_created INTEGER, data TEXT);
             INSERT INTO message VALUES('m', 'ses_ref', 1000, '{\"role\":\"user\"}');
             INSERT INTO part VALUES('p', 'm', 1000, '{\"type\":\"text\",\"text\":\"Build an index\"}');",
        ).unwrap();
        let address = crate::history::opencode_db_session_path(&native, "ses_ref");
        register_history_source(&db, "opencode", "ses_ref", &address);
        let reference = resolve_session_reference_blocking(&db, &dir, "opencode".into(), "ses_ref".into(), "", None, &[]).unwrap();
        assert!(reference.exported);
        assert!(std::fs::read_to_string(reference.file_path).unwrap().contains("[user]\nBuild an index"));
    }

    #[test]
    fn resolve_session_reference_exports_visible_messages_before_the_first_transcript_flush() {
        let dir = scratch_dir("session-reference-live");
        let db = crate::db::Db::open_at(&dir.join("index.db")).unwrap();
        let id = "new-codex-thread";
        let live = [
            ReferenceMessage { role: "user".into(), text: "刚发出的消息".into() },
            ReferenceMessage { role: "thinking".into(), text: "internal".into() },
            ReferenceMessage { role: "assistant".into(), text: "收到".into() },
        ];
        let reference = resolve_session_reference_blocking(
            &db, &dir, "codex".into(), id.into(), "", None, &live,
        ).unwrap();
        assert!(reference.exported);
        assert_eq!(reference.session_id, id);
        let text = std::fs::read_to_string(reference.file_path).unwrap();
        assert!(text.contains("[user]\n刚发出的消息\n\n[assistant]\n收到"));
        assert!(!text.contains("internal"));
        assert!(session_meta_by_id(&db, "codex", id).unwrap().is_none());
    }

    #[test]
    fn resolve_session_reference_leaves_no_file_when_history_is_missing() {
        let dir = scratch_dir("session-reference-missing");
        let db = crate::db::Db::open_at(&dir.join("index.db")).unwrap();
        let error = resolve_session_reference_blocking(&db, &dir, "kimi".into(), "missing".into(), "", None, &[])
            .unwrap_err();
        assert!(error.contains("conversation history not found"));
        assert_eq!(std::fs::read_dir(dir.join("session-refs")).unwrap().count(), 0);
    }

fn assistant_text(page: &SessionPage) -> &str {
    &page
        .messages
        .iter()
        .find(|row| row.role == "assistant")
        .unwrap()
        .text
}

fn restore_modified(path: &Path, modified: std::time::SystemTime) {
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(modified))
        .unwrap();
}

use serde_json::json;

const COMPRESSED_ROLLOUT: &str = "/home/dev/.codex/sessions/2026/12/16/rollout-abc.jsonl.zst";
const PLAIN_ROLLOUT: &str = "/home/dev/.codex/sessions/2026/12/16/rollout-abc.jsonl";
const SESSION_A: &str = "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b";

fn zstd_rollout(bytes: &[u8]) -> Vec<u8> {
    zstd::stream::encode_all(bytes, 1).unwrap()
}

/// 带 session_meta 头的合法 Codex rollout;body 区分不同次拉取的内容。
fn codex_rollout(session_id: &str, body: &str) -> Vec<u8> {
    format!(
        "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{session_id}\",\"cwd\":\"/ws\"}}}}\n{body}"
    )
    .into_bytes()
}

/// 缓存目录里除目标文件外的残留(临时文件等)。
fn stray_cache_files(dir: &Path, cache_name: &str) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name != cache_name)
        .collect()
}

fn archived_fixture() -> SessionMeta {
    SessionMeta {
        engine: "codex".into(),
        session_id: "archived-1".into(),
        workspace_path: "/ws/demo".into(),
        file_path: "/tmp/archived-1.jsonl".into(),
        file_size: 12,
        file_mtime_ms: 34,
        title: "Archived title".into(),
        preview: "preview".into(),
        created_at: Some(1),
        updated_at: Some(2),
        message_count: 3,
        pinned: false,
        custom_title: None,
        model: Some("provider/model".into()),
        effort: Some("high".into()),
        provider: Some("provider".into()),
        remote: None,
        remote_path: None,
    }
}
