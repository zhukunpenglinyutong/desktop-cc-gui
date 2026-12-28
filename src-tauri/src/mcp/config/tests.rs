use super::*;

struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("ccgui-mcp-test-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn write_enabled_rejects_readonly_and_unknown_sources() {
    let error = write_enabled("kimi_user:alpha", true, "", None).unwrap_err();
    assert_eq!(error.code, "readonly");
    let error = write_enabled("bogus:alpha", true, "", None).unwrap_err();
    assert_eq!(error.code, "invalid_input");
    let error = write_enabled("codex_project:alpha", true, "", None).unwrap_err();
    assert_eq!(error.code, "invalid_input");
}

#[test]
fn new_engine_toggle_through_the_command_path_does_not_deadlock() {
    // mcp_set_enabled → config::write_enabled → sources::write_enabled：外层
    // 若先拿 WRITE_LOCK，内层再拿就死锁。放到线程里限时，卡住时测试报错而不是挂起。
    let _guard = crate::paths::HOME_ENV_LOCK.lock();
    let dir = TempDir::new("omp-toggle-command-path");
    let path = dir.path().join("mcp.json");
    let original = "{\n  \"mcpServers\": {\n    \"alpha\": { \"command\": \"npx\" }\n  }\n}\n";
    std::fs::write(&path, original).unwrap();
    std::env::set_var("OMP_CODING_AGENT_DIR", dir.path());
    let version = file_hash(original.as_bytes());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(write_enabled("omp_user:alpha", false, &version, None));
    });
    let result = rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("toggle deadlocked on WRITE_LOCK");
    std::env::remove_var("OMP_CODING_AGENT_DIR");
    assert!(!result.unwrap().enabled);
    let written: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        written["mcpServers"]["alpha"]["enabled"],
        serde_json::json!(false)
    );
}

mod claude;
mod codex;
