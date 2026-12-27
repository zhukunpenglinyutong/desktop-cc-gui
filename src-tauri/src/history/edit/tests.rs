use super::*;
use crate::history::fixtures::Scratch;
use serde_json::Value;

fn register(db: &crate::db::Db, engine: &str, sid: &str, path: &Path) {
    db.0.lock().execute(
        "INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms,title) VALUES(?1,?2,'/fixture',?3,0,0,'fixture')",
        rusqlite::params![engine, sid, path.to_string_lossy()],
    ).unwrap();
}

fn omp_text(sid: &str, text: &str) -> String {
    format!(
        "{}\n{}\n",
        serde_json::json!({"type":"session","id":sid,"cwd":"/fixture"}),
        serde_json::json!({"type":"message","message":{"role":"user","content":[{"type":"text","text":text}]}})
    )
}

mod identity;
mod local;
#[cfg(target_os = "linux")]
mod remote;
