use super::*;

#[test]
fn codex_zst_rollout_scans_and_opens_after_in_place_compression() {
    use crate::history::scanner::{
        scan_with,
        tests::{write_zstd_jsonl, HomeGuard},
    };
    let scratch = Scratch::new();
    let _guard = HomeGuard::set(&scratch.0);
    let workspace = scratch.0.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let db = scratch.db();
    db.0.lock()
        .execute(
            "INSERT INTO workspaces(id,path,name) VALUES('w',?1,'ws')",
            [workspace.to_string_lossy().as_ref()],
        )
        .unwrap();
    let dir = scratch.0.join(".codex/sessions/2026/12/22");
    let plain = dir.join("rollout-abc.jsonl");
    let compressed = dir.join("rollout-abc.jsonl.zst");
    let meta = json!({"type":"session_meta","payload":{"id":"abc","cwd":workspace}});
    let prompt = r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"查一下历史 🔎"}]}}"#;
    write_zstd_jsonl(&compressed, &[&format!("\u{feff}{meta}"), prompt]);
    std::fs::write(&plain, format!("{meta}\n{prompt}\n")).unwrap();
    let subagent = dir.join("rollout-sub.jsonl.zst");
    let child = json!({"type":"session_meta","payload":{
        "id":"sub","cwd":workspace,"source":{"subagent":true}
    }});
    write_zstd_jsonl(&subagent, &[&child.to_string(), prompt]);
    assert_eq!(scan_with(&db, || {}).unwrap().reparsed, 1);
    assert_eq!(session_file_path(&db, "codex", "abc").unwrap(), plain);
    std::fs::remove_file(plain).unwrap();
    assert_eq!(scan_with(&db, || {}).unwrap().reparsed, 1);
    assert!(crate::history::discovery::is_codex_subagent_file(&subagent));
    let meta = session_meta_by_id(&db, "codex", "abc").unwrap().unwrap();
    assert_eq!(Path::new(&meta.file_path), compressed);
    assert_eq!(meta.title, "查一下历史 🔎");
    let page = load_session_page_blocking(&db, "codex", "abc", None, None, false).unwrap();
    assert_eq!(page.messages[0].text, meta.title);
    assert_eq!(scan_with(&db, || {}).unwrap().reparsed, 0);
}

#[test]
fn codex_zst_remote_cache_round_trips_and_rejects_incomplete_or_oversized_frames() {
    use std::io::Read;
    let scratch = Scratch::new();
    let db = scratch.db();
    let body = r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"remote"}]}}"#;
    let bytes = zstd_rollout(&[b"\xef\xbb\xbf".as_slice(), &codex_rollout("abc", body)].concat());
    let cache = scratch.0.join("digest.jsonl.zst");
    let save = |data: &[u8]| RemoteFetch::begin(cache.clone()).store("codex", "abc", data);
    save(&bytes).unwrap();
    let page =
        remote_session_page_blocking(&db, "codex", "abc", &cache, None, None, false).unwrap();
    assert_eq!(page.messages[0].text, "remote");
    let incomplete = &bytes[..bytes.len() - 1];
    assert!(save(incomplete).unwrap_err().contains("解压失败"));
    let large = std::io::Cursor::new(codex_rollout("abc", ""))
        .chain(std::io::repeat(0).take(MAX_REMOTE_SESSION_BYTES + 1));
    let large = zstd::encode_all(large, 0).unwrap();
    assert!(save(&large).unwrap_err().contains("解压后过大"));
    assert_eq!(std::fs::read(&cache).unwrap(), bytes);

    // Local reads must not turn a failed decoder into a partial success.
    std::fs::write(&cache, incomplete).unwrap();
    assert!(parse_session_file("codex", &cache, &HashSet::new()).is_err());
    assert!(crate::history::scan_summary_file("codex", &cache, &HashSet::new()).is_err());
}

#[test]
fn codex_zst_remote_paths_restrict_engine_directory_and_filename() {
    for root in ["sessions", "archived_sessions"] {
        let path = format!("/home/dev/.codex/{root}/rollout-abc.jsonl.zst");
        assert!(is_plausible_remote_session_path("codex", &path));
        assert!(!is_plausible_remote_session_path("dsh", &path));
        assert!(!is_plausible_remote_session_path("omp", &path));
    }
    for invalid in [
        "/tmp/rollout-abc.jsonl.zst",
        "/tmp/sessions/../rollout-abc.jsonl.zst",
        "/tmp/sessions/other.jsonl.zst",
        "/tmp/sessions/rollout-abc.jsonl.zstd",
    ] {
        assert!(!is_plausible_remote_session_path("codex", invalid));
    }
}

#[test]
fn remote_session_path_shape_is_per_engine() {
    // 合法形态:绝对 .jsonl 且落在该引擎已知会话目录下
    assert!(is_plausible_remote_session_path(
        "claude",
        "/home/dev/.claude/projects/-home-dev-proj/s-1.jsonl"
    ));
    assert!(is_plausible_remote_session_path(
        "codex",
        "/home/dev/.codex/sessions/2026/09/15/rollout-abc.jsonl"
    ));
    assert!(is_plausible_remote_session_path(
        "omp",
        "/home/dev/.omp/agent/sessions/s-1.jsonl"
    ));
    // 形状不符:相对路径、非 jsonl、`..` 段、目录形态不匹配
    assert!(!is_plausible_remote_session_path(
        "claude",
        "home/dev/x.jsonl"
    ));
    assert!(!is_plausible_remote_session_path(
        "claude",
        "/home/dev/.claude/projects/p/s.txt"
    ));
    assert!(!is_plausible_remote_session_path(
        "claude",
        "/home/dev/.claude/projects/../settings.jsonl"
    ));
    // 任意 .jsonl(不在会话目录形态下)一律拒绝 —— 防借 IPC 读发行版文件
    assert!(!is_plausible_remote_session_path(
        "claude",
        "/etc/cron.d/job.jsonl"
    ));
    assert!(!is_plausible_remote_session_path(
        "codex",
        "/home/dev/.claude/projects/p/s.jsonl"
    ));
}

#[test]
fn remote_compressed_rollout_keeps_existing_delete_guards() {
    assert!(is_plausible_remote_session_path(
        "codex",
        COMPRESSED_ROLLOUT
    ));
    assert!(!is_plausible_remote_session_path(
        "claude",
        COMPRESSED_ROLLOUT
    ));
    for path in [PLAIN_ROLLOUT, COMPRESSED_ROLLOUT] {
        assert!(remote_session_delete_script("codex", path).is_err());
        let script = codex_delete::snapshot_script(path).unwrap();
        assert!(script.contains("CCGUI_SESSION_DELETE_REFUSED"));
    }
    let invalid = "/home/dev/.codex/sessions/other.jsonl.zst";
    assert!(remote_session_delete_script("codex", invalid).is_err());
}

#[test]
fn remote_fetch_script_follows_links_and_hard_caps_the_read() {
    let script = remote_session_fetch_script(COMPRESSED_ROLLOUT);
    assert!(script.starts_with("set -o pipefail; "));
    // -L:符号链接按真实文件大小判断,而不是链接本身的长度。
    assert!(script.contains(&format!("stat -L -c %s -- '{COMPRESSED_ROLLOUT}'")));
    assert!(script.contains(&format!("-le {MAX_REMOTE_SESSION_BYTES}")));
    // 读取本身封顶在上限 + 1 字节:stat 之后文件再增长也不会无限输出。
    assert!(script.contains(&format!(
        "head -c {} -- '{COMPRESSED_ROLLOUT}' | base64 -w0",
        MAX_REMOTE_SESSION_BYTES + 1
    )));
    // 远端只做有界读取和编码,解压留在本地。
    assert!(!script.contains("zstd"));
    assert!(!script.contains("cat "));
}

#[test]
fn remote_transfer_receive_cap_bounds_encoded_payload() {
    use base64::Engine as _;
    // base64(64 MiB + 1) = 89_478_488 字符,再加 16 字节换行余量。
    assert_eq!(
        remote_transfer_receive_cap(MAX_REMOTE_SESSION_BYTES),
        89_478_488 + 16
    );

    let at_limit = vec![0u8; 65];
    let encoded_at_limit = base64::engine::general_purpose::STANDARD.encode(&at_limit);
    assert!(encoded_at_limit.len() <= remote_transfer_receive_cap(64));

    let beyond = vec![0u8; 100];
    let encoded_beyond = base64::engine::general_purpose::STANDARD.encode(&beyond);
    assert!(encoded_beyond.len() > remote_transfer_receive_cap(64));
}

#[test]
fn remote_zstd_transcript_is_decoded_locally() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let body = concat!(
        r#"{"type":"response_item","payload":{"type":"message","role":"user","content":"中文 🚀"}}"#,
        "\n",
        r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":"回答"}}"#,
    );
    let header = codex_rollout(SESSION_A, "");
    let packed = [zstd_rollout(&header), zstd_rollout(body.as_bytes())].concat();
    let plain = [header.as_slice(), body.as_bytes()].concat();
    for (name, bytes) in [("chat.jsonl.zst", packed), ("chat.jsonl", plain)] {
        let fetch = RemoteFetch::begin(scratch.0.join(name));
        fetch.store("codex", SESSION_A, &bytes).unwrap();
        assert_eq!(std::fs::read(&fetch.path).unwrap(), bytes);
        let page = |before| {
            remote_session_page_blocking(
                &db,
                "codex",
                SESSION_A,
                &fetch.path,
                Some(1),
                before,
                false,
            )
            .unwrap()
        };
        let recent = page(None);
        assert_eq!(recent.messages[0].text, "回答");
        let earlier = page(Some(recent.next_before.unwrap()));
        assert_eq!(earlier.messages[0].text, "中文 🚀");
        assert!(earlier.next_before.is_none());
    }
}

#[test]
fn remote_zstd_transcript_rejects_truncated_frame() {
    let mut bytes = zstd_rollout(&codex_rollout(SESSION_A, ""));
    bytes.extend(zstd_rollout(
        b"{\"type\":\"response_item\",\"payload\":\"hello\"}\n",
    ));
    bytes.pop();
    let error =
        validate_remote_codex(&bytes, true, SESSION_A, MAX_REMOTE_SESSION_BYTES).unwrap_err();
    assert!(error.contains("解压失败"), "{error}");
}

#[test]
fn remote_zstd_transcript_enforces_decoded_output_limit() {
    assert_eq!(MAX_REMOTE_SESSION_BYTES, 64 * 1024 * 1024);
    let within = codex_rollout(SESSION_A, &"a".repeat(200));
    let limit = within.len() as u64;
    validate_remote_codex(&zstd_rollout(&within), true, SESSION_A, limit).unwrap();
    let over = codex_rollout(SESSION_A, &"a".repeat(201));
    let error = validate_remote_codex(&zstd_rollout(&over), true, SESSION_A, limit).unwrap_err();
    assert!(error.contains("解压后过大"), "{error}");

    let scratch = Scratch::new();
    let fetch = RemoteFetch::begin(scratch.0.join("session.jsonl.zst"));
    let error = fetch
        .store(
            "codex",
            SESSION_A,
            &vec![0; MAX_REMOTE_SESSION_BYTES as usize + 1],
        )
        .unwrap_err();
    assert!(error.contains("远程会话文件超过上限"), "{error}");
    assert!(!fetch.path.exists());
}

#[test]
fn failed_remote_transcript_decode_preserves_cached_transcript() {
    let scratch = Scratch::new();
    let fetch = RemoteFetch::begin(scratch.0.join("session.jsonl.zst"));
    let good = zstd_rollout(&codex_rollout(SESSION_A, "previous\n"));
    std::fs::write(&fetch.path, &good).unwrap();
    let replacement = zstd_rollout(&codex_rollout(SESSION_A, "replacement\n"));
    let truncated = &replacement[..replacement.len() / 2];
    let error = fetch.store("codex", SESSION_A, truncated).unwrap_err();
    assert!(error.contains("解压失败"), "{error}");
    assert_eq!(std::fs::read(&fetch.path).unwrap(), good);
    assert!(stray_cache_files(&scratch.0, "session.jsonl.zst").is_empty());

    fetch.store("codex", SESSION_A, &replacement).unwrap();
    assert_eq!(std::fs::read(&fetch.path).unwrap(), replacement);
    assert!(stray_cache_files(&scratch.0, "session.jsonl.zst").is_empty());
}

#[test]
fn remote_codex_transcript_with_other_session_identity_is_rejected() {
    for compressed in [true, false] {
        let scratch = Scratch::new();
        let name = if compressed {
            "session.jsonl.zst"
        } else {
            "session.jsonl"
        };
        let path = scratch.0.join(name);
        let encode = |bytes: &[u8]| {
            if compressed {
                zstd_rollout(bytes)
            } else {
                bytes.to_vec()
            }
        };
        let save = |bytes: &[u8]| RemoteFetch::begin(path.clone()).store("codex", SESSION_A, bytes);
        let requested = encode(&codex_rollout(SESSION_A, "A\n"));
        save(&requested).unwrap();
        let other = encode(&codex_rollout("other", "B\n"));
        let error = save(&other).unwrap_err();
        assert!(error.contains("身份不匹配"), "{error}");
        assert_eq!(std::fs::read(&path).unwrap(), requested);

        let anonymous = encode(b"{\"type\":\"response_item\",\"payload\":\"B\"}\n");
        assert!(save(&anonymous).unwrap_err().contains("session_meta"));
        assert_eq!(std::fs::read(&path).unwrap(), requested);
        // A pre-upgrade cache hit must also prove its identity.
        std::fs::write(&path, &other).unwrap();
        assert!(save(&other).unwrap_err().contains("身份不匹配"));
        let grown = encode(&codex_rollout(SESSION_A, "A2\n"));
        save(&grown).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), grown);
        assert!(stray_cache_files(&scratch.0, name).is_empty());
    }
}

#[test]
fn remote_non_codex_transcript_skips_codex_identity_check() {
    let scratch = Scratch::new();
    let fetch = RemoteFetch::begin(scratch.0.join("session.jsonl"));
    let bytes = b"{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}\n";
    fetch.store("claude", "session-1", bytes).unwrap();
    assert_eq!(std::fs::read(&fetch.path).unwrap(), bytes);
}

#[test]
fn concurrent_remote_transcript_saves_all_succeed_and_leave_only_the_cache() {
    let scratch = Scratch::new();
    let path = scratch.0.join("session.jsonl.zst");
    let mut handles = Vec::new();
    let start = Arc::new(std::sync::Barrier::new(4));
    for worker in 0..4 {
        let path = path.clone();
        let start = Arc::clone(&start);
        handles.push(std::thread::spawn(move || {
            let mut saved = Vec::new();
            for round in 0..5 {
                let fetch = RemoteFetch::begin(path.clone());
                let body = format!("worker {worker} round {round}\n");
                let bytes = zstd_rollout(&codex_rollout(SESSION_A, &body));
                start.wait();
                let result = fetch.store("codex", SESSION_A, &bytes);
                saved.push((fetch.ticket, bytes, result));
            }
            saved
        }));
    }
    let mut saved = Vec::new();
    for handle in handles {
        saved.extend(handle.join().unwrap());
    }
    assert_eq!(saved.len(), 20);
    for (ticket, _, result) in &saved {
        assert!(result.is_ok(), "ticket {ticket} 保存失败: {result:?}");
    }
    let newest = saved.iter().max_by_key(|(ticket, ..)| *ticket).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), newest.1);
    assert!(stray_cache_files(&scratch.0, "session.jsonl.zst").is_empty());
}

#[test]
fn late_remote_transcript_response_does_not_overwrite_newer_cache() {
    let scratch = Scratch::new();
    let path = scratch.0.join("session.jsonl.zst");
    let other = RemoteFetch::begin(scratch.0.join("other.jsonl.zst"));
    let newer = zstd_rollout(&codex_rollout(SESSION_A, "newer\n"));
    let older = zstd_rollout(&codex_rollout(SESSION_A, "older\n"));
    // Repeat with unchanged bytes. The cache hit must advance the ticket too.
    for _ in 0..2 {
        let late = RemoteFetch::begin(path.clone());
        RemoteFetch::begin(path.clone())
            .store("codex", SESSION_A, &newer)
            .unwrap();
        late.store("codex", SESSION_A, &older).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), newer);
    }
    other.store("codex", SESSION_A, &older).unwrap();
    assert_eq!(std::fs::read(&other.path).unwrap(), older);
}

#[test]
fn failed_or_cancelled_remote_fetch_does_not_block_an_earlier_success() {
    let scratch = Scratch::new();
    let path = scratch.0.join("session.jsonl.zst");
    let earlier = RemoteFetch::begin(path.clone());
    let failed = RemoteFetch::begin(path.clone());
    assert!(failed.store("codex", SESSION_A, b"broken").is_err());
    drop(RemoteFetch::begin(path.clone()));
    let valid = zstd_rollout(&codex_rollout(SESSION_A, "answer\n"));
    earlier.store("codex", SESSION_A, &valid).unwrap();
    assert_eq!(std::fs::read(path).unwrap(), valid);
}

#[test]
fn remote_cache_replacement_invalidates_equal_size_same_mtime_page() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let path = scratch.0.join("session.jsonl");
    let save = |text: &str| {
        let body = serde_json::json!({
            "type":"response_item","payload":{"type":"message","role":"assistant","content":text}
        });
        RemoteFetch::begin(path.clone())
            .store(
                "codex",
                SESSION_A,
                &codex_rollout(SESSION_A, &body.to_string()),
            )
            .unwrap();
    };
    let page =
        || remote_session_page_blocking(&db, "codex", SESSION_A, &path, None, None, false).unwrap();
    save("old");
    let original = crate::history::stat_signature(&path).unwrap();
    let time = std::fs::metadata(&path).unwrap().modified().unwrap();
    assert_eq!(assistant_text(&page()), "old");
    save("new");
    restore_modified(&path, time);
    assert_eq!(crate::history::stat_signature(&path).unwrap(), original);
    assert_eq!(assistant_text(&page()), "new");
}

#[test]
fn load_all_remote_session_messages_rejects_invalid_remote_path() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();

    let traversal = rt.block_on(fetch_remote_session_bytes(
        &db,
        "/remote/ws",
        "claude",
        "sid-1",
        "/home/dev/.claude/projects/../secrets.jsonl",
    ));
    assert!(traversal.is_err());
    assert!(traversal.unwrap_err().contains("远程会话路径不合法"));

    let outside = rt.block_on(fetch_remote_session_bytes(
        &db,
        "/remote/ws",
        "claude",
        "sid-1",
        "/etc/passwd.jsonl",
    ));
    assert!(outside.is_err());
    assert!(outside.unwrap_err().contains("远程会话路径不合法"));
}

#[test]
fn load_all_remote_codex_zst_session_returns_full_transcript() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
    let raw = [
        json!({"type":"session_meta","payload":{"id":"sid-zst"}}).to_string(),
        json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"first question"}]}}).to_string(),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"first answer"}]}}).to_string(),
        json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"second question"}]}}).to_string(),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"second answer"}]}}).to_string(),
    ]
    .join("\n")
        + "\n";
    let compressed = zstd::encode_all(raw.as_bytes(), 0).unwrap();
    let fetch = RemoteFetch::begin(scratch.0.join("codex-zst.jsonl.zst"));
    fetch.store("codex", "sid-zst", &compressed).unwrap();
    let cache_path = fetch.path;
    assert!(cache_path.to_string_lossy().ends_with(".jsonl.zst"));

    let all =
        load_all_remote_session_messages_blocking(&db, "codex", "sid-zst", &cache_path).unwrap();
    let texts: Vec<&str> = all.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(
        texts,
        vec![
            "first question",
            "first answer",
            "second question",
            "second answer"
        ]
    );
}

const CODEX_USER_RECORD: &str = r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"hello"}]}}"#;
const CODEX_COMPLETE_ASSISTANT_RECORD: &str = r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"complete"}]}}"#;
const CODEX_TRUNCATED_ASSISTANT_RECORD: &str = r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"truncated"}]}"#;

fn truncated_codex_transcripts() -> [String; 2] {
    [
        CODEX_TRUNCATED_ASSISTANT_RECORD.to_string(),
        format!("{CODEX_USER_RECORD}\n{CODEX_TRUNCATED_ASSISTANT_RECORD}"),
    ]
}

#[test]
fn codex_local_markdown_export_snapshot_rejects_truncated_assistant_records() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
    for (index, transcript) in truncated_codex_transcripts().into_iter().enumerate() {
        let id = format!("codex-truncated-local-{index}");
        let file = scratch.0.join(format!("{id}.jsonl"));
        std::fs::write(&file, transcript).unwrap();
        register_history_source(&db, "codex", &id, &file);
        let error = local_markdown_snapshot(&db, "codex", &id, "/ws", None)
            .err()
            .expect("truncated Codex export snapshot must fail closed");
        assert!(error.contains("incomplete Codex transcript"), "{error}");
        let page = load_session_page_blocking(&db, "codex", &id, None, None, true).unwrap();
        assert_eq!(page.messages.len(), index);
    }
}

#[test]
fn codex_export_snapshot_reads_one_file_across_replacement() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
    let id = "codex-swap-during-export";
    let file = scratch.0.join(format!("{id}.jsonl"));
    let replacement = scratch.0.join(format!("{id}-new.jsonl"));
    let original = format!("{CODEX_USER_RECORD}\n{CODEX_COMPLETE_ASSISTANT_RECORD}\n");
    let swapped = format!(
        "{}\n{}",
        r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"swapped question"}]}}"#,
        r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"half""#
    );
    std::fs::write(&file, &original).unwrap();
    std::fs::write(&replacement, &swapped).unwrap();
    register_history_source(&db, "codex", id, &file);

    let target = file.clone();
    crate::history::extract::EXPORT_AFTER_FIRST_LINE_HOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            let _ = std::fs::rename(&replacement, &target);
        }));
    });

    match local_markdown_snapshot(&db, "codex", id, "/ws", None) {
        Ok(snapshot) => {
            let page = page_from_cached(&snapshot, None, None);
            assert_eq!(page.messages.len(), 2);
            assert_eq!(page.messages[0].text, "hello");
            assert_eq!(page.messages[1].text, "complete");
            assert!(page.messages.iter().all(|m| !m.text.contains("swapped")));
        }
        Err(error) => assert!(error.contains("incomplete Codex transcript"), "{error}"),
    }
}

#[test]
fn pi_and_omp_export_snapshots_reject_corrupt_and_partial_transcripts() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
    let user = r#"{"type":"message","timestamp":"2026-01-01T00:00:00Z","message":{"role":"user","content":[{"type":"text","text":"hello"}]}}"#;
    let partial_assistant = r#"{"type":"message","timestamp":"2026-01-01T00:00:01Z","message":{"role":"assistant","content":[{"type":"text","text":"truncated"}]"#;
    for engine in ["pi", "omp"] {
        for (kind, content, expected_browse_rows) in [
            ("whole", partial_assistant.to_string(), 0usize),
            ("partial", format!("{user}\n{partial_assistant}"), 1usize),
        ] {
            let id = format!("{engine}-corrupt-{kind}");
            let file = scratch.0.join(format!("{id}.jsonl"));
            std::fs::write(&file, &content).unwrap();
            register_history_source(&db, engine, &id, &file);
            let error = local_markdown_snapshot(&db, engine, &id, "/ws", None)
                .err()
                .expect("corrupt/partial transcript export must fail closed");
            assert!(
                error.contains(&format!("incomplete {engine} transcript")),
                "{error}"
            );
            let remote_error =
                markdown_snapshot_from_bytes(engine, &HashSet::new(), content.as_bytes())
                    .err()
                    .expect("remote corrupt/partial transcript export must fail closed");
            assert!(
                remote_error.contains(&format!("incomplete {engine} transcript")),
                "{remote_error}"
            );
            // History browsing stays tolerant.
            let page = load_session_page_blocking(&db, engine, &id, None, None, true).unwrap();
            assert_eq!(page.messages.len(), expected_browse_rows);
        }
        let empty = markdown_snapshot_from_bytes(engine, &HashSet::new(), b"")
            .expect("genuinely empty snapshot stays exportable");
        assert!(page_from_cached(&empty, None, None).messages.is_empty());
    }
}

#[test]
fn remote_export_snapshot_never_stages_a_transcript_during_parsing() {
    use crate::history::extract::EXPORT_AFTER_FIRST_LINE_HOOK;

    let scratch = Scratch::new();
    let _home = crate::history::scanner::tests::HomeGuard::set(&scratch.0);
    let dir = crate::paths::app_home().join("remote-sessions");
    assert!(dir.starts_with(&scratch.0));
    std::fs::create_dir_all(&dir).unwrap();
    for (tail, valid) in [
        (CODEX_COMPLETE_ASSISTANT_RECORD, true),
        (CODEX_TRUNCATED_ASSISTANT_RECORD, false),
    ] {
        let during_parse = dir.clone();
        EXPORT_AFTER_FIRST_LINE_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                assert_eq!(std::fs::read_dir(during_parse).unwrap().count(), 0);
            }));
        });
        let transcript = format!("{CODEX_USER_RECORD}\n{tail}\n");
        let result = markdown_snapshot_from_bytes("codex", &HashSet::new(), transcript.as_bytes());
        EXPORT_AFTER_FIRST_LINE_HOOK.with(|hook| {
            assert!(
                hook.borrow_mut().take().is_none(),
                "first line hook did not run"
            );
        });
        assert_eq!(result.is_ok(), valid);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    }
}

#[test]
fn codex_remote_markdown_export_snapshot_rejects_truncated_assistant_records() {
    for transcript in truncated_codex_transcripts() {
        let error = markdown_snapshot_from_bytes("codex", &HashSet::new(), transcript.as_bytes())
            .err()
            .expect("truncated remote Codex export snapshot must fail closed");
        assert!(error.contains("incomplete Codex transcript"), "{error}");
    }
    let complete = markdown_snapshot_from_bytes(
        "codex",
        &HashSet::new(),
        format!("{CODEX_USER_RECORD}\n{CODEX_COMPLETE_ASSISTANT_RECORD}\n").as_bytes(),
    )
    .expect("a complete Codex snapshot stays exportable");
    assert_eq!(page_from_cached(&complete, None, None).messages.len(), 2);
    let empty = markdown_snapshot_from_bytes("codex", &HashSet::new(), b"")
        .expect("a genuinely empty Codex snapshot stays exportable");
    assert!(page_from_cached(&empty, None, None).messages.is_empty());
}

#[test]
fn remote_codex_markdown_export_validates_and_expands_the_requested_rollout() {
    use base64::Engine as _;
    let plain = codex_rollout(SESSION_A, CODEX_USER_RECORD);
    for compressed in [false, true] {
        let bytes = if compressed {
            zstd_rollout(&plain)
        } else {
            plain.clone()
        };
        let read = |id| {
            let raw = base64::engine::general_purpose::STANDARD.encode(&bytes);
            remote_export_bytes("codex", id, compressed, raw)
        };
        assert!(read("other").unwrap_err().contains("身份不匹配"));
        let decoded = read(SESSION_A).unwrap();
        assert_eq!(decoded, plain);
        let snapshot = markdown_snapshot_from_bytes("codex", &HashSet::new(), &decoded).unwrap();
        assert_eq!(
            page_from_cached(&snapshot, None, None).messages[0].text,
            "hello"
        );
    }
}

#[test]
fn selected_codex_id_is_checked_through_the_last_decoded_header() {
    use base64::Engine as _;
    let scratch = Scratch::new();
    let db = scratch.db();
    for compressed in [false, true] {
        let id = if compressed { "A-zstd" } else { "A" };
        let path = scratch
            .0
            .join(if compressed { "a.jsonl.zst" } else { "a.jsonl" });
        let encode = |data: &[u8]| {
            if compressed {
                zstd_rollout(data)
            } else {
                data.to_vec()
            }
        };
        let good = codex_rollout(id, CODEX_USER_RECORD);
        let wrong = codex_rollout("B", CODEX_USER_RECORD);
        std::fs::write(&path, encode(&good)).unwrap();
        register_history_source(&db, "codex", id, &path);
        let read = || local_markdown_snapshot(&db, "codex", id, "/ws", None);
        assert_eq!(
            page_from_cached(&read().unwrap(), None, None).messages[0].text,
            "hello"
        );
        for bytes in [
            CODEX_USER_RECORD.to_owned(),
            format!(
                "{}\n{CODEX_USER_RECORD}",
                r#"{"type":"session_meta","payload":{}}"#
            ),
        ] {
            std::fs::write(&path, encode(bytes.as_bytes())).unwrap();
            assert_eq!(
                page_from_cached(&read().unwrap(), None, None)
                    .messages
                    .len(),
                1
            );
        }
        let conflict = [good.as_slice(), b"\n", wrong.as_slice()].concat();
        for data in [&wrong, &conflict] {
            std::fs::write(&path, encode(data)).unwrap();
            assert!(read().err().unwrap().contains("export_source_mismatch"));
        }
        let raw = base64::engine::general_purpose::STANDARD.encode(encode(&conflict));
        let decoded = remote_export_bytes("codex", id, compressed, raw).unwrap();
        assert!(
            markdown_snapshot_from_source("codex", Some(id), &HashSet::new(), &decoded)
                .err()
                .unwrap()
                .contains("export_source_mismatch")
        );
    }
}
