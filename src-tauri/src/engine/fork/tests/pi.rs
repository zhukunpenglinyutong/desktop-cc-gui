use super::*;

fn pi_header(session_id: &str, cwd: &str, ts: &str) -> String {
    serde_json::json!({
        "type": "session",
        "version": 3,
        "id": session_id,
        "timestamp": ts,
        "cwd": cwd
    })
    .to_string()
}

fn pi_user_line(id: &str, parent_id: Option<&str>, text: &str, ts: &str) -> String {
    serde_json::json!({
        "type": "message",
        "id": id,
        "parentId": parent_id,
        "timestamp": ts,
        "message": {
            "role": "user",
            "content": [{ "type": "text", "text": text }],
            "timestamp": 1765000000000_i64
        }
    })
    .to_string()
}

fn pi_image_only_user_line(id: &str, parent_id: Option<&str>, ts: &str) -> String {
    serde_json::json!({
        "type": "message",
        "id": id,
        "parentId": parent_id,
        "timestamp": ts,
        "message": {
            "role": "user",
            "content": [{ "type": "image", "mimeType": "image/png", "data": "aGk=" }],
            "timestamp": 1765000000500_i64
        }
    })
    .to_string()
}

fn pi_assistant_line(
    id: &str,
    parent_id: &str,
    text: &str,
    ts: &str,
    usage_ts_ms: i64,
) -> String {
    serde_json::json!({
        "type": "message",
        "id": id,
        "parentId": parent_id,
        "timestamp": ts,
        "message": {
            "role": "assistant",
            "model": "claude-sonnet-4-5",
            "content": [{ "type": "text", "text": text }],
            "stopReason": "stop",
            "usage": {
                "input": 100,
                "output": 40,
                "cacheRead": 10,
                "cacheWrite": 0,
                "totalTokens": 150
            },
            "timestamp": usage_ts_ms
        }
    })
    .to_string()
}

fn pi_tool_call_line(
    id: &str,
    parent_id: &str,
    call_id: &str,
    text: Option<&str>,
    stop_reason: &str,
    ts: &str,
) -> String {
    let mut parts = Vec::new();
    if let Some(t) = text {
        parts.push(serde_json::json!({ "type": "text", "text": t }));
    }
    parts.push(serde_json::json!({
        "type": "toolCall",
        "id": call_id,
        "name": "read",
        "arguments": { "path": "README.md" }
    }));
    serde_json::json!({
        "type": "message",
        "id": id,
        "parentId": parent_id,
        "timestamp": ts,
        "message": {
            "role": "assistant",
            "content": parts,
            "stopReason": stop_reason
        }
    })
    .to_string()
}

fn pi_tool_result_line(id: &str, parent_id: &str, call_id: &str, text: &str, ts: &str) -> String {
    serde_json::json!({
        "type": "message",
        "id": id,
        "parentId": parent_id,
        "timestamp": ts,
        "message": {
            "role": "toolResult",
            "toolCallId": call_id,
            "toolName": "read",
            "content": [{ "type": "text", "text": text }],
            "isError": false
        }
    })
    .to_string()
}

fn read_json_lines(path: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn register_pi_source(
    db: &crate::db::Db,
    session_id: &str,
    workspace_path: &str,
    path: &Path,
    title: &str,
    message_count: i64,
) {
    db.0.lock()
        .execute(
            "INSERT INTO sessions(engine, session_id, workspace_path, file_path,
                 file_size, file_mtime_ms, title, preview, message_count)
             VALUES('pi', ?1, ?2, ?3, 0, 0, ?4, '', ?5)",
            rusqlite::params![
                session_id,
                workspace_path,
                path.to_string_lossy().into_owned(),
                title,
                message_count
            ],
        )
        .unwrap();
}

#[test]
fn fork_support_table_registers_pi_and_all_expected_engines() {
    for engine in ["claude", "codex", "dsh", "pi"] {
        assert!(
            fork_support(engine).is_some(),
            "fork_support must actually register {engine}"
        );
    }
    let mut engines: Vec<&str> = FORK_SUPPORT.iter().map(|s| s.engine).collect();
    engines.sort_unstable();
    assert_eq!(engines, ["claude", "codex", "dsh", "pi"]);
}

#[test]
fn pi_source_id_validation_matches_pi_cli_rules() {
    // 两版 Pi 的 `--session-id` 均接受 `custom.jsonl` / `custom.JSONL`，
    // 源 ID 语法校验与 `--session` 的路径解析分开。
    for valid in [
        "01a262dc-8837-77b0-87d1-a8737ce2d44e",
        "3f7a1c2e-9b44-4d18-8a55-6c0d2e7b91af",
        "my_session-1.2",
        "custom.jsonl",
        "custom.JSONL",
        "a",
        "9",
    ] {
        assert!(pi_source_id_ok(valid), "expected valid Pi id: {valid}");
    }
    for invalid in [
        "",
        "-leading-dash",
        "trailing-dash-",
        ".leading-dot",
        "trailing-dot.",
        "_leading_underscore",
        "has/slash",
        "has\\backslash",
        "has space",
        "中文会话",
    ] {
        assert!(!pi_source_id_ok(invalid), "expected invalid Pi id: {invalid}");
    }
}

#[test]
fn pi_fork_cut_keeps_exactly_the_anchored_turn() {
    let dir = std::env::temp_dir().join(format!("ccgui-pi-cut-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let src_id = "01a262dc-8837-77b0-87d1-a8737ce2d44e";
    let path = dir.join(format!("2026-12-11T02-09-00-000Z_{src_id}.jsonl"));

    let system = serde_json::json!({
        "type": "message",
        "id": "sys1",
        "parentId": null,
        "timestamp": "2026-12-11T02:09:00.000Z",
        "message": { "role": "system", "content": "", "sections": { "preamble": "You are Pi." } }
    })
    .to_string();
    let compaction = serde_json::json!({
        "type": "compaction",
        "id": "c1",
        "parentId": "a1b",
        "timestamp": "2026-12-11T02:09:05.000Z",
        "summary": "Compacted turn 1",
        "firstKeptEntryId": "u1",
        "tokensBefore": 1200
    })
    .to_string();
    let model_change = serde_json::json!({
        "type": "model_change",
        "id": "mc1",
        "parentId": "a2",
        "timestamp": "2026-12-11T02:09:11.000Z",
        "provider": "anthropic",
        "modelId": "claude-sonnet-4-5"
    })
    .to_string();

    let lines = vec![
        // 0 header
        pi_header(src_id, "/ws", "2026-12-11T02:09:00.000Z"),
        // 1 system
        system,
        // 2..5 turn 0: user + toolCall + toolResult + assistant
        pi_user_line("u1", Some("sys1"), "检查 README", "2026-12-11T02:09:01.000Z"),
        pi_tool_call_line("a1a", "u1", "tc1", None, "toolUse", "2026-12-11T02:09:02.000Z"),
        pi_tool_result_line("tr1", "a1a", "tc1", "readme body", "2026-12-11T02:09:03.000Z"),
        pi_assistant_line("a1b", "tr1", "已检查 README", "2026-12-11T02:09:04.000Z", 1765000004000),
        // 6 compaction after a1b
        compaction,
        // 7..8 turn 1: image-only user turn
        pi_image_only_user_line("u2", Some("c1"), "2026-12-11T02:09:07.000Z"),
        pi_assistant_line("a2", "u2", "收到图片", "2026-12-11T02:09:08.000Z", 1765000008000),
        // 9 model_change
        model_change,
        // 10..11 turn 2: final turn
        pi_user_line("u3", Some("mc1"), "继续重构", "2026-12-11T02:09:12.000Z"),
        pi_assistant_line("a3", "u3", "开始重构", "2026-12-11T02:09:13.000Z", 1765000013000),
    ];
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();

    let frames = std::collections::HashSet::new();
    let parsed = crate::history::parse_session_file("pi", &path, &frames).unwrap();

    // 锚定第 0 轮回答 a1b：精确止于 a1b（保留工具调用与工具结果）。
    let anchor0 = ForkAnchor {
        user_text_sha256: text_sha256_hex("检查 README"),
        user_entry_id: Some("u1".into()),
        assistant_entry_id: Some("a1b".into()),
        assistant_text_sha256: Some(text_sha256_hex("已检查 README")),
        ..Default::default()
    };
    let cut0 = fork_keep_count_pi(&path, &anchor0, &parsed.messages, &frames).unwrap();
    assert_eq!(cut0, 6);
    let target0 = new_bare_uuid();
    let branch0 = pi_copy_prefix(&path, &target0, cut0).unwrap();
    let branch0_msgs = crate::history::parse_session_file("pi", &branch0, &frames)
        .unwrap()
        .messages;
    assert_eq!(
        branch0_msgs
            .iter()
            .map(|m| (m.role.as_str(), m.text.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("user", "检查 README"),
            ("tool", "read"),
            ("assistant", "已检查 README"),
        ]
    );
    assert!(
        branch0_msgs[1].result.is_some(),
        "toolResult must remain paired with its toolCall in the forked branch"
    );

    // 锚定最后一轮回答 a3：返回哨兵 `usize::MAX`。
    let anchor2 = ForkAnchor {
        user_text_sha256: text_sha256_hex("继续重构"),
        assistant_entry_id: Some("a3".into()),
        ..Default::default()
    };
    assert_eq!(
        fork_keep_count_pi(&path, &anchor2, &parsed.messages, &frames),
        Some(usize::MAX)
    );

    // 找不到的锚点返回 None，绝不退化成 tip。
    let missing = ForkAnchor {
        user_text_sha256: text_sha256_hex("不存在的消息"),
        ..Default::default()
    };
    assert_eq!(
        fork_keep_count_pi(&path, &missing, &parsed.messages, &frames),
        None
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pi_branch_path_uses_utc_timestamp_in_source_dir() {
    use chrono::TimeZone;
    // UTC+8 2026-12-31 01:02:03.456 -> UTC 2026-12-30 17:02:03.456
    let now = chrono::FixedOffset::east_opt(8 * 3600)
        .unwrap()
        .with_ymd_and_hms(2026, 12, 31, 1, 2, 3)
        .single()
        .unwrap()
        + chrono::Duration::milliseconds(456);
    let source = Path::new("/home/u/.pi/agent/sessions/--repo--/2026-12-01T00-00-00-000Z_src.jsonl");
    let target = "8a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";
    assert_eq!(
        pi_branch_path(source, target, now).unwrap(),
        Path::new("/home/u/.pi/agent/sessions/--repo--")
            .join(format!("2026-12-30T17-02-03-456Z_{target}.jsonl"))
    );
}

#[test]
fn pi_fork_strips_leading_title_line_so_session_is_first_record_and_rejects_invalid_head() {
    let dir = std::env::temp_dir().join(format!("ccgui-pi-head-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = crate::db::Db::open_at(&dir.join("app.db")).unwrap();

    // 兼容性问题：源会话在 `session` 前面有旧式 `title` 行时，
    // 分支必须以 `type == "session"` 为第 0 行，并通过末尾 `session_info` 保留标题，
    // 否则 Pi 1.8.0 / 1.12.0 按 ID 找不到、按路径打开也会报无效会话。
    let src_id = "custom.JSONL";
    let source = dir.join(format!("2026-12-11T02-09-00-000Z_{src_id}.jsonl"));
    let title_line = serde_json::json!({ "type": "title", "title": "原标题" }).to_string();
    let header_line = serde_json::json!({
        "type": "session",
        "version": 3,
        "id": src_id,
        "timestamp": "2026-12-11T02:09:00.000Z",
        "cwd": "/repo/project",
        "extraField": "keep-me"
    })
    .to_string();
    let body = [
        title_line,
        header_line,
        pi_user_line("u1", None, "hello", "2026-12-11T02:09:01.000Z"),
        pi_assistant_line("a1", "u1", "hi", "2026-12-11T02:09:02.000Z", 1765000002000),
    ]
    .join("\n")
        + "\n";
    std::fs::write(&source, &body).unwrap();
    register_pi_source(&db, src_id, "/repo/project", &source, "原标题", 2);

    let plan = fork_session_blocking(&db, "pi", src_id, None, None).unwrap();
    assert!(is_uuid(&plan.target_session_id));
    let meta = crate::history::reader::session_meta_by_id(&db, "pi", &plan.target_session_id)
        .unwrap()
        .unwrap();
    let lines = read_json_lines(Path::new(&meta.file_path));
    assert_eq!(lines[0]["type"], "session", "session 必须是首条有效记录");
    assert_eq!(lines[0]["id"], plan.target_session_id);
    assert_eq!(lines[0]["cwd"], "/repo/project");
    assert_eq!(lines[0]["extraField"], "keep-me");
    assert_eq!(lines[0]["parentSession"], source.to_string_lossy().as_ref());
    assert!(
        !lines.iter().any(|l| l["type"] == "title"),
        "分支文件不得保留前置 title 行"
    );
    let last = lines.last().unwrap();
    assert_eq!(last["type"], "session_info");
    assert_eq!(last["parentId"], "a1");
    assert_eq!(last["name"], "原标题 (fork #1)");

    // 首条记录既不是 `session` 也不是可转换的 `title` → 登记前报错且不留孤儿文件。
    let broken_id = "broken-head";
    let broken = dir.join("broken.jsonl");
    std::fs::write(
        &broken,
        format!("{}\n", pi_user_line("u1", None, "hello", "2026-12-11T02:09:01.000Z")),
    )
    .unwrap();
    register_pi_source(&db, broken_id, "/repo/project", &broken, "broken", 1);
    let err = fork_session_blocking(&db, "pi", broken_id, None, None).unwrap_err();
    assert!(err.contains("会话头"), "{err}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pi_fork_at_assistant_reply_keeps_selected_reply_despite_sibling_branch_summary() {
    // 评审问题 #1 精确复现：
    // 第 2 问 u2 -> 工具调用 a2_tool -> 工具结果 tr2 -> 第 2 答 a2_reply；
    // 再用 `/tree` 回到 tr2 追加与 a2_reply 并列的 branch_summary(parentId="tr2")。
    // 从第 2 答分叉，必须保留 u2 / a2_tool / tr2 / a2_reply，绝不能丢掉第 2 答。
    let dir = std::env::temp_dir().join(format!("ccgui-pi-p1-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = crate::db::Db::open_at(&dir.join("app.db")).unwrap();
    let src_id = "01a262dc-8837-77b0-87d1-a8737ce2d44e";
    let path = dir.join(format!("2026-12-11T02-09-00-000Z_{src_id}.jsonl"));

    let sibling_summary = serde_json::json!({
        "type": "branch_summary",
        "id": "bs_sib",
        "parentId": "tr2",
        "fromId": "a2_reply",
        "timestamp": "2026-12-11T02:09:06.000Z",
        "summary": "Switched away after tool result"
    })
    .to_string();
    let body = [
        pi_header(src_id, "/ws", "2026-12-11T02:09:00.000Z"),
        pi_user_line("u1", None, "第一问", "2026-12-11T02:09:01.000Z"),
        pi_assistant_line("a1", "u1", "第一答", "2026-12-11T02:09:02.000Z", 1765000002000),
        pi_user_line("u2", Some("a1"), "第二问", "2026-12-11T02:09:03.000Z"),
        pi_tool_call_line("a2_tool", "u2", "tc2", None, "toolUse", "2026-12-11T02:09:04.000Z"),
        pi_tool_result_line("tr2", "a2_tool", "tc2", "tool output", "2026-12-11T02:09:04.500Z"),
        pi_assistant_line("a2_reply", "tr2", "第二答", "2026-12-11T02:09:05.000Z", 1765000005000),
        sibling_summary,
    ]
    .join("\n")
        + "\n";
    std::fs::write(&path, &body).unwrap();
    register_pi_source(&db, src_id, "/ws", &path, "第一问", 5);

    // 方式 A：带被点击的助手记录 ID（常规历史页路径）
    let by_id = ForkAnchor {
        user_text_sha256: text_sha256_hex("第二问"),
        user_entry_id: Some("u2".into()),
        assistant_entry_id: Some("a2_reply".into()),
        assistant_text_sha256: Some(text_sha256_hex("第二答")),
        ..Default::default()
    };
    // 方式 B：不带记录 ID，仅靠用户文本 + 助手文本摘要（流式刚结束未重载兜底）
    let by_text = ForkAnchor {
        user_text_sha256: text_sha256_hex("第二问"),
        assistant_text_sha256: Some(text_sha256_hex("第二答")),
        ..Default::default()
    };

    for anchor in [by_id, by_text] {
        let plan = fork_session_blocking(&db, "pi", src_id, Some(&anchor), None).unwrap();
        let meta = crate::history::reader::session_meta_by_id(&db, "pi", &plan.target_session_id)
            .unwrap()
            .unwrap();
        let out_lines = read_json_lines(Path::new(&meta.file_path));
        let non_meta_ids: Vec<&str> = out_lines
            .iter()
            .skip(1)
            .filter(|v| v["type"] != "session_info")
            .map(|v| v["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            non_meta_ids,
            ["u1", "a1", "u2", "a2_tool", "tr2", "a2_reply"],
            "必须保留所选回答 a2_reply，绝不能被并列 branch_summary 顶替"
        );
        let parsed = crate::history::parse_session_file(
            "pi",
            Path::new(&meta.file_path),
            &Default::default(),
        )
        .unwrap();
        assert_eq!(
            parsed.messages.last().map(|m| m.text.as_str()),
            Some("第二答")
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pi_fork_repeated_prompts_handle_unflushed_tail_and_trailing_whitespace() {
    // 评审问题 #2 两个复现用例：
    // (1) 连发三次「继续」，磁盘只有前两条，前端已显示第三条（sameTextCount=3, tailOccurrence=1）点第二答：
    //     - 有 assistant_entry_id 时直接精准命中第二答；
    //     - 无 assistant_entry_id 时拒绝盲猜，明确报错提示刷新重试，绝不退回第一轮。
    // (2) 第二次输入末尾带空格和换行 `"继续 \n"`：前后端按 trim 统一归一化，
    //     点第一答不带入第二答，点第二答不报找不到。
    let dir = std::env::temp_dir().join(format!("ccgui-pi-p2-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = crate::db::Db::open_at(&dir.join("app.db")).unwrap();
    let src_id = "pi-dup-ws";
    let path = dir.join(format!("2026-12-11T02-09-00-000Z_{src_id}.jsonl"));
    let body = [
        pi_header(src_id, "/ws", "2026-12-11T02:09:00.000Z"),
        pi_user_line("u1", None, "继续", "2026-12-11T02:09:01.000Z"),
        pi_assistant_line("a1", "u1", "第一答", "2026-12-11T02:09:02.000Z", 1765000002000),
        pi_user_line("u2", Some("a1"), "继续 \n", "2026-12-11T02:09:03.000Z"),
        pi_assistant_line("a2", "u2", "第二答", "2026-12-11T02:09:04.000Z", 1765000004000),
    ]
    .join("\n")
        + "\n";
    std::fs::write(&path, &body).unwrap();
    register_pi_source(&db, src_id, "/ws", &path, "继续", 4);

    // (1a) 无 ID 且磁盘条数(2) < 前端同文本数(3)：必须报错提示刷新，不能静默选第一轮。
    let stale_no_id = ForkAnchor {
        user_text_sha256: text_sha256_hex("继续"),
        seq_hint: Some(3),
        tail_occurrence: Some(1),
        same_text_count: Some(3),
        assistant_text_sha256: Some(text_sha256_hex("第二答")),
        ..Default::default()
    };
    let err = fork_session_blocking(&db, "pi", src_id, Some(&stale_no_id), None).unwrap_err();
    assert!(err.contains("刷新"), "无法确认时应提示刷新重试: {err}");

    // (1b) 带已保存的 assistant_entry_id（即使前端已显示未落盘的第三问）：仍精准分叉到第二答！
    let with_id = ForkAnchor {
        user_text_sha256: text_sha256_hex("继续"),
        seq_hint: Some(3),
        tail_occurrence: Some(1),
        same_text_count: Some(3),
        user_entry_id: Some("u2".into()),
        assistant_entry_id: Some("a2".into()),
        assistant_text_sha256: Some(text_sha256_hex("第二答")),
    };
    let plan2 = fork_session_blocking(&db, "pi", src_id, Some(&with_id), None).unwrap();
    let meta2 = crate::history::reader::session_meta_by_id(&db, "pi", &plan2.target_session_id)
        .unwrap()
        .unwrap();
    let msgs2 = crate::history::parse_session_file("pi", Path::new(&meta2.file_path), &Default::default())
        .unwrap()
        .messages;
    assert_eq!(
        msgs2.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(),
        ["继续", "第一答", "继续", "第二答"]
    );

    // (2a) 第二次输入带尾空格换行，点第一答（不带 ID、按归一化文本计数 tail=1, count=2）：只留第一轮。
    let first_by_norm = ForkAnchor {
        user_text_sha256: text_sha256_hex("继续"),
        seq_hint: Some(1),
        tail_occurrence: Some(1),
        same_text_count: Some(2),
        assistant_text_sha256: Some(text_sha256_hex("第一答")),
        ..Default::default()
    };
    let plan1 = fork_session_blocking(&db, "pi", src_id, Some(&first_by_norm), None).unwrap();
    let meta1 = crate::history::reader::session_meta_by_id(&db, "pi", &plan1.target_session_id)
        .unwrap()
        .unwrap();
    let msgs1 = crate::history::parse_session_file("pi", Path::new(&meta1.file_path), &Default::default())
        .unwrap()
        .messages;
    assert_eq!(
        msgs1.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(),
        ["继续", "第一答"]
    );

    // (2b) 点第二答（归一化后 sha256("继续"), tail=0, count=2）：精准命中第二轮，不报找不到。
    let second_by_norm = ForkAnchor {
        user_text_sha256: text_sha256_hex("继续"),
        seq_hint: Some(3),
        tail_occurrence: Some(0),
        same_text_count: Some(2),
        assistant_text_sha256: Some(text_sha256_hex("第二答")),
        ..Default::default()
    };
    let plan2_norm = fork_session_blocking(&db, "pi", src_id, Some(&second_by_norm), None).unwrap();
    let meta2_norm =
        crate::history::reader::session_meta_by_id(&db, "pi", &plan2_norm.target_session_id)
            .unwrap()
            .unwrap();
    let msgs2_norm = crate::history::parse_session_file(
        "pi",
        Path::new(&meta2_norm.file_path),
        &Default::default(),
    )
    .unwrap()
    .messages;
    assert_eq!(
        msgs2_norm.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(),
        ["继续", "第一答", "继续", "第二答"]
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pi_fork_rejects_incomplete_tool_call_cycles_broken_links_and_duplicate_ids() {
    // 评审问题 #3：未配对 toolCall、环路、断链、重复 ID 必须全部明确报错且不留文件或 DB 记录。
    let dir = std::env::temp_dir().join(format!("ccgui-pi-p3-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = crate::db::Db::open_at(&dir.join("app.db")).unwrap();

    let assert_rejected_cleanly = |case_id: &str, body: &str, at: Option<&ForkAnchor>, needle: &str| {
        let case_dir = dir.join(case_id);
        std::fs::create_dir_all(&case_dir).unwrap();
        let src_path = case_dir.join(format!("2026-12-11T02-09-00-000Z_{case_id}.jsonl"));
        std::fs::write(&src_path, body).unwrap();
        register_pi_source(&db, case_id, "/ws", &src_path, case_id, 2);

        let err = fork_session_blocking(&db, "pi", case_id, at, None)
            .expect_err(&format!("{case_id} must be rejected"));
        assert!(err.contains(needle), "{case_id}: expected `{needle}`, got `{err}`");

        let jsonls: Vec<PathBuf> = std::fs::read_dir(&case_dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("jsonl"))
            .collect();
        assert_eq!(jsonls, vec![src_path], "{case_id}: 失败时不能留下任何分支文件");
        let rows: i64 = db
            .0
            .lock()
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE engine='pi' AND session_id<>?1 AND title=?2",
                rusqlite::params![case_id, case_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 0, "{case_id}: 失败时不能留下任何分支登记记录");
    };

    // (a) 助手说完「让我先查一下」并发出 toolCall 后中断，无 toolResult 和最终回答
    let incomplete_body = [
        pi_header("inc-tool", "/ws", "2026-12-11T02:09:00.000Z"),
        pi_user_line("u1", None, "帮我查一下", "2026-12-11T02:09:01.000Z"),
        pi_tool_call_line(
            "a1",
            "u1",
            "tc_open",
            Some("让我先查一下"),
            "aborted",
            "2026-12-11T02:09:02.000Z",
        ),
    ]
    .join("\n")
        + "\n";
    let inc_anchor = ForkAnchor {
        user_text_sha256: text_sha256_hex("帮我查一下"),
        user_entry_id: Some("u1".into()),
        assistant_entry_id: Some("a1".into()),
        ..Default::default()
    };
    assert_rejected_cleanly("inc-tool", &incomplete_body, Some(&inc_anchor), "未完成的工具调用");

    // (b) 环路：a <-> b 互相指向
    let cycle_body = [
        pi_header("cycle-id", "/ws", "2026-12-11T02:09:00.000Z"),
        pi_user_line("a", Some("b"), "Q1", "2026-12-11T02:09:01.000Z"),
        pi_assistant_line("b", "a", "A1", "2026-12-11T02:09:02.000Z", 1765000002000),
    ]
    .join("\n")
        + "\n";
    assert_rejected_cleanly("cycle-id", &cycle_body, None, "循环引用");

    // (c) 断链：a1 的 parentId 指向不存在的条目
    let broken_body = [
        pi_header("broken-link", "/ws", "2026-12-11T02:09:00.000Z"),
        pi_user_line("u1", None, "Q1", "2026-12-11T02:09:01.000Z"),
        pi_assistant_line("a1", "missing_parent", "A1", "2026-12-11T02:09:02.000Z", 1765000002000),
    ]
    .join("\n")
        + "\n";
    assert_rejected_cleanly("broken-link", &broken_body, None, "断链");

    // (d) 重复记录 ID
    let dup_id_body = [
        pi_header("dup-entry-id", "/ws", "2026-12-11T02:09:00.000Z"),
        pi_user_line("same", None, "Q1", "2026-12-11T02:09:01.000Z"),
        pi_assistant_line("same", "same", "A1", "2026-12-11T02:09:02.000Z", 1765000002000),
    ]
    .join("\n")
        + "\n";
    assert_rejected_cleanly("dup-entry-id", &dup_id_body, None, "重复记录 ID");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pi_fork_snapshot_verifies_source_identity_cwd_and_isolates_concurrent_disk_mutations() {
    // 评审问题 #4：
    // 1. 源文件头被替换成不同 ID / 不同工作目录的会话 → 明确拒绝；
    // 2. 源文件被截短到只剩会话头（0 条消息）→ 明确拒绝，绝不登记 0 消息空分支；
    // 3. 定位与写出共享同一份快照：即使定位后源文件被追加一轮或截短，写出仍精确反映原快照。
    let dir = std::env::temp_dir().join(format!("ccgui-pi-p4-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = crate::db::Db::open_at(&dir.join("app.db")).unwrap();

    // (1a) ID 不一致
    let wrong_id_path = dir.join("wrong_id.jsonl");
    std::fs::write(
        &wrong_id_path,
        [
            pi_header("someone-else", "/ws", "2026-12-11T02:09:00.000Z"),
            pi_user_line("u1", None, "Q1", "2026-12-11T02:09:01.000Z"),
            pi_assistant_line("a1", "u1", "A1", "2026-12-11T02:09:02.000Z", 1765000002000),
        ]
        .join("\n")
            + "\n",
    )
    .unwrap();
    register_pi_source(&db, "expected-id", "/ws", &wrong_id_path, "Q1", 2);
    let err = fork_session_blocking(&db, "pi", "expected-id", None, None).unwrap_err();
    assert!(err.contains("身份与登记记录不一致"), "{err}");

    // (1b) 工作目录不一致
    let wrong_cwd_path = dir.join("wrong_cwd.jsonl");
    std::fs::write(
        &wrong_cwd_path,
        [
            pi_header("cwd-src", "/other/repo", "2026-12-11T02:09:00.000Z"),
            pi_user_line("u1", None, "Q1", "2026-12-11T02:09:01.000Z"),
            pi_assistant_line("a1", "u1", "A1", "2026-12-11T02:09:02.000Z", 1765000002000),
        ]
        .join("\n")
            + "\n",
    )
    .unwrap();
    register_pi_source(&db, "cwd-src", "/ws", &wrong_cwd_path, "Q1", 2);
    let err = fork_session_blocking(&db, "pi", "cwd-src", None, None).unwrap_err();
    assert!(err.contains("工作目录与登记记录不一致"), "{err}");

    // (2) 截短到只剩会话头：必须拒绝，不能登记 0 消息空分支
    let header_only_path = dir.join("header_only.jsonl");
    std::fs::write(
        &header_only_path,
        pi_header("hdr-only", "/ws", "2026-12-11T02:09:00.000Z") + "\n",
    )
    .unwrap();
    register_pi_source(&db, "hdr-only", "/ws", &header_only_path, "Q1", 0);
    let err = fork_session_blocking(&db, "pi", "hdr-only", None, None).unwrap_err();
    assert!(err.contains("没有可分叉的对话消息"), "{err}");

    // (3) 单一快照隔离：prepare 拿到快照后，即使外部立即把源文件追加新轮或截短到只剩头，
    //     write_with_title 写出的仍然是原快照对应的精确轮次。
    let snap_dir = dir.join("snapshot-case");
    std::fs::create_dir_all(&snap_dir).unwrap();
    let snap_id = "snap-src";
    let snap_path = snap_dir.join(format!("2026-12-11T02-09-00-000Z_{snap_id}.jsonl"));
    let original = [
        pi_header(snap_id, "/ws", "2026-12-11T02:09:00.000Z"),
        pi_user_line("u1", None, "第一问", "2026-12-11T02:09:01.000Z"),
        pi_assistant_line("a1", "u1", "第一答", "2026-12-11T02:09:02.000Z", 1765000002000),
    ]
    .join("\n")
        + "\n";
    std::fs::write(&snap_path, &original).unwrap();
    register_pi_source(&db, snap_id, "/ws", &snap_path, "第一问", 2);

    let anchor = ForkAnchor {
        user_text_sha256: text_sha256_hex("第一问"),
        assistant_entry_id: Some("a1".into()),
        ..Default::default()
    };
    let prepared = prepare_pi_fork(&db, snap_id, Some(&anchor)).unwrap();
    // 模拟定位与写出之间源文件被外部追加了第二轮：
    let mutated = format!(
        "{original}{}\n{}\n",
        pi_user_line("u2", Some("a1"), "后来追加的问", "2026-12-11T02:09:10.000Z"),
        pi_assistant_line("a2", "u2", "后来追加的答", "2026-12-11T02:09:11.000Z", 1765000011000),
    );
    std::fs::write(&snap_path, &mutated).unwrap();

    let (_plan, written) = prepared.write_with_title("第一问 (fork #1)").unwrap();
    let parsed = crate::history::parse_session_file("pi", &written, &Default::default()).unwrap();
    assert_eq!(
        parsed.messages.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(),
        ["第一问", "第一答"],
        "定位后磁盘追加的新轮次绝不能混进分支"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pi_fork_excludes_standalone_bash_execution_after_selected_reply() {
    // 评审问题 #5：第二答与第三问之间插入独立的 `bashExecution`，从第二答分叉应止于第二答，
    // 绝不把独立的 `bashExecution` 带进分支上下文。
    let dir = std::env::temp_dir().join(format!("ccgui-pi-p5-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = crate::db::Db::open_at(&dir.join("app.db")).unwrap();
    let src_id = "pi-bash-exec";
    let path = dir.join(format!("2026-12-11T02-09-00-000Z_{src_id}.jsonl"));

    let bash_exec = serde_json::json!({
        "type": "message",
        "id": "b1",
        "parentId": "a2",
        "timestamp": "2026-12-11T02:09:04.500Z",
        "message": {
            "role": "bashExecution",
            "command": "echo secret-cmd",
            "output": "secret-cmd\n",
            "exitCode": 0,
            "cancelled": false,
            "truncated": false,
            "timestamp": 1765000004500_i64
        }
    })
    .to_string();
    let body = [
        pi_header(src_id, "/ws", "2026-12-11T02:09:00.000Z"),
        pi_user_line("u1", None, "第一问", "2026-12-11T02:09:01.000Z"),
        pi_assistant_line("a1", "u1", "第一答", "2026-12-11T02:09:02.000Z", 1765000002000),
        pi_user_line("u2", Some("a1"), "第二问", "2026-12-11T02:09:03.000Z"),
        pi_assistant_line("a2", "u2", "第二答", "2026-12-11T02:09:04.000Z", 1765000004000),
        bash_exec,
        pi_user_line("u3", Some("b1"), "第三问", "2026-12-11T02:09:05.000Z"),
        pi_assistant_line("a3", "u3", "第三答", "2026-12-11T02:09:06.000Z", 1765000006000),
    ]
    .join("\n")
        + "\n";
    std::fs::write(&path, &body).unwrap();
    register_pi_source(&db, src_id, "/ws", &path, "第一问", 6);

    for anchor in [
        ForkAnchor {
            user_text_sha256: text_sha256_hex("第二问"),
            user_entry_id: Some("u2".into()),
            assistant_entry_id: Some("a2".into()),
            assistant_text_sha256: Some(text_sha256_hex("第二答")),
            ..Default::default()
        },
        ForkAnchor {
            user_text_sha256: text_sha256_hex("第二问"),
            assistant_text_sha256: Some(text_sha256_hex("第二答")),
            ..Default::default()
        },
    ] {
        let plan = fork_session_blocking(&db, "pi", src_id, Some(&anchor), None).unwrap();
        let meta = crate::history::reader::session_meta_by_id(&db, "pi", &plan.target_session_id)
            .unwrap()
            .unwrap();
        let lines = read_json_lines(Path::new(&meta.file_path));
        assert!(
            !lines.iter().any(|l| l["message"]["role"] == "bashExecution"),
            "分支绝不能把第二答之后的独立 bashExecution 带入上下文"
        );
        let ids: Vec<&str> = lines
            .iter()
            .skip(1)
            .filter(|l| l["type"] != "session_info")
            .map(|l| l["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["u1", "a1", "u2", "a2"]);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pi_fork_and_history_preserve_context_edit_rewrites_and_omissions() {
    // 兼容性问题 #7：Pi 的 `context_edit` 改写或移除回答后，
    // 历史解析器与分叉后的新分支必须保留编辑结果，并清晰标记 `context_edited` / `context_omitted`。
    let dir = std::env::temp_dir().join(format!("ccgui-pi-p7-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = crate::db::Db::open_at(&dir.join("app.db")).unwrap();
    let src_id = "pi-ctx-edit";
    let path = dir.join(format!("2026-12-11T02-09-00-000Z_{src_id}.jsonl"));

    let edit_a1 = serde_json::json!({
        "type": "context_edit",
        "id": "ce1",
        "parentId": "a1",
        "timestamp": "2026-12-11T02:09:02.500Z",
        "targetId": "a1",
        "replacement": { "content": "改写后的第一答" }
    })
    .to_string();
    let omit_a2 = serde_json::json!({
        "type": "context_edit",
        "id": "ce2",
        "parentId": "a2",
        "timestamp": "2026-12-11T02:09:04.500Z",
        "targetId": "a2",
        "replacement": null
    })
    .to_string();
    let body = [
        pi_header(src_id, "/ws", "2026-12-11T02:09:00.000Z"),
        pi_user_line("u1", None, "第一问", "2026-12-11T02:09:01.000Z"),
        pi_assistant_line("a1", "u1", "原始第一答", "2026-12-11T02:09:02.000Z", 1765000002000),
        edit_a1,
        pi_user_line("u2", Some("ce1"), "第二问", "2026-12-11T02:09:03.000Z"),
        pi_assistant_line("a2", "u2", "将被移除的第二答", "2026-12-11T02:09:04.000Z", 1765000004000),
        omit_a2,
    ]
    .join("\n")
        + "\n";
    std::fs::write(&path, &body).unwrap();
    register_pi_source(&db, src_id, "/ws", &path, "第一问", 4);

    // 源会话历史解析即应反映 context_edit 并透传 entry_id
    let src_parsed = crate::history::parse_session_file("pi", &path, &Default::default()).unwrap();
    assert_eq!(src_parsed.messages[1].text, "改写后的第一答");
    assert!(src_parsed.messages[1].context_edited);
    assert!(!src_parsed.messages[1].context_omitted);
    assert_eq!(src_parsed.messages[1].entry_id.as_deref(), Some("a1"));
    assert_eq!(src_parsed.messages[3].text, "将被移除的第二答");
    assert!(src_parsed.messages[3].context_omitted);
    assert_eq!(src_parsed.messages[3].entry_id.as_deref(), Some("a2"));

    // 从第二答分叉：分支必须保留 ce1 与紧随 a2 的 ce2，重读分支后界面与 Pi 上下文完全一致
    let anchor = ForkAnchor {
        user_text_sha256: text_sha256_hex("第二问"),
        user_entry_id: Some("u2".into()),
        assistant_entry_id: Some("a2".into()),
        assistant_text_sha256: Some(text_sha256_hex("将被移除的第二答")),
        ..Default::default()
    };
    let plan = fork_session_blocking(&db, "pi", src_id, Some(&anchor), None).unwrap();
    let meta = crate::history::reader::session_meta_by_id(&db, "pi", &plan.target_session_id)
        .unwrap()
        .unwrap();
    let branch_lines = read_json_lines(Path::new(&meta.file_path));
    assert!(branch_lines.iter().any(|l| l["id"] == "ce1"));
    assert!(branch_lines.iter().any(|l| l["id"] == "ce2"));

    let branch_parsed =
        crate::history::parse_session_file("pi", Path::new(&meta.file_path), &Default::default())
            .unwrap();
    assert_eq!(branch_parsed.messages[1].text, "改写后的第一答");
    assert!(branch_parsed.messages[1].context_edited);
    assert!(branch_parsed.messages[3].context_omitted);

    // 后续轮次（第 3 轮之后）才回过头改写第 1 答时，从第 2 答分叉也必须保留该活跃编辑，
    // 保证源会话界面、分支界面与 Pi 恢复三者一致。
    let src_id_later = "pi-ctx-edit-later";
    let path_later = dir.join(format!("2026-12-11T02-10-00-000Z_{src_id_later}.jsonl"));
    let late_edit_a1 = serde_json::json!({
        "type": "context_edit",
        "id": "ce3",
        "parentId": "a3",
        "timestamp": "2026-12-11T02:09:07.000Z",
        "targetId": "a1",
        "replacement": { "content": "第3轮之后改写的第一答" }
    })
    .to_string();
    let later_body = [
        pi_header(src_id_later, "/ws", "2026-12-11T02:09:00.000Z"),
        pi_user_line("u1", None, "第一问", "2026-12-11T02:09:01.000Z"),
        pi_assistant_line("a1", "u1", "原始第一答", "2026-12-11T02:09:02.000Z", 1765000002000),
        pi_user_line("u2", Some("a1"), "第二问", "2026-12-11T02:09:03.000Z"),
        pi_assistant_line("a2", "u2", "第二答", "2026-12-11T02:09:04.000Z", 1765000004000),
        pi_user_line("u3", Some("a2"), "第三问", "2026-12-11T02:09:05.000Z"),
        pi_assistant_line("a3", "u3", "第三答", "2026-12-11T02:09:06.000Z", 1765000006000),
        late_edit_a1,
    ]
    .join("\n")
        + "\n";
    std::fs::write(&path_later, &later_body).unwrap();
    register_pi_source(&db, src_id_later, "/ws", &path_later, "第一问", 6);

    let anchor_later = ForkAnchor {
        user_text_sha256: text_sha256_hex("第二问"),
        user_entry_id: Some("u2".into()),
        assistant_entry_id: Some("a2".into()),
        assistant_text_sha256: Some(text_sha256_hex("第二答")),
        ..Default::default()
    };
    let later_plan = fork_session_blocking(&db, "pi", src_id_later, Some(&anchor_later), None).unwrap();
    let later_meta = crate::history::reader::session_meta_by_id(&db, "pi", &later_plan.target_session_id)
        .unwrap()
        .unwrap();
    let later_parsed =
        crate::history::parse_session_file("pi", Path::new(&later_meta.file_path), &Default::default())
            .unwrap();
    assert_eq!(later_parsed.messages.len(), 4);
    assert_eq!(later_parsed.messages[1].text, "第3轮之后改写的第一答");
    assert!(later_parsed.messages[1].context_edited);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pi_fork_follows_current_label_state_and_does_not_resurrect_cleared_labels() {
    // 评审跟进点 #9：第一答加书签 bm1、第二答加书签 bm2、第三轮后清除 bm1，再从第二答分叉：
    // 旧书签 bm1 不得复活，bm2 保留，且指向被剥离 label 的 compaction.firstKeptEntryId 正确修正。
    let dir = std::env::temp_dir().join(format!("ccgui-pi-p9-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = crate::db::Db::open_at(&dir.join("app.db")).unwrap();
    let src_id = "pi-labels";
    let path = dir.join(format!("2026-12-11T02-09-00-000Z_{src_id}.jsonl"));

    let label_a1 = serde_json::json!({
        "type": "label",
        "id": "lbl1",
        "parentId": "a1",
        "timestamp": "2026-12-11T02:09:02.500Z",
        "targetId": "a1",
        "label": "bm1"
    })
    .to_string();
    let compaction = serde_json::json!({
        "type": "compaction",
        "id": "c1",
        "parentId": "u2",
        "timestamp": "2026-12-11T02:09:03.500Z",
        "summary": "summary",
        "firstKeptEntryId": "lbl1",
        "tokensBefore": 500
    })
    .to_string();
    let label_a2 = serde_json::json!({
        "type": "label",
        "id": "lbl2",
        "parentId": "a2",
        "timestamp": "2026-12-11T02:09:04.500Z",
        "targetId": "a2",
        "label": "bm2"
    })
    .to_string();
    let clear_a1 = serde_json::json!({
        "type": "label",
        "id": "lbl3",
        "parentId": "a3",
        "timestamp": "2026-12-11T02:09:07.000Z",
        "targetId": "a1",
        "label": null
    })
    .to_string();
    let body = [
        pi_header(src_id, "/ws", "2026-12-11T02:09:00.000Z"),
        pi_user_line("u1", None, "第一问", "2026-12-11T02:09:01.000Z"),
        pi_assistant_line("a1", "u1", "第一答", "2026-12-11T02:09:02.000Z", 1765000002000),
        label_a1,
        pi_user_line("u2", Some("lbl1"), "第二问", "2026-12-11T02:09:03.000Z"),
        compaction,
        pi_assistant_line("a2", "c1", "第二答", "2026-12-11T02:09:04.000Z", 1765000004000),
        label_a2,
        pi_user_line("u3", Some("lbl2"), "第三问", "2026-12-11T02:09:05.000Z"),
        pi_assistant_line("a3", "u3", "第三答", "2026-12-11T02:09:06.000Z", 1765000006000),
        clear_a1,
    ]
    .join("\n")
        + "\n";
    std::fs::write(&path, &body).unwrap();
    register_pi_source(&db, src_id, "/ws", &path, "第一问", 6);

    let anchor = ForkAnchor {
        user_text_sha256: text_sha256_hex("第二问"),
        user_entry_id: Some("u2".into()),
        assistant_entry_id: Some("a2".into()),
        ..Default::default()
    };
    let plan = fork_session_blocking(&db, "pi", src_id, Some(&anchor), None).unwrap();
    let meta = crate::history::reader::session_meta_by_id(&db, "pi", &plan.target_session_id)
        .unwrap()
        .unwrap();
    let lines = read_json_lines(Path::new(&meta.file_path));

    let labels: Vec<(&str, &str)> = lines
        .iter()
        .filter(|l| l["type"] == "label")
        .map(|l| (l["targetId"].as_str().unwrap(), l["label"].as_str().unwrap()))
        .collect();
    assert_eq!(labels, vec![("a2", "bm2")], "已清除的 bm1 书签不得复活，bm2 必须保留");

    let u2 = lines.iter().find(|l| l["id"] == "u2").unwrap();
    assert_eq!(u2["parentId"], "a1", "剥离 lbl1 后 u2.parentId 必须重连到 a1");
    let c1 = lines.iter().find(|l| l["id"] == "c1").unwrap();
    assert_eq!(
        c1["firstKeptEntryId"], "u2",
        "指向被剥离 lbl1 的 compaction.firstKeptEntryId 必须重映射到 u2"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pi_fork_end_to_end_registers_discoverable_branch_and_deduplicates_usage() {
    let dir = std::env::temp_dir().join(format!("ccgui-pi-e2e-{}", uuid::Uuid::new_v4()));
    let ws = dir.join("workspace");
    let sessions_dir = dir.join("sessions");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&sessions_dir).unwrap();
    let ws_canon = dunce::canonicalize(&ws).unwrap();
    let ws_str = ws_canon.to_string_lossy().into_owned();

    let db = crate::db::Db::open_at(&dir.join("app.db")).unwrap();
    let src_id = "pi-custom-session-01";
    let src_path = sessions_dir.join(format!("2026-12-11T02-09-00-000Z_{src_id}.jsonl"));
    let body = [
        pi_header(src_id, &ws_str, "2026-12-11T02:09:00.000Z"),
        pi_user_line("u1", None, "第一轮提问", "2026-12-11T02:09:01.000Z"),
        pi_assistant_line("a1", "u1", "第一轮回答", "2026-12-11T02:09:02.000Z", 1765000002000),
        pi_user_line("u2", Some("a1"), "第二轮提问", "2026-12-11T02:09:03.000Z"),
        pi_assistant_line("a2", "u2", "第二轮回答", "2026-12-11T02:09:04.000Z", 1765000004000),
    ]
    .join("\n")
        + "\n";
    std::fs::write(&src_path, &body).unwrap();
    register_pi_source(&db, src_id, &ws_str, &src_path, "第一轮提问", 4);
    db.remember_session_model("pi", src_id, "anthropic/claude-sonnet-4-5", 1)
        .unwrap();
    db.remember_session_effort("pi", src_id, "high", 1).unwrap();
    db.record_accepted_internal_frame_hash("pi", src_id, &"a".repeat(64), &ws_str)
        .unwrap();

    // 1. 中间分叉（第 1 轮）
    let anchor = ForkAnchor {
        user_text_sha256: text_sha256_hex("第一轮提问"),
        seq_hint: Some(1),
        tail_occurrence: Some(0),
        user_entry_id: Some("u1".into()),
        assistant_entry_id: Some("a1".into()),
        assistant_text_sha256: Some(text_sha256_hex("第一轮回答")),
        ..Default::default()
    };
    let mid_plan = fork_session_blocking(&db, "pi", src_id, Some(&anchor), None).unwrap();
    assert_eq!(mid_plan.source_engine, "pi");
    assert_eq!(mid_plan.source_session_id, src_id);
    assert_eq!(mid_plan.workspace_path, ws_str);
    assert!(!mid_plan.at_tip);
    assert_eq!(mid_plan.keep_records, Some(3));
    assert!(is_uuid(&mid_plan.target_session_id));
    assert!(mid_plan.degraded.is_empty());

    let mid_meta = crate::history::reader::session_meta_by_id(&db, "pi", &mid_plan.target_session_id)
        .unwrap()
        .expect("分支必须登记进 sessions 表");
    let mid_path = Path::new(&mid_meta.file_path);
    assert!(mid_path.is_file());
    assert_eq!(mid_path.parent(), Some(sessions_dir.as_path()));
    assert_eq!(mid_meta.custom_title.as_deref(), Some("第一轮提问 (fork #1)"));
    assert_eq!(mid_meta.title, "第一轮提问");
    assert_eq!(mid_meta.message_count, 2);
    assert_eq!(mid_meta.model.as_deref(), Some("anthropic/claude-sonnet-4-5"));
    assert_eq!(mid_meta.effort.as_deref(), Some("high"));
    assert_eq!(frame_row_count(&db, "pi", &mid_plan.target_session_id), 1);
    assert!(
        crate::history::discovery::pi_resume_matches(
            mid_path,
            &mid_plan.target_session_id,
            &ws_canon
        ),
        "pi_resume_matches 必须接受分支文件"
    );

    let mid_msgs = crate::history::parse_session_file("pi", mid_path, &Default::default())
        .unwrap()
        .messages;
    assert_eq!(
        mid_msgs.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(),
        ["第一轮提问", "第一轮回答"]
    );
    assert_eq!(std::fs::read_to_string(&src_path).unwrap(), body);

    let src_lines = read_json_lines(&src_path);
    let mid_lines = read_json_lines(mid_path);
    assert_eq!(mid_lines.len(), 4);
    assert_eq!(mid_lines[0]["id"], mid_plan.target_session_id);
    assert_eq!(mid_lines[0]["parentSession"], src_path.to_string_lossy().as_ref());
    assert_eq!(mid_lines[1], src_lines[1]);
    assert_eq!(mid_lines[2], src_lines[2]);
    assert_eq!(mid_lines[3]["type"], "session_info");
    assert_eq!(mid_lines[3]["parentId"], "a1");
    assert_eq!(mid_lines[3]["name"], "第一轮提问 (fork #1)");

    // 2. tip 分叉：保留全部 2 轮并递增编号到 #2。
    let tip_plan = fork_session_blocking(&db, "pi", src_id, None, None).unwrap();
    assert!(tip_plan.at_tip);
    assert_eq!(tip_plan.keep_records, None);
    let tip_meta = crate::history::reader::session_meta_by_id(&db, "pi", &tip_plan.target_session_id)
        .unwrap()
        .unwrap();
    assert_eq!(tip_meta.custom_title.as_deref(), Some("第一轮提问 (fork #2)"));
    assert_eq!(tip_meta.message_count, 4);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pi_tree_fork_excludes_off_branch_summary_and_prunes_abandoned_branches() {
    let dir = std::env::temp_dir().join(format!("ccgui-pi-tree-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let src_id = "01a262dc-8837-77b0-87d1-a8737ce2d44e";
    let path = dir.join(format!("2026-12-11T02-09-00-000Z_{src_id}.jsonl"));

    let branch_summary = serde_json::json!({
        "type": "branch_summary",
        "id": "bs1",
        "parentId": "a1",
        "fromId": "a2",
        "timestamp": "2026-12-11T02:09:05.000Z",
        "summary": "Explored old approach"
    })
    .to_string();

    let lines = vec![
        pi_header(src_id, "/ws", "2026-12-11T02:09:00.000Z"),
        pi_user_line("u1", None, "Q1", "2026-12-11T02:09:01.000Z"),
        pi_assistant_line("a1", "u1", "A1", "2026-12-11T02:09:02.000Z", 1765000002000),
        pi_user_line("u2", Some("a1"), "Q2-old", "2026-12-11T02:09:03.000Z"),
        pi_assistant_line("a2", "u2", "A2-old", "2026-12-11T02:09:04.000Z", 1765000004000),
        branch_summary,
        pi_user_line("u3", Some("bs1"), "Q2-new", "2026-12-11T02:09:06.000Z"),
        pi_assistant_line("a3", "u3", "A2-new", "2026-12-11T02:09:07.000Z", 1765000007000),
    ];
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
    let frames = std::collections::HashSet::new();
    let parsed = crate::history::parse_session_file("pi", &path, &frames).unwrap();

    // 1. 锚定旧分支 Q2-old：必须停在 a2，排除挂在 a1 下的 bs1。
    let anchor_old = ForkAnchor {
        user_text_sha256: text_sha256_hex("Q2-old"),
        assistant_entry_id: Some("a2".into()),
        ..Default::default()
    };
    let cut_old = fork_keep_count_pi(&path, &anchor_old, &parsed.messages, &frames).unwrap();
    assert_eq!(cut_old, 5);
    let old_branch = pi_copy_prefix(&path, &new_bare_uuid(), cut_old).unwrap();
    let old_lines = read_json_lines(&old_branch);
    let old_ids: Vec<&str> = old_lines.iter().skip(1).map(|v| v["id"].as_str().unwrap()).collect();
    assert_eq!(old_ids, ["u1", "a1", "u2", "a2"]);

    // 2. 锚定新分支 Q2-new（末轮）：剪掉废弃分支 u2/a2，只留活跃单链。
    let anchor_new = ForkAnchor {
        user_text_sha256: text_sha256_hex("Q2-new"),
        assistant_entry_id: Some("a3".into()),
        ..Default::default()
    };
    let cut_new = fork_keep_count_pi(&path, &anchor_new, &parsed.messages, &frames).unwrap();
    assert_eq!(cut_new, usize::MAX);
    let new_branch = pi_copy_prefix(&path, &new_bare_uuid(), cut_new).unwrap();
    let new_lines = read_json_lines(&new_branch);
    let new_ids: Vec<&str> = new_lines.iter().skip(1).map(|v| v["id"].as_str().unwrap()).collect();
    assert_eq!(new_ids, ["u1", "a1", "bs1", "u3", "a3"]);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pi_v1_legacy_session_without_entry_ids_still_forks_cleanly() {
    let dir = std::env::temp_dir().join(format!("ccgui-pi-v1-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("2026-01-01T00-00-00-000Z_legacy.jsonl");
    let lines = [
        serde_json::json!({
            "type": "session",
            "version": 1,
            "id": "legacy",
            "timestamp": "2026-01-01T00:00:00.000Z",
            "cwd": "/ws"
        })
        .to_string(),
        serde_json::json!({
            "type": "message",
            "timestamp": "2026-01-01T00:00:01.000Z",
            "message": { "role": "user", "content": [{ "type": "text", "text": "v1 Q1" }] }
        })
        .to_string(),
        serde_json::json!({
            "type": "message",
            "timestamp": "2026-01-01T00:00:02.000Z",
            "message": { "role": "assistant", "content": [{ "type": "text", "text": "v1 A1" }] }
        })
        .to_string(),
        serde_json::json!({
            "type": "message",
            "timestamp": "2026-01-01T00:00:03.000Z",
            "message": { "role": "user", "content": [{ "type": "text", "text": "v1 Q2" }] }
        })
        .to_string(),
    ];
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();

    let frames = std::collections::HashSet::new();
    let parsed = crate::history::parse_session_file("pi", &path, &frames).unwrap();
    let anchor = ForkAnchor {
        user_text_sha256: text_sha256_hex("v1 Q1"),
        ..Default::default()
    };
    let cut = fork_keep_count_pi(&path, &anchor, &parsed.messages, &frames).unwrap();
    assert_eq!(cut, 3);
    let target = new_bare_uuid();
    let branch = pi_copy_prefix(&path, &target, cut).unwrap();
    let msgs = crate::history::parse_session_file("pi", &branch, &frames)
        .unwrap()
        .messages;
    assert_eq!(
        msgs.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(),
        ["v1 Q1", "v1 A1"]
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pi_fork_appends_session_info_chained_to_leaf_and_overrides_source_name() {
    let dir = std::env::temp_dir().join(format!("ccgui-pi-info-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = crate::db::Db::open_at(&dir.join("app.db")).unwrap();
    let src_id = "01a262dc-8837-77b0-87d1-a8737ce2d44e";
    let src_path = dir.join(format!("2026-12-11T02-09-00-000Z_{src_id}.jsonl"));
    let old_info = serde_json::json!({
        "type": "session_info",
        "id": "si0",
        "parentId": "a1",
        "timestamp": "2026-12-11T02:09:03.000Z",
        "name": "终端旧名称"
    })
    .to_string();
    let body = [
        pi_header(src_id, "/ws", "2026-12-11T02:09:00.000Z"),
        pi_user_line("u1", None, "主会话", "2026-12-11T02:09:01.000Z"),
        pi_assistant_line("a1", "u1", "答复", "2026-12-11T02:09:02.000Z", 1765000002000),
        old_info,
    ]
    .join("\n")
        + "\n";
    std::fs::write(&src_path, &body).unwrap();
    register_pi_source(&db, src_id, "/ws", &src_path, "主会话", 2);

    // 第一次分叉：新 `session_info` 挂在 `a1` 下，覆盖旧名称。
    let first = fork_session_blocking(&db, "pi", src_id, None, None).unwrap();
    let first_meta = crate::history::reader::session_meta_by_id(&db, "pi", &first.target_session_id)
        .unwrap()
        .unwrap();
    let first_lines = read_json_lines(Path::new(&first_meta.file_path));
    let first_info = first_lines.last().unwrap();
    assert_eq!(first_info["type"], "session_info");
    assert_eq!(first_info["parentId"], "a1");
    assert_eq!(first_info["name"], "主会话 (fork #1)");

    // 对分支再分叉：孙分支的 `session_info` 同样写入新分支名。
    let second = fork_session_blocking(&db, "pi", &first.target_session_id, None, None).unwrap();
    let second_meta =
        crate::history::reader::session_meta_by_id(&db, "pi", &second.target_session_id)
            .unwrap()
            .unwrap();
    let second_lines = read_json_lines(Path::new(&second_meta.file_path));
    let second_info = second_lines.last().unwrap();
    assert_eq!(second_info["type"], "session_info");
    assert_eq!(second_info["name"], "主会话 (fork #1) (fork #1)");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pi_fork_rejects_invalid_source_id_and_rolls_back_on_registration_failure() {
    let dir = std::env::temp_dir().join(format!("ccgui-pi-rb-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = crate::db::Db::open_at(&dir.join("app.db")).unwrap();

    for bad in ["../escape", "-flag", "has space"] {
        let err = fork_session_blocking(&db, "pi", bad, None, None).unwrap_err();
        assert!(err.contains("会话 id 格式不合法"), "{bad}: {err}");
    }

    let src_id = "pi-rollback-src";
    let src_path = dir.join(format!("2026-12-11T02-09-00-000Z_{src_id}.jsonl"));
    let body = [
        pi_header(src_id, "/ws", "2026-12-11T02:09:00.000Z"),
        pi_user_line("u1", None, "hello", "2026-12-11T02:09:01.000Z"),
        pi_assistant_line("a1", "u1", "world", "2026-12-11T02:09:02.000Z", 1765000002000),
    ]
    .join("\n")
        + "\n";
    std::fs::write(&src_path, &body).unwrap();
    register_pi_source(&db, src_id, "/ws", &src_path, "hello", 2);
    db.record_accepted_internal_frame_hash("pi", src_id, &"b".repeat(64), "/ws")
        .unwrap();
    db.0.lock()
        .execute_batch(
            "CREATE TEMP TRIGGER pi_fork_block_title
               BEFORE UPDATE OF custom_title ON sessions
             BEGIN SELECT RAISE(ABORT, 'pi fork test: title blocked'); END;",
        )
        .unwrap();

    let err = fork_session_blocking(&db, "pi", src_id, None, None).unwrap_err();
    assert!(err.contains("设置分支标题失败"), "{err}");

    let jsonl_files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("jsonl"))
        .collect();
    assert_eq!(jsonl_files, vec![src_path], "失败回滚后不能残留分支文件");
    let total_sessions: i64 = db
        .0
        .lock()
        .query_row("SELECT COUNT(*) FROM sessions WHERE engine='pi'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(total_sessions, 1, "只应保留源会话行");

    let _ = std::fs::remove_dir_all(&dir);
}
