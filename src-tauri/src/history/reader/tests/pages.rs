use super::super::pages::{summary_result, OUTPUT_PREVIEW_BYTES};
use super::*;
use base64::Engine as _;

#[test]
fn swimlane_keeps_compact_dispatch_names_and_bounded_text_receipts() {
    for label in ["AgentSwarm", "spawnAgent", "spawn_subagent"] {
        let mut row = plain(1, "tool");
        row.text = label.into();
        row.result = Some(json!({ "text": "中".repeat(OUTPUT_PREVIEW_BYTES) }));
        let history = subagent_history(&[row]);
        assert_eq!(history.len(), 1, "{label}");
        let result = history[0].result.as_ref().unwrap();
        assert_eq!(result["text"], "中".repeat(OUTPUT_PREVIEW_BYTES / 3));
        assert_eq!(result["outputTruncated"], true);
    }
}

#[test]
fn session_page_restores_subagents_older_than_the_visible_page() {
    let scratch = Scratch::new();
    let path = scratch.0.join("session.jsonl");
    let db_path = scratch.0.join("app.db");
    let brief = "# Target\nReview the relay.\n# Acceptance\nRecover without toggling.";
    let mut lines = vec![
        json!({"type":"message","message":{"role":"user","content":"Review"}}),
        json!({"type":"message","message":{"role":"assistant","content":[{
            "type":"toolCall","id":"dispatch","name":"task",
            "arguments":{"tasks":[{"name":"SavedReviewer","agent":"reviewer","task":brief}]}
        }]}}),
        json!({"type":"message","message":{"role":"toolResult","toolCallId":"dispatch",
            "content":[{"type":"text","text":"Spawned"}],
            "details":{"progress":[{"id":"SavedReviewer","status":"pending"}]}
        }}),
        json!({"type":"message","message":{"role":"assistant","content":[{
            "type":"toolCall","id":"roster","name":"hub","arguments":{"op":"jobs"}
        }]}}),
        json!({"type":"message","message":{"role":"toolResult","toolCallId":"roster",
            "content":[{"type":"text","text":"Review complete"}],
            "details":{"op":"jobs","jobs":[{"id":"SavedReviewer","status":"completed"}]}
        }}),
    ];
    for i in 0..120 {
        lines.push(
            json!({"type":"message","message":{"role":"assistant","content":format!("later {i}")}}),
        );
    }
    std::fs::write(
        &path,
        lines
            .iter()
            .map(serde_json::Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
    {
        let db = crate::db::Db::open_at(&db_path).unwrap();
        db.0.lock().execute(
            "INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms,title) VALUES('omp','saved','/ws',?1,1,1,'Review')",
            rusqlite::params![path.to_string_lossy().as_ref()],
        ).unwrap();
    }
    // Reopen the DB as a fresh process would, with no frontend roster cache.
    let db = crate::db::Db::open_at(&db_path).unwrap();
    let page = load_session_page_blocking(&db, "omp", "saved", Some(100), None, false).unwrap();
    assert_eq!(page.messages.len(), 100);
    assert!(page
        .messages
        .iter()
        .all(|message| message.text.starts_with("later")));
    let wire = serde_json::to_value(&page).unwrap();
    let forced = load_session_page_blocking(&db, "omp", "saved", Some(100), None, true).unwrap();
    assert_eq!(serde_json::to_value(&forced).unwrap(), wire);
    let history = wire["subagentHistory"]
        .as_array()
        .expect("session history is independent of pagination");
    let task = history.iter().find(|row| row["text"] == "task").unwrap();
    assert_eq!(task["args"]["tasks"][0]["name"], "SavedReviewer");
    assert_eq!(task["args"]["tasks"][0]["task"], brief);
    let roster = history.iter().find(|row| row["text"] == "hub").unwrap();
    assert_eq!(
        roster["result"]["details"]["jobs"][0]["status"],
        "completed"
    );
    let older = load_session_page_blocking(&db, "omp", "saved", Some(100), page.next_before, false)
        .unwrap();
    assert!(older.messages.iter().any(|row| row.text == "task"));
}

fn plain(seq: i64, role: &str) -> Message {
    Message {
        seq,
        role: role.into(),
        ..Message::default()
    }
}

fn delegation(seq: i64) -> Message {
    let mut message = plain(seq, "tool");
    message.text = "task · worker".into();
    message.args = Some(json!({"tasks": []}));
    message
}

#[test]
fn async_status_fold_preserves_timestamps_without_closing_pending_turns() {
    let status = |seq| {
        let mut message = plain(seq, "__agent_status__");
        message.ts = Some(format!("2026-10-28T10:00:{seq:02}Z"));
        message.result = Some(json!({"details": {"jobs": [
            {"id": "Reviewer", "status": "completed"}
        ]}}));
        message
    };
    let mut task = delegation(1);
    task.ts = Some("2026-10-28T10:00:01Z".into());
    let messages = vec![
        plain(0, "user"),
        task,
        status(2),
        plain(3, "assistant"), // status must not consume the delegation's boundary
        plain(4, "user"),
        status(5),             // does not spend pending user 4
        plain(6, "assistant"), // no new delegation: not another boundary
        plain(7, "user"),      // replaces user 4 in the full fold
        status(8),
    ];
    let fold = subagent_fold(&messages);
    let seqs: Vec<_> = fold.iter().map(|(_, row)| row.seq).collect();
    assert_eq!(seqs, [0, 1, 2, 3, 5, 8, 7]);
    let task = &fold.iter().find(|(_, row)| row.seq == 1).unwrap().1;
    assert_eq!(task.ts.as_deref(), Some("2026-10-28T10:00:01Z"));
    let status = &fold.iter().find(|(_, row)| row.seq == 5).unwrap().1;
    assert_eq!(status.role, "__agent_status__");
    assert_eq!(status.ts.as_deref(), Some("2026-10-28T10:00:05Z"));
    assert_eq!(
        status.result.as_ref().unwrap()["details"]["jobs"][0]["status"],
        "completed"
    );
    for start in 0..=messages.len() {
        let cut = serde_json::to_value(subagent_history_until(&messages, &fold, start)).unwrap();
        let fresh = serde_json::to_value(subagent_history(&messages[..start])).unwrap();
        assert_eq!(cut, fresh, "start={start}");
    }
}

#[test]
fn session_page_keeps_older_async_status_and_timestamp_in_subagent_history() {
    let mut status = plain(3, "__agent_status__");
    status.ts = Some("2026-10-28T10:00:03Z".into());
    status.result = Some(json!({"details": {"jobs": [
        {"id": "Reviewer", "jobId": "Reviewer", "type": "task", "status": "failed"}
    ]}}));
    let mut messages = vec![
        plain(0, "user"),
        delegation(1),
        plain(2, "assistant"),
        status,
    ];
    messages.extend((4..124).map(|seq| plain(seq, "assistant")));
    let cached = CachedSession::untracked(ParsedSession { messages });
    let page = page_from_cached(&cached, Some(100), None);
    assert_eq!(page.messages.len(), 100);
    assert!(page
        .messages
        .iter()
        .all(|message| message.role == "assistant"));
    let wire = serde_json::to_value(&page).unwrap();
    let status = wire["subagentHistory"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["role"] == "__agent_status__")
        .unwrap();
    assert_eq!(status["ts"], "2026-10-28T10:00:03Z");
    assert_eq!(status["result"]["details"]["jobs"][0]["status"], "failed");
    assert_eq!(status["text"], "");
    let older = page_from_cached(&cached, Some(100), page.next_before);
    assert!(older.subagent_history.is_empty());
    assert!(older
        .messages
        .iter()
        .any(|row| row.role == "__agent_status__"));
}

#[test]
fn session_page_trips_the_byte_budget_instead_of_the_frame_limit() {
    let mut messages = Vec::new();
    for seq in 0..10 {
        let mut row = plain(seq, "assistant");
        // Each retained result is ~1MB: a count-only slice of ten rows
        // would hand a single IPC/WebSocket frame roughly 10MB.
        row.result = Some(json!({ "log": "x".repeat(1_000_000) }));
        messages.push(row);
    }
    let cached = CachedSession::untracked(ParsedSession { messages });
    let page = page_from_cached(&cached, Some(100), None);
    assert!(page.messages.len() >= 1 && page.messages.len() < 10);
    let bytes: usize = page.messages.iter().map(message_footprint).sum();
    assert!(
        bytes <= PAGE_BYTES_BUDGET + 1_000_100,
        "page stayed near the budget: {bytes}"
    );
    // The cut is a real cursor: the next page continues before it.
    assert_eq!(page.next_before, page.messages.first().map(|row| row.seq));
    let older = page_from_cached(&cached, Some(100), page.next_before);
    assert!(!older.messages.is_empty());
    assert!(older.messages.last().map(|row| row.seq) < page.next_before);

    // One oversized row must still come back alone, or paging stalls
    // forever on the same cursor.
    let mut huge = plain(0, "assistant");
    huge.result = Some(json!({ "log": "y".repeat(5_000_000) }));
    let cached = CachedSession::untracked(ParsedSession {
        messages: vec![huge],
    });
    let page = page_from_cached(&cached, Some(100), None);
    assert_eq!(page.messages.len(), 1);
    assert_eq!(page.next_before, None);
}

#[test]
fn budget_trimmed_page_still_reports_the_newest_usage() {
    let mut with_usage = plain(0, "assistant");
    with_usage.usage = Some(json!({ "input_tokens": 42 }));
    let mut huge = plain(1, "tool");
    huge.result = Some(json!({ "log": "z".repeat(3_000_000) }));
    let messages = vec![with_usage, huge];
    let cached = CachedSession::untracked(ParsedSession { messages });
    let page = page_from_cached(&cached, Some(100), None);
    assert_eq!(page.messages.len(), 1, "the budget keeps only the huge row");
    assert_eq!(page.latest_usage, Some(json!({ "input_tokens": 42 })));
    let wire = serde_json::to_value(&page).unwrap();
    assert_eq!(wire["latestUsage"]["input_tokens"], 42);

    // A page that carries its own usage does not repeat it.
    let page = page_from_cached(&cached, Some(100), page.next_before);
    assert!(page.messages[0].usage.is_some());
    assert_eq!(page.latest_usage, None);
    assert!(serde_json::to_value(&page)
        .unwrap()
        .get("latestUsage")
        .is_none());
}

/// Regression for oversized history pages: a turn's screenshots must
/// leave the page as short references, whether they arrived as a user
/// attachment or inside a tool result. Shipping the base64 here is what
/// made a reconnect (IPC / WebSocket) carry the whole transcript.
#[test]
fn parsed_page_payload_has_no_inline_image_bytes() {
    let dir = scratch_dir("image-payload");
    let file = dir.join("sess-1.jsonl");
    // A 1000x600 PNG: base64 is ~1MB, so a leak is unmistakable.
    let mut png = Vec::new();
    let image = image::RgbImage::from_fn(1000, 600, |x, y| {
        image::Rgb([(x % 255) as u8, (y % 255) as u8, 42])
    });
    image::DynamicImage::ImageRgb8(image)
        .write_to(std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let encoded = base64::engine::general_purpose::STANDARD.encode(&png);
    let attachment = format!("data:image/png;base64,{encoded}");
    let image_block = json!({
        "type": "image",
        "source": { "type": "base64", "media_type": "image/png", "data": encoded }
    });
    let lines = [
        json!({
            "type": "user",
            "timestamp": "2026-11-20T10:00:00.000Z",
            "message": {"role": "user", "content": [
                {"type": "text", "text": "看这张图"}, image_block.clone()
            ]}
        }),
        json!({
            "type": "assistant",
            "timestamp": "2026-11-20T10:00:01.000Z",
            "message": {"role": "assistant", "content": [
                {"type": "tool_use", "id": "tool-1", "name": "screenshot", "input": {}},
                image_block.clone()
            ]}
        }),
        json!({
            "type": "user",
            "timestamp": "2026-11-20T10:00:02.000Z",
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "tool-1", "content": [
                    {"type": "text", "text": "screenshot ready"}, image_block
                ]}
            ]}
        }),
    ];
    let body: String = lines.iter().map(|line| format!("{line}\n")).collect();
    std::fs::write(&file, body).unwrap();

    let parsed = parse_for_page("claude", &file, &HashSet::new()).unwrap();
    let wire = serde_json::to_string(&parsed.messages).unwrap();
    assert!(!wire.contains(&encoded), "raw base64 leaked into the page");
    assert!(
        !wire.contains("data:image"),
        "data URL leaked into the page"
    );
    assert!(
        wire.len() < 32 * 1024,
        "page payload stayed bounded: {}",
        wire.len()
    );

    let user = parsed
        .messages
        .iter()
        .find(|m| m.text == "看这张图")
        .unwrap();
    assert!(crate::history::images::is_ref(&user.images[0]));
    assert_eq!(
        crate::history::images::load(&user.images[0], true).unwrap(),
        attachment
    );
    let tool = parsed.messages.iter().find(|m| m.role == "tool").unwrap();
    let result = tool.result.as_ref().unwrap().to_string();
    assert!(result.contains("ccgui-image:"), "{result}");
    assert!(!result.contains(&encoded));
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn load_session_image_command_resolves_a_stored_reference() {
    let mut bytes = Vec::new();
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
        8,
        8,
        image::Rgba([1, 2, 3, 255]),
    ))
    .write_to(std::io::Cursor::new(&mut bytes), image::ImageFormat::Png)
    .unwrap();
    let data_url = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(&bytes)
    );
    let reference = crate::history::images::externalize(&data_url).unwrap();

    let generated = crate::history::reader::load_session_image(reference.clone(), Some(false))
        .await
        .unwrap();
    assert!(generated.starts_with("data:image/png;base64,"));
    let full = crate::history::reader::load_session_image(reference, Some(true))
        .await
        .unwrap();
    assert_eq!(full, data_url);
}

#[test]
fn consecutive_image_edit_turns_stay_referenced_and_bounded() {
    fn collect_refs(value: &serde_json::Value, out: &mut Vec<String>) {
        match value {
            serde_json::Value::String(text) if crate::history::images::is_ref(text) => {
                out.push(text.clone());
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    collect_refs(item, out);
                }
            }
            serde_json::Value::Object(map) => {
                for item in map.values() {
                    collect_refs(item, out);
                }
            }
            _ => {}
        }
    }

    const TURNS: usize = 6;
    let dir = scratch_dir("consecutive-images");
    let file = dir.join("session.jsonl");
    let mut lines = Vec::new();
    let mut encoded = Vec::new();

    for turn in 0..TURNS {
        let mut images = Vec::new();
        for variant in 0..3 {
            let seed = (turn * 3 + variant) as u32;
            let image = image::RgbImage::from_fn(800, 600, |x, y| {
                image::Rgb([
                    ((x + seed * 13) % 256) as u8,
                    ((y + seed * 31) % 256) as u8,
                    ((x * y + seed * 7) % 256) as u8,
                ])
            });
            let mut png = Vec::new();
            image::DynamicImage::ImageRgb8(image)
                .write_to(std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                .unwrap();
            let payload = base64::engine::general_purpose::STANDARD.encode(&png);
            images.push(payload.clone());
            encoded.push(payload);
        }

        let ts = format!("2026-11-24T10:{turn:02}:00.000Z");
        let tool_id = format!("edit-{turn}");
        lines.push(serde_json::json!({
            "type": "user",
            "timestamp": ts,
            "message": {"role": "user", "content": [
                {"type": "text", "text": format!("继续修改第 {turn} 轮")},
                {"type": "image", "source": {
                    "type": "base64", "media_type": "image/png", "data": images[0]
                }}
            ]}
        }));
        lines.push(serde_json::json!({
            "type": "assistant",
            "timestamp": ts,
            "message": {"role": "assistant", "content": [
                {"type": "text", "text": format!("应用第 {turn} 轮修改")},
                {"type": "tool_use", "id": tool_id, "name": "edit_image", "input": {}},
                {"type": "image", "source": {
                    "type": "base64", "media_type": "image/png", "data": images[1]
                }}
            ]}
        }));
        lines.push(serde_json::json!({
            "type": "user",
            "timestamp": ts,
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": tool_id, "content": [
                    {"type": "text", "text": format!("第 {turn} 轮图片已更新")},
                    {"type": "image", "source": {
                        "type": "base64", "media_type": "image/png", "data": images[2]
                    }}
                ]}
            ]}
        }));
    }

    std::fs::write(
        &file,
        lines
            .iter()
            .map(serde_json::Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();

    let parsed = parse_for_page("claude", &file, &HashSet::new()).unwrap();
    let cached = CachedSession::untracked(parsed);
    let page = page_from_cached(&cached, Some(100), None);
    assert_eq!(page.next_before, None);
    let wire = serde_json::to_string(&page).unwrap();
    assert!(
        !wire.contains("data:image"),
        "inline image leaked: {}",
        wire.len()
    );
    for payload in &encoded {
        assert!(!wire.contains(payload), "raw base64 leaked into page");
    }
    assert!(
        wire.len() < 128 * 1024,
        "page payload grew to {}",
        wire.len()
    );

    let value = serde_json::to_value(&page.messages).unwrap();
    let mut refs = Vec::new();
    collect_refs(&value, &mut refs);
    assert_eq!(refs.len(), TURNS * 3);
    assert_eq!(
        refs.iter().collect::<HashSet<_>>().len(),
        TURNS * 3,
        "each edit should keep its own content address"
    );
    for reference in refs {
        let full = crate::history::images::load(&reference, true).unwrap();
        assert!(full.starts_with("data:image/png;base64,"));
    }

    std::fs::remove_dir_all(dir).ok();
}

#[test]
#[ignore = "manual payload measurement"]
fn measure_real_session_payload() {
    let path = std::path::PathBuf::from(std::env::var("PAYLOAD_PATH").unwrap());
    let engine = std::env::var("PAYLOAD_ENGINE").unwrap_or_else(|_| "codex".into());
    let started = std::time::Instant::now();
    let parsed = parse_for_page(&engine, &path, &HashSet::new()).unwrap();
    let parse_ms = started.elapsed().as_millis();
    let wire = serde_json::to_string(&parsed.messages).unwrap();
    let images: usize = parsed.messages.iter().map(|m| m.images.len()).sum();
    println!(
        "engine={engine} parse_ms={parse_ms} messages={} images={images} refs={} data_urls={} wire_bytes={}",
        parsed.messages.len(),
        wire.matches("ccgui-image:").count(),
        wire.matches("data:image").count(),
        wire.len(),
    );
}

#[test]
fn session_page_counts_visible_rows_not_hidden_async_status() {
    // A long run of async notifications after the last visible reply must
    // not fill (or displace) the newest page: the conversation would look
    // empty until the user paged back.
    let mut messages = vec![plain(0, "user")];
    messages.extend((1..=150).map(|seq| plain(seq, "assistant")));
    messages.extend((151..=270).map(|seq| {
        let mut status = plain(seq, "__agent_status__");
        status.ts = Some(format!("2026-10-28T10:{:02}:{:02}Z", seq / 60, seq % 60));
        status.result = Some(json!({"details": {"jobs": [
            {"id": "Worker", "status": "completed"}
        ]}}));
        status
    }));
    let cached = CachedSession::untracked(ParsedSession { messages });

    let page = page_from_cached(&cached, Some(100), None);
    let visible: Vec<_> = page
        .messages
        .iter()
        .filter(|message| message.role != "__agent_status__")
        .collect();
    assert_eq!(visible.len(), 100);
    assert_eq!(visible.first().unwrap().seq, 51);
    assert!(page
        .messages
        .iter()
        .any(|message| message.role == "__agent_status__"));

    let older = page_from_cached(&cached, Some(100), page.next_before);
    let visible: Vec<_> = older
        .messages
        .iter()
        .filter(|message| message.role != "__agent_status__")
        .collect();
    assert_eq!(visible.len(), 51);
    assert_eq!(visible.first().unwrap().seq, 0);
    assert!(older.next_before.is_none());
}

    fn history_cache(messages: Vec<Message>) -> CachedSession {
        CachedSession {
            fold: subagent_fold(&messages),
            parsed: ParsedSession { messages },
            footprint: 0,
        }
    }

    #[test]
    fn serialized_task_bindings_match_across_cuts_and_reused_ids() {
        let mut rows = Vec::new();
        for (i, state) in ["running", "paused", "completed", "stopped", "failed"].iter().enumerate() {
            let seq = i as i64 * 2 + 1;
            let mut call = plain(seq, "tool");
            call.text = "Worker".into();
            call.tool_call_id = Some(format!("call-{i}"));
            call.args = Some(json!({"command":"sleep 2"}));
            if i == 4 {
                call.result = Some(json!({"isError":true,"receiptOrder":seq + 2}));
            }
            let mut report = plain(seq + 1, "__agent_status__");
            report.result = Some(json!({"claudeTask":{
                "id":"reused","run_id":format!("run-{i}"),"tool_use_id":format!("call-{i}"),
                "status":state
            }}));
            rows.extend([call, report]);
        }
        let mut across = plain(11, "tool");
        across.text = "Worker".into();
        across.tool_call_id = Some("across".into());
        rows.push(across);
        rows.extend((12..130).map(|seq| plain(seq, "assistant")));
        let mut late = plain(130, "__agent_status__");
        late.result = Some(json!({"claudeTask":{
            "id":"reused","run_id":"later","tool_use_id":"across","status":"running"
        }}));
        let mut ambiguous = plain(131, "__agent_status__");
        ambiguous.result = Some(json!({"claudeTask":{"id":"reused","status":"failed"}}));
        rows.extend([late, ambiguous]);
        let cached = history_cache(rows);
        let task_rows = |limit| {
            let page = page_from_cached(&cached, Some(limit), None);
            let wire: serde_json::Value = serde_json::from_slice(&serde_json::to_vec(&page).unwrap()).unwrap();
            wire["subagentHistory"].as_array().unwrap().iter()
                .chain(wire["messages"].as_array().unwrap())
                .filter(|row| row["role"] == "tool" || row["role"] == "__agent_status__")
                .cloned().collect::<Vec<_>>()
        };
        let small = task_rows(100);
        assert_eq!(small, task_rows(500));
        assert_eq!(small.len(), 13);
        assert_eq!(small[8]["receiptOrder"], 11);
        assert_eq!(small[9]["receiptOrder"], 10);
        assert_eq!(small[10]["toolCallId"], "across");
        assert!(small[12]["result"]["claudeTask"].get("tool_use_id").is_none());
    }

#[test]
fn codex_exits_survive_serialized_page_cuts_and_preview_removal() {
    let output = "中🦀".repeat(300);
    let success = format!("Chunk ID: test\r\nWall time: 0.1 seconds\r\nProcess exited with code 0\r\nOriginal token count: 700\r\nOutput:\r\n{output}");
    let failure = format!("Exit code: 2\nWall time: 1 seconds\nOutput:\n{output}");
    let mut rows = Vec::new();
    for (seq, receipt) in [(1, &success), (2, &failure)] {
        let mut row = plain(seq, "tool");
        row.text = "exec_command".into();
        row.args = Some(json!({"cmd":"pnpm dev"}));
        row.tool_call_id = Some(format!("call-{seq}"));
        row.result = Some(json!(receipt));
        rows.push(row);
    }
    rows.extend((3..=112).map(|seq| {
        let mut read = plain(seq, "tool");
        read.text = format!("Read · file-{seq}");
        read
    }));
    let mut cached = history_cache(rows);
    let serialize = |page: &SessionPage| {
        let bytes = serde_json::to_vec(page).unwrap();
        assert!(bytes.len() <= PAGE_BYTES_BUDGET);
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()
    };
    let full = serialize(&page_from_cached(&cached, Some(500), None));
    assert!(full["nextBefore"].is_null());
    assert_eq!(full["messages"].as_array().unwrap().len(), 112);
    assert_eq!(full["messages"][0]["result"], success);
    assert_eq!(full["messages"][1]["result"], failure);
    let page = page_from_cached(&cached, Some(100), None);
    assert_eq!(page.next_before, Some(13));
    let small = serialize(&page);
    // Leave room for both identities and their exits but neither output.
    let spare = PAGE_BYTES_BUDGET - serde_json::to_vec(&page).unwrap().len();
    cached
        .parsed
        .messages
        .last_mut()
        .unwrap()
        .text
        .push_str(&"x".repeat(spare + 1800));
    let trimmed = serialize(&page_from_cached(&cached, Some(100), None));
    for wire in [&small, &trimmed] {
        assert_eq!(wire["nextBefore"], 13);
        assert_eq!(wire["messages"].as_array().unwrap().len(), 100);
        assert_eq!(wire["subagentHistory"].as_array().unwrap().len(), 2);
        for (i, (code, state)) in [(0, "complete"), (2, "failed")].into_iter().enumerate() {
            let row = &wire["subagentHistory"][i];
            assert_eq!(row["toolCallId"], full["messages"][i]["toolCallId"]);
            assert_eq!(row["receiptOrder"], full["messages"][i]["receiptOrder"]);
            let result = &row["result"];
            assert_eq!(result["outputTruncated"], true);
            assert_eq!(result["exitCode"], code, "expected {state} after paging");
            assert!(
                small["subagentHistory"][i]["result"]["aggregatedOutput"]
                    .as_str()
                    .unwrap()
                    .len()
                    <= OUTPUT_PREVIEW_BYTES
            );
            assert!(trimmed["subagentHistory"][i]["result"]
                .get("aggregatedOutput")
                .is_none());
        }
    }
    let older = serialize(&page_from_cached(&cached, Some(100), page.next_before));
    assert_eq!(
        older["messages"].as_array().unwrap(),
        &full["messages"].as_array().unwrap()[..12]
    );

    // Structured receipts carry an explicit status as well as the exit.
    let mut rows = cached.parsed.messages;
    rows.last_mut().unwrap().text = "Read".into();
    for (i, (code, status)) in [(0, "completed"), (2, "failed")].into_iter().enumerate() {
        rows[i].result =
            Some(json!({"metadata":{"exit_code":code},"status":status,"output":output}));
    }
    let cached = history_cache(rows);
    for (limit, key) in [(100, "subagentHistory"), (500, "messages")] {
        let wire = serialize(&page_from_cached(&cached, Some(limit), None));
        for (i, (code, status)) in [(0, "completed"), (2, "failed")].into_iter().enumerate() {
            let result = &wire[key][i]["result"];
            assert_eq!(result["metadata"]["exit_code"], code);
            assert_eq!(result["status"], status);
        }
    }
}

#[test]
fn codex_summary_keeps_numeric_metadata_and_ignores_output_prose() {
    let output = "log".repeat(500);
    for key in ["exit_code", "exitCode"] {
        for code in [0, 2] {
            let result = json!({"metadata":{key:code,"unrelated":output},"output":output,"status":"completed"});
            let summary = summary_result(&result);
            assert_eq!(summary["metadata"], json!({key:code}));
            assert_eq!(summary["status"], "completed");
            assert_eq!(summary["outputTruncated"], true);
        }
    }
    for result in [
        json!(format!(
            "log\nExit code: 0\nWall time: 1 seconds\nOutput:\n{output}"
        )),
        json!(format!("Process exited with code 2\n{output}")),
        json!(format!(
            "Wall time: 1 seconds\nProcess exited with code 0\n{output}"
        )),
        json!({"metadata":{"exit_code":"0"},"output":output}),
        json!({"stdout":format!("Exit code: 2\nWall time: 1 seconds\nOutput:\n{output}")}),
        json!({"output":output}),
    ] {
        let summary = summary_result(&result);
        assert!(summary.get("exitCode").is_none() && summary.get("exit_code").is_none());
        assert!(summary.get("metadata").is_none());
    }
}

    #[test]
    fn summarized_output_is_utf8_bounded_and_the_original_is_addressable() {
        let mut call = plain(1, "tool");
        call.text = "Bash".into();
        call.tool_call_id = Some("c".into());
        let output = format!("{}🦀trailing", "中".repeat(341));
        call.result = Some(json!({"aggregatedOutput":output,"exitCode":2}));
        let cached = history_cache(vec![call, plain(2, "assistant"), plain(3, "assistant")]);
        let page = page_from_cached(&cached, Some(1), None);
        let preview = page.subagent_history[0].result.as_ref().unwrap();
        assert_eq!(preview["aggregatedOutput"], "中".repeat(341));
        assert_eq!(preview["outputTruncated"], true);
        assert_eq!(preview["exitCode"], 2);
        let original = page_from_cached(&cached, Some(1), Some(2));
        assert_eq!(original.messages[0].result.as_ref().unwrap()["aggregatedOutput"], output);
        let exact = json!({"aggregatedOutput":"🦀".repeat(256)});
        assert_eq!(summary_result(&exact), exact);
    }

    #[test]
    fn page_with_256_old_failures_fits_the_budget_and_can_reload_complete_logs() {
        let mut rows = Vec::new();
        let output = "x".repeat(32 * 1024);
        for seq in 1..=256 {
            let mut row = plain(seq, "tool");
            row.text = "Bash".into();
            row.tool_call_id = Some(format!("call-{seq}"));
            row.result = Some(json!({"aggregatedOutput":output,"isError":true}));
            rows.push(row);
        }
        rows.extend((257..=356).map(|seq| plain(seq, "assistant")));
        let cached = history_cache(rows);
        let page = page_from_cached(&cached, Some(100), None);
        assert_eq!(page.messages.len(), 100);
        assert_eq!(page.subagent_history.len(), 256);
        assert!(serde_json::to_vec(&page).unwrap().len() <= PAGE_BYTES_BUDGET);
        for row in &page.subagent_history {
            let result = row.result.as_ref().unwrap();
            assert_eq!(result["isError"], true);
            assert_eq!(result["outputTruncated"], true);
            assert!(result["aggregatedOutput"].as_str().unwrap().len() <= OUTPUT_PREVIEW_BYTES);
        }
        let full = page_from_cached(&cached, Some(1), Some(129));
        assert_eq!(full.messages[0].tool_call_id.as_deref(), Some("call-128"));
        assert_eq!(full.messages[0].result.as_ref().unwrap()["aggregatedOutput"], output);
    }

    #[test]
    fn claude_task_with_a_distant_unqualified_status_survives_the_visible_cut() {
        for status in ["running", "paused", "stopped", "completed", "failed"] {
            let mut call = plain(1, "tool");
            call.text = "Bash".into();
            call.tool_call_id = Some("call".into());
            call.args = Some(json!({"command":"sleep 1","run_in_background":true}));
            let mut started = plain(2, "__agent_status__");
            started.result = Some(json!({"claudeTask":{
                "id":"t","tool_use_id":"call","event":"started","status":"running"
            }}));
            let mut rows = vec![call, started];
            rows.extend((3..=112).map(|seq| {
                let mut row = plain(seq, "tool");
                row.text = "Read".into();
                row
            }));
            let mut update = plain(113, "__agent_status__");
            update.result = Some(json!({"claudeTask":{"id":"t","status":status}}));
            rows.push(update);
            let cached = history_cache(rows);
            let project = |limit| {
                let page = serde_json::to_value(page_from_cached(&cached, Some(limit), None)).unwrap();
                page["subagentHistory"].as_array().unwrap().iter()
                    .chain(page["messages"].as_array().unwrap())
                    .filter(|row| row["text"] != "Read").cloned().collect::<Vec<_>>()
            };
            let small = project(100);
            assert_eq!(small, project(500));
            assert_eq!(small.len(), 3);
            assert_eq!(small[0]["toolCallId"], small[1]["result"]["claudeTask"]["tool_use_id"]);
            assert_eq!(small[2]["result"]["claudeTask"]["status"], status);
        }
    }

    #[test]
    fn aggregate_budget_counts_escaping_fold_cursor_and_usage_without_losing_calls() {
        let mut rows: Vec<_> = (1..=380).map(|seq| {
            let mut row = plain(seq, "tool");
            row.text = "Bash".into();
            row.tool_call_id = Some(format!("call-{seq}"));
            row.result = Some(json!({"aggregatedOutput":"\u{0001}".repeat(1200),"status":"completed"}));
            row
        }).collect();
        rows[0].usage = Some(json!({"input_tokens":42}));
        rows.extend((381..=481).map(|seq| plain(seq, "assistant")));
        let cached = history_cache(rows);
        let page = page_from_cached(&cached, Some(100), None);
        assert_eq!(page.messages.len(), 100);
        assert_eq!(page.subagent_history.iter().filter(|m| m.role == "tool").count(), 380);
        assert!(serde_json::to_vec(&page).unwrap().len() <= PAGE_BYTES_BUDGET);
        assert_eq!(page.latest_usage.unwrap()["input_tokens"], 42);
        let mut cursor = page.next_before;
        let mut seen = page.messages.len();
        while let Some(before) = cursor {
            let older = page_from_cached(&cached, Some(500), cursor);
            assert!(serde_json::to_vec(&older).unwrap().len() <= PAGE_BYTES_BUDGET);
            assert!(!older.messages.is_empty());
            assert!(older.next_before < Some(before));
            seen += older.messages.len();
            cursor = older.next_before;
        }
        assert_eq!(seen, 481);
    }

    #[test]
    fn paged_history_keeps_old_background_bash_call_and_failure_receipt() {
        let mut bash = plain(0, "tool");
        bash.text = "bash · sleep 30".into();
        bash.tool_call_id = Some("background-bash-1".into());
        bash.args = Some(json!({"command": "sleep 30"}));
        bash.result = Some(json!({"aggregatedOutput": "Command running in background"}));
        let mut messages = vec![bash];
        let mut started = plain(1, "__agent_status__");
        started.result = Some(json!({"claudeTask": {
            "id": "bg-1", "run_id": "run1", "tool_use_id": "background-bash-1", "status": "running"
        }}));
        messages.push(started);
        messages.extend((2..=111).map(|seq| {
            let mut read = plain(seq, "tool");
            read.text = format!("Read · file-{seq}.txt");
            read.tool_call_id = Some(format!("read-{seq}"));
            read
        }));
        let mut failure = plain(112, "__agent_status__");
        failure.result = Some(json!({"claudeTask": {
            "id": "bg-1", "run_id": "run1", "status": "failed", "summary": "Exit code 1"
        }}));
        messages.push(failure);

        let fold = subagent_fold(&messages);
        let cached = CachedSession { parsed: ParsedSession { messages }, fold, footprint: 0 };
        let page = page_from_cached(&cached, Some(100), None);
        let full = page_from_cached(&cached, Some(500), None);
        assert_eq!(page.messages.iter().filter(|m| m.role != "__agent_status__").count(), 100);
        assert_eq!(full.messages.iter().filter(|m| m.role != "__agent_status__").count(), 111);

        let summarized_call = page.subagent_history.iter().find(|m| m.tool_call_id.as_deref() == Some("background-bash-1") && m.args.is_some()).expect("old Bash call identity survives pagination");
        assert_eq!(summarized_call.args.as_ref().unwrap()["command"], "sleep 30");
        assert_ne!(summarized_call.result.as_ref().and_then(|r| r.get("isError")).and_then(serde_json::Value::as_bool), Some(true));
        assert_eq!(summarized_call.result.as_ref().unwrap()["aggregatedOutput"], "Command running in background");
        let startup = page.subagent_history.iter().find(|m| m.role == "__agent_status__" && m.result.as_ref().and_then(|r| r.get("claudeTask")).and_then(|task| task.get("status")).and_then(serde_json::Value::as_str) == Some("running")).expect("startup task identity survives pagination");
        assert_eq!(startup.result.as_ref().unwrap()["claudeTask"]["tool_use_id"], "background-bash-1");
        assert_eq!(startup.result.as_ref().unwrap()["claudeTask"]["run_id"], "run1");

        let failed_tasks = |messages: &[Message]| -> Vec<serde_json::Value> {
            messages.iter().filter_map(|message| {
                let task = message.result.as_ref()?.get("claudeTask")?;
                (task.get("status").and_then(serde_json::Value::as_str) == Some("failed")).then(|| task.clone())
            }).collect()
        };
        let page_failed = failed_tasks(&page.messages);
        let full_failed = failed_tasks(&full.messages);
        assert_eq!(page_failed.len(), 1, "background failure notification survives pagination");
        assert_eq!(page_failed, full_failed, "paged failed-task state/count matches the full page");
        assert_eq!(page_failed[0]["id"], "bg-1");
        assert_eq!(page_failed[0]["run_id"], "run1");
        assert_eq!(page_failed[0]["status"], "failed");
        assert!(page_failed[0].get("tool_use_id").is_none(), "failure notification omits tool_use_id");
        assert!(full.messages.iter().any(|m| m.tool_call_id.as_deref() == Some("background-bash-1") && m.args.is_some()));
    }

/// Cutting the cached full fold at a page start must reproduce a fresh
/// fold of that prefix byte for byte — including the pending-user row
/// that the full fold spends past the cut, and one a newer user replaces
/// so it never appears in the full fold at all.
#[test]
fn truncated_fold_matches_a_fresh_prefix_fold() {
    let messages = vec![
        plain(0, "user"),      // closed by the delegation at 1
        delegation(1),         // emits user 0 + itself
        plain(2, "assistant"), // turn boundary
        plain(3, "user"),      // replaced by user 4: absent from the full fold
        plain(4, "user"),      // closed by the delegation at 5
        delegation(5),
        plain(6, "user"),      // spent past the cut by the boundary at 7
        plain(7, "thinking"),  // turn boundary, emits user 6
        plain(8, "user"),      // trailing unclosed user
        plain(9, "assistant"), // no boundary: follows a boundary, not a delegation
    ];
    let fold = subagent_fold(&messages);
    for start in 0..=messages.len() {
        let cut = serde_json::to_value(subagent_history_until(&messages, &fold, start)).unwrap();
        let fresh = serde_json::to_value(subagent_history(&messages[..start])).unwrap();
        assert_eq!(cut, fresh, "start={start}");
    }
}

#[test]
fn load_all_session_messages_returns_full_transcript_across_pages() {
    let scratch = Scratch::new();
    let path = scratch.0.join("full-export.jsonl");
    let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();

    let mut lines = vec![json!({"type":"session","id":"full-export","cwd":"/ws"})];
    for i in 0..8 {
        lines.push(json!({
            "type": "message",
            "message": { "role": "user", "content": format!("question {i}") }
        }));
        lines.push(json!({
            "type": "message",
            "message": { "role": "assistant", "content": [{ "type": "text", "text": format!("answer {i}") }] }
        }));
    }
    let body = lines
        .into_iter()
        .map(|value| value.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&path, format!("{body}\n")).unwrap();
    register_history_source(&db, "omp", "full-export", &path);

    // Timeline paging cuts at limit=4...
    let page = load_session_page_blocking(&db, "omp", "full-export", Some(4), None, false).unwrap();
    assert_eq!(page.messages.len(), 4);
    assert!(page.next_before.is_some());

    // ...while full export returns every message in order without truncation.
    let all = load_all_session_messages_blocking(
        &db,
        "omp",
        "full-export",
        "/ws",
        &path.to_string_lossy(),
    )
    .unwrap();
    assert!(load_all_session_messages_blocking(
        &db,
        "omp",
        "full-export",
        "/other",
        &path.to_string_lossy()
    )
    .is_err());
    assert_eq!(all.len(), 16);
    assert_eq!(all[0].text, "question 0");
    assert_eq!(all[15].text, "answer 7");
    assert_eq!(
        load_all_session_messages_blocking(&db, "omp", "full-export", "/ws", "old").unwrap_err(),
        "export_source_mismatch"
    );
    std::fs::write(&path, format!("{body}\n{{bad\n{body}")).unwrap();
    assert!(load_all_session_messages_blocking(
        &db,
        "omp",
        "full-export",
        "/ws",
        &path.to_string_lossy()
    )
    .is_err());
    for (engine, image) in [
        (
            "omp",
            json!({"type":"message","message":{"role":"user","content":[{"type":"image","data":"blob:sha256:missing"}]}}),
        ),
        (
            "dsh",
            json!({"type":"user/message","data":{"content":[{"type":"image_url"}]}}),
        ),
    ] {
        let header = json!({"type":"session","id":"image","cwd":"/ws"});
        let bytes = format!("{header}\n{image}\n").into_bytes();
        std::fs::write(
            &path,
            if engine == "dsh" {
                zstd::encode_all(&bytes[..], 1).unwrap()
            } else {
                bytes
            },
        )
        .unwrap();
        let rows = load_all_remote_session_messages_blocking(&db, engine, "image", &path).unwrap();
        assert_eq!(rows[0].images.len(), 1);
    }
    std::fs::write(
        &path,
        r#"{"type":"session","id":"indent","cwd":"/ws"}
{"type":"message","message":{"role":"user","content":"    code"}}"#,
    )
    .unwrap();
    let rows = load_all_remote_session_messages_blocking(&db, "omp", "indent", &path).unwrap();
    assert_eq!(rows[0].text, "    code");
}

#[test]
fn load_all_session_messages_hides_recorded_internal_frames() {
    let home = scratch_dir("full-export-frames");
    let workspace = Path::new("/ws");
    let path = home.join("session.jsonl");
    let recorded = "<CCGUI_INTERNAL_12345678>{\"pluginId\":\"bridge\"}</CCGUI_INTERNAL_12345678>";
    let unrecorded = "<CCGUI_INTERNAL_87654321>{\"pluginId\":\"other\"}</CCGUI_INTERNAL_87654321>";
    write_session(
        &path,
        workspace,
        &format!("before {recorded} after {unrecorded}"),
    );

    let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
    register_history_source(&db, "omp", "sid-1", &path);
    db.record_accepted_internal_frame_hash(
        "omp",
        "sid-1",
        &crate::history::internal_frame_hash(recorded),
        &workspace.to_string_lossy(),
    )
    .unwrap();

    let all =
        load_all_session_messages_blocking(&db, "omp", "sid-1", "/ws", &path.to_string_lossy())
            .unwrap();
    let assistant = all
        .iter()
        .find(|m| m.role == "assistant")
        .expect("assistant row");
    assert_eq!(assistant.text, format!("before  after {unrecorded}"));

    drop(db);
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn load_all_session_messages_externalizes_opencode_attachments_and_nested_tool_images() {
    let scratch = Scratch::new();
    let _home_lock = crate::paths::HOME_ENV_LOCK.lock();
    struct RestoreHome(Option<std::ffi::OsString>);
    impl Drop for RestoreHome {
        fn drop(&mut self) {
            match &self.0 {
                Some(value) => std::env::set_var("HOME", value),
                None => std::env::remove_var("HOME"),
            }
        }
    }
    let _restore = RestoreHome(std::env::var_os("HOME"));
    std::env::set_var("HOME", &scratch.0);

    let db_file = scratch.0.join("opencode.db");
    let conn = rusqlite::Connection::open(&db_file).unwrap();
    // Minimal valid 1x1 PNG encoded as base64 data URL.
    let png_data_url = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+ip1sAAAAASUVORK5CYII=";
    let user_msg = json!({"id":"msg_1","role":"user","time":{"created":1}}).to_string();
    let asst_msg = json!({"id":"msg_2","role":"assistant","time":{"created":2}}).to_string();
    let p_text = json!({"type":"text","text":"look at these"}).to_string();
    let p_img1 = json!({"type":"file","mime":"image/png","url":png_data_url}).to_string();
    let p_img2 = json!({"type":"file","mime":"image/png","url":png_data_url}).to_string();
    let p_tool = json!({
        "type": "tool",
        "tool": "inspect",
        "callID": "call_img",
        "state": {
            "input": { "screenshot": { "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+ip1sAAAAASUVORK5CYII=" } } },
            "output": "ok"
        }
    })
    .to_string();
    conn.execute_batch(
        "CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT NOT NULL, time_created INTEGER NOT NULL, data TEXT NOT NULL);
         CREATE TABLE part(id TEXT PRIMARY KEY, message_id TEXT NOT NULL, time_created INTEGER NOT NULL, data TEXT NOT NULL);",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO message VALUES('msg_1','ses_img',1,?1)",
        [&user_msg],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO message VALUES('msg_2','ses_img',2,?1)",
        [&asst_msg],
    )
    .unwrap();
    conn.execute("INSERT INTO part VALUES('p1','msg_1',1,?1)", [&p_text])
        .unwrap();
    conn.execute("INSERT INTO part VALUES('p2','msg_1',2,?1)", [&p_img1])
        .unwrap();
    conn.execute("INSERT INTO part VALUES('p3','msg_1',3,?1)", [&p_img2])
        .unwrap();
    conn.execute("INSERT INTO part VALUES('p4','msg_2',4,?1)", [&p_tool])
        .unwrap();
    drop(conn);

    let address = crate::history::opencode_db_session_path(&db_file, "ses_img");
    let app_db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
    register_history_source(&app_db, "opencode", "ses_img", &address);

    let exported = load_all_session_messages_blocking(
        &app_db,
        "opencode",
        "ses_img",
        "/ws",
        &address.to_string_lossy(),
    )
    .unwrap();
    let user = exported
        .iter()
        .find(|m| m.role == "user")
        .expect("user row");
    assert_eq!(user.images.len(), 2);
    assert!(user.images.iter().all(|img| img.starts_with("ccgui-image:")));
    assert!(user.images.iter().all(|img| !img.contains("data:image/")));

    let tool = exported
        .iter()
        .find(|m| m.role == "tool")
        .expect("tool row");
    let serialized_args = serde_json::to_string(&tool.args).unwrap();
    assert!(serialized_args.contains("ccguiImage"));
    assert!(!serialized_args.contains("iVBORw0KGgo"));
}
