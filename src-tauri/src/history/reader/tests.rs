use super::*;
mod claude_titles;
mod deletion;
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

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("ccgui-history-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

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
