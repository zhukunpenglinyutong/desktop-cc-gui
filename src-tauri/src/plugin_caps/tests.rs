use super::*;

pub(super) fn grants(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}
#[test]
fn plugin_env_path_extracts_exact_key() {
    let mut env = HashMap::new();
    assert!(plugin_env_path(&env).is_none());
    env.insert("PATH".to_string(), "/opt/plugin/bin".to_string());
    assert_eq!(
        plugin_env_path(&env).as_deref(),
        Some(std::ffi::OsStr::new("/opt/plugin/bin"))
    );
    // Unix: a lowercase `path` is a different variable and must not be
    // merged into PATH. (Windows matches case-insensitively, like std.)
    #[cfg(not(windows))]
    {
        let mut lower = HashMap::new();
        lower.insert("path".to_string(), "/lower".to_string());
        assert!(plugin_env_path(&lower).is_none());
    }
}

#[test]
fn truncate_output_caps_at_64kb() {
    let small = b"hello";
    assert_eq!(truncate_output(small), "hello");
    let big = vec![b'a'; MAX_OUTPUT_BYTES + 10];
    assert_eq!(truncate_output(&big).len(), MAX_OUTPUT_BYTES);
}
#[tokio::test]
async fn plugin_exec_kill_requires_an_installed_record() {
    // Cleanup needs no exec: grant, but the plugin must exist — a random
    // id can never be in plugins.json.
    let error = plugin_exec_kill("ccgui-test-never-installed".to_string())
        .await
        .unwrap_err();
    assert!(error.contains("ccgui-test-never-installed"), "{error}");
}
