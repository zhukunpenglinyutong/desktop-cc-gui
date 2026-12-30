use super::*;

#[test]
fn export_matrix_preserves_quoted_markers_but_omits_private_agy_fields() {
    let marker = crate::engine::images::AGY_IMAGE_MARKER;
    let text = format!("~~~html{marker}example\n~~~\nAfter");
    let prompt = crate::engine::images::agy_prompt_with_images(
        &text, &["a.png".into()], Path::new("/workspace"),
    );
    let question = user_message(1, &prompt, None);
    assert_eq!(question.text, text);
    assert_eq!(question.images.len(), 1);
    let body = [encode_string_field(1, "visible answer"), encode_string_field(3, "thinking"),
        encode_bytes_field(5, &encode_string_field(1, "tool result"))].concat();
    let decoded = decode_step(STEP_ASSISTANT, &encode_bytes_field(20, &body)).unwrap();
    assert_eq!(decoded.texts, ["visible answer"]);
    assert!(crate::history::extract::parse_session_bytes_for_export("agy", b"", &HashSet::new()).is_err());
}

#[test]
fn proto_walk_finds_nested_utf8() {
    // field 20 { field 1 = "你好世界 assistant reply here" }
    let inner = encode_string_field(1, "你好世界 assistant reply here");
    let outer = {
        let mut out = Vec::new();
        write_varint(&mut out, (20 << 3) | 2);
        write_varint(&mut out, inner.len() as u64);
        out.extend(inner);
        out
    };
    let texts = decode_step(STEP_ASSISTANT, &outer).unwrap().texts;
    assert!(texts.iter().any(|t| t.contains("你好世界")), "{:?}", texts);
    assert_eq!(
        pick_assistant(&texts).as_deref(),
        Some("你好世界 assistant reply here")
    );
}

fn assistant_from_body(body: &[u8]) -> Option<String> {
    let step = decode_step(STEP_ASSISTANT, &encode_bytes_field(20, body)).unwrap();
    pick_assistant(&step.texts)
}

#[test]
fn assistant_prefers_depth1_field1_and_cjk() {
    let body = [
        encode_string_field(3, "The user asked about storage plans in general terms."),
        encode_string_field(
            1,
            "An alternative answer that happens to be longer than the Chinese one.",
        ),
        encode_string_field(1, "拥有 5TB 空间说明您使用的是高阶方案。"),
        encode_bytes_field(
            5,
            &encode_string_field(1, r#"ommandLine":"for f in /tmp/feishu_*.json; do jq"#),
        ),
    ]
    .concat();
    assert_eq!(
        assistant_from_body(&body).as_deref(),
        Some("拥有 5TB 空间说明您使用的是高阶方案。")
    );
}

#[test]
fn strips_wecom_font_and_mentions() {
    assert_eq!(
        sanitize_assistant("[<font color=\"info\">完成</font>] 九思 <@Yyming>"),
        "[完成] 九思 @Yyming"
    );
    assert_eq!(
        sanitize_assistant("<font color=\"warning\">逾期</font>"),
        "逾期"
    );
}

#[test]
fn rejects_progress_status() {
    assert!(looks_like_status_ping(
        "正在拉取相关仓库的最新提交记录以查找对应成员在周五（2026-09-11）的代码与 PR 记录，请稍候..."
    ));
    assert!(looks_like_status_ping(
        "I will wait for the background fetch to complete and analyze the commits."
    ));
    assert!(looks_like_status_ping("Waiting for notification."));
    assert!(!looks_like_status_ping(
        "已按照您的要求全部调整完毕，并已推送到企微群。"
    ));
}

#[test]
fn ignores_thinking_field3() {
    let body = encode_string_field(
        3,
        "Investigating Enterprise WeChat webhook markdown support for @mentions.",
    );
    assert!(assistant_from_body(&body).is_none());
}

#[test]
fn rejects_tool_json_fragments() {
    assert!(looks_like_tool_fragment(
        r#"ommandLine":"curl -s -X POST https://project.feishu.cn/mcp"#
    ));
    assert!(looks_like_tool_fragment(
        r#"jects/fx/fx-data-server","WaitMsBeforeAsync":30000,"toolAction":"Search""#
    ));
    assert!(!looks_like_assistant(
        r#"ommandLine":"for f in /tmp/feishu_*.json; do jq -r '.try'"#
    ));
}

#[test]
fn tool_only_step_does_not_surface_nested_field1_as_reply() {
    // A step that only calls a tool has no depth-1 / field-1 reply. Field 1
    // nested deeper belongs to the tool payload (here: the content of a
    // file being written) and must not be shown as an assistant message.
    let tool = [
        encode_string_field(
            1,
            "# 设计文档\n\n本文件描述登录模块的重构方案，包括会话存储与令牌刷新。",
        ),
        encode_string_field(2, "/repo/docs/design.md"),
    ]
    .concat();
    let mut level1 = Vec::new();
    write_varint(&mut level1, (5 << 3) | 2);
    write_varint(&mut level1, tool.len() as u64);
    level1.extend(tool);
    let mut payload = Vec::new();
    write_varint(&mut payload, (20 << 3) | 2);
    write_varint(&mut payload, level1.len() as u64);
    payload.extend(level1);
    let texts = decode_step(STEP_ASSISTANT, &payload).unwrap().texts;
    assert!(texts.is_empty(), "the decoder must ignore deeper field 1");
    assert_eq!(pick_assistant(&texts), None);
}

#[test]
fn assistant_reply_with_markdown_table_survives() {
    // A reply whose table rows carry 3+ pipes used to be classified as a
    // tool fragment, dropping the ENTIRE reply from reloaded history
    // (upstream #1388). Multi-line CJK tables are prose, not tool dumps.
    let reply =
        "## 排版测试\n\n| 名称 | 类型 | 说明 |\n| --- | --- | --- |\n| 示例 | 字符串 | 演示内容 |";
    assert!(
        looks_like_assistant(reply),
        "markdown table reply must read as assistant prose"
    );
    // Single-line pipe dumps without CJK still read as tool summaries.
    assert!(looks_like_tool_fragment("col_a | col_b | col_c | col_d"));
}

#[test]
fn tool_json_is_not_treated_as_assistant() {
    let json = r#"{"DirectoryPath":"/tmp","toolAction":"Checking","toolSummary":"Check config"}"#;
    assert!(assistant_from_body(&encode_string_field(1, json)).is_none());
}

#[test]
fn malformed_or_hidden_payloads_do_not_add_empty_history_rows() {
    let frames = HashSet::new();
    for payload in [
        vec![],
        vec![0xff; 12],
        vec![0x0a, 0xff],
        encode_string_field(3, "private header"),
    ] {
        assert!(assistant_step(1, &payload, &frames).is_none());
        assert!(user_step(1, &mut std::iter::empty(), &payload).is_none());
    }
}

#[test]
fn prompt_history_precedes_step_text_and_keeps_the_original_timestamp() {
    let mut users = vec![UserTurn {
        text: "第一轮".into(),
        ts_ms: Some(123),
    }]
    .into_iter();
    let inner = encode_string_field(2, "fallback prompt");
    let mut payload = vec![];
    write_varint(&mut payload, (20 << 3) | 2);
    write_varint(&mut payload, inner.len() as u64);
    payload.extend(inner);
    let first = user_step(1, &mut users, &payload).unwrap();
    assert_eq!(first.text, "第一轮");
    assert_eq!(first.ts.as_deref(), Some("123"));
    let second = user_step(2, &mut users, &payload).unwrap();
    assert_eq!(second.text, "fallback prompt");
    assert_eq!(second.ts, None);
}

#[test]
fn export_keeps_short_replies_and_skips_tool_only_steps() {
    let scratch = crate::plugins::test_support::Scratch::new();
    let _home = crate::history::scanner::tests::HomeGuard::set(&scratch.0);
    let path = scratch.path("short.db");
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch("CREATE TABLE steps(idx INTEGER, step_type INTEGER, step_payload BLOB);")
        .unwrap();
    let tool = encode_bytes_field(5, &encode_string_field(1, "工具输出。"));
    let hidden = [
        encode_string_field(3, "内部思考内容，不能导出。"),
        encode_string_field(8, "重复副本，不能导出。"),
        tool,
    ]
    .concat();
    for (idx, body) in [
        hidden.clone(),
        [encode_string_field(1, "完成了。"), hidden].concat(),
        encode_string_field(1, "好"),
        encode_string_field(1, "OK"),
        encode_string_field(1, "✅"),
        encode_string_field(1, "🙂 done"),
    ]
    .into_iter()
    .enumerate()
    {
        conn.execute(
            "INSERT INTO steps VALUES(?1, ?2, ?3)",
            rusqlite::params![idx as i64, STEP_ASSISTANT, encode_bytes_field(20, &body)],
        )
        .unwrap();
    }
    let parsed = parse_agy_session_for_export(&path, &HashSet::new()).unwrap();
    let replies: Vec<_> = parsed.messages.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(replies, ["完成了。", "好", "OK", "✅", "🙂 done"]);
}

#[test]
fn export_rejects_malformed_steps_even_after_valid_text_or_with_a_prompt_log() {
    let scratch = crate::plugins::test_support::Scratch::new();
    let _home = crate::history::scanner::tests::HomeGuard::set(&scratch.0);
    let path = scratch.path("broken.db");
    let home = crate::engine::agy::agy_home();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("history.jsonl"),
        r#"{"conversationId":"broken","display":"logged prompt"}"#,
    )
    .unwrap();
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch("CREATE TABLE steps(idx INTEGER, step_type INTEGER, step_payload BLOB);")
        .unwrap();
    let valid = encode_string_field(1, "visible");
    conn.execute(
        "INSERT INTO steps VALUES(7, ?1, ?2)",
        rusqlite::params![STEP_ASSISTANT, encode_bytes_field(20, &valid)],
    )
    .unwrap();
    for (kind, payload) in [
        (STEP_ASSISTANT, vec![0xa2, 0x01, 9, 0x0a]),
        (STEP_ASSISTANT, encode_bytes_field(20, &[0x0a, 5, b'x'])),
        (STEP_USER, encode_bytes_field(20, &[0x12, 0x80])),
        (STEP_ASSISTANT, encode_bytes_field(20, &[0x0a, 1, 0xff])),
        (
            STEP_ASSISTANT,
            encode_bytes_field(20, &[&valid[..], &[0x1a, 2, b'x']].concat()),
        ),
        (STEP_ASSISTANT, vec![0x80]),
        (
            STEP_ASSISTANT,
            vec![
                0x10, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 2,
            ],
        ),
        (STEP_ASSISTANT, vec![0x09, 1]),
        (STEP_ASSISTANT, vec![0x0d, 1]),
        (STEP_ASSISTANT, vec![0x00, 0]),
        (STEP_ASSISTANT, vec![0x0f]),
    ] {
        conn.execute(
            "INSERT OR REPLACE INTO steps(rowid,idx,step_type,step_payload) VALUES(2,41,?1,?2)",
            rusqlite::params![kind, payload],
        )
        .unwrap();
        let error = parse_agy_session_for_export(&path, &HashSet::new())
            .err()
            .expect("malformed step must abort export");
        assert_eq!(
            error,
            format!(
                "incomplete agy transcript {} step 41: malformed protobuf payload",
                path.display()
            )
        );
    }
}

fn assistant_step(seq: i64, payload: &[u8], frames: &HashSet<String>) -> Option<Message> {
    let mut row = build_agy_session(
        Some(vec![decode_step(STEP_ASSISTANT, payload).ok()?]),
        vec![],
        frames,
    )
    .messages
    .pop()?;
    row.seq = seq;
    Some(row)
}
fn user_step(
    seq: i64,
    users: &mut impl Iterator<Item = UserTurn>,
    payload: &[u8],
) -> Option<Message> {
    let mut row = build_agy_session(
        Some(vec![decode_step(STEP_USER, payload).ok()?]),
        users.next().into_iter().collect(),
        &HashSet::new(),
    )
    .messages
    .pop()?;
    row.seq = seq;
    Some(row)
}
