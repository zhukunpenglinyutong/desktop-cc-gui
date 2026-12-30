use super::*;

#[test]
fn copied_frames_are_bounded_by_the_same_caps_as_live_recording() {
    // 复制 `accepted_internal_frames` 走一条 `INSERT ... SELECT`，上限必须与
    // IPC 那条路径（每会话 5 000 / 全局 100 000）同口径：
    // `record_accepted_internal_frame_hash` **没有任何上限**（它的 `Ok(false)`
    // 只表示"这条身份已经存在"），逐条调用等于把上限换成猜谜。
    let source_id = "11111111-1111-4111-8111-111111111111";
    let target = "22222222-2222-4222-8222-222222222222";
    let body = claude_user_line(source_id, "你好", false, "2026-10-22T11:00:00.000Z") + "\n";
    let (dir, db, _source_path) = fork_source_fixture("claude", source_id, "C:/repo", &body);
    db.record_accepted_internal_frame_hash("claude", source_id, &"a".repeat(64), "C:/repo")
        .unwrap();
    db.record_accepted_internal_frame_hash("claude", source_id, &"b".repeat(64), "C:/repo")
        .unwrap();

    // 先把分支这一行的单会话配额占满（递归 CTE 一条语句写满 5 000 条）。
    {
        let conn = db.0.lock();
        conn.execute(
            "WITH RECURSIVE c(x) AS (SELECT 0 UNION ALL SELECT x+1 FROM c WHERE x < ?2 - 1)
             INSERT INTO accepted_internal_frames(engine, session_id, frame_hash, workspace_path)
             SELECT 'claude', ?1, printf('pre%06d', x), '/ws' FROM c",
            rusqlite::params![target, MAX_RECORDED_FRAMES_PER_SESSION],
        )
        .unwrap();
    }
    assert_eq!(
        frame_row_count(&db, "claude", target),
        MAX_RECORDED_FRAMES_PER_SESSION
    );
    {
        let conn = db.0.lock();
        let error = copy_accepted_frames(&conn, "claude", source_id, target, "/ws", 2)
            .expect_err("配额已满必须报错，而不是静默少复制几条");
        assert!(error.contains("上限"), "{error}");
    }

    // 空目标上复制整份集合：内容一一对应，并清掉 FTS 标记——标记只认文件
    // stat + INDEX_VERSION，不清就会让搬过来的内部帧文本永久可搜。
    let target2 = "33333333-3333-4333-8333-333333333333";
    {
        let conn = db.0.lock();
        // `fts_state` 有指向 `sessions` 的外键（`PRAGMA foreign_keys=ON`），
        // 先给分支补一行会话，标记才有地方挂。
        conn.execute(
            "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms)
             VALUES('claude', ?1, '/ws', '/ws/x.jsonl', 0, 0)",
            rusqlite::params![target2],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO fts_state(engine, session_id, file_size, file_mtime_ms, version, indexed_at)
             VALUES('claude', ?1, 1, 1, '1', 1)",
            rusqlite::params![target2],
        )
        .unwrap();
        copy_accepted_frames(&conn, "claude", source_id, target2, "/ws", 2).unwrap();
        let copied: Vec<String> = {
            let mut stmt = conn
                .prepare(
                    "SELECT frame_hash FROM accepted_internal_frames
                      WHERE engine='claude' AND session_id=?1 ORDER BY frame_hash",
                )
                .unwrap();
            let rows = stmt
                .query_map(rusqlite::params![target2], |r| r.get::<_, String>(0))
                .unwrap();
            rows.map(|r| r.unwrap()).collect()
        };
        assert_eq!(copied, vec!["a".repeat(64), "b".repeat(64)]);
        let stamped: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM fts_state WHERE engine='claude' AND session_id=?1",
                rusqlite::params![target2],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stamped, 0, "复制后必须让索引按新身份集合重新派生");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn codex_rewind_forks_only_when_the_retained_rollout_is_small() {
    use serde_json::json;

    let source_id = "01a191b1-7741-71b1-b55b-74b820b5210f";
    let message = |text: &str| json!({"type":"response_item","payload":{
        "type":"message","role":"user","content":[{"type":"input_text","text":text}]
    }});
    let event = |kind: &str| json!({"type":"event_msg","payload":{"type":kind}});
    let body: String = [
        json!({"type":"session_meta","payload":{"id":source_id,"cwd":"C:/repo"}}),
        event("task_started"), message("small first turn"), event("task_complete"),
        event("task_started"), message("large second turn"),
        json!({"type":"response_item","payload":{"type":"function_call","name":"read_file",
            "call_id":"call_1","arguments": "tool arguments".repeat(160_000)}}),
        json!({"type":"response_item","payload":{"type":"function_call_output",
            "call_id":"call_1","output": "tool output".repeat(200_000)}}),
        event("task_complete"),
        event("task_started"), message("edited third turn"), event("task_complete"),
    ].iter().map(|line| format!("{line}\n")).collect();
    let (dir, db, source_path) = fork_source_fixture("codex", source_id, "C:/repo", &body);
    db.0.lock().execute(
        "UPDATE sessions SET custom_title = 'Naming root (fork #2)' WHERE session_id = ?1",
        [source_id],
    ).unwrap();
    let anchor = |text: &str| ForkAnchor {
        user_text_sha256: text_sha256_hex(text),
        seq_hint: None,
        tail_occurrence: Some(0),
        rewind_before: None,
        source_revision: None,
    };

    let plan = fork_session_blocking(&db, "codex", source_id, Some(&anchor("small first turn")), None, true)
        .expect("large discarded turns must not block a small rewind");
    let target = crate::history::reader::session_meta_by_id(&db, "codex", &plan.target_session_id)
        .unwrap().unwrap();
    assert_eq!(target.custom_title.as_deref(), Some("Naming root (fork #3)"));
    let transcript = std::fs::read_to_string(target.file_path).unwrap();
    assert!(transcript.contains("small first turn"));
    assert!(!transcript.contains("large second turn"));
    assert!(transcript.len() < 1024);

    let before = std::fs::read_dir(&dir).unwrap().count();
    let preview_error = checked_fork_plan(&db, "codex", source_id, Some(&anchor("large second turn")), true)
        .unwrap_err();
    assert_eq!(preview_error, "rewind_native_context_too_large");
    let error = fork_session_blocking(&db, "codex", source_id, Some(&anchor("large second turn")), None, true)
        .unwrap_err();
    assert_eq!(error, "rewind_native_context_too_large");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), before);
    let sessions: i64 = db.0.lock().query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0)).unwrap();
    assert_eq!(sessions, 2);
    assert_eq!(std::fs::read_to_string(source_path).unwrap(), body);
    drop(db);
    let _ = std::fs::remove_dir_all(dir);
}

/// 在 `<root>/<rel>` 写一份 Codex rollout（目录按需建好），返回它的路径。
fn write_codex_rollout(root: &Path, rel: &str, lines: &[serde_json::Value]) -> PathBuf {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let body: String = lines.iter().map(|line| format!("{line}\n")).collect();
    std::fs::write(&path, body).unwrap();
    path
}

fn read_json_lines(path: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn codex_channel_branch_rebinds_only_routing_records_and_pins_the_gui_channel() {
    let source = "01a191b1-7741-71b1-b55b-74b820b5210f";
    let settings = |model: &str| {
        serde_json::json!({
            "type": "event_msg", "payload": { "type": "thread_settings_applied",
                "thread_id": source, "thread_settings": {
                    "model_provider_id": "custom", "model": model, "approval_policy": "never"
                }
            }
        })
    };
    let question = serde_json::json!({"type":"response_item","payload":{
        "type":"message","role":"user","content":[{"type":"input_text","text":"custom 中文😀"}]
    }});
    let records = [
        serde_json::json!({"type":"session_meta","payload":{
            "id":source,"session_id":source,"cwd":"/w","model_provider":"custom"
        }}),
        settings("first"),
        question.clone(),
        settings("second"),
    ];
    let body = records
        .iter()
        .map(|line| format!("{line}\n"))
        .collect::<String>();
    let (dir, db, path) = fork_source_fixture("codex", source, "/w", &body);
    db.remember_session_provider("codex", source, "gui-relay", 1)
        .unwrap();
    let channel = CodexForkChannel {
        provider_id: "gui-relay".into(),
        model_provider: "relay".into(),
    };
    let plan = fork_session_blocking(&db, "codex", source, None, Some(&channel), false).unwrap();
    let row = crate::history::reader::session_meta_by_id(&db, "codex", &plan.target_session_id)
        .unwrap()
        .unwrap();
    assert_eq!(row.provider.as_deref(), Some("gui-relay"));
    assert_eq!(std::fs::read_to_string(path).unwrap(), body);
    let lines = read_json_lines(Path::new(&row.file_path));
    assert_eq!(lines.len(), records.len());
    assert_eq!(lines[0]["payload"]["model_provider"], "relay");
    assert_eq!(lines[0]["payload"]["forked_from_id"], source);
    assert_eq!(lines[2], question);
    for index in [1, 3] {
        let mut expected = records[index].clone();
        expected["payload"]["thread_id"] = serde_json::json!(plan.target_session_id);
        expected["payload"]["thread_settings"]["model_provider_id"] = serde_json::json!("relay");
        assert_eq!(lines[index], expected);
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn codex_channel_rejects_stale_targets_and_partial_or_unrelated_forks() {
    let mut section = crate::config::ProviderSection::default();
    section.providers.insert(
        "gui".into(),
        serde_json::json!({
            "settingsConfig":{"config":"model_provider = \"relay\""}
        }),
    );
    let mut channel = CodexForkChannel {
        provider_id: "gui".into(),
        model_provider: "relay".into(),
    };
    let validate = |channel: &CodexForkChannel, engine: &str, at: Option<&ForkAnchor>| {
        channel.validate(engine, at, &section)
    };
    validate(&channel, "codex", None).unwrap();
    assert!(validate(&channel, "claude", None).is_err());
    let anchor = ForkAnchor {
        user_text_sha256: "0".repeat(64),
        seq_hint: None,
        tail_occurrence: None,
        rewind_before: None,
        source_revision: None,
    };
    assert!(validate(&channel, "codex", Some(&anchor)).is_err());
    channel.model_provider = "old".into();
    assert!(validate(&channel, "codex", None).is_err());
    channel.provider_id = "removed".into();
    assert!(validate(&channel, "codex", None).is_err());
    channel.provider_id = crate::config::LOCAL_PROVIDER_ID.into();
    validate(&channel, "codex", None).unwrap();
    channel.model_provider = "invalid\n".into();
    assert!(validate(&channel, "codex", None).is_err());
}

#[test]
fn stale_codex_channel_and_bad_identity_never_leave_a_branch() {
    let source = "01a191b1-7741-71b1-b55b-74b820b5210f";
    let meta = serde_json::json!({"type":"session_meta","payload":{"id":source,"model_provider":"custom"}});
    let (dir, db, path) = fork_source_fixture("codex", source, "/w", &format!("{meta}\n"));
    let channel = CodexForkChannel {
        provider_id: "gui-relay".into(),
        model_provider: "relay".into(),
    };
    db.remember_session_provider("codex", source, "gui-relay", 1)
        .unwrap();
    let plan = resolve_fork_plan(&db, "codex", source, None).unwrap();
    let target = &plan.target_session_id;
    let written = channel.copy_history(&db, &plan).unwrap();
    db.remember_session_provider("codex", source, "different", 2)
        .unwrap();
    let error = register_fork_or_rollback(
        &db,
        "codex",
        source,
        target,
        &written,
        "branch",
        Some("gui-relay"),
        &mut Vec::new(),
    )
    .unwrap_err();
    assert_eq!(error, codex_channel::CHANNEL_CHANGED);
    assert!(!written.exists());
    assert_eq!(session_row_count(&db, "codex", target), 0);
    assert_eq!(
        channel.copy_history(&db, &plan).unwrap_err(),
        codex_channel::CHANNEL_CHANGED
    );
    db.remember_session_provider("codex", source, "gui-relay", 3)
        .unwrap();
    std::fs::write(
        path,
        r#"{"type":"session_meta","payload":{"id":"someone-else"}}"#,
    )
    .unwrap();
    assert_eq!(
        channel.copy_history(&db, &plan).unwrap_err(),
        "CCGUI_CODEX_FORK_SOURCE_CHANGED"
    );
    assert!(!std::fs::read_dir(&dir).unwrap().any(|item| item
        .unwrap()
        .file_name()
        .to_string_lossy()
        .contains(target)));
    let _ = std::fs::remove_dir_all(dir);
}

/// 分支第一条 `session_meta` 与 Codex 原生分叉同形（0.164 `codex exec fork` 实测）：
/// `id` / `session_id` 换新、`forked_from_id` 指向源；`cwd` 不动。没有
/// `forked_from_id` 时，用量统计按"新血缘"把复制过来的旧用量再算一遍。回放进来的
/// 父会话 `session_meta`（较早版本原生分叉的产物）描述的是父会话，原样保留。
#[test]
fn codex_branch_identity_matches_the_native_fork_shape() {
    let root = std::env::temp_dir().join(format!("ccgui-codex-id-{}", uuid::Uuid::new_v4()));
    let src_id = "01a191b1-7741-71b1-b55b-74b820b5210f";
    let meta = serde_json::json!({"type": "session_meta", "payload": {
        "id": src_id, "session_id": src_id, "cwd": "/w", "history_mode": "paginated"}});
    let replayed =
        serde_json::json!({"type": "session_meta", "payload": {"id": "parent", "cwd": "/w"}});
    let user = serde_json::json!({"type": "response_item", "payload": {"type": "message", "role": "user",
        "content": [{"type": "input_text", "text": "Q1"}]}});
    let source = write_codex_rollout(
        &root,
        &format!("home/sessions/2025/01/02/rollout-2025-01-02T03-04-05-{src_id}.jsonl"),
        &[meta, replayed.clone(), user.clone()],
    );

    let target = "8a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";
    let written = codex_copy_prefix(&source, target, usize::MAX).unwrap();
    let lines = read_json_lines(&written);
    let head = &lines[0]["payload"];
    assert_eq!(head["id"], target);
    assert_eq!(
        head["session_id"], target,
        "session_id 留着源 id，Codex 会把分支当成源会话"
    );
    assert_eq!(
        head["forked_from_id"], src_id,
        "血缘缺失时用量统计会重复计数"
    );
    assert_eq!(head["cwd"], "/w");
    assert_eq!(head["history_mode"], "paginated", "其余字段原样保留");
    assert_eq!(lines[1], replayed, "只改第一条 session_meta");
    assert_eq!(lines[2], user);
    let _ = std::fs::remove_dir_all(&root);
}

/// 源会话本身是原生分叉时，它的 `forked_from_id` 与 `history_base` 一起指向祖先
/// （0.164 的原生分叉不复制历史，靠 `history_base` 引用）。分支必须保留这条血缘：
/// 覆盖 `forked_from_id` 会让它与 `history_base` 互相矛盾。没有 `session_id` 的
/// 旧格式也不能凭空补一个出来。
#[test]
fn codex_branch_keeps_an_existing_lineage() {
    let root = std::env::temp_dir().join(format!("ccgui-codex-lineage-{}", uuid::Uuid::new_v4()));
    let src_id = "01a19503-a5fe-7ca0-86cc-ce6a35a6b6a9";
    let base = serde_json::json!({"thread_id": "grand", "end_ordinal_exclusive": 36});
    let meta = serde_json::json!({"type": "session_meta", "payload": {
        "id": src_id, "forked_from_id": "grand", "history_base": base.clone(), "cwd": "/w"}});
    let source = write_codex_rollout(
        &root,
        &format!("home/sessions/rollout-{src_id}.jsonl"),
        &[meta],
    );

    let target = "9b2c3d4e-5f60-4b7c-8d9e-0f1a2b3c4d5e";
    let written = codex_copy_prefix(&source, target, usize::MAX).unwrap();
    let head = &read_json_lines(&written)[0]["payload"];
    assert_eq!(head["id"], target);
    assert_eq!(head["forked_from_id"], "grand");
    assert_eq!(head["history_base"], base);
    assert!(
        head.get("session_id").is_none(),
        "旧格式没有 session_id，不能凭空补"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// 源会话第一行里的 `forked_from_id` 是 `null` 或空串时视为没有血缘，补成源 id：
/// 留着它，用量统计就会把分支当成一条新血缘，复制过来的旧用量再算一遍。
#[test]
fn codex_branch_fills_a_null_or_empty_lineage() {
    for empty in [
        serde_json::Value::Null,
        serde_json::json!(""),
        serde_json::json!("  "),
    ] {
        let root = std::env::temp_dir().join(format!("ccgui-codex-null-{}", uuid::Uuid::new_v4()));
        let src_id = "01a191b1-7741-71b1-b55b-74b820b5210f";
        let meta = serde_json::json!({"type": "session_meta", "payload": {
            "id": src_id, "forked_from_id": empty.clone(), "cwd": "/w"}});
        let source = write_codex_rollout(
            &root,
            &format!("home/sessions/rollout-{src_id}.jsonl"),
            &[meta],
        );
        let written =
            codex_copy_prefix(&source, "8a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d", usize::MAX).unwrap();
        assert_eq!(
            read_json_lines(&written)[0]["payload"]["forked_from_id"],
            src_id,
            "forked_from_id = {empty}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// 源会话已归档（`archived_sessions/`）时，分支必须落回同一个 Codex home 的
/// `sessions/<今天>/`：放在归档目录里，Codex 续接时直接拒绝
/// （"session … is archived"，0.164 实测）。
#[test]
fn codex_branch_of_an_archived_session_lands_in_active_sessions() {
    let root = std::env::temp_dir().join(format!("ccgui-codex-arch-{}", uuid::Uuid::new_v4()));
    let src_id = "01a191b1-7741-71b1-b55b-74b820b5210f";
    let meta = serde_json::json!({"type": "session_meta", "payload": {"id": src_id, "cwd": "/w"}});
    let source = write_codex_rollout(
        &root,
        &format!("home/archived_sessions/rollout-2025-01-02T03-04-05-{src_id}.jsonl"),
        &[meta],
    );

    let before = chrono::Local::now();
    let written =
        codex_copy_prefix(&source, "8a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d", usize::MAX).unwrap();
    let after = chrono::Local::now();
    let day_dir = |now: chrono::DateTime<chrono::Local>| {
        root.join("home/sessions")
            .join(now.format("%Y/%m/%d").to_string())
    };
    let parent = written.parent().unwrap();
    assert!(
        parent == day_dir(before) || parent == day_dir(after),
        "分支应落在 sessions/<今天>/，实际 {}",
        written.display()
    );
    assert!(source.is_file(), "源文件不动");
    let _ = std::fs::remove_dir_all(&root);
}

/// 文件名按**本地时间**（Codex 自己的规则），日期目录同；找不到 `sessions` /
/// `archived_sessions` 祖先时退回源文件所在目录。
///
/// 用一个非零时区钉住"按给定时区格式化"：UTC 2026-10-30 23:05:07 在 UTC+10 是
/// 10-31 09:05:07。若实现先折成 UTC，日期目录与文件名都会落在 10-30，这里会红；
/// 只用 `Local` 测的话，在时区为 UTC 的机器上看不出差别。
#[test]
fn codex_branch_path_uses_local_time_and_falls_back_to_the_source_dir() {
    use chrono::TimeZone;
    let now = chrono::FixedOffset::east_opt(10 * 3600)
        .unwrap()
        .from_utc_datetime(
            &chrono::NaiveDate::from_ymd_opt(2026, 10, 30)
                .unwrap()
                .and_hms_opt(23, 5, 7)
                .unwrap(),
        );
    let id = "8a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";

    let nested = Path::new("/x/.codex/sessions/2025/01/02/rollout-a.jsonl");
    assert_eq!(
        codex_branch_path(nested, id, now).unwrap(),
        Path::new("/x/.codex/sessions/2026/10/31")
            .join(format!("rollout-2026-10-31T09-05-07-{id}.jsonl"))
    );
    let loose = Path::new("/tmp/elsewhere/rollout-a.jsonl");
    assert_eq!(
        codex_branch_path(loose, id, now).unwrap(),
        Path::new("/tmp/elsewhere").join(format!("rollout-2026-10-31T09-05-07-{id}.jsonl"))
    );
}

/// 同一来源并发分叉：编号是「读标题快照 → 写文件 → 登记」三步，不串行就会读到
/// 同一份快照、拿到同一个 `#N`。桌面端与局域网网页端驱动的是同一个进程，所以
/// 由 `fork_session_blocking` 在进程内逐个执行。
#[test]
fn concurrent_forks_of_one_source_get_distinct_numbers() {
    let dir = std::env::temp_dir().join(format!("ccgui-fork-race-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = std::sync::Arc::new(crate::db::Db::open_at(&dir.join("app.db")).unwrap());
    let src_id = "11111111-1111-4111-8111-111111111111";
    let src_path = dir.join(format!("{src_id}.jsonl"));
    let body = [
        claude_user_line(src_id, "并发分叉", false, "2026-10-22T11:00:00.000Z"),
        claude_assistant_line(src_id, "好的", "2026-10-22T11:00:05.000Z"),
    ]
    .join("\n");
    std::fs::write(&src_path, body + "\n").unwrap();
    db.0.lock()
        .execute(
            "INSERT INTO sessions(engine, session_id, workspace_path, file_path,
                 file_size, file_mtime_ms, title, preview, message_count)
             VALUES('claude', ?1, ?2, ?3, 0, 0, '并发分叉', '', 2)",
            rusqlite::params![src_id, dir.to_string_lossy(), src_path.to_string_lossy()],
        )
        .unwrap();

    const FORKS: usize = 6;
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(FORKS));
    let handles: Vec<_> = (0..FORKS)
        .map(|_| {
            let (db, barrier) = (db.clone(), barrier.clone());
            std::thread::spawn(move || {
                barrier.wait();
                fork_session_blocking(&db, "claude", src_id, None, None, false)
                    .unwrap()
                    .target_session_id
            })
        })
        .collect();
    let targets: Vec<String> = handles.into_iter().map(|h| h.join().unwrap()).collect();

    let mut titles: Vec<String> = targets
        .iter()
        .map(|target| {
            db.0.lock()
                .query_row(
                    "SELECT custom_title FROM sessions WHERE engine='claude' AND session_id=?1",
                    [target],
                    |r| r.get(0),
                )
                .unwrap()
        })
        .collect();
    titles.sort();
    let expected: Vec<String> = (1..=FORKS)
        .map(|n| format!("并发分叉 (fork #{n})"))
        .collect();
    assert_eq!(titles, expected, "并发分叉不能撞号");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rewind_repeated_prompts_require_independent_identity_after_an_append() {
    use std::io::Write;

    let id = "11111111-1111-4111-8111-111111111111";
    let first = "2026-12-19T00:01:00.000Z";
    let second = "2026-12-19T00:02:00.000Z";
    let body = [
        claude_user_line(id, "keep this", false, "2026-12-19T00:00:00.000Z"),
        claude_assistant_line(id, "kept answer", "2026-12-19T00:00:05.000Z"),
        claude_user_line(id, "continue", false, first),
        claude_assistant_line(id, "discard this", "2026-12-19T00:01:05.000Z"),
        claude_user_line(id, "continue", false, second),
    ]
    .join("\n");
    let (dir, db, path) = fork_source_fixture("claude", id, "C:/repo", &(body + "\n"));
    let mut anchor = ForkAnchor {
        user_text_sha256: text_sha256_hex("keep this"),
        seq_hint: Some(1),
        tail_occurrence: Some(0),
        source_revision: None,
        rewind_before: Some(anchor::RewindTarget {
            transcript_seq: None,
            user_text_sha256: text_sha256_hex("continue"),
            transcript_timestamp: None,
            tail_occurrence: Some(1),
        }),
    };
    // The selected first 'continue' used to be one from the tail. The same
    // offset now points to the second prompt, across a different boundary.
    writeln!(
        std::fs::OpenOptions::new().append(true).open(&path).unwrap(),
        "{}",
        claude_user_line(id, "continue", false, "2026-12-19T00:03:00.000Z")
    )
    .unwrap();
    assert_eq!(
        preview_rewind_revision(&db, "claude", id, &anchor).unwrap_err(),
        "rewind_source_changed: selected message is ambiguous; refresh history"
    );
    anchor.rewind_before.as_mut().unwrap().transcript_timestamp = Some(second.into());
    assert_eq!(
        preview_rewind_revision(&db, "claude", id, &anchor).unwrap_err(),
        "rewind_source_changed: selected message boundary changed; refresh history"
    );
    anchor.rewind_before.as_mut().unwrap().transcript_timestamp = Some(first.into());
    anchor.source_revision = Some(preview_rewind_revision(&db, "claude", id, &anchor).unwrap());
    let plan = fork_session_blocking(&db, "claude", id, Some(&anchor), None, true).unwrap();
    let branch = crate::history::reader::session_meta_by_id(&db, "claude", &plan.target_session_id)
        .unwrap()
        .unwrap();
    let transcript = std::fs::read_to_string(branch.file_path).unwrap();
    assert!(transcript.contains("kept answer"));
    assert!(!transcript.contains("continue"));
    assert!(!transcript.contains("discard this"));
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rewind_confirmation_rejects_a_duplicate_appended_after_preview() {
    use serde_json::json;
    let id = "01a191b1-7741-71b1-b55b-74b820b5210f";
    let msg = |text: &str| json!({"type":"response_item","payload":{
        "type":"message","role":"user","content":[{"type":"input_text","text":text}]}});
    let end = json!({"type":"event_msg","payload":{"type":"task_complete"}});
    let body = format!("{}\n{}\n{end}\n{}\n{end}\n",
        json!({"type":"session_meta","payload":{"id":id,"cwd":"C:/repo"}}), msg("continue"), msg("edit me"));
    let (dir, db, path) = fork_source_fixture("codex", id, "C:/repo", &body);
    let mut anchor = ForkAnchor { user_text_sha256: text_sha256_hex("continue"), seq_hint: None,
        tail_occurrence: Some(0), rewind_before: None, source_revision: None };
    anchor.source_revision = Some(preview_rewind_revision(&db, "codex", id, &anchor).unwrap());
    use std::io::Write;
    writeln!(std::fs::OpenOptions::new().append(true).open(path).unwrap(), "{}\n{end}", msg("continue")).unwrap();
    let error = fork_session_blocking(&db, "codex", id, Some(&anchor), None, true).unwrap_err();
    assert_eq!(error, "rewind_source_changed: preview again");
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rewind_preview_rejects_a_stale_predecessor_before_any_branch_is_written() {
    use serde_json::json;
    let id = "01a191b1-7741-71b1-b55b-74b820b5210f";
    let msg = |text: &str| json!({"type":"response_item","payload":{
        "type":"message","role":"user","content":[{"type":"input_text","text":text}]}});
    let end = json!({"type":"event_msg","payload":{"type":"task_complete"}});
    let body = format!("{}\n{}\n{end}\n{}\n{end}\n{}\n{end}\n",
        json!({"type":"session_meta","payload":{"id":id,"cwd":"C:/repo"}}),
        msg("continue"), msg("edit me"), msg("continue"));
    let (dir, db, _) = fork_source_fixture("codex", id, "C:/repo", &body);
    let anchor = ForkAnchor {
        user_text_sha256: text_sha256_hex("continue"), seq_hint: None, tail_occurrence: Some(0),
        source_revision: None, rewind_before: Some(anchor::RewindTarget {
            transcript_seq: None,
            user_text_sha256: text_sha256_hex("edit me"), transcript_timestamp: None,
            tail_occurrence: Some(0),
        }),
    };
    assert!(preview_rewind_revision(&db, "codex", id, &anchor).unwrap_err().contains("rewind_source_changed"));
    assert!(fork_session_blocking(&db, "codex", id, Some(&anchor), None, true).unwrap_err().contains("rewind_source_changed"));
    let count: i64 = db.0.lock().query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0)).unwrap();
    assert_eq!(count, 1);
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rewind_same_native_turn_followup_requires_summary_instead_of_retaining_the_edit() {
    use serde_json::json;
    let id = "01a191b1-7741-71b1-b55b-74b820b5210f";
    let msg = |text: &str| json!({"type":"response_item","payload":{
        "type":"message","role":"user","content":[{"type":"input_text","text":text}]}});
    for separate_turns in [false, true] {
        let mut rows = vec![
            json!({"type":"session_meta","payload":{"id":id,"cwd":"C:/repo"}}),
            json!({"type":"event_msg","payload":{"type":"task_started"}}), msg("original question"),
        ];
        let end = json!({"type":"event_msg","payload":{"type":"task_complete"}});
        if separate_turns { rows.push(end.clone()); }
        rows.push(msg("followup to edit"));
        rows.push(end);
        let body: String = rows.iter().map(|row| format!("{row}\n")).collect();
        let (dir, db, _) = fork_source_fixture("codex", id, "C:/repo", &body);
        let mut anchor = ForkAnchor {
            user_text_sha256: text_sha256_hex("original question"), seq_hint: None, tail_occurrence: Some(0),
            source_revision: None, rewind_before: Some(anchor::RewindTarget {
                transcript_seq: None,
                user_text_sha256: text_sha256_hex("followup to edit"), transcript_timestamp: None,
                tail_occurrence: Some(0),
            }),
        };
        if separate_turns {
            anchor.source_revision = Some(preview_rewind_revision(&db, "codex", id, &anchor).unwrap());
            let plan = fork_session_blocking(&db, "codex", id, Some(&anchor), None, true).unwrap();
            let source = crate::history::reader::session_meta_by_id(&db, "codex", &plan.target_session_id).unwrap().unwrap();
            let transcript = std::fs::read_to_string(source.file_path).unwrap();
            assert!(transcript.contains("original question"));
            assert!(!transcript.contains("followup to edit"));
        } else {
            assert_eq!(preview_rewind_revision(&db, "codex", id, &anchor).unwrap_err(), "rewind_native_unavailable");
            assert_eq!(fork_session_blocking(&db, "codex", id, Some(&anchor), None, true).unwrap_err(), "rewind_native_unavailable");
        }
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
