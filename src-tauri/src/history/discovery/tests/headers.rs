use super::*;

#[test]
fn identify_head_reads_session_line_after_title_line() {
    let dir = scratch_dir("identify");
    let path = dir.join("s.jsonl");
    std::fs::write(
        &path,
        concat!(
            "{\"type\":\"title\",\"v\":1,\"title\":\"t\"}\n",
            "{\"type\":\"session\",\"version\":3,\"id\":\"abc\",\"cwd\":\"/tmp/ws\"}\n",
        ),
    )
    .unwrap();
    assert_eq!(
        identify_head("omp", &path),
        Some(("abc".to_string(), "/tmp/ws".to_string()))
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn identify_head_skips_codex_subagent_rollout() {
    let dir = scratch_dir("identify-subagent");
    let path = dir.join("s.jsonl");
    std::fs::write(
        &path,
        concat!(
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"child\",\"cwd\":\"/ws\",",
            "\"source\":{\"subagent\":{\"thread_spawn\":{\"parent_thread_id\":\"parent\",",
            "\"depth\":1,\"agent_path\":\"/root/review\",\"agent_nickname\":\"Hypatia\"}}}}}\n",
        ),
    )
    .unwrap();
    assert_eq!(identify_head("codex", &path), None);
    assert!(is_codex_subagent_file(&path));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn dsh_log_generation_reads_v0_and_later() {
    assert_eq!(dsh_log_generation("session.jsonl.zstd"), Some(0));
    assert_eq!(dsh_log_generation("session.v3.jsonl.zstd"), Some(3));
    assert_eq!(dsh_log_generation("session.v12.jsonl.zstd"), Some(12));
    assert_eq!(dsh_log_generation("session.v03.jsonl.zstd"), None);
    assert_eq!(dsh_log_generation("session.v0.jsonl.zstd"), None);
    assert_eq!(dsh_log_generation("session.jsonl"), None);
    assert_eq!(dsh_log_generation("session.lock"), None);
}

#[test]
fn dsh_session_log_picks_highest_generation() {
    let dir = scratch_dir("dsh-gen");
    write_zstd_jsonl(
        &dir.join("session.jsonl.zstd"),
        &[r#"{"type":"session","id":"old"}"#],
    );
    write_zstd_jsonl(
        &dir.join("session.v3.jsonl.zstd"),
        &[r#"{"type":"session","id":"new"}"#],
    );
    std::fs::write(dir.join("session.lock"), "").unwrap();
    let picked = dsh_session_log(&dir).unwrap();
    assert_eq!(picked.file_name().unwrap(), "session.v3.jsonl.zstd");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn identify_head_skips_dsh_subagent_session() {
    let dir = scratch_dir("identify-dsh-subagent");
    let path = dir.join("session.v3.jsonl.zstd");
    write_zstd_jsonl(
        &path,
        &[
            r#"{"type":"session","version":3,"id":"child","cwd":"/ws","createdAt":1,"isSeeded":false,"origin":"subagent","parentSession":"parent","delegationDepth":1}"#,
            r#"{"type":"user/message","time":1,"data":{"content":[{"type":"text","text":"你是一名只读代码评审员"}]}}"#,
        ],
    );
    assert_eq!(identify_head("dsh", &path), None);
    assert!(is_dsh_subagent_file(&path));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn identify_head_keeps_top_level_dsh_session() {
    let dir = scratch_dir("identify-dsh-parent");
    let path = dir.join("session.v3.jsonl.zstd");
    write_zstd_jsonl(
        &path,
        &[
            r#"{"type":"session","version":3,"id":"parent","cwd":"/ws","createdAt":1,"isSeeded":false,"delegationDepth":0}"#,
        ],
    );
    assert_eq!(
        identify_head("dsh", &path),
        Some(("parent".to_string(), "/ws".to_string()))
    );
    assert!(!is_dsh_subagent_file(&path));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn identify_head_first_line_session_still_works() {
    let dir = scratch_dir("identify-old");
    let path = dir.join("s.jsonl");
    std::fs::write(
        &path,
        "{\"type\":\"session\",\"version\":3,\"id\":\"old\",\"cwd\":\"/tmp/ws\"}\n",
    )
    .unwrap();
    assert_eq!(
        identify_head("pi", &path),
        Some(("old".to_string(), "/tmp/ws".to_string()))
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// v0.9 upgrade path: codex rollouts under managed provider homes are
/// enumerated alongside the active home's sessions.
#[test]
fn codex_candidates_include_provider_homes() {
    let home = scratch_dir("codex-candidates-legacy");
    let active = home
        .join(".codex")
        .join("sessions")
        .join("2026")
        .join("09")
        .join("01");
    let managed = home
        .join(".ccgui")
        .join("codex-provider-homes")
        .join("p1")
        .join("sessions")
        .join("2026")
        .join("08")
        .join("19");
    std::fs::create_dir_all(&active).unwrap();
    std::fs::create_dir_all(&managed).unwrap();
    std::fs::write(active.join("rollout-2026-09-01T00-00-00-new.jsonl"), "").unwrap();
    std::fs::write(managed.join("rollout-2026-08-19T00-00-00-old.jsonl"), "").unwrap();

    let _guard = HomeGuard::set(&home);
    let found = codex_candidates();
    let names: Vec<String> = found
        .iter()
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .collect();
    assert!(names.iter().any(|n| n.contains("new")));
    assert!(names.iter().any(|n| n.contains("old")));

    std::fs::remove_dir_all(&home).ok();
}

/// A first line past MAX_HEAD_BYTES must terminate the chunked read at
/// the cap — no full-file read, no hang; identification just comes back
/// empty and the file is skipped.
#[test]
fn peek_head_stays_bounded_when_line_exceeds_cap() {
    let dir = scratch_dir("peek-cap");
    let path = dir.join("big.jsonl");
    let huge = "x".repeat(2 * 1024 * 1024);
    std::fs::write(
        &path,
        format!(
            "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"a\",\"cwd\":\"{huge}\"}}}}}}\n"
        ),
    )
    .unwrap();
    assert!(peek_head_json_lines(&path, false, 8).is_empty());
    assert_eq!(identify_head("codex", &path), None);
    std::fs::remove_dir_all(&dir).ok();
}
