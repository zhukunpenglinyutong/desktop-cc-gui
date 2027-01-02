use super::*;
use crate::history::fixtures::HomeGuard;

#[test]
fn user_turns_strip_the_internal_prompt_tail() {
    // agy's history.jsonl records the effective prompt verbatim, internal
    // system/request tail included; user rows must strip it like every
    // other engine's.
    let scratch = std::env::temp_dir().join(format!("ccgui-agy-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&scratch).unwrap();
    let guard = HomeGuard::set_var("ANTIGRAVITY_HOME", &scratch);
    let id = "conv-strip-tail";
    std::fs::write(
        scratch.join("history.jsonl"),
        concat!(
            "{\"conversationId\":\"conv-strip-tail\",\"timestamp\":1,",
            "\"display\":\"hello\\n\\n[CCGUI internal system-tail]\\nprivate protocol\"}\n"
        ),
    )
    .unwrap();
    // No readable steps db: the fallback loop still surfaces user turns.
    let session = scratch.join(format!("{id}.db"));
    std::fs::write(&session, b"").unwrap();
    let parsed = parse_agy_session(&session, &HashSet::new());
    drop(guard);
    let _ = std::fs::remove_dir_all(&scratch);
    let users: Vec<&str> = parsed
        .messages
        .iter()
        .filter(|m| m.role == "user")
        .map(|m| m.text.as_str())
        .collect();
    assert_eq!(users, ["hello"]);
}

#[test]
fn parses_live_agy_conversation_if_present() {
    let _guard = crate::paths::HOME_ENV_LOCK.lock();
    let path = crate::engine::agy::agy_home()
        .join("conversations")
        .join("55541c2b-d633-420a-b1ff-39cbaf07a231.db");
    if !path.is_file() {
        return;
    }
    let parsed = parse_agy_session(&path, &HashSet::new());
    assert!(
        parsed
            .messages
            .iter()
            .any(|m| m.role == "user" && m.text.contains("飞书")),
        "users: {:?}",
        parsed
            .messages
            .iter()
            .filter(|m| m.role == "user")
            .map(|m| &m.text)
            .collect::<Vec<_>>()
    );
    assert!(
        parsed.messages.iter().all(|m| m.role != "tool"),
        "history must not dump reconstructed tool rows"
    );
    assert!(
        parsed
            .messages
            .iter()
            .all(|m| !m.text.contains("ommandLine") && !m.text.contains("WaitMsBeforeAsync")),
        "junk: {:?}",
        parsed
            .messages
            .iter()
            .map(|m| m.text.chars().take(60).collect::<String>())
            .collect::<Vec<_>>()
    );
    assert!(
        parsed
            .messages
            .iter()
            .any(|m| m.role == "assistant" && m.text.contains("飞书")),
        "roles: {:?}",
        parsed
            .messages
            .iter()
            .map(|m| (&m.role, m.text.chars().take(40).collect::<String>()))
            .collect::<Vec<_>>()
    );
    assert!(
        parsed
            .messages
            .iter()
            .all(|m| !m.text.contains("<font") && !m.text.contains("</font>")),
        "wecom tags leaked"
    );
    assert!(
        parsed.messages.iter().all(|m| {
            let t = m.text.as_str();
            !t.starts_with("The user")
                && !t.starts_with("Initial assessment")
                && !t.starts_with("Investigating ")
                && !t.starts_with("The request involves")
                && !t.starts_with("正在")
                && !t.starts_with("Waiting for")
                && !t.starts_with("I will wait")
        }),
        "thinking leaked: {:?}",
        parsed
            .messages
            .iter()
            .filter(|m| m.role == "assistant")
            .map(|m| m.text.chars().take(50).collect::<String>())
            .collect::<Vec<_>>()
    );
}

#[test]
fn recorded_frames_preserve_agy_replies_and_summary() {
    let path = std::env::temp_dir().join(format!("ccgui-agy-{}.db", uuid::Uuid::new_v4()));
    let recorded = r#"<CCGUI_INTERNAL_accepted>{"plugin":"bridge","patch":{"goal":"done"}}</CCGUI_INTERNAL_accepted>"#;
    let unrecorded = r#"<CCGUI_INTERNAL_example>{"v":1}</CCGUI_INTERNAL_example>"#;
    let visible = format!("已完成桥接验证，未记录的示例仍保留。\n{unrecorded}");
    let text = format!("{visible}\n{recorded}");
    let inner = encode_string_field(1, &text);
    let mut payload = Vec::new();
    write_varint(&mut payload, (20 << 3) | 2);
    write_varint(&mut payload, inner.len() as u64);
    payload.extend(inner);
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE steps(idx INTEGER, step_type INTEGER, step_payload BLOB);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO steps VALUES(0, ?1, ?2)",
            rusqlite::params![STEP_ASSISTANT, payload],
        )
        .unwrap();
    }
    let accepted =
        HashSet::from([crate::history::recordable_internal_frame_hash(recorded).unwrap()]);

    let parsed = crate::history::parse_session_file("agy", &path, &accepted).unwrap();
    let summary = crate::history::scan_summary_file("agy", &path, &accepted).unwrap();
    std::fs::remove_file(&path).unwrap();

    let replies: Vec<_> = parsed
        .messages
        .iter()
        .filter(|message| message.role == "assistant")
        .map(|message| message.text.as_str())
        .collect();
    assert_eq!(replies, [visible.as_str()]);
    assert_eq!(summary.preview, visible);
    assert_eq!(summary.message_count, 1);
}

#[test]
fn user_turns_fall_back_to_step_payload_without_history_jsonl() {
    // Newer agy builds do not write history.jsonl; the STEP_USER payload
    // (depth 1 / field 2) is then the only record of the prompt. Without
    // the fallback every user row disappears on reload (upstream #1388).
    let scratch = std::env::temp_dir().join(format!("ccgui-agy-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&scratch).unwrap();
    let guard = HomeGuard::set_var("ANTIGRAVITY_HOME", &scratch);
    // No history.jsonl in scratch on purpose.
    let payload = {
        let inner = encode_string_field(2, "第一轮提问");
        let mut blob = Vec::new();
        write_varint(&mut blob, (20 << 3) | 2);
        write_varint(&mut blob, inner.len() as u64);
        blob.extend(inner);
        blob
    };
    let path = scratch.join("conv-fallback.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE steps(idx INTEGER, step_type INTEGER, step_payload BLOB);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO steps VALUES(0, ?1, ?2)",
            rusqlite::params![STEP_USER, payload],
        )
        .unwrap();
    }
    let parsed = parse_agy_session(&path, &HashSet::new());
    drop(guard);
    std::fs::remove_dir_all(&scratch).unwrap();
    let users: Vec<&str> = parsed
        .messages
        .iter()
        .filter(|m| m.role == "user")
        .map(|m| m.text.as_str())
        .collect();
    assert_eq!(users, ["第一轮提问"]);
}

#[test]
fn multi_turn_steps_parse_into_ordered_messages() {
    // Real agy 1.2.x layout: alternating STEP_USER (field 2) and
    // STEP_ASSISTANT (field 1, plus a field 8 copy) rows in one db.
    let payload = |step_type, fields: Vec<Vec<u8>>| {
        // One wrapper level, matching real agy STEP_USER payloads
        // (user text is recorded at walk depth 1 / field 2).
        let mut blob = Vec::new();
        for f in fields {
            write_varint(&mut blob, (20 << 3) | 2);
            write_varint(&mut blob, f.len() as u64);
            blob.extend(f);
        }
        (step_type, blob)
    };
    let assistant = |text: &str| {
        let mut blob = Vec::new();
        let inner = encode_string_field(1, text);
        write_varint(&mut blob, (20 << 3) | 2);
        write_varint(&mut blob, inner.len() as u64);
        blob.extend(inner);
        blob
    };
    let steps = vec![
        payload(STEP_USER, vec![encode_string_field(2, "第一轮提问")]),
        (
            STEP_ASSISTANT,
            assistant("这是第一轮的中文回复内容，字数足够通过过滤。"),
        ),
        payload(STEP_USER, vec![encode_string_field(2, "第二轮提问")]),
        (
            STEP_ASSISTANT,
            assistant("这是第二轮的中文回复内容，字数足够通过过滤。"),
        ),
        payload(STEP_USER, vec![encode_string_field(2, "第三轮提问")]),
        (
            STEP_ASSISTANT,
            assistant("这是第三轮的中文回复内容，字数足够通过过滤。"),
        ),
    ];
    let scratch = crate::history::fixtures::Scratch::new();
    let _guard = HomeGuard::set_var("ANTIGRAVITY_HOME", &scratch.0);
    std::fs::write(
        scratch.path("history.jsonl"),
        r#"{"conversationId":"partial","display":"第二轮提问","timestamp":2}"#,
    )
    .unwrap();
    let path = scratch.path("partial.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE steps(idx INTEGER, step_type INTEGER, step_payload BLOB);",
        )
        .unwrap();
        for (i, (step_type, blob)) in steps.iter().enumerate() {
            conn.execute(
                "INSERT INTO steps VALUES(?1, ?2, ?3)",
                rusqlite::params![i as i64, step_type, blob],
            )
            .unwrap();
        }
    }
    let parsed = parse_agy_session(&path, &HashSet::new());
    let strict = read_agy_session(&path, &HashSet::new(), true).unwrap();
    assert_eq!(
        serde_json::to_value(&strict.messages).unwrap(),
        serde_json::to_value(&parsed.messages).unwrap()
    );
    std::fs::remove_file(&path).unwrap();
    let roles: Vec<(&str, &str)> = parsed
        .messages
        .iter()
        .map(|m| (m.role.as_str(), m.text.as_str()))
        .collect();
    assert_eq!(
        roles,
        [
            ("user", "第一轮提问"),
            ("assistant", "这是第一轮的中文回复内容，字数足够通过过滤。"),
            ("user", "第二轮提问"),
            ("assistant", "这是第二轮的中文回复内容，字数足够通过过滤。"),
            ("user", "第三轮提问"),
            ("assistant", "这是第三轮的中文回复内容，字数足够通过过滤。"),
        ]
    );
}

#[test]
fn user_message_extracts_image_attachments_and_strips_internal_tails() {
    // Real send order: effective_prompt appends the internal tail first,
    // then build_command appends the image block after it.
    let raw = crate::engine::images::agy_prompt_with_images(
        "请分析这两张截图\n\n[CCGUI internal system-tail]\nsystem context",
        &["/tmp/a.png".to_string(), "/tmp/b.jpg".to_string()],
        Path::new("/tmp/ws"),
    );
    let msg = user_message(1, &raw, Some(1700000000000));
    assert_eq!(msg.seq, 1);
    assert_eq!(msg.role, "user");
    assert_eq!(msg.text, "请分析这两张截图");
    assert_eq!(msg.ts.as_deref(), Some("1700000000000"));
    assert_eq!(msg.images, vec!["/tmp/a.png", "/tmp/b.jpg"]);
}

#[test]
fn image_only_prompt_survives_history_jsonl_trim() {
    // An image-only send puts the marker at the very start of the prompt,
    // and load_user_turns trims each history.jsonl row — eating the
    // marker's leading blank lines.
    let scratch = std::env::temp_dir().join(format!("ccgui-agy-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&scratch).unwrap();
    let guard = HomeGuard::set_var("ANTIGRAVITY_HOME", &scratch);
    let prompt = crate::engine::images::agy_prompt_with_images(
        "",
        &["/tmp/a.png".to_string()],
        Path::new("/tmp/ws"),
    );
    let row = serde_json::json!({
        "display": prompt,
        "timestamp": 1,
        "conversationId": "conv-image-only",
    });
    std::fs::write(scratch.join("history.jsonl"), format!("{row}\n")).unwrap();
    let path = scratch.join("conv-image-only.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE steps(idx INTEGER, step_type INTEGER, step_payload BLOB);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO steps VALUES(0, ?1, ?2)",
            rusqlite::params![STEP_USER, Vec::<u8>::new()],
        )
        .unwrap();
    }
    let parsed = parse_agy_session(&path, &HashSet::new());
    drop(guard);
    std::fs::remove_dir_all(&scratch).unwrap();
    let user = parsed
        .messages
        .iter()
        .find(|m| m.role == "user")
        .expect("user row");
    assert_eq!(user.text, "");
    assert_eq!(user.images, vec!["/tmp/a.png"]);
}

#[test]
fn review_export_agy_partial_log_keeps_short_first_question_in_chat() {
    let scratch = crate::history::fixtures::Scratch::new();
    let _guard = HomeGuard::set_var("ANTIGRAVITY_HOME", &scratch.0);
    std::fs::write(
        scratch.path("history.jsonl"),
        r#"{"conversationId":"partial","display":"你好","timestamp":1}"#,
    )
    .unwrap();
    let path = scratch.path("partial.db");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE steps(idx INTEGER, step_type INTEGER, step_payload BLOB);")
        .unwrap();
    for (index, (kind, field, text)) in [
        (STEP_USER, 2, "你好"),
        (
            STEP_ASSISTANT,
            1,
            "这是第一轮的中文回复内容，字数足够通过过滤。",
        ),
        (STEP_USER, 2, "第二轮提问"),
        (
            STEP_ASSISTANT,
            1,
            "这是第二轮的中文回复内容，字数足够通过过滤。",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let inner = encode_string_field(field, text);
        let mut blob = Vec::new();
        write_varint(&mut blob, (20 << 3) | 2);
        write_varint(&mut blob, inner.len() as u64);
        blob.extend(inner);
        db.execute(
            "INSERT INTO steps VALUES(?1, ?2, ?3)",
            rusqlite::params![index as i64, kind, blob],
        )
        .unwrap();
    }
    drop(db);
    let parsed = parse_agy_session(&path, &HashSet::new());
    let prompts: Vec<_> = parsed
        .messages
        .iter()
        .filter(|m| m.role == "user")
        .map(|m| m.text.as_str())
        .collect();
    assert_eq!(prompts, ["你好", "第二轮提问"]);
    let strict = read_agy_session(&path, &HashSet::new(), true).unwrap();
    assert_eq!(strict.messages.len(), 4);
    assert_eq!(strict.messages[0].text, "你好");
    assert_eq!(strict.messages[2].text, "第二轮提问");

    // With a complete log the original prompt wins, including code indentation.
    std::fs::write(
        scratch.path("history.jsonl"),
        r#"{"conversationId":"partial","display":"    你好\n    第二行","timestamp":1}
{"conversationId":"partial","display":"第二轮提问","timestamp":2}"#,
    )
    .unwrap();
    let strict = read_agy_session(&path, &HashSet::new(), true).unwrap();
    assert_eq!(strict.messages[0].text, "    你好\n    第二行");
}

#[test]
fn acp_mixed_and_image_only_turns_survive_reload_and_strict_export() {
    let scratch = crate::history::fixtures::Scratch::new();
    let _guard = HomeGuard::set_var("ANTIGRAVITY_HOME", &scratch.0);
    let ws = scratch.path("ws");
    let img1 = ws.join("one.png");
    let img2 = ws.join("two.jpg");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(&img1, b"png").unwrap();
    std::fs::write(&img2, b"jpg").unwrap();

    let mixed = crate::engine::images::agy_acp_text_with_image_refs(
        "请描述这两张图",
        &[
            img1.to_string_lossy().into_owned(),
            "two.jpg".to_string(),
        ],
        &ws,
    );
    let image_only = crate::engine::images::agy_acp_text_with_image_refs(
        "",
        &[img1.to_string_lossy().into_owned()],
        &ws,
    );

    let path = scratch.path("acp-images.db");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE steps(idx INTEGER, step_type INTEGER, step_payload BLOB);")
        .unwrap();
    for (index, (kind, field, text)) in [
        (STEP_USER, 2, mixed.as_str()),
        (
            STEP_ASSISTANT,
            1,
            "第一轮收到图文消息并返回完整的中文回复内容。",
        ),
        (STEP_USER, 2, image_only.as_str()),
        (
            STEP_ASSISTANT,
            1,
            "第二轮收到纯图消息并返回完整的中文回复内容。",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let inner = encode_string_field(field, text);
        let mut blob = Vec::new();
        write_varint(&mut blob, (20 << 3) | 2);
        write_varint(&mut blob, inner.len() as u64);
        blob.extend(inner);
        db.execute(
            "INSERT INTO steps VALUES(?1, ?2, ?3)",
            rusqlite::params![index as i64, kind, blob],
        )
        .unwrap();
    }
    drop(db);

    let expected_img1 = img1.to_string_lossy().into_owned();
    let expected_img2 = img2.to_string_lossy().into_owned();

    // Tolerant history reload
    let parsed = parse_agy_session(&path, &HashSet::new());
    assert_eq!(parsed.messages.len(), 4);
    assert_eq!(parsed.messages[0].role, "user");
    assert_eq!(parsed.messages[0].text, "请描述这两张图");
    assert_eq!(parsed.messages[0].images, vec![expected_img1.clone(), expected_img2.clone()]);
    assert_eq!(parsed.messages[2].role, "user");
    assert_eq!(parsed.messages[2].text, "");
    assert_eq!(parsed.messages[2].images, vec![expected_img1.clone()]);

    // Strict export path
    let strict = read_agy_session(&path, &HashSet::new(), true).unwrap();
    assert_eq!(strict.messages.len(), 4);
    assert_eq!(strict.messages[0].text, "请描述这两张图");
    assert_eq!(strict.messages[0].images, vec![expected_img1.clone(), expected_img2]);
    assert_eq!(strict.messages[2].text, "");
    assert_eq!(strict.messages[2].images, vec![expected_img1]);
}
