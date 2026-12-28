use super::super::{search, tests::*};
use super::*;
use crate::history::parse_session_file;

#[test]
fn index_pending_parses_changed_files_only() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
    let path = write_session_file(
        &scratch,
        "s1.jsonl",
        &[claude_user_line("索引管道里的中文内容")],
    );
    register_file_session(&db, "s1", &path);

    assert_eq!(index_pending(&db).unwrap(), 1);
    assert_eq!(pending_count(&db).unwrap(), 0);
    let page = search(&db, "索引管道", None, None).unwrap();
    assert_eq!(page.hits.len(), 1);
    assert!(page.pending == 0);

    // Second pass with no change: nothing re-parses.
    assert_eq!(index_pending(&db).unwrap(), 0);

    // Appending to the file and refreshing the stat re-indexes.
    let mut lines = vec![claude_user_line("索引管道里的中文内容")];
    lines.push(claude_user_line("追加的新消息内容"));
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
    register_file_session(&db, "s1", &path);
    assert_eq!(index_pending(&db).unwrap(), 1);
    let page = search(&db, "追加的新消息", None, None).unwrap();
    assert_eq!(page.hits.len(), 1);
    // Old content stays (replace-then-insert keeps one copy).
    let count: i64 =
        db.0.lock()
            .query_row("SELECT COUNT(*) FROM session_messages", [], |r| r.get(0))
            .unwrap();
    assert_eq!(count, 2);
}

/// The index only needs text. Parsing for it must not copy a session's
/// inline images into the app-home image store: that ran for every
/// session after every scan, including ones the user never opened.
#[test]
fn indexing_does_not_copy_session_images_into_the_store() {
    use base64::Engine as _;
    use sha2::Digest as _;
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
    let seed = uuid::Uuid::new_v4();
    let image = image::RgbImage::from_fn(64, 64, |x, y| {
        image::Rgb([seed.as_bytes()[(x % 16) as usize], y as u8, 9])
    });
    let mut png = Vec::new();
    image::DynamicImage::ImageRgb8(image)
        .write_to(std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let stored = std::env::temp_dir()
        .join("ccgui-next-session-images-test")
        .join(format!("{:x}.png", sha2::Sha256::digest(&png)));
    let line = serde_json::json!({
        "type": "user",
        "timestamp": "2026-11-30T10:00:00.000Z",
        "message": {"role": "user", "content": [
            {"type": "text", "text": "索引里的图片会话"},
            {"type": "image", "source": {
                "type": "base64",
                "media_type": "image/png",
                "data": base64::engine::general_purpose::STANDARD.encode(&png)
            }}
        ]}
    })
    .to_string();
    let path = write_session_file(&scratch, "img.jsonl", &[line]);
    register_file_session(&db, "img", &path);

    assert_eq!(index_pending(&db).unwrap(), 1);
    assert_eq!(
        search(&db, "索引里的图片", None, None).unwrap().hits.len(),
        1
    );
    assert!(!stored.exists(), "indexing wrote {}", stored.display());
}

#[test]
fn reindexing_unchanged_messages_keeps_their_rows_and_ids() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
    let path = write_session_file(
        &scratch,
        "stable.jsonl",
        &[
            claude_user_line("保持不变的内容"),
            claude_assistant_line("回复不变"),
        ],
    );
    register_file_session(&db, "stable", &path);
    assert_eq!(index_pending(&db).unwrap(), 1);
    let ids_before: Vec<i64> = {
        let conn = db.0.lock();
        let mut stmt = conn
            .prepare("SELECT id FROM session_messages ORDER BY seq")
            .unwrap();
        let rows = stmt.query_map([], |r| r.get(0)).unwrap();
        rows.collect::<Result<Vec<_>, _>>().unwrap()
    };

    // Force a pass over the same content: a replace-then-insert would
    // allocate new ids (and retokenize every message in the FTS index).
    db.0.lock().execute("DELETE FROM fts_state", []).unwrap();
    assert_eq!(index_pending(&db).unwrap(), 1);
    let ids_after: Vec<i64> = {
        let conn = db.0.lock();
        let mut stmt = conn
            .prepare("SELECT id FROM session_messages ORDER BY seq")
            .unwrap();
        let rows = stmt.query_map([], |r| r.get(0)).unwrap();
        rows.collect::<Result<Vec<_>, _>>().unwrap()
    };
    assert_eq!(
        ids_after, ids_before,
        "unchanged rows must not be rewritten"
    );
}

#[test]
fn incremental_reindex_updates_changed_text_and_drops_removed_seqs() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
    let path = write_session_file(
        &scratch,
        "edit.jsonl",
        &[
            claude_user_line("第一段保持"),
            claude_assistant_line("旧内容要消失"),
            claude_user_line("最后一段保持"),
        ],
    );
    register_file_session(&db, "edit", &path);
    assert_eq!(index_pending(&db).unwrap(), 1);
    assert_eq!(search(&db, "旧内容", None, None).unwrap().hits.len(), 1);

    // Edit the middle message in place (same seq) and remove nothing yet.
    std::fs::write(
        &path,
        [
            claude_user_line("第一段保持"),
            claude_assistant_line("新内容可以搜到"),
            claude_user_line("最后一段保持"),
        ]
        .join("\n")
            + "\n",
    )
    .unwrap();
    register_file_session(&db, "edit", &path);
    assert_eq!(index_pending(&db).unwrap(), 1);
    assert!(search(&db, "旧内容", None, None).unwrap().hits.is_empty());
    assert_eq!(search(&db, "新内容", None, None).unwrap().hits.len(), 1);
    assert_eq!(search(&db, "第一段保持", None, None).unwrap().hits.len(), 1);
    assert_eq!(
        search(&db, "最后一段保持", None, None).unwrap().hits.len(),
        1
    );

    // Drop the middle message: its index row must not survive a pass.
    std::fs::write(
        &path,
        [
            claude_user_line("第一段保持"),
            claude_user_line("最后一段保持"),
        ]
        .join("\n")
            + "\n",
    )
    .unwrap();
    register_file_session(&db, "edit", &path);
    assert_eq!(index_pending(&db).unwrap(), 1);
    assert!(search(&db, "新内容", None, None).unwrap().hits.is_empty());
    assert_eq!(search(&db, "第一段保持", None, None).unwrap().hits.len(), 1);
    assert_eq!(
        search(&db, "最后一段保持", None, None).unwrap().hits.len(),
        1
    );
    let count: i64 = db
        .read()
        .query_row("SELECT COUNT(*) FROM session_messages", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 2, "only the two remaining user rows");
}

#[test]
fn a_frame_recorded_mid_parse_never_gets_indexed_as_visible() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
    let frame =
        "<CCGUI_INTERNAL_race-1>{\"note\":\"racehidden\"}</CCGUI_INTERNAL_race-1>".to_string();
    let path = write_session_file(
        &scratch,
        "race.jsonl",
        &[
            claude_user_line("可见的提问"),
            claude_assistant_line(&format!("可见的回复 {frame}")),
        ],
    );
    register_file_session(&db, "race", &path);

    // index_one's first step: the identity set this parse is derived from.
    let (accepted_frames, accepted_signature) =
        db.accepted_internal_frames("claude", "race").unwrap();
    assert!(accepted_frames.is_empty());
    let parsed = parse_session_file("claude", &path, &accepted_frames).unwrap();
    // The frame is visible in this parse — exactly the content that must
    // not be published if an identity is recorded before the write.
    assert!(parsed
        .messages
        .iter()
        .any(|message| message.text.contains("racehidden")));
    let (file_size, file_mtime_ms) = crate::history::stat_signature(&path).unwrap();
    let row = PendingSession {
        engine: "claude".into(),
        session_id: "race".into(),
        file_path: path.to_string_lossy().into_owned(),
        file_size,
        file_mtime_ms,
        message_count: 2,
    };

    // The capture validator records the frame while that parse is running:
    // insert identity + drop the fts stamp (the record path's own sequence).
    let hash = crate::history::recordable_internal_frame_hash(&frame).unwrap();
    assert!(db
        .record_accepted_internal_frame_hash("claude", "race", &hash, "/ws")
        .unwrap());

    // The stale parse is refused: nothing is published, nothing is stamped.
    assert!(!write_index(&db, &row, &parsed, &accepted_signature).unwrap());
    assert!(search(&db, "racehidden", None, None)
        .unwrap()
        .hits
        .is_empty());
    assert_eq!(pending_count(&db).unwrap(), 1, "the session stays pending");

    // The fresh pass reads the enlarged identity set and hides the frame.
    assert_eq!(index_pending(&db).unwrap(), 1);
    assert_eq!(pending_count(&db).unwrap(), 0);
    assert!(search(&db, "racehidden", None, None)
        .unwrap()
        .hits
        .is_empty());
    assert_eq!(search(&db, "可见的回复", None, None).unwrap().hits.len(), 1);
}

#[test]
fn index_pending_stamps_unparseable_file_until_file_changes() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
    let path = scratch.0.join("missing.jsonl");
    let register = |size: i64, mtime: i64| {
        db.0
                .lock()
                .execute(
                    "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, message_count)
                     VALUES('claude', 'gone', '/ws', ?1, ?2, ?3, 3)
                     ON CONFLICT(engine, session_id) DO UPDATE SET file_size=excluded.file_size,
                        file_mtime_ms=excluded.file_mtime_ms",
                    rusqlite::params![path.to_string_lossy().as_ref(), size, mtime],
                )
                .unwrap();
    };
    register(10, 10);
    // Parse fails → failure stamp: nothing indexed, nothing left pending.
    assert_eq!(index_pending(&db).unwrap(), 0);
    assert_eq!(pending_count(&db).unwrap(), 0);
    // A stable stat never retries…
    assert_eq!(index_pending(&db).unwrap(), 0);
    // …but a changed file re-pends the session for one fresh attempt.
    register(11, 11);
    assert_eq!(pending_count(&db).unwrap(), 1);
    assert_eq!(index_pending(&db).unwrap(), 0);
    assert_eq!(pending_count(&db).unwrap(), 0);
}

#[test]
fn index_pending_survives_a_head_batch_of_permanent_failures() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
    // More dead rows than one batch used to hold, inserted first so the
    // old refetch loop met them at the head of every pending query.
    for i in 0..24 {
        db.0
                .lock()
                .execute(
                    "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, message_count)
                     VALUES('claude', ?1, '/ws', ?2, 10, 10, 3)",
                    rusqlite::params![format!("dead-{i}"), scratch.0.join(format!("dead-{i}.jsonl")).to_string_lossy().as_ref()],
                )
                .unwrap();
    }
    // Good sessions behind the failures must still be indexed.
    for i in 0..4 {
        let path = write_session_file(
            &scratch,
            &format!("good-{i}.jsonl"),
            &[claude_user_line("可索引的正常内容")],
        );
        register_file_session(&db, &format!("good-{i}"), &path);
    }
    assert_eq!(index_pending(&db).unwrap(), 4);
    assert_eq!(pending_count(&db).unwrap(), 0);
    let page = search(&db, "可索引的正常内容", None, None).unwrap();
    assert_eq!(page.hits.len(), 4);
}
