use super::*;

#[test]
fn strip_verbatim_prefix_removes_windows_prefix_only() {
    assert_eq!(
        strip_verbatim_prefix(r"\\?\C:\Users\zlt\proj"),
        r"C:\Users\zlt\proj"
    );
    assert_eq!(
        strip_verbatim_prefix(r"C:\Users\zlt\proj"),
        r"C:\Users\zlt\proj"
    );
    assert_eq!(
        strip_verbatim_prefix("/Users/demo/proj"),
        "/Users/demo/proj"
    );
}

/// A workspace recorded with a trailing separator must still find the
/// history the CLI wrote under the trimmed spelling, and the config root
/// must honor CLAUDE_CONFIG_DIR.
#[test]
fn discover_claude_matches_trailing_slash_spelling_under_config_dir() {
    let home = scratch_dir("discover-claude");
    let config_dir = home.join("claude-config");
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let encoded = crate::history::claude_encode_project_path(&workspace.to_string_lossy());
    let project_dir = config_dir.join("projects").join(&encoded);
    std::fs::create_dir_all(&project_dir).unwrap();
    std::fs::write(project_dir.join("s1.jsonl"), "{}\n").unwrap();

    let _guard = ClaudeConfigDirGuard::set(&config_dir);
    let spelled = PathBuf::from(format!("{}/", workspace.to_string_lossy()));
    let found = discover_claude(&spelled);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].session_id, "s1");

    std::fs::remove_dir_all(&home).ok();
}

fn write_kimi_wire_session(
    index_dir: &Path,
    session_dir: &Path,
    workspace: &Path,
    session_id: &str,
) {
    let wire = session_dir.join("agents").join("main");
    std::fs::create_dir_all(index_dir).unwrap();
    std::fs::create_dir_all(&wire).unwrap();
    std::fs::write(wire.join("wire.jsonl"), "{}\n").unwrap();
    let line = format!(
        "{{\"workDir\":\"{}\",\"sessionId\":\"{session_id}\",\"sessionDir\":\"{}\"}}",
        workspace.to_string_lossy().replace('\\', "\\\\"),
        session_dir.to_string_lossy().replace('\\', "\\\\"),
    );
    std::fs::write(index_dir.join("session_index.jsonl"), format!("{line}\n")).unwrap();
}

/// v0.9 upgrade path: sessions under the old CLI home (~/.kimi) and under
/// managed provider homes (~/.ccgui/kimi-provider-homes/<id>/) must both
/// stay discoverable next to the current ~/.kimi-code home.
#[test]
fn discover_kimi_reads_legacy_and_provider_homes() {
    let home = scratch_dir("discover-kimi-legacy");
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    write_kimi_wire_session(
        &home.join(".kimi"),
        &home.join("old-cli-session"),
        &workspace,
        "old-cli",
    );
    let provider_home = home.join(".ccgui").join("kimi-provider-homes").join("p1");
    write_kimi_wire_session(
        &provider_home,
        &home.join("managed-session"),
        &workspace,
        "managed",
    );

    let _guard = HomeGuard::set(&home);
    let found = discover_kimi(&workspace);
    let mut ids: Vec<&str> = found.iter().map(|f| f.session_id.as_str()).collect();
    ids.sort();
    assert_eq!(ids, ["managed", "old-cli"]);

    std::fs::remove_dir_all(&home).ok();
}

/// v0.9 upgrade path: grok sessions written under a managed provider home
/// keep their <encoded-cwd>/<session>/chat_history.jsonl shape.
#[test]
fn discover_grok_reads_provider_homes() {
    let home = scratch_dir("discover-grok-legacy");
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let encoded: String = workspace
        .to_string_lossy()
        .bytes()
        .map(|b| format!("%{b:02X}"))
        .collect();
    let session_dir = home
        .join(".ccgui")
        .join("grok-provider-homes")
        .join("p1")
        .join("sessions")
        .join(encoded)
        .join("g1");
    std::fs::create_dir_all(&session_dir).unwrap();
    std::fs::write(session_dir.join("chat_history.jsonl"), "{}\n").unwrap();

    let _guard = HomeGuard::set(&home);
    let found = discover_grok(&workspace);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].session_id, "g1");

    std::fs::remove_dir_all(&home).ok();
}

/// minimax: runtime sqlite rows are the only workspace→session link; a
/// row without a transcript on disk (GUI-side delete leaves the CLI's
/// row behind) must drop out instead of resurrecting.
#[test]
fn discover_minimax_links_runtime_rows_to_transcripts() {
    let home = scratch_dir("discover-minimax");
    let data = home.join("minimax-data");
    let workspace = home.join("ws");
    let relative = "2026/09/20/17-19-21-163-session_bXZzX2Nj";
    let session_dir = data.join("v2").join("sessions").join(relative);
    std::fs::create_dir_all(&session_dir).unwrap();
    std::fs::write(session_dir.join("manifest.json"), "{}\n").unwrap();
    std::fs::write(session_dir.join("messages.jsonl"), "{}\n").unwrap();

    let db_dir = data.join("v2").join("sqlite");
    std::fs::create_dir_all(&db_dir).unwrap();
    let conn = rusqlite::Connection::open(db_dir.join("runtime-state.sqlite")).unwrap();
    let ws = workspace.to_string_lossy().replace('\'', "''");
    conn.execute_batch(&format!(
            "CREATE TABLE local_runtime_sessions (
                session_id TEXT PRIMARY KEY, workspace_dir TEXT, project_workspace_dir TEXT,
                history_relative_dir TEXT, session_kind TEXT, visibility TEXT, archived INTEGER);
            INSERT INTO local_runtime_sessions VALUES ('mvs_hit', '{ws}', '{ws}', '{relative}', 'conversation', 'visible', 0);
            INSERT INTO local_runtime_sessions VALUES ('mvs_other_workspace', '/elsewhere', '/elsewhere', '{relative}', 'conversation', 'visible', 0);
            INSERT INTO local_runtime_sessions VALUES ('mvs_task', '{ws}', '{ws}', '{relative}', 'task', 'visible', 0);
            INSERT INTO local_runtime_sessions VALUES ('mvs_archived', '{ws}', '{ws}', '{relative}', 'conversation', 'visible', 1);
            INSERT INTO local_runtime_sessions VALUES ('mvs_missing_transcript', '{ws}', '{ws}', 'gone/session', 'conversation', 'visible', 0);",
        ))
        .unwrap();

    let prev = std::env::var_os("MINIMAX_DATA_DIR");
    std::env::set_var("MINIMAX_DATA_DIR", &data);
    let found = discover_minimax(&workspace);
    match &prev {
        Some(value) => std::env::set_var("MINIMAX_DATA_DIR", value),
        None => std::env::remove_var("MINIMAX_DATA_DIR"),
    }
    assert_eq!(found.len(), 1, "only the matching visible conversation");
    assert_eq!(found[0].session_id, "mvs_hit");
    assert!(found[0].file_path.ends_with("messages.jsonl"));
    std::fs::remove_dir_all(&home).ok();
}
