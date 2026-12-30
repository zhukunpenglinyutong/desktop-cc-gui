use super::super::*;

#[test]
fn tool_result_permission_denial_surfaces_path() {
    let line = serde_json::json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [{
                "type": "tool_result",
                "tool_use_id": "toolu_1",
                "is_error": true,
                "content": [{
                    "type": "text",
                    "text": "Claude requested permissions to read from C:\\dev\\frontend, but you haven't granted it yet."
                }]
            }]
        }
    })
    .to_string();
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(&line, &mut out);
    assert_eq!(
        out.len(),
        2,
        "the denial card plus the call's activity settle marker"
    );
    assert!(matches!(
        &out[1],
        EngineEvent::ToolSettled { tool_call_id: Some(id), .. } if id == "toolu_1"
    ));
    match &out[0] {
        EngineEvent::PermissionDenied {
            tool,
            path,
            message,
            ..
        } => {
            assert_eq!(*tool, None);
            assert_eq!(path.as_deref(), Some(r"C:\dev\frontend"));
            assert!(message.contains("requested permissions"));
        }
        _ => panic!("expected permission denial"),
    }
}

#[test]
fn tool_result_denial_resolves_path_from_tool_input() {
    let engine = ClaudeEngine::new();
    let start = serde_json::json!({
        "type": "stream_event",
        "event": {
            "type": "content_block_start",
            "index": 0,
            "content_block": { "type": "tool_use", "id": "toolu_9", "name": "Read", "input": {} }
        }
    })
    .to_string();
    let delta = serde_json::json!({
        "type": "stream_event",
        "event": {
            "type": "content_block_delta",
            "index": 0,
            "delta": { "type": "input_json_delta", "partial_json": "{\"file_path\":\"/etc/hosts\"}" }
        }
    })
    .to_string();
    let stop = serde_json::json!({
        "type": "stream_event",
        "event": { "type": "content_block_stop", "index": 0 }
    })
    .to_string();
    // Pathless denial text: nothing for extract_absolute_path to find.
    let denial = serde_json::json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [{
                "type": "tool_result",
                "tool_use_id": "toolu_9",
                "is_error": true,
                "content": "Claude requested permissions to read this file, but you haven't granted it yet."
            }]
        }
    })
    .to_string();
    let mut out = Vec::new();
    for line in [&start, &delta, &stop, &denial] {
        engine.parse_line(line, &mut out);
    }
    let denial = out
        .iter()
        .find(|e| matches!(e, EngineEvent::PermissionDenied { .. }))
        .expect("expected permission denial");
    match denial {
        EngineEvent::PermissionDenied {
            tool,
            path,
            tool_use_id,
            ..
        } => {
            assert_eq!(tool.as_deref(), Some("Read"));
            assert_eq!(path.as_deref(), Some("/etc/hosts"));
            assert_eq!(tool_use_id.as_deref(), Some("toolu_9"));
        }
        _ => unreachable!(),
    }
}

#[test]
    fn tool_result_failures_keep_status_and_permission_denials_stay_out_of_timeline() {
    for (is_error, text) in [
        (
            false,
            "Claude requested permissions to read from /etc, but you haven't granted it yet.",
        ),
        (true, "file not found: /tmp/missing.txt"),
        (true, "mv: /tmp/a: Permission denied"),
        (true, "permission denied: docker"),
        (
            true,
            "Exit code 1\nThe operation requires approval outside workspace",
        ),
        (
            true,
            "Exit code 1\nClaude requested permissions to run Bash, but you haven't granted it yet.",
        ),
    ] {
        let line = serde_json::json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": "toolu_1",
                    "is_error": is_error,
                    "content": text
                }]
            }
        })
        .to_string();
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(&line, &mut out);
            let is_permission_denial = is_claude_permission_denial(text);
            if is_error && !is_permission_denial {
                assert!(matches!(
                    &out[..],
                    [EngineEvent::Message {
                        patch: true,
                        tool_call_id: Some(id),
                        result: Some(result),
                        ..
                    }] if id == "toolu_1" && result["isError"] == true
                ), "failed tool results must retain their failure fact: {out:?}");
            } else {
                assert!(matches!(
                &out[..],
                [EngineEvent::ToolSettled { tool_call_id: Some(id), .. }] if id == "toolu_1"
                ), "permission denials settle without a duplicate result row: {out:?}");
            }
    }
}

#[test]
fn failed_tool_result_ends_the_call_in_run_activity() {
    // A failing command comes back as an is_error tool_result (real
    // transcripts: "Exit code 1\n…"). The timeline skips it, but the
    // run-activity panel must not keep listing the call as running.
    let engine = ClaudeEngine::new();
    let id = "claude-failed-tool-activity";
    let lines = [
        serde_json::json!({"type": "stream_event", "event": {"type": "message_start", "message": {}}}),
        serde_json::json!({"type": "stream_event", "event": {
            "type": "content_block_start", "index": 0,
            "content_block": {"type": "tool_use", "id": "toolu_f", "name": "Bash", "input": {}}
        }}),
        serde_json::json!({"type": "stream_event", "event": {
            "type": "content_block_delta", "index": 0,
            "delta": {"type": "input_json_delta", "partial_json": "{\"command\":\"pnpm test\"}"}
        }}),
        serde_json::json!({"type": "stream_event", "event": {"type": "content_block_stop", "index": 0}}),
        serde_json::json!({"type": "stream_event", "event": {"type": "message_stop"}}),
    ];
    let feed = |line: &Value| {
        let mut out = Vec::new();
        engine.parse_line(&line.to_string(), &mut out);
        for event in &out {
            crate::engine::activity::observe(id, "claude", event);
        }
    };
    for line in &lines {
        feed(line);
    }
    let running = crate::engine::activity::snapshot(&[id.to_string()]);
    assert_eq!(running[0].tools.len(), 1, "the command is running");
    feed(
        &serde_json::json!({"type": "user", "message": {"role": "user", "content": [{
            "type": "tool_result", "tool_use_id": "toolu_f", "is_error": true,
            "content": "Exit code 1\nFAIL"
        }]}}),
    );
    let settled = crate::engine::activity::snapshot(&[id.to_string()]);
    crate::engine::activity::end(id);
    assert!(
        settled[0].tools.is_empty(),
        "a failed command is no longer running"
    );
    }

    #[test]
    fn task_ledger_caps_live_generations_even_when_a_retired_id_is_reused() {
        let mut ledger = TaskLedger::default();
        let mut out = Vec::new();
        let report = |id: usize, run: &str, status: &str| serde_json::json!({
            "task_id": id.to_string(), "run_id": run, "status": status,
        });
        ledger.report(report(256, "old", "completed"), true, &mut out);
        for id in 0..256 {
            let status = if id == 0 { "paused" } else { "running" };
            ledger.report(report(id, "a", status), true, &mut out);
        }
        let live = |ledger: &TaskLedger| ledger.current.values().filter(|t| t.live()).count();
        assert_eq!(live(&ledger), 256);
        out.clear();
        ledger.report(report(257, "new", "running"), true, &mut out);
        ledger.report(report(256, "new", "running"), true, &mut out);
        assert!(out.is_empty());
        assert!(!ledger.current.contains_key("257"));
        assert_eq!(ledger.current["256"].run.as_deref(), Some("old"));

        // Replacing a live generation consumes no extra slot. Its old run
        // cannot reclaim ownership even when a later terminal frees space.
        ledger.report(report(1, "b", "running"), true, &mut out);
        assert_eq!(ledger.current["1"].run.as_deref(), Some("b"));
        assert_eq!(live(&ledger), 256);
        ledger.report(report(0, "a", "completed"), true, &mut out);
        assert_eq!(live(&ledger), 255);
        ledger.report(report(1, "a", "running"), true, &mut out);
        ledger.report(report(256, "old", "running"), true, &mut out);
        assert_eq!(ledger.current["1"].run.as_deref(), Some("b"));
        assert_eq!(live(&ledger), 255);
        ledger.report(report(256, "new", "running"), true, &mut out);
        assert_eq!(ledger.current["256"].run.as_deref(), Some("new"));
        assert_eq!(live(&ledger), 256);
    }

    #[test]
    fn late_task_terminal_does_not_clear_reused_task_id_run() {
        let engine = ClaudeEngine::new();
        let parse = |value: Value| {
            let mut out = Vec::new();
            engine.parse_line(&value.to_string(), &mut out);
            out
        };
        parse(serde_json::json!({"type":"system","subtype":"task_started","task_id":"task1","run_id":"runA","is_backgrounded":true}));
        parse(serde_json::json!({"type":"system","subtype":"task_started","task_id":"task1","run_id":"runB","is_backgrounded":true}));
        let late = parse(serde_json::json!({"type":"system","subtype":"task_notification","task_id":"task1","run_id":"runA","status":"completed"}));
        assert!(matches!(late.as_slice(), [EngineEvent::ClaudeTask { status, details, .. }] if status == "completed" && details["run_id"] == "runA"));
        let absent = parse(serde_json::json!({"type":"system","subtype":"background_tasks_changed","tasks":[]}));
        assert!(absent.iter().any(|event| matches!(event, EngineEvent::ClaudeTask { id, status, details } if id == "task1" && status == "stopped" && details["run_id"] == "runB")));
    }

    #[test]
    fn late_task_status_and_stopped_notification_do_not_leak_to_reused_task_id() {
        let engine = ClaudeEngine::new();
        let parse = |value: Value| {
            let mut out = Vec::new();
            engine.parse_line(&value.to_string(), &mut out);
            out
        };
        parse(serde_json::json!({"type":"system","subtype":"task_started","task_id":"task1","run_id":"runA","is_backgrounded":true}));
        parse(serde_json::json!({"type":"system","subtype":"task_updated","task_id":"task1","run_id":"runA","patch":{"status":"failed"}}));
        parse(serde_json::json!({"type":"system","subtype":"task_started","task_id":"task1","run_id":"runB","is_backgrounded":true}));
        parse(serde_json::json!({"type":"system","subtype":"task_updated","task_id":"task1","run_id":"runA","patch":{"status":"failed"}}));
        parse(serde_json::json!({"type":"system","subtype":"task_notification","task_id":"task1","run_id":"runA","status":"stopped"}));
        assert!(
            !*engine.stopped_task_result_pending.lock().unwrap(),
            "late stopped notification from runA must not arm stopped_task_result_pending while runB owns task1"
        );

        let desc_with_run = parse(serde_json::json!({
            "type": "system", "subtype": "task_updated", "task_id": "task1",
            "run_id": "runB", "patch": { "description": "new" }
        }));
        assert!(
            matches!(desc_with_run.as_slice(), [EngineEvent::ClaudeTask { status, details, .. }] if status == "running" && details["description"] == "new"),
            "metadata-only update on runB must stay running: {desc_with_run:?}"
        );

        let desc_no_run = parse(serde_json::json!({
            "type": "system", "subtype": "task_updated", "task_id": "task1",
            "patch": { "description": "newer" }
        }));
        assert!(
            matches!(desc_no_run.as_slice(), [EngineEvent::ClaudeTask { status, details, .. }] if status == "running" && details["description"] == "newer"),
            "metadata-only update without run_id must resolve runB status rather than stale runA failure: {desc_no_run:?}"
        );
    }
    #[test]
    fn run_id_less_task_terminal_clears_owned_run_and_blocks_stale_progress() {
        for (terminal_subtype, include_run_id) in [
            ("task_notification", true),
            ("task_notification", false),
            ("task_updated", true),
            ("task_updated", false),
        ] {
            let engine = ClaudeEngine::new();
            let parse = |value: Value| {
                let mut out = Vec::new();
                engine.parse_line(&value.to_string(), &mut out);
                out
            };
            let started_a = parse(serde_json::json!({
                "type": "system", "subtype": "task_started", "task_id": "task1",
                "run_id": "runA", "is_backgrounded": true
            }));
            assert!(matches!(started_a.as_slice(), [EngineEvent::ClaudeTask { status, details, .. }]
                if status == "running" && details.get("run_id").and_then(Value::as_str) == Some("runA")));

            let terminal = if terminal_subtype == "task_notification" {
                let mut frame = serde_json::json!({
                    "type": "system", "subtype": "task_notification",
                    "task_id": "task1", "status": "failed"
                });
                if include_run_id { frame["run_id"] = serde_json::json!("runA"); }
                frame
            } else {
                let mut frame = serde_json::json!({
                    "type": "system", "subtype": "task_updated", "task_id": "task1",
                    "patch": { "status": "failed" }
                });
                if include_run_id { frame["run_id"] = serde_json::json!("runA"); }
                frame
            };
            let terminal_events = parse(terminal);
            assert!(matches!(terminal_events.as_slice(), [EngineEvent::ClaudeTask { status, details, .. }]
                if status == "failed" && details.get("run_id").and_then(Value::as_str) == Some("runA")),
                "{terminal_subtype} include_run_id={include_run_id}: {terminal_events:?}");
            assert!(
                !engine.tasks.lock().unwrap().current["task1"].live(),
                "{terminal_subtype} include_run_id={include_run_id}: terminal must clear the running task"
            );
            assert_eq!(
                engine.tasks.lock().unwrap().current.get("task1")
                    .filter(|task| task.run.as_deref() == Some("runA"))
                    .map(|task| task.status.as_str()),
                Some("failed"),
                "{terminal_subtype} include_run_id={include_run_id}: terminal must be recorded under runA"
            );

            let started_b = parse(serde_json::json!({
                "type": "system", "subtype": "task_started", "task_id": "task1",
                "run_id": "runB", "is_backgrounded": true
            }));
            assert!(matches!(started_b.as_slice(), [EngineEvent::ClaudeTask { status, details, .. }]
                if status == "running" && details.get("run_id").and_then(Value::as_str) == Some("runB")));
            assert_eq!(
                engine.tasks.lock().unwrap().current.get("task1")
                    .filter(|task| task.background && task.live()).map(|task| task.run.clone()),
                Some(Some("runB".to_string())),
                "{terminal_subtype} include_run_id={include_run_id}: runB must own the task"
            );

            let stale = parse(serde_json::json!({
                "type": "system", "subtype": "task_progress", "task_id": "task1", "run_id": "runA"
            }));
            assert!(
                !stale.iter().any(|event| matches!(event, EngineEvent::ClaudeTask { status, details, .. }
                    if status == "running" && details.get("run_id").and_then(Value::as_str) == Some("runA"))),
                "{terminal_subtype} include_run_id={include_run_id}: stale runA progress emitted a running event: {stale:?}"
            );
            assert!(
                stale.is_empty(),
                "{terminal_subtype} include_run_id={include_run_id}: stale runA progress must be dropped: {stale:?}"
            );
        }
    }

    #[test]
    fn task_updates_and_complete_rosters_settle_background_state() {
        let engine = ClaudeEngine::new();
        let parse = |value: Value| {
            let mut out = Vec::new();
            engine.parse_line(&value.to_string(), &mut out);
            out
        };

        let started = parse(serde_json::json!({
            "type": "system", "subtype": "task_started", "task_id": "bg-1",
            "description": "long-running command", "is_backgrounded": true
        }));
        assert!(matches!(started.as_slice(), [EngineEvent::ClaudeTask { status, .. }] if status == "running"));

        let paused = parse(serde_json::json!({
            "type": "system", "subtype": "task_updated", "task_id": "bg-1",
            "patch": { "status": "paused" }
        }));
        assert!(matches!(paused.as_slice(), [EngineEvent::ClaudeTask { status, .. }] if status == "paused"));

        let absent_from_roster = parse(serde_json::json!({
            "type": "system", "subtype": "background_tasks_changed", "tasks": []
        }));
        assert!(matches!(
            absent_from_roster.as_slice(),
            [EngineEvent::BackgroundTasks { pending: 0 }]
        ), "a paused task is already non-running and is not resurrected as stopped: {absent_from_roster:?}");

        parse(serde_json::json!({
            "type": "system", "subtype": "task_started", "task_id": "bg-2", "is_backgrounded": true
        }));
        let ended = parse(serde_json::json!({
            "type": "system", "subtype": "background_tasks_changed", "tasks": []
        }));
        assert!(matches!(
            ended.as_slice(),
            [EngineEvent::BackgroundTasks { pending: 0 }, EngineEvent::ClaudeTask { id, status, .. }]
                if id == "bg-2" && status == "stopped"
        ), "an omitted running task must settle: {ended:?}");
    }

    #[test]
    fn description_only_task_updates_preserve_failed_paused_and_stopped_statuses() {
        let engine = ClaudeEngine::new();
        let parse = |value: Value| {
            let mut out = Vec::new();
            engine.parse_line(&value.to_string(), &mut out);
            out
        };

        for (task_id, status) in [("failed-task", "failed"), ("paused-task", "paused"), ("stopped-task", "stopped")] {
            parse(serde_json::json!({ "type": "system", "subtype": "task_started", "task_id": task_id }));
            let terminal = parse(serde_json::json!({
                "type": "system", "subtype": "task_updated", "task_id": task_id,
                "patch": { "status": status }
            }));
            assert!(matches!(terminal.as_slice(), [EngineEvent::ClaudeTask { status: actual, .. }] if actual == status));

            let described = parse(serde_json::json!({
                "type": "system", "subtype": "task_updated", "task_id": task_id,
                "patch": { "description": "updated description" }
            }));
            assert!(matches!(described.as_slice(), [EngineEvent::ClaudeTask { status: actual, details, .. }]
                if actual == status && details["description"] == "updated description"),
                "description-only patch must preserve {status}: {described:?}");
        }
    }

    #[test]
    fn background_roster_does_not_stop_foreground_agents_and_tracks_promotion() {
        let engine = ClaudeEngine::new();
        let parse = |value: Value| {
            let mut out = Vec::new();
            engine.parse_line(&value.to_string(), &mut out);
            out
        };
        parse(serde_json::json!({ "type": "system", "subtype": "task_started", "task_id": "fg",
            "task_type": "local_agent", "is_backgrounded": false }));
        let roster = parse(serde_json::json!({ "type": "system", "subtype": "background_tasks_changed",
            "tasks": [{ "task_id": "bg" }] }));
        assert!(!roster.iter().any(|e| matches!(e, EngineEvent::ClaudeTask { id, .. } if id == "fg")));
        parse(serde_json::json!({ "type": "system", "subtype": "task_updated", "task_id": "fg",
            "patch": { "is_backgrounded": true } }));
        let empty = parse(serde_json::json!({ "type": "system", "subtype": "background_tasks_changed", "tasks": [] }));
        for task in ["fg", "bg"] {
            assert!(empty.iter().any(|e| matches!(e, EngineEvent::ClaudeTask { id, status, .. } if id == task && status == "stopped")));
        }
    }

    #[test]
    fn legacy_task_started_without_background_flag_tracks_known_background_and_not_foreground() {
        let engine = ClaudeEngine::new();
        let parse = |value: Value| {
            let mut out = Vec::new();
            engine.parse_line(&value.to_string(), &mut out);
            out
        };
        let started = parse(serde_json::json!({ "type": "system", "subtype": "task_started", "task_id": "legacy-bg",
            "task_type": "local_bash" }));
        assert!(started.iter().any(|e| matches!(e, EngineEvent::ClaudeTask { id, status, details } if id == "legacy-bg" && status == "running" && details["is_backgrounded"] == true)));
        let removed = parse(serde_json::json!({ "type": "system", "subtype": "background_tasks_changed", "tasks": [] }));
        assert!(removed.iter().any(|e| matches!(e, EngineEvent::ClaudeTask { id, status, .. } if id == "legacy-bg" && status == "stopped")));

        parse(serde_json::json!({ "type": "system", "subtype": "task_started", "task_id": "legacy-fg",
            "task_type": "local_agent" }));
        parse(serde_json::json!({ "type": "system", "subtype": "task_started", "task_id": "explicit-fg",
            "task_type": "local_bash", "is_backgrounded": false }));
        parse(serde_json::json!({ "type": "system", "subtype": "task_started", "task_id": "unknown" }));
        let foreground_removed = parse(serde_json::json!({ "type": "system", "subtype": "background_tasks_changed", "tasks": [] }));
        assert!(!foreground_removed.iter().any(|e| matches!(e, EngineEvent::ClaudeTask { status, .. } if status == "stopped")));

        // Roster membership is sufficient evidence for an otherwise
        // unclassified legacy task.
        parse(serde_json::json!({ "type": "system", "subtype": "background_tasks_changed",
            "tasks": [{ "task_id": "listed-agent" }] }));
        parse(serde_json::json!({ "type": "system", "subtype": "task_started", "task_id": "listed-agent" }));
        let removed = parse(serde_json::json!({ "type": "system", "subtype": "background_tasks_changed", "tasks": [] }));
        assert!(removed.iter().any(|e| matches!(e, EngineEvent::ClaudeTask { id, status, .. } if id == "listed-agent" && status == "stopped")));
    }

    #[test]
    fn failed_foreground_tool_result_carries_failure_into_timeline_row() {
        let engine = ClaudeEngine::new();
        let start = serde_json::json!({ "type": "stream_event", "event": {
            "type": "content_block_start", "index": 0,
            "content_block": { "type": "tool_use", "id": "toolu_fail", "name": "Bash", "input": {} }
        }});
        let mut out = Vec::new();
        engine.parse_line(&start.to_string(), &mut out);
        let failed_result = serde_json::json!({ "type": "user", "message": { "role": "user", "content": [{
            "type": "tool_result", "tool_use_id": "toolu_fail", "is_error": true,
            "content": "Exit code 2\\ncommand failed"
        }] }});
        let mut out = Vec::new();
        engine.parse_line(&failed_result.to_string(), &mut out);
        assert!(matches!(
            out.as_slice(),
            [EngineEvent::Message { patch: true, tool_call_id: Some(id), result: Some(result), .. }]
                if id == "toolu_fail" && result["isError"] == true && result["aggregatedOutput"].as_str().unwrap().contains("Exit code 2")
        ), "failed command result must reach the corresponding tool row: {out:?}");

        let success = serde_json::json!({ "type": "result", "subtype": "success", "is_error": false });
        let mut out = Vec::new();
        engine.parse_line(&success.to_string(), &mut out);
        assert!(out.iter().any(|event| matches!(event, EngineEvent::Done { .. })));
}

#[test]
fn successful_tool_output_with_permission_language_reaches_the_tool_row() {
    let text = "permission denied and requires approval are examples in this file";
    let line = serde_json::json!({
        "type": "user",
        "message": { "content": [{
            "type": "tool_result",
            "tool_use_id": "toolu_1",
            "is_error": false,
            "content": text
        }] }
    })
    .to_string();
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(&line, &mut out);
    assert!(
        matches!(
            out.as_slice(),
            [EngineEvent::Message {
                patch: true,
                tool_call_id: Some(id),
                result: Some(Value::String(result)),
                ..
            }] if id == "toolu_1" && result == text
        ),
        "{out:?}"
    );
}

#[test]
fn result_permission_denials_emit_structured_events() {
    let line = serde_json::json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "session_id": "s-1",
        "permission_denials": [{
            "tool_name": "Read",
            "tool_use_id": "toolu_1",
            "tool_input": { "file_path": "/Users/x/secrets/key.pem" }
        }]
    })
    .to_string();
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(&line, &mut out);
    assert_eq!(out.len(), 2);
    match &out[0] {
        // The same call's mid-turn copy carries this id too: the
        // frontend matches the two by it.
        EngineEvent::PermissionDenied {
            tool,
            path,
            tool_use_id,
            ..
        } => {
            assert_eq!(tool.as_deref(), Some("Read"));
            assert_eq!(path.as_deref(), Some("/Users/x/secrets/key.pem"));
            assert_eq!(tool_use_id.as_deref(), Some("toolu_1"));
        }
        _ => panic!("expected permission denial"),
    }
    assert!(matches!(out[1], EngineEvent::Done { .. }));
}

/// A declined AskUserQuestion is the user's answer, not a grantable
/// permission. CodeBuddy 2.179 lists it in `permission_denials` (shape
/// copied from a real run) and its mid-turn result reads "Permission
/// denied by SDK"; neither may raise a "permission required" card.
#[test]
fn declined_question_never_surfaces_as_permission_denial() {
    let engine = ClaudeEngine::new();
    let start = serde_json::json!({
        "type": "stream_event",
        "event": {
            "type": "content_block_start",
            "index": 0,
            "content_block": {
                "type": "tool_use", "id": "call_ask_1", "name": "AskUserQuestion", "input": {}
            }
        }
    })
    .to_string();
    let stop = serde_json::json!({
        "type": "stream_event",
        "event": { "type": "content_block_stop", "index": 0 }
    })
    .to_string();
    let declined = serde_json::json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [{
                "type": "tool_result",
                "tool_use_id": "call_ask_1",
                "is_error": true,
                "content": [{ "type": "text", "text": "Permission denied by SDK" }]
            }]
        }
    })
    .to_string();
    let result = serde_json::json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "session_id": "s-1",
        "permission_denials": [{
            "tool_name": "AskUserQuestion",
            "tool_use_id": "call_ask_1",
            "tool_input": { "questions": [{ "question": "Which color?", "header": "Color" }] }
        }]
    })
    .to_string();
    let mut out = Vec::new();
    for line in [&start, &stop, &declined, &result] {
        engine.parse_line(line, &mut out);
    }
    assert!(
        !out.iter()
            .any(|e| matches!(e, EngineEvent::PermissionDenied { .. })),
        "declined question surfaced as a permission denial: {out:?}"
    );
    assert!(matches!(out.last(), Some(EngineEvent::Done { .. })));
}

#[test]
fn extract_absolute_path_handles_windows_and_posix() {
    assert_eq!(
        extract_absolute_path("read from C:\\dev\\proj, but"),
        Some(r"C:\dev\proj".to_string())
    );
    assert_eq!(
        extract_absolute_path("write to \"/etc/hosts\"."),
        Some("/etc/hosts".to_string())
    );
    assert_eq!(extract_absolute_path("no path here"), None);
}
