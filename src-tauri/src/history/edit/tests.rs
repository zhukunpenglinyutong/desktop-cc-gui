use super::*;
use serde_json::Value;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("ccgui-session-edit-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    fn db(&self) -> crate::db::Db {
        crate::db::Db::open_at(&self.path("app.db")).unwrap()
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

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
