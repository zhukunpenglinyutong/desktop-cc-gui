use super::*;
use crate::history::scanner::tests::{scratch_dir, HOME_LOCK};

/// Env-mutating guard for CODEBUDDY_CONFIG_DIR; shares HOME_LOCK so every
/// env-dependent scanner test stays serialized.
struct CodebuddyConfigDirGuard {
    _lock: parking_lot::MutexGuard<'static, ()>,
    prev: Option<std::ffi::OsString>,
}
impl CodebuddyConfigDirGuard {
    fn set(dir: &Path) -> Self {
        let lock = HOME_LOCK.lock();
        let prev = std::env::var_os("CODEBUDDY_CONFIG_DIR");
        std::env::set_var("CODEBUDDY_CONFIG_DIR", dir);
        Self { _lock: lock, prev }
    }
}
impl Drop for CodebuddyConfigDirGuard {
    fn drop(&mut self) {
        match &self.prev {
            Some(value) => std::env::set_var("CODEBUDDY_CONFIG_DIR", value),
            None => std::env::remove_var("CODEBUDDY_CONFIG_DIR"),
        }
    }
}

#[test]
fn discover_codebuddy_attributes_by_transcript_cwd_not_dir_name() {
    let home = scratch_dir("discover-codebuddy");
    let config_dir = home.join("codebuddy-config");
    let workspace = home.join("ws").join("CCGUI 项目");
    std::fs::create_dir_all(&workspace).unwrap();
    // Real CLI v2.175.0 dir naming: leading separator dropped,
    // spaces/underscores/case kept — nothing like the Claude slug the
    // old code derived. A name the app cannot recompute on purpose.
    let project_dir = config_dir
        .join("projects")
        .join("Users-someone-CCGUI 项目-ws_backup");
    std::fs::create_dir_all(&project_dir).unwrap();
    let cwd = workspace.to_string_lossy().replace('\\', "\\\\");
    std::fs::write(
            project_dir.join("sess-1.jsonl"),
            format!(
                "{{\"type\":\"file-history-snapshot\",\"messageId\":\"m0\",\"snapshot\":{{}}}}\n{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"hi\"}}],\"sessionId\":\"sess-1\",\"cwd\":\"{cwd}\"}}\n",
            ),
        )
        .unwrap();
    // A sibling project dir whose sessions belong to another workspace.
    let other_dir = config_dir.join("projects").join("elsewhere");
    std::fs::create_dir_all(&other_dir).unwrap();
    std::fs::write(
            other_dir.join("sess-2.jsonl"),
            "{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"x\"}],\"sessionId\":\"sess-2\",\"cwd\":\"/somewhere/else\"}\n",
        )
        .unwrap();

    let _guard = CodebuddyConfigDirGuard::set(&config_dir);
    let found = discover_codebuddy(&workspace);
    assert_eq!(found.len(), 1, "expected only the workspace session");
    assert_eq!(found[0].session_id, "sess-1");
    assert!(found[0].file_path.ends_with("sess-1.jsonl"));

    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn discover_codebuddy_retries_io_error_with_unchanged_stat() {
    let home = scratch_dir("discover-codebuddy-io-retry");
    let config_dir = home.join("codebuddy-config");
    let workspace = home.join("ws");
    let project_dir = config_dir.join("projects").join("project");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&project_dir).unwrap();
    let path = project_dir.join("recovered.jsonl");
    let line = serde_json::json!({
        "type": "message",
        "role": "user",
        "content": [],
        "sessionId": "recovered",
        "cwd": workspace.to_string_lossy(),
    });
    std::fs::write(&path, format!("{line}\n")).unwrap();
    let original_stat = crate::history::stat_signature(&path);

    let _guard = CodebuddyConfigDirGuard::set(&config_dir);
    inject_codebuddy_head_io_error(&path);
    assert!(discover_codebuddy(&workspace).is_empty());
    assert_eq!(crate::history::stat_signature(&path), original_stat);

    // No size/mtime change: only a transient error not entering the cache
    // allows the second discovery to see this session.
    let found = discover_codebuddy(&workspace);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].session_id, "recovered");
    assert_eq!(crate::history::stat_signature(&path), original_stat);

    std::fs::remove_dir_all(&home).ok();
}

#[cfg(unix)]
#[test]
fn discover_codebuddy_matches_symlink_and_raw_workspace_paths() {
    let home = scratch_dir("discover-codebuddy-symlink");
    let config_dir = home.join("codebuddy-config");
    let workspace = home.join("ws");
    let nested = workspace.join("nested");
    let alias = home.join("ws-alias");
    std::fs::create_dir_all(&nested).unwrap();
    std::os::unix::fs::symlink(&workspace, &alias).unwrap();
    let write_transcript = |project: &str, name: &str, id: &str, cwd: &Path| {
        let project_dir = config_dir.join("projects").join(project);
        std::fs::create_dir_all(&project_dir).unwrap();
        let line = serde_json::json!({
            "type": "message",
            "role": "user",
            "content": [],
            "sessionId": id,
            "cwd": cwd.to_string_lossy(),
        });
        std::fs::write(project_dir.join(name), format!("{line}\n")).unwrap();
    };
    let linked_cwd = alias.join("nested");
    write_transcript("linked", "linked.jsonl", "linked", &linked_cwd);

    let _guard = CodebuddyConfigDirGuard::set(&config_dir);
    // The recorded cwd uses the alias while the registered workspace is
    // its real path. Raw starts_with alone cannot attribute this session.
    let found = discover_codebuddy(&workspace);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].session_id, "linked");

    // The reverse spelling must work too: a raw transcript cwd belongs to
    // a workspace registered through its symlink.
    write_transcript("raw", "raw.jsonl", "raw", &nested);
    let found = discover_codebuddy(&alias);
    let mut ids: Vec<&str> = found.iter().map(|file| file.session_id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(ids, ["linked", "raw"]);

    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn discover_codebuddy_falls_back_to_file_stem_without_session_id() {
    let home = scratch_dir("discover-codebuddy-stem");
    let config_dir = home.join("codebuddy-config");
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let project_dir = config_dir.join("projects").join("any-name");
    std::fs::create_dir_all(&project_dir).unwrap();
    let cwd = workspace.to_string_lossy().replace('\\', "\\\\");
    std::fs::write(
            project_dir.join("stem-id.jsonl"),
            format!(
                "{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"hi\"}}],\"cwd\":\"{cwd}\"}}\n"
            ),
        )
        .unwrap();

    let _guard = CodebuddyConfigDirGuard::set(&config_dir);
    let found = discover_codebuddy(&workspace);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].session_id, "stem-id");

    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn codebuddy_transcripts_pick_newest_duplicate_deterministically() {
    let home = scratch_dir("discover-codebuddy-dupe");
    let config_dir = home.join("codebuddy-config");
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let cwd = workspace.to_string_lossy().replace('\\', "\\\\");
    let mut paths = Vec::new();
    for dir in ["a", "b"] {
        let project = config_dir.join("projects").join(dir);
        std::fs::create_dir_all(&project).unwrap();
        let path = project.join("same.jsonl");
        std::fs::write(
                &path,
                format!(
                    "{{\"type\":\"message\",\"role\":\"user\",\"content\":[],\"sessionId\":\"dup\",\"cwd\":\"{cwd}\"}}\n"
                ),
            )
            .unwrap();
        paths.push(path);
    }
    // Make the second copy strictly newer: read_dir order is unspecified,
    // so selection must come from mtime, not enumeration order.
    let newer = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
    std::fs::File::options()
        .write(true)
        .open(&paths[1])
        .unwrap()
        .set_modified(newer)
        .unwrap();

    let _guard = CodebuddyConfigDirGuard::set(&config_dir);
    let transcripts = codebuddy_transcripts();
    assert_eq!(transcripts.len(), 1);
    assert_eq!(transcripts[0].path, paths[1]);
    let found = discover_codebuddy(&workspace);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].file_path, paths[1]);
    // Deletion must see every copy, not only the retained one.
    let copies = codebuddy_session_paths("dup");
    assert_eq!(copies.len(), 2);

    std::fs::remove_dir_all(&home).ok();
}
