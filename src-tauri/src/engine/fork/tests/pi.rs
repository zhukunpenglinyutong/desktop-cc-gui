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

fn read_json_lines(path: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn pi_source_id_validation_matches_pi_cli_rules() {
    for valid in [
        "01a262dc-8837-77b0-87d1-a8737ce2d44e",
        "3f7a1c2e-9b44-4d18-8a55-6c0d2e7b91af",
        "my_session-1.2",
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
        "session.jsonl",
        "session.JSONL",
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
    let tool_call = serde_json::json!({
        "type": "message",
        "id": "a1a",
        "parentId": "u1",
        "timestamp": "2026-12-11T02:09:02.000Z",
        "message": {
            "role": "assistant",
            "content": [{ "type": "toolCall", "id": "tc1", "name": "read", "arguments": { "path": "README.md" } }]
        }
    })
    .to_string();
    let tool_result = serde_json::json!({
        "type": "message",
        "id": "tr1",
        "parentId": "a1a",
        "timestamp": "2026-12-11T02:09:03.000Z",
        "message": {
            "role": "toolResult",
            "toolCallId": "tc1",
            "toolName": "read",
            "content": [{ "type": "text", "text": "readme body" }],
            "isError": false
        }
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
    let async_status = serde_json::json!({
        "type": "custom_message",
        "id": "cm1",
        "parentId": "c1",
        "timestamp": "2026-12-11T02:09:06.000Z",
        "customType": "async-result",
        "content": "<task-result id=\"bg-1\" status=\"completed\">ok</task-result>"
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
        // 2 turn 0: user + toolCall + toolResult + assistant + compaction + async status
        pi_user_line("u1", Some("sys1"), "检查 README", "2026-12-11T02:09:01.000Z"),
        tool_call,
        tool_result,
        pi_assistant_line("a1b", "tr1", "已检查 README", "2026-12-11T02:09:04.000Z", 1765000004000),
        compaction,
        async_status,
        // 8 turn 1: image-only user turn
        pi_image_only_user_line("u2", Some("cm1"), "2026-12-11T02:09:07.000Z"),
        pi_assistant_line("a2", "u2", "收到图片", "2026-12-11T02:09:08.000Z", 1765000008000),
        // 10 model_change
        model_change,
        // 11 turn 2: final turn
        pi_user_line("u3", Some("mc1"), "继续重构", "2026-12-11T02:09:12.000Z"),
        pi_assistant_line("a3", "u3", "开始重构", "2026-12-11T02:09:13.000Z", 1765000013000),
    ];
    let body = lines.join("\n") + "\n";
    std::fs::write(&path, &body).unwrap();

    let frames = std::collections::HashSet::new();
    let parsed = crate::history::parse_session_file("pi", &path, &frames).unwrap();

    // 锚定第 0 轮：切在第 8 行（纯图片轮）之前，保留完整工具对、compaction 与 async-result。
    let anchor0 = ForkAnchor {
        user_text_sha256: text_sha256_hex("检查 README"),
        seq_hint: None,
        tail_occurrence: None,
    };
    let cut0 = fork_keep_count_pi(&path, &anchor0, &parsed.messages, &frames).unwrap();
    assert_eq!(cut0, 8);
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
            ("__compact_summary__", "Compacted turn 1"),
            ("__agent_status__", ""),
        ]
    );
    assert!(
        branch0_msgs[1].result.is_some(),
        "toolResult must remain paired with its toolCall in the forked branch"
    );

    // 锚定第 1 轮（纯图片轮）：切在第 11 行（第 2 轮）之前，确保图片轮不会错位。
    let anchor1 = ForkAnchor {
        user_text_sha256: text_sha256_hex(""),
        seq_hint: None,
        tail_occurrence: None,
    };
    let cut1 = fork_keep_count_pi(&path, &anchor1, &parsed.messages, &frames).unwrap();
    assert_eq!(cut1, 11);

    // 锚定最后一轮：返回哨兵 `usize::MAX`（整份搬走）。
    let anchor2 = ForkAnchor {
        user_text_sha256: text_sha256_hex("继续重构"),
        seq_hint: None,
        tail_occurrence: None,
    };
    assert_eq!(
        fork_keep_count_pi(&path, &anchor2, &parsed.messages, &frames),
        Some(usize::MAX)
    );

    // 找不到的锚点返回 None，绝不退化成 tip。
    let missing = ForkAnchor {
        user_text_sha256: text_sha256_hex("不存在的消息"),
        seq_hint: None,
        tail_occurrence: None,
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
fn pi_copy_prefix_rewrites_session_header_and_rejects_missing_header() {
    let dir = std::env::temp_dir().join(format!("ccgui-pi-head-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();

    // 带前置 `title` 行的 Pi 会话：必须改写 `type == "session"` 行而不是假设第 0 行。
    let src_id = "custom_pi-session.1";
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
    let user_line = pi_user_line("u1", None, "hello", "2026-12-11T02:09:01.000Z");
    std::fs::write(&source, format!("{title_line}\n{header_line}\n{user_line}\n")).unwrap();

    let target = "8a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";
    let written = pi_copy_prefix(&source, target, usize::MAX).unwrap();
    let lines = read_json_lines(&written);
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["type"], "title");
    assert_eq!(lines[1]["type"], "session");
    assert_eq!(lines[1]["version"], 3);
    assert_eq!(lines[1]["id"], target);
    assert_eq!(lines[1]["cwd"], "/repo/project");
    assert_eq!(lines[1]["extraField"], "keep-me");
    assert_eq!(lines[1]["parentSession"], source.to_string_lossy().as_ref());
    assert_ne!(lines[1]["timestamp"], "2026-12-11T02:09:00.000Z");
    assert_eq!(lines[2]["id"], "u1");

    // 缺少 `type == "session"` 头部的损坏文件：报错且不留孤儿文件。
    let broken = dir.join("broken.jsonl");
    std::fs::write(&broken, format!("{user_line}\n")).unwrap();
    let target2 = "9b2c3d4e-5f60-4b7c-8d9e-0f1a2b3c4d5e";
    let err = pi_copy_prefix(&broken, target2, usize::MAX).unwrap_err();
    assert!(err.contains("缺少 Pi 会话头"), "{err}");
    assert!(
        !std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().contains(target2)),
        "失败后不得残留孤儿文件"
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
    // 刻意用非 UUID 的自定义 Pi session id 覆盖 `source_id_ok`。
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

    db.0.lock()
        .execute(
            "INSERT INTO sessions(engine, session_id, workspace_path, file_path,
                 file_size, file_mtime_ms, title, preview, message_count)
             VALUES('pi', ?1, ?2, ?3, 0, 0, '第一轮提问', '', 4)",
            rusqlite::params![src_id, &ws_str, src_path.to_string_lossy().into_owned()],
        )
        .unwrap();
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

    // 权限/恢复校验必须认出分支文件。
    assert!(
        crate::history::discovery::pi_resume_matches(
            mid_path,
            &mid_plan.target_session_id,
            &ws_canon
        ),
        "pi_resume_matches 必须接受分支文件"
    );

    // 分支里只有第 1 轮消息；源文件一字未改。
    let mid_msgs = crate::history::parse_session_file("pi", mid_path, &Default::default())
        .unwrap()
        .messages;
    assert_eq!(
        mid_msgs.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(),
        ["第一轮提问", "第一轮回答"]
    );
    assert_eq!(std::fs::read_to_string(&src_path).unwrap(), body);

    // 复制过来的助手记录保持原 `id`、`timestamp` 与 `message.timestamp` 不变，
    // `usage_stats::parsers::pi` 据此产出相同的去重键，不会重复计费；
    // 末尾追加的 `session_info` 挂在 `a1` 下，记录分支标题供 Pi CLI `/resume` 使用。
    let src_lines = read_json_lines(&src_path);
    let mid_lines = read_json_lines(mid_path);
    assert_eq!(mid_lines.len(), 4);
    assert_eq!(mid_lines[0]["id"], mid_plan.target_session_id);
    assert_eq!(
        mid_lines[0]["parentSession"],
        src_path.to_string_lossy().as_ref()
    );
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
        // 0 header
        pi_header(src_id, "/ws", "2026-12-11T02:09:00.000Z"),
        // 1..2 shared root turn
        pi_user_line("u1", None, "Q1", "2026-12-11T02:09:01.000Z"),
        pi_assistant_line("a1", "u1", "A1", "2026-12-11T02:09:02.000Z", 1765000002000),
        // 3..4 abandoned /tree branch
        pi_user_line("u2", Some("a1"), "Q2-old", "2026-12-11T02:09:03.000Z"),
        pi_assistant_line("a2", "u2", "A2-old", "2026-12-11T02:09:04.000Z", 1765000004000),
        // 5 branch_summary 挂在 a1 下（不属于 u2 子树）
        branch_summary,
        // 6..7 active /tree branch
        pi_user_line("u3", Some("bs1"), "Q2-new", "2026-12-11T02:09:06.000Z"),
        pi_assistant_line("a3", "u3", "A2-new", "2026-12-11T02:09:07.000Z", 1765000007000),
    ];
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
    let frames = std::collections::HashSet::new();
    let parsed = crate::history::parse_session_file("pi", &path, &frames).unwrap();

    // 1. 锚定旧分支 Q2-old：必须停在 a2（第 4 行），不能把挂在 a1 下的 bs1 吃进分支，
    //    否则 Pi 会把 bs1 当成 leafId 而丢掉用户刚点的 Q2-old/A2-old。
    let anchor_old = ForkAnchor {
        user_text_sha256: text_sha256_hex("Q2-old"),
        seq_hint: None,
        tail_occurrence: None,
    };
    let cut_old = fork_keep_count_pi(&path, &anchor_old, &parsed.messages, &frames).unwrap();
    assert_eq!(cut_old, 5, "不能把跨分支的 branch_summary 纳入 Q2-old 的切点");
    let old_branch = pi_copy_prefix(&path, &new_bare_uuid(), cut_old).unwrap();
    let old_lines = read_json_lines(&old_branch);
    let old_ids: Vec<&str> = old_lines
        .iter()
        .skip(1)
        .map(|v| v["id"].as_str().unwrap())
        .collect();
    assert_eq!(old_ids, ["u1", "a1", "u2", "a2"]);

    // 2. 锚定新分支 Q2-new（末轮）：剪掉废弃分支 u2/a2，只留活跃单链 u1->a1->bs1->u3->a3。
    let anchor_new = ForkAnchor {
        user_text_sha256: text_sha256_hex("Q2-new"),
        seq_hint: None,
        tail_occurrence: None,
    };
    let cut_new = fork_keep_count_pi(&path, &anchor_new, &parsed.messages, &frames).unwrap();
    assert_eq!(cut_new, usize::MAX);
    let new_branch = pi_copy_prefix(&path, &new_bare_uuid(), cut_new).unwrap();
    let new_lines = read_json_lines(&new_branch);
    let new_ids: Vec<&str> = new_lines
        .iter()
        .skip(1)
        .map(|v| v["id"].as_str().unwrap())
        .collect();
    assert_eq!(new_ids, ["u1", "a1", "bs1", "u3", "a3"]);

    // 3. 文件末尾紧跟一条跨分支 branch_summary（尚无 u3）：锚定 Q2-old 仍必须停在 a2，
    //    不能返回 usize::MAX。
    let trailing_path = dir.join("trailing_bs.jsonl");
    let trailing_body = lines[..6].join("\n") + "\n";
    std::fs::write(&trailing_path, &trailing_body).unwrap();
    let trailing_parsed = crate::history::parse_session_file("pi", &trailing_path, &frames).unwrap();
    let cut_trailing =
        fork_keep_count_pi(&trailing_path, &anchor_old, &trailing_parsed.messages, &frames)
            .unwrap();
    assert_eq!(cut_trailing, 5);
    let trailing_branch = pi_copy_prefix(&trailing_path, &new_bare_uuid(), cut_trailing).unwrap();
    let trailing_lines = read_json_lines(&trailing_branch);
    let trailing_ids: Vec<&str> = trailing_lines
        .iter()
        .skip(1)
        .map(|v| v["id"].as_str().unwrap())
        .collect();
    assert_eq!(trailing_ids, ["u1", "a1", "u2", "a2"]);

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
        seq_hint: None,
        tail_occurrence: None,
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
    db.0.lock()
        .execute(
            "INSERT INTO sessions(engine, session_id, workspace_path, file_path,
                 file_size, file_mtime_ms, title, preview, message_count)
             VALUES('pi', ?1, '/ws', ?2, 0, 0, '主会话', '', 2)",
            rusqlite::params![src_id, src_path.to_string_lossy().into_owned()],
        )
        .unwrap();

    // 第一次分叉：新 `session_info` 挂在 `si0` 之后，覆盖旧名称。
    let first = fork_session_blocking(&db, "pi", src_id, None, None).unwrap();
    let first_meta = crate::history::reader::session_meta_by_id(&db, "pi", &first.target_session_id)
        .unwrap()
        .unwrap();
    let first_lines = read_json_lines(Path::new(&first_meta.file_path));
    let first_info = first_lines.last().unwrap();
    assert_eq!(first_info["type"], "session_info");
    assert_eq!(first_info["parentId"], "si0");
    assert_eq!(first_info["name"], "主会话 (fork #1)");
    let first_info_id = first_info["id"].as_str().unwrap().to_string();
    assert_ne!(first_info_id, "si0");

    // 对分支再分叉：孙分支的 `session_info` 挂在父分支的新 `session_info` 下。
    let second = fork_session_blocking(&db, "pi", &first.target_session_id, None, None).unwrap();
    let second_meta =
        crate::history::reader::session_meta_by_id(&db, "pi", &second.target_session_id)
            .unwrap()
            .unwrap();
    let second_lines = read_json_lines(Path::new(&second_meta.file_path));
    let second_info = second_lines.last().unwrap();
    assert_eq!(second_info["type"], "session_info");
    assert_eq!(second_info["parentId"], first_info_id);
    assert_eq!(second_info["name"], "主会话 (fork #1) (fork #1)");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pi_tree_pruning_survives_parent_cycles_interleaved_off_branch_and_leading_title() {
    let dir = std::env::temp_dir().join(format!("ccgui-pi-edge-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();

    // 1. 环路保护：损坏的循环 parentId（a <-> b）绝不能死循环。
    let cycle_path = dir.join("cycle.jsonl");
    let cycle_lines = [
        pi_header("cycle-src", "/ws", "2026-12-11T02:09:00.000Z"),
        pi_user_line("a", Some("b"), "Q1", "2026-12-11T02:09:01.000Z"),
        pi_assistant_line("b", "a", "A1", "2026-12-11T02:09:02.000Z", 1765000002000),
    ];
    std::fs::write(&cycle_path, cycle_lines.join("\n") + "\n").unwrap();
    let cycle_branch = pi_copy_prefix(&cycle_path, &new_bare_uuid(), usize::MAX).unwrap();
    let cycle_out = read_json_lines(&cycle_branch);
    assert_eq!(cycle_out.len(), 3);

    // 2. 交错跨分支条目 + 前置 title 行：
    //    title -> session -> u1 -> a1 -> u2 -> a2a -> bs_off(parentId=a1) -> a2b(parentId=a2a) -> u3
    //    锚定 u2 时切点必须覆盖到 a2b，且导出时剔除 bs_off 并保留前置 title 行。
    let inter_path = dir.join("interleaved.jsonl");
    let title_line = serde_json::json!({ "type": "title", "title": "前置标题" }).to_string();
    let bs_off = serde_json::json!({
        "type": "branch_summary",
        "id": "bs_off",
        "parentId": "a1",
        "fromId": "a2a",
        "timestamp": "2026-12-11T02:09:04.500Z",
        "summary": "off branch"
    })
    .to_string();
    let inter_lines = [
        title_line,                                                                       // 0
        pi_header("inter-src", "/ws", "2026-12-11T02:09:00.000Z"),                        // 1
        pi_user_line("u1", None, "Q1", "2026-12-11T02:09:01.000Z"),                       // 2
        pi_assistant_line("a1", "u1", "A1", "2026-12-11T02:09:02.000Z", 1765000002000),   // 3
        pi_user_line("u2", Some("a1"), "Q2", "2026-12-11T02:09:03.000Z"),                 // 4
        pi_assistant_line("a2a", "u2", "A2-a", "2026-12-11T02:09:04.000Z", 1765000004000),// 5
        bs_off,                                                                           // 6
        pi_assistant_line("a2b", "a2a", "A2-b", "2026-12-11T02:09:05.000Z", 1765000005000),// 7
        pi_user_line("u3", Some("bs_off"), "Q3", "2026-12-11T02:09:06.000Z"),             // 8
    ];
    std::fs::write(&inter_path, inter_lines.join("\n") + "\n").unwrap();
    let frames = std::collections::HashSet::new();
    let parsed = crate::history::parse_session_file("pi", &inter_path, &frames).unwrap();
    let anchor = ForkAnchor {
        user_text_sha256: text_sha256_hex("Q2"),
        seq_hint: None,
        tail_occurrence: None,
    };
    let cut = fork_keep_count_pi(&inter_path, &anchor, &parsed.messages, &frames).unwrap();
    assert_eq!(cut, 8);
    let out_branch = pi_copy_prefix(&inter_path, &new_bare_uuid(), cut).unwrap();
    let out_lines = read_json_lines(&out_branch);
    assert_eq!(out_lines[0]["type"], "title");
    assert_eq!(out_lines[1]["type"], "session");
    let kept_ids: Vec<&str> = out_lines[2..]
        .iter()
        .map(|v| v["id"].as_str().unwrap())
        .collect();
    assert_eq!(kept_ids, ["u1", "a1", "u2", "a2a", "a2b"]);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pi_fork_handles_repeated_user_prompts_with_tail_occurrence_and_bad_lines() {
    let dir = std::env::temp_dir().join(format!("ccgui-pi-dup-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("2026-12-11T02-09-00-000Z_dup.jsonl");
    let lines = [
        pi_header("dup", "/ws", "2026-12-11T02:09:00.000Z"),                               // 0
        "{not valid json".to_string(),                                                     // 1 坏行容忍
        String::new(),                                                                     // 2 空行不偏移行号
        pi_user_line("u1", None, "继续", "2026-12-11T02:09:01.000Z"),                      // 3
        pi_assistant_line("a1", "u1", "R1", "2026-12-11T02:09:02.000Z", 1765000002000),    // 4
        pi_user_line("u2", Some("a1"), "继续", "2026-12-11T02:09:03.000Z"),                // 5
        pi_assistant_line("a2", "u2", "R2", "2026-12-11T02:09:04.000Z", 1765000004000),    // 6
        pi_user_line("u3", Some("a2"), "继续", "2026-12-11T02:09:05.000Z"),                // 7
        pi_assistant_line("a3", "u3", "R3", "2026-12-11T02:09:06.000Z", 1765000006000),    // 8
    ];
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();

    let frames = std::collections::HashSet::new();
    let parsed = crate::history::parse_session_file("pi", &path, &frames).unwrap();
    // 选中间那条「继续」（tail_occurrence = 1），即使 seq_hint 漂移到最后一条附近也必须精准命中。
    let anchor = ForkAnchor {
        user_text_sha256: text_sha256_hex("继续"),
        seq_hint: Some(99),
        tail_occurrence: Some(1),
    };
    let cut = fork_keep_count_pi(&path, &anchor, &parsed.messages, &frames).unwrap();
    assert_eq!(cut, 7);
    let branch = pi_copy_prefix(&path, &new_bare_uuid(), cut).unwrap();
    let msgs = crate::history::parse_session_file("pi", &branch, &frames)
        .unwrap()
        .messages;
    assert_eq!(
        msgs.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(),
        ["继续", "R1", "继续", "R2"]
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pi_fork_rejects_invalid_source_id_and_rolls_back_on_registration_failure() {
    let dir = std::env::temp_dir().join(format!("ccgui-pi-rb-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = crate::db::Db::open_at(&dir.join("app.db")).unwrap();

    // 1. 非法源会话 id 在解析阶段即被拒绝（不触盘、不查库）。
    for bad in ["../escape", "-flag", "foo.jsonl"] {
        let err = resolve_fork_plan(&db, "pi", bad, None).unwrap_err();
        assert!(err.contains("会话 id 格式不合法"), "{bad}: {err}");
    }

    // 2. 登记事务失败时必须删除已写出的分支文件并回滚 sessions / accepted_internal_frames。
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
    db.0.lock()
        .execute(
            "INSERT INTO sessions(engine, session_id, workspace_path, file_path,
                 file_size, file_mtime_ms, title, preview, message_count)
             VALUES('pi', ?1, '/ws', ?2, 0, 0, 'hello', '', 2)",
            rusqlite::params![src_id, src_path.to_string_lossy().into_owned()],
        )
        .unwrap();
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

#[test]
fn pi_fork_handles_header_only_session_and_sanitizes_multiline_session_info() {
    let dir = std::env::temp_dir().join(format!("ccgui-pi-empty-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let src_path = dir.join("2026-12-11T02-09-00-000Z_empty.jsonl");
    std::fs::write(&src_path, pi_header("empty", "/ws", "2026-12-11T02:09:00.000Z") + "\n").unwrap();

    let target = new_bare_uuid();
    let branch = pi_copy_prefix(&src_path, &target, usize::MAX).unwrap();
    // 空白标题不写无效记录。
    append_pi_session_info(&branch, "   \r\n  ").unwrap();
    assert_eq!(read_json_lines(&branch).len(), 1);

    // 多行标题会被折成单行，且空会话的 `session_info.parentId` 为 null。
    append_pi_session_info(&branch, "第一行\r\n第二行\n第三行").unwrap();
    let lines = read_json_lines(&branch);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[1]["type"], "session_info");
    assert!(lines[1]["parentId"].is_null());
    assert_eq!(lines[1]["name"], "第一行 第二行 第三行");

    let _ = std::fs::remove_dir_all(&dir);
}
