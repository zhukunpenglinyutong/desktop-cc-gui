use super::*;
use crate::engine::{tool_call_message_with_id, tool_result_patch_with_id};

fn opencode_history(ws: &Workspace, session: &str, ms: i64) -> PathBuf {
    let path = ws.0.join("opencode.db");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
         CREATE TABLE part(id TEXT PRIMARY KEY, message_id TEXT, time_created INTEGER, data TEXT);",
    ).unwrap();
    for (i, role, part) in [
        (
            2,
            "assistant",
            json!({"type":"tool","tool":"write","callID":"call","state":{"status":"completed"}}),
        ),
        (1, "user", json!({"type":"text","text":PROMPT})),
    ] {
        let message = json!({"role":role,"time":{"created":ms}});
        db.execute(
            "INSERT INTO message VALUES(?1,?2,?1,?3)",
            rusqlite::params![i, session, message.to_string()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO part VALUES(?1,?1,?1,?2)",
            rusqlite::params![i, part.to_string()],
        )
        .unwrap();
    }
    history::opencode_db_session_path(&path, session)
}

fn transcript(ws: &Workspace, engine: &str, session: &str, ms: i64) -> PathBuf {
    let path = ws.0.join("history.jsonl");
    let rows = match engine {
        "claude" | "qoder" => vec![
            claude_prompt(FIRST),
            json!({"type":"assistant","message":{"role":"assistant","content":[
                {"type":"tool_use","name":"Write","id":"call","input":{}}
            ]}}),
        ],
        "codex" => vec![
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"native"}}),
            json!({"type":"response_item","timestamp":FIRST,"payload":{"type":"message","role":"user",
                "content":[{"type":"input_text","text":PROMPT}]}}),
            json!({"type":"event_msg","payload":{"type":"turn_aborted","turn_id":"native"}}),
        ],
        "opencode" => return opencode_history(ws, session, ms),
        "pi" | "omp" | "minimax" => vec![
            json!({"type":"message","timestamp":FIRST,"message":{"role":"user","timestamp":ms,
                "content":[{"type":"text","text":PROMPT}]}}),
            json!({"type":"message","timestamp":FIRST,"message":{"role":"assistant","timestamp":ms,
                "content":[{"type":"toolCall","id":"call","name":"write","arguments":{}}]}}),
        ],
        "kimi" => vec![
            json!({"type":"turn.prompt","time":ms,"input":PROMPT}),
            json!({"type":"context.append_loop_event","event":{"type":"content.part",
                "part":{"type":"tool_call","id":"call","name":"write_file"}}}),
        ],
        "grok" => vec![
            json!({"type":"user","created_at":FIRST,"content":PROMPT}),
            json!({"type":"assistant","tool_calls":[{"id":"call","function":{"name":"write_file"}}]}),
        ],
        "codebuddy" => vec![
            json!({"type":"message","timestamp":ms,"role":"user","content":[{"type":"input_text","text":PROMPT}]}),
            json!({"type":"function_call","call_id":"call","name":"Write"}),
        ],
        "dsh" => {
            let row = json!({"type":"user/message","time":ms,"data":{"content":PROMPT}});
            fs::write(
                &path,
                zstd::encode_all(format!("{row}\n").as_bytes(), 1).unwrap(),
            )
            .unwrap();
            return path;
        }
        "agy" => {
            // AGY exposes visible steps, without native tool receipts.
            let path = ws.0.join("history.db");
            rusqlite::Connection::open(&path)
                .unwrap()
                .execute_batch("CREATE TABLE steps(step_type INTEGER, payload BLOB)")
                .unwrap();
            return path;
        }
        _ => unreachable!(),
    };
    let mut out = File::create(&path).unwrap();
    for row in rows {
        writeln!(out, "{row}").unwrap();
    }
    path
}

fn check_engine(engine: &str, native: bool, can_restore: bool) {
    let ws = Workspace::new();
    let mut turn = ws.turn();
    turn.engine = engine.into();
    turn.started_at_ms = history::parse_ts_ms_str(FIRST).unwrap();
    let session = match engine {
        "dsh" => "session-06bc6ebb-33c1-481d-bc29-516638052413",
        "opencode" => "ses_test",
        "minimax" => "mvs_test",
        _ => "06bc6ebb-33c1-481d-bc29-516638052413",
    };
    let support = crate::engine::fork::fork_support(engine);
    assert_eq!(support.is_some(), native);
    if let Some(support) = support {
        assert!((support.source_id_ok)(session));
        let branch = (support.target_id)();
        assert_eq!(branch.starts_with("session-"), engine == "dsh");
        assert!((support.source_id_ok)(&branch));
    }
    let path = transcript(&ws, engine, session, turn.started_at_ms);
    turn.db.0.lock().execute(
        "INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms)
         VALUES(?1,?2,?3,?4,0,0)",
        rusqlite::params![engine, session, ws.0.to_str(), path.to_str()],
    ).unwrap();
    let file = ws.0.join("edit.txt");
    fs::write(&file, "original").unwrap();
    let args = json!({"filePath":"edit.txt","content":"edited"});
    tools::observe(
        &mut turn,
        &tool_call_message_with_id("write", Some(&args), Some("call")),
    );
    fs::write(&file, "edited").unwrap();
    tools::observe(
        &mut turn,
        &tool_result_patch_with_id("write", Some(&json!({"status":"completed"})), Some("call")),
    );
    if engine == "codex" {
        turn.codex_turn_id = Some("native".into());
    }
    persistence::save(&turn, session, &ws.0).unwrap();
    let live = SnapshotAnchor {
        live_turn_id: Some(turn.live_turn_id.clone()),
        transcript_timestamp: None,
        ..anchor(FIRST)
    };
    let plan = preview(&turn.db, &ws.0, engine, session, &ws.0, &live).unwrap();
    assert_eq!(plan.available, can_restore);
    assert!(
        !preview(&turn.db, &ws.0, engine, session, &ws.0, &anchor(SECOND))
            .unwrap()
            .available
    );
    let ts = match engine {
        "opencode" | "minimax" | "kimi" | "codebuddy" | "dsh" => turn.started_at_ms.to_string(),
        _ => FIRST.into(),
    };
    let report = restore(
        &turn.db,
        &ws.0,
        engine,
        session,
        &ws.0,
        &anchor(&ts),
        &["edit.txt".into()],
    )
    .unwrap();
    if can_restore {
        assert_eq!(plan.transcript_timestamp.as_deref(), Some(ts.as_str()));
        assert_eq!(plan.files, ["edit.txt"]);
        assert_eq!(report.reverted, ["edit.txt"]);
        assert_eq!(fs::read(file).unwrap(), b"original");
    } else {
        assert!(plan.transcript_timestamp.is_none());
        assert!(plan.files.is_empty());
        assert_eq!(report.conflicts, ["edit.txt"]);
        assert_eq!(fs::read(file).unwrap(), b"edited");
    }
}

#[test]
fn a_tool_id_cannot_override_the_codex_turn_id() {
    let ws = Workspace::new();
    let mut turn = ws.turn();
    turn.engine = "codex".into();
    turn.codex_turn_id = Some("expected".into());
    write(&mut turn, &ws.0, "edited", "new");
    let call = turn.tool_call_ids.iter().next().unwrap();
    ws.append_transcript(&turn.db, "codex", "source", &[
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"different"}}),
        json!({"type":"response_item","timestamp":FIRST,"payload":{"type":"message","role":"user",
            "content":[{"type":"input_text","text":PROMPT}]}}),
        json!({"type":"response_item","payload":{"type":"function_call","name":"write","call_id":call,"arguments":"{}"}}),
    ]);
    assert!(captured_turn_key(&turn, "source").is_none());
}

macro_rules! engine_cases {
    ($($engine:ident: ($native:literal, $restore:literal)),+ $(,)?) => {$(
        #[test]
        fn $engine() {
            check_engine(stringify!($engine), $native, $restore);
        }
    )+};
}

// Native prefix fork and file attribution are independent capabilities.
engine_cases! {
    claude: (true, true), codex: (true, true), opencode: (false, true),
    pi: (false, true), omp: (false, true), kimi: (false, true),
    minimax: (false, true), qoder: (false, true), grok: (false, true),
    codebuddy: (false, true), dsh: (true, false), agy: (false, false),
}

#[test]
fn repeated_or_cancelled_receipts_cannot_authorize_a_different_write() {
    let ws = Workspace::new();
    let mut turn = ws.turn();
    let start = |id: &str, path: &str, text: &str| {
        tool_call_message_with_id(
            "write",
            Some(&json!({"path":path,"content":text})),
            Some(id),
        )
    };
    let done = |id: &str, status: &str| {
        tool_result_patch_with_id("write", Some(&json!({"status":status})), Some(id))
    };
    for path in ["keep", "cancel", "late", "reused", "changed"] {
        tools::observe(&mut turn, &start(path, path, "new"));
        fs::write(ws.0.join(path), "new").unwrap();
    }
    tools::observe(&mut turn, &start("keep", "keep", "new"));
    tools::observe(&mut turn, &start("changed", "changed", "different"));
    tools::observe(&mut turn, &start("reused", "other", "new"));
    fs::write(ws.0.join("other"), "new").unwrap();
    for id in ["changed", "reused", "late", "keep", "keep"] {
        tools::observe(&mut turn, &done(id, "completed"));
    }
    tools::observe(&mut turn, &done("late", "failed"));
    tools::observe(&mut turn, &done("cancel", "aborted"));
    ws.save(&mut turn, "source", FIRST);
    let result = preview_source(&ws, &turn);
    assert_eq!(result.files, ["keep"]);
    assert_eq!(
        result.conflicts,
        ["cancel", "changed", "late", "other", "reused"]
    );
}

#[test]
fn qoder_missing_id_does_not_shift_the_next_receipt() {
    let ws = Workspace::new();
    let turn = ws.turn();
    ws.append_transcript(
        &turn.db,
        "qoder",
        "source",
        &[
            claude_prompt(FIRST),
            json!({"type":"assistant","message":{"role":"assistant","content":[
                {"type":"tool_use","name":"Read"},
                {"type":"tool_use","name":"Write","id":"write-2"}
            ]}}),
            json!({"type":"user","toolUseResult":{},"message":{"content":[
                {"type":"tool_result","tool_use_id":"write-2","content":"written"}
            ]}}),
        ],
    );
    let parsed =
        history::parse_session_file("qoder", &ws.0.join("source.jsonl"), &HashSet::new()).unwrap();
    let rows = parsed.messages;
    assert_eq!(rows.len(), 3);
    assert!(rows[1].tool_call_id.is_none() && rows[1].result.is_none());
    assert_eq!(rows[2].tool_call_id.as_deref(), Some("write-2"));
    assert_eq!(rows[2].result, Some(json!("written")));
}

#[test]
fn confirmation_rechecks_native_evidence_even_for_unchanged_text_and_time() {
    for engine in ["claude", "codex"] {
        let ws = Workspace::new();
        let mut turn = ws.turn();
        turn.engine = engine.into();
        if engine == "codex" {
            turn.codex_turn_id = Some("native".into());
        }
        write(&mut turn, &ws.0, "edited", "new");
        ws.save(&mut turn, "source", FIRST);
        let approved = preview_source(&ws, &turn).files;
        assert_eq!(approved, ["edited"]);
        let path = ws.0.join("source.jsonl");
        let original = fs::read_to_string(&path).unwrap();
        let id = turn
            .codex_turn_id
            .as_ref()
            .unwrap_or_else(|| turn.tool_call_ids.iter().next().unwrap());
        fs::write(path, original.replace(id, "other")).unwrap();
        let result = restore(
            &turn.db,
            &ws.0,
            engine,
            "source",
            &ws.0,
            &anchor(FIRST),
            &approved,
        )
        .unwrap();
        assert_eq!(result.conflicts, ["edited"], "{engine}");
        assert_eq!(fs::read(ws.0.join("edited")).unwrap(), b"new");
    }
}
