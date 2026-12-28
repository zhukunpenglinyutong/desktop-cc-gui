use super::*;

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
    let texts = proto_strings(&outer);
    assert!(
        texts.iter().any(|t| t.text.contains("你好世界")),
        "{:?}",
        texts.iter().map(|t| &t.text).collect::<Vec<_>>()
    );
    assert_eq!(
        pick_assistant(&texts).as_deref(),
        Some("你好世界 assistant reply here")
    );
}

fn proto(depth: u8, field: u64, text: &str) -> ProtoText {
    ProtoText {
        depth,
        field,
        text: text.to_string(),
    }
}

#[test]
fn assistant_prefers_depth1_field1_and_cjk() {
    let texts = vec![
        proto(1, 3, "The user asked about storage plans in general terms."),
        proto(1, 1, "拥有 5TB 空间说明您使用的是高阶方案。"),
        proto(3, 1, r#"ommandLine":"for f in /tmp/feishu_*.json; do jq"#),
    ];
    assert_eq!(
        pick_assistant(&texts).as_deref(),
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
    let texts = vec![proto(
        1,
        3,
        "Investigating Enterprise WeChat webhook markdown support for @mentions.",
    )];
    assert!(pick_assistant(&texts).is_none());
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
    let texts = proto_strings(&payload);
    assert!(
        texts.iter().all(|t| t.depth != 1 || t.field != 1),
        "fixture must keep field 1 below depth 1"
    );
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
    assert!(pick_assistant(&[proto(1, 1, json)]).is_none());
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
