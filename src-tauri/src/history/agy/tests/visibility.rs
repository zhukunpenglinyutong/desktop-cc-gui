use super::*;
use crate::history::fixtures::HomeGuard;

#[test]
fn user_turns_strip_the_internal_prompt_tail() {
    let _guard = crate::paths::HOME_ENV_LOCK.lock();
    // agy's history.jsonl records the effective prompt verbatim, internal
    // system/request tail included; user rows must strip it like every
    // other engine's.
    let scratch = std::env::temp_dir().join(format!("ccgui-agy-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&scratch).unwrap();
    let previous = std::env::var_os("ANTIGRAVITY_HOME");
    std::env::set_var("ANTIGRAVITY_HOME", &scratch);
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
    match previous {
        Some(value) => std::env::set_var("ANTIGRAVITY_HOME", value),
        None => std::env::remove_var("ANTIGRAVITY_HOME"),
    }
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
    let _guard = crate::paths::HOME_ENV_LOCK.lock();
    // Newer agy builds do not write history.jsonl; the STEP_USER payload
    // (depth 1 / field 2) is then the only record of the prompt. Without
    // the fallback every user row disappears on reload (upstream #1388).
    let scratch = std::env::temp_dir().join(format!("ccgui-agy-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&scratch).unwrap();
    let previous = std::env::var_os("ANTIGRAVITY_HOME");
    std::env::set_var("ANTIGRAVITY_HOME", &scratch);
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
    match previous {
        Some(value) => std::env::set_var("ANTIGRAVITY_HOME", value),
        None => std::env::remove_var("ANTIGRAVITY_HOME"),
    }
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
    ];
    let path = std::env::temp_dir().join(format!("ccgui-agy-{}.db", uuid::Uuid::new_v4()));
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
    let _guard = crate::paths::HOME_ENV_LOCK.lock();
    // An image-only send puts the marker at the very start of the prompt,
    // and load_user_turns trims each history.jsonl row — eating the
    // marker's leading blank lines.
    let scratch = std::env::temp_dir().join(format!("ccgui-agy-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&scratch).unwrap();
    let previous = std::env::var_os("ANTIGRAVITY_HOME");
    std::env::set_var("ANTIGRAVITY_HOME", &scratch);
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
    match previous {
        Some(value) => std::env::set_var("ANTIGRAVITY_HOME", value),
        None => std::env::remove_var("ANTIGRAVITY_HOME"),
    }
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
fn agent_provenance_with_image_fixture_is_checked_after_annotation_split() {
    let id = "e2bc8148-cdac-4828-a9a5-2f2f1280fd0c";
    let frame = format!("\n\n<!-- ccgui:agent-start:{id} -->\n## Agent Role and Instructions\n\nAgent Name: Bot\n\nprivate instructions");
    let prompt = format!(
        "  请看截图{frame}\n<!-- ccgui:agent-end:{id}:{} -->",
        frame.encode_utf16().count()
    );
    let accepted = HashSet::from([format!(
        "agent:{}",
        crate::history::extract::agent_prompt_hash(&prompt)
    )]);
    let raw = crate::engine::images::agy_prompt_with_images(
        &format!("{prompt}\n\n[CCGUI internal request-tail]\nplugin private"),
        &["/tmp/a.png".into()],
        Path::new("/tmp/ws"),
    );
    let row = recorded_user_message(1, &raw, None, &accepted);
    assert_eq!(row.text, "  请看截图");
    assert_eq!(row.images, ["/tmp/a.png"]);
    let quoted = recorded_user_message(1, &format!("Example:\n{raw}"), None, &accepted);
    assert!(quoted.text.contains("private instructions"));
}

#[test]
fn recorded_agent_prompt_round_trips_through_persistence_and_agy_loader() {
    let _guard = crate::paths::HOME_ENV_LOCK.lock();
    struct RestoreHome(Option<std::ffi::OsString>);
    impl Drop for RestoreHome {
        fn drop(&mut self) {
            match &self.0 {
                Some(value) => std::env::set_var("ANTIGRAVITY_HOME", value),
                None => std::env::remove_var("ANTIGRAVITY_HOME"),
            }
        }
    }
    let previous = RestoreHome(std::env::var_os("ANTIGRAVITY_HOME"));
    let scratch = std::env::temp_dir().join(format!("ccgui-agy-agent-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&scratch).unwrap();
    std::env::set_var("ANTIGRAVITY_HOME", &scratch);

    let id = "e2bc8148-cdac-4828-a9a5-2f2f1280fd0c";
    let frame = format!("\n\n<!-- ccgui:agent-start:{id} -->\n## Agent Role and Instructions\n\nAgent Name: Bot\n\nprivate instructions");
    let prompt = format!(
        "  请看截图{frame}\n<!-- ccgui:agent-end:{id}:{} -->",
        frame.encode_utf16().count()
    );
    let with_image = crate::engine::images::agy_prompt_with_images(
        &prompt,
        &["/tmp/a.png".into()],
        Path::new("/tmp/ws"),
    );
    let history =
        serde_json::json!({"display":with_image,"timestamp":1,"conversationId":"conv-agent"});
    std::fs::write(scratch.join("history.jsonl"), format!("{history}\n")).unwrap();

    let registry = crate::db::Db::open_at(&scratch.join("app.db")).unwrap();
    let identity = format!(
        "agent:{}",
        crate::history::extract::agent_prompt_hash(&prompt)
    );
    registry
        .record_accepted_internal_frame_hash("agy", "conv-agent", &identity, "/tmp/ws")
        .unwrap();
    let (accepted, _) = registry
        .accepted_internal_frames("agy", "conv-agent")
        .unwrap();
    assert!(
        accepted.contains(&identity),
        "the accepted identity survives the app database round trip"
    );

    let transcript = scratch.join("conv-agent.db");
    let conn = rusqlite::Connection::open(&transcript).unwrap();
    conn.execute_batch("CREATE TABLE steps(idx INTEGER, step_type INTEGER, step_payload BLOB);")
        .unwrap();
    drop(conn);
    let parsed = super::parse_agy_session(&transcript, &accepted);
    assert_eq!(parsed.messages.len(), 1);
    assert_eq!(parsed.messages[0].text, "  请看截图");
    assert_eq!(parsed.messages[0].images, ["/tmp/a.png"]);
    assert!(!parsed.messages[0].text.contains("private instructions"));

    drop(registry);
    drop(previous);
    std::fs::remove_dir_all(scratch).unwrap();
}
