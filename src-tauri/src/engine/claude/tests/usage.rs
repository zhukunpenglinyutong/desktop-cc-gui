use super::super::*;

fn compact_result_line() -> String {
    serde_json::json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "session_id": "s-1",
        "usage": {
            "input_tokens": 30190,
            "output_tokens": 1200,
            "total_tokens": 31390,
            "model_context_window": 200000
        }
    })
    .to_string()
}

#[test]
fn compact_boundary_emits_usage_and_overrides_turn_result_once() {
    let engine = ClaudeEngine::new();
    let boundary = serde_json::json!({
        "type": "system",
        "subtype": "compact_boundary",
        "compactMetadata": { "preTokens": 30190, "postTokens": 8038, "durationMs": 4207 }
    })
    .to_string();
    let mut out = Vec::new();
    engine.parse_line(&boundary, &mut out);
    assert_eq!(out.len(), 1);
    match &out[0] {
        EngineEvent::Usage(usage) => {
            assert_eq!(usage["input_tokens"], 8038);
            assert_eq!(usage["total_tokens"], 8038);
        }
        _ => panic!("expected usage event"),
    }

    // The following result's billing usage is replaced by the
    // post-compaction occupancy, keeping output and the context window.
    let mut out = Vec::new();
    engine.parse_line(&compact_result_line(), &mut out);
    match &out[0] {
        EngineEvent::Done { usage, .. } => {
            let usage = usage.as_ref().expect("usage");
            assert_eq!(usage["input_tokens"], 8038);
            assert_eq!(usage["output_tokens"], 1200);
            assert_eq!(usage["total_tokens"], 8038 + 1200);
            assert_eq!(usage["model_context_window"], 200000);
        }
        _ => panic!("expected done event"),
    }

    // Single-shot: the next turn without a boundary keeps billing usage.
    let mut out = Vec::new();
    engine.parse_line(&compact_result_line(), &mut out);
    match &out[0] {
        EngineEvent::Done { usage, .. } => {
            assert_eq!(usage.as_ref().expect("usage")["input_tokens"], 30190);
        }
        _ => panic!("expected done event"),
    }
}

#[test]
fn result_without_compact_boundary_keeps_billing_usage() {
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(&compact_result_line(), &mut out);
    match &out[0] {
        EngineEvent::Done { usage, .. } => {
            let usage = usage.as_ref().expect("usage");
            assert_eq!(usage["input_tokens"], 30190);
            assert_eq!(usage["total_tokens"], 31390);
        }
        _ => panic!("expected done event"),
    }
}

#[test]
fn compact_boundary_without_metadata_stays_silent() {
    let line = serde_json::json!({
        "type": "system",
        "subtype": "compact_boundary"
    })
    .to_string();
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(&line, &mut out);
    assert!(out.is_empty());
}

/// The UI's context gauge divided by a hardcoded 200k because nothing
/// read the window the CLI reports per model. The result line carries it
/// under `modelUsage`; the model that did the work is the busiest one, so
/// a cheap subagent's window must not win a mixed turn.
#[test]
fn result_reports_the_window_of_the_model_that_did_the_work() {
    let line = serde_json::json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "session_id": "s-1",
        "usage": { "input_tokens": 900000, "output_tokens": 2000, "total_tokens": 902000 },
        "modelUsage": {
            "claude-haiku-4-5": {
                "inputTokens": 300, "outputTokens": 40, "contextWindow": 200000
            },
            "claude-opus-5[1m]": {
                "inputTokens": 880000, "outputTokens": 1250, "contextWindow": 1000000
            }
        }
    })
    .to_string();
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(&line, &mut out);
    match &out[0] {
        EngineEvent::Done { usage, .. } => {
            let usage = usage.as_ref().expect("usage");
            assert_eq!(usage["model_context_window"], 1_000_000);
            // The billing figures stay the CLI's own.
            assert_eq!(usage["input_tokens"], 900000);
        }
        _ => panic!("expected done event"),
    }
}

/// Nothing usable reported ⇒ no key at all, so the UI keeps its own
/// explicit fallback instead of this layer inventing a number.
#[test]
fn result_without_a_reported_window_adds_nothing() {
    for models in [
        None,
        Some(serde_json::json!({})),
        Some(serde_json::json!({
            "m": { "inputTokens": 10, "contextWindow": 0 }
        })),
    ] {
        let mut value = serde_json::json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "session_id": "s-1",
            "usage": { "input_tokens": 10, "output_tokens": 1, "total_tokens": 11 }
        });
        if let Some(models) = models {
            value["modelUsage"] = models;
        }
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(&value.to_string(), &mut out);
        match &out[0] {
            EngineEvent::Done { usage, .. } => {
                assert!(usage
                    .as_ref()
                    .expect("usage")
                    .get("model_context_window")
                    .is_none());
            }
            _ => panic!("expected done event"),
        }
    }
}

/// An explicitly reported window is the more specific statement and must
/// survive the per-model map.
#[test]
fn explicit_context_window_beats_the_model_map() {
    let line = serde_json::json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "session_id": "s-1",
        "usage": {
            "input_tokens": 10, "output_tokens": 1, "total_tokens": 11,
            "model_context_window": 500000
        },
        "modelUsage": { "m": { "inputTokens": 10, "contextWindow": 200000 } }
    })
    .to_string();
    let mut out = Vec::new();
    ClaudeEngine::new().parse_line(&line, &mut out);
    match &out[0] {
        EngineEvent::Done { usage, .. } => {
            assert_eq!(
                usage.as_ref().expect("usage")["model_context_window"],
                500000
            );
        }
        _ => panic!("expected done event"),
    }
}

/// A compacted turn's usage is rebuilt from the boundary, so the window
/// has to be re-attached there too — that path dropped it before.
#[test]
fn compacted_turn_keeps_the_reported_window() {
    let engine = ClaudeEngine::new();
    let boundary = serde_json::json!({
        "type": "system",
        "subtype": "compact_boundary",
        "compactMetadata": { "preTokens": 900000, "postTokens": 40000, "durationMs": 1000 }
    })
    .to_string();
    let mut out = Vec::new();
    engine.parse_line(&boundary, &mut out);

    let result = serde_json::json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "session_id": "s-1",
        "usage": { "input_tokens": 900000, "output_tokens": 50, "total_tokens": 900050 },
        "modelUsage": { "claude-opus-5[1m]": { "inputTokens": 900000, "contextWindow": 1000000 } }
    })
    .to_string();
    let mut out = Vec::new();
    engine.parse_line(&result, &mut out);
    match &out[0] {
        EngineEvent::Done { usage, .. } => {
            let usage = usage.as_ref().expect("usage");
            assert_eq!(usage["input_tokens"], 40000);
            assert_eq!(usage["model_context_window"], 1_000_000);
        }
        _ => panic!("expected done event"),
    }
}

#[test]
fn build_command_passes_effort_flag() {
    let engine = ClaudeEngine::new();
    let mut request = SendRequest {
        prompt: "hi".into(),
        workspace: std::path::PathBuf::from("/tmp"),
        effort: Some("xhigh".into()),
        ..Default::default()
    };
    let built = engine.build_command(&request, "claude").unwrap();
    let args: Vec<String> = built
        .command
        .as_std()
        .get_args()
        .map(|a| a.to_string_lossy().to_string())
        .collect();
    assert!(args.windows(2).any(|w| w == ["--effort", "xhigh"]));

    request.effort = Some("ultra".into());
    let built = engine.build_command(&request, "claude").unwrap();
    let args: Vec<String> = built
        .command
        .as_std()
        .get_args()
        .map(|a| a.to_string_lossy().to_string())
        .collect();
    assert!(args.windows(2).any(|w| w == ["--effort", "ultra"]));
    assert_eq!(
        built
            .command
            .as_std()
            .get_envs()
            .find(|(k, _)| *k == "CLAUDE_CODE_EFFORT_LEVEL")
            .and_then(|(_, v)| v),
        Some(std::ffi::OsStr::new("ultra"))
    );
}

/// 任务工作台只读节点：必须真正落到启动参数（plan 模式 + 白名单 +
/// 显式拒绝写工具），不允许只靠节点名假装。
#[test]
fn read_only_tool_constraints_force_plan_mode_and_whitelist() {
    let engine = ClaudeEngine::new();
    assert!(engine.supports_tool_constraints());
    let request = SendRequest {
        prompt: "hi".into(),
        workspace: std::path::PathBuf::from("/tmp"),
        permission: Some("auto".into()),
        allowed_tools: Some(vec!["Read".into(), "Grep".into()]),
        ..Default::default()
    };
    let built = engine.build_command(&request, "claude").unwrap();
    let args: Vec<String> = built
        .command
        .as_std()
        .get_args()
        .map(|a| a.to_string_lossy().to_string())
        .collect();
    assert!(args.windows(2).any(|w| w == ["--permission-mode", "plan"]));
    assert!(args.windows(2).any(|w| w == ["--allowedTools", "Read"]));
    let deny_at = args
        .iter()
        .position(|a| a == "--disallowedTools")
        .expect("deny list");
    for tool in ["Bash", "Edit", "Write", "NotebookEdit", "Task"] {
        assert!(
            args[deny_at + 1..].iter().any(|a| a == tool),
            "{tool} must be explicitly denied"
        );
    }
    // 普通权限参数不应同时出现（避免 mode 冲突）。
    assert!(!args
        .windows(2)
        .any(|w| w == ["--permission-mode", "acceptEdits"]));
}

/// 子代理（`parent_tool_use_id` 非空）的流事件不属于主轮次：不得产出
/// delta / 工具行 / 模型报告，否则后台 subagent 会把已落定的主轮次重新
/// 拉回 streaming，并把它的工具输出混进主时间线（issue #1641）。
#[test]
fn subagent_stream_lines_are_ignored() {
    let agent = "toolu_subagent_parent";
    let lines = [
        serde_json::json!({
            "type": "stream_event",
            "event": {"type": "message_start", "message": {"id": "msg_sub"}},
            "parent_tool_use_id": agent,
        }),
        serde_json::json!({
            "type": "stream_event",
            "event": {
                "type": "content_block_start", "index": 0,
                "content_block": {
                    "type": "tool_use", "id": "toolu_sub_bash", "name": "Bash"
                }
            },
            "parent_tool_use_id": agent,
        }),
        serde_json::json!({
            "type": "stream_event",
            "event": {
                "type": "content_block_delta", "index": 0,
                "delta": {
                    "type": "input_json_delta",
                    "partial_json": "{\"command\":\"echo sub\"}"
                }
            },
            "parent_tool_use_id": agent,
        }),
        serde_json::json!({
            "type": "stream_event",
            "event": {"type": "content_block_stop", "index": 0},
            "parent_tool_use_id": agent,
        }),
        serde_json::json!({
            "type": "stream_event",
            "event": {
                "type": "content_block_delta", "index": 1,
                "delta": {"type": "text_delta", "text": "subagent answer"}
            },
            "parent_tool_use_id": agent,
        }),
        serde_json::json!({
            "type": "assistant",
            "message": {"role": "assistant", "model": "claude-haiku-sub"},
            "parent_tool_use_id": agent,
        }),
        serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": [{
                "type": "tool_result",
                "tool_use_id": "toolu_sub_bash",
                "content": "sub output"
            }]},
            "parent_tool_use_id": agent,
        }),
    ];
    let engine = ClaudeEngine::new();
    for line in lines {
        let mut out = Vec::new();
        engine.parse_line(&line.to_string(), &mut out);
        assert!(
            out.is_empty(),
            "subagent line leaked into main turn: {line} -> {out:?}"
        );
    }

    // 主轮次（parent_tool_use_id 为 null）仍照常解析。
    let mut out = Vec::new();
    engine.parse_line(
        &serde_json::json!({
            "type": "stream_event",
            "event": {
                "type": "content_block_delta", "index": 0,
                "delta": {"type": "text_delta", "text": "main"}
            },
            "parent_tool_use_id": null,
        })
        .to_string(),
        &mut out,
    );
    assert!(
        matches!(out.as_slice(), [EngineEvent::Delta(text)] if text == "main"),
        "{out:?}"
    );
}

    #[test]
    fn claude_unbound_restart_revokes_the_old_call_even_without_a_terminal() {
        use crate::engine::activity;
        for ended in [true, false] {
            let chat = "claude-unbound-restart";
            let engine = ClaudeEngine::new();
            activity::begin(chat, "claude", 42);
            let feed = |mut frame: Value| {
                frame["type"] = "system".into();
                frame["task_id"] = "t".into();
                let mut events = Vec::new();
                engine.parse_line(&frame.to_string(), &mut events);
                for event in &events {
                    activity::observe(chat, "claude", event);
                }
                events
            };
            let owner = || activity::claude_task_owner(chat, "t").unwrap();
            feed(serde_json::json!({"subtype":"task_started","tool_use_id":"a"}));
            let first = owner();
            if ended {
                feed(serde_json::json!({"subtype":"task_notification","tool_use_id":"a","status":"failed"}));
            }
            let new = feed(serde_json::json!({"subtype":"task_started"}));
            assert!(matches!(new.as_slice(), [EngineEvent::ClaudeTask { details, .. }]
                if !details.contains_key("tool_use_id") && !details.contains_key("run_id")));
            let second = owner();
            assert_ne!(first.generation, second.generation);
            assert_eq!(second.tool_use_id, None);
            assert!(feed(serde_json::json!({"subtype":"task_progress","tool_use_id":"a"})).is_empty());
            assert_eq!(owner(), second);
            activity::end(chat);
        }
    }

    #[test]
    fn claude_reused_task_id_does_not_resolve_a_stale_call_to_the_latest_run() {
        let engine = ClaudeEngine::new();
        let parse = |value: Value| {
            let mut events = Vec::new();
            engine.parse_line(&value.to_string(), &mut events);
            events
        };
        for call in ["a", "b"] {
            parse(serde_json::json!({"type":"system","subtype":"task_started","task_id":"t",
                "tool_use_id":call,"run_id":call,"is_backgrounded":true}));
        }
        for stale in [
            serde_json::json!({"type":"system","subtype":"task_updated","task_id":"t",
                "tool_use_id":"a","patch":{"status":"stopped"}}),
            serde_json::json!({"type":"system","subtype":"task_notification","task_id":"t","status":"failed"}),
            serde_json::json!({"type":"system","subtype":"task_progress","task_id":"t","tool_use_id":"a"}),
        ] {
            assert!(parse(stale).is_empty());
        }
        let empty = parse(serde_json::json!({"type":"system","subtype":"background_tasks_changed","tasks":[]}));
        assert!(matches!(empty.as_slice(), [EngineEvent::BackgroundTasks { pending: 0 },
            EngineEvent::ClaudeTask { status, details, .. }] if status == "stopped"
            && details["run_id"] == "b" && details["tool_use_id"] == "b"));
    }

    #[test]
    fn claude_call_identity_survives_partial_rosters_and_pause_but_not_completion() {
        use crate::engine::activity;
        let run = "claude-call-identity";
        let engine = ClaudeEngine::new();
        activity::begin(run, "claude", 42);
        let feed = |mut frame: Value| {
            frame["type"] = Value::String("system".into());
            let mut events = Vec::new();
            engine.parse_line(&frame.to_string(), &mut events);
            for event in &events {
                activity::observe(run, "claude", event);
            }
            events
        };
        let owner = || activity::claude_task_owner(run, "t");
        let start = serde_json::json!({"subtype":"task_started","task_id":"t","run_id":"r","tool_use_id":"c","is_backgrounded":true});
        feed(start.clone());
        let original = owner().unwrap();
        let roster = serde_json::json!({"subtype":"background_tasks_changed","tasks":[{"task_id":"t","tool_use_id":"c"}]});
        let snapshot = feed(roster.clone());
        assert!(matches!(snapshot.as_slice(), [EngineEvent::BackgroundTasks { pending: 1 },
            EngineEvent::ClaudeTask { status, details, .. }] if status == "running" && details["run_id"] == "r"));
        for invalid in [
            serde_json::json!({"subtype":"task_notification","task_id":"t","status":"stopped"}),
            serde_json::json!({"subtype":"task_notification","task_id":"t","tool_use_id":"other","status":"failed"}),
            serde_json::json!({"subtype":"task_updated","task_id":"t","tool_use_id":"c","patch":{"tool_use_id":"other","status":"completed"}}),
            serde_json::json!({"subtype":"background_tasks_changed","tasks":[{}]}),
        ] {
            assert!(feed(invalid).is_empty());
            assert_eq!(owner().as_ref(), Some(&original));
        }
        assert!(!*engine.stopped_task_result_pending.lock().unwrap());
        let update = |s: &str| serde_json::json!({"subtype":"task_updated","task_id":"t","tool_use_id":"c","patch":{"status":s}});
        feed(serde_json::json!({"subtype":"task_updated","task_id":"t","run_id":"r","patch":{"status":"paused"}}));
        assert!(owner().is_none());
        feed(serde_json::json!({"subtype":"task_progress","task_id":"t","run_id":"r"}));
        assert_eq!(owner().as_ref(), Some(&original));
        feed(update("paused"));
        assert!(owner().is_none());
        feed(serde_json::json!({"subtype":"background_tasks_changed","tasks":[]}));
        feed(update("running"));
        assert_eq!(owner().as_ref(), Some(&original));
        feed(update("completed"));
        for stale in [update("running"), start, roster] {
            assert!(!feed(stale).iter().any(|e| matches!(e, EngineEvent::ClaudeTask { status, .. } if status == "running")));
            assert!(owner().is_none());
        }
        activity::end(run);
    }

    #[test]
    fn run_id_less_terminal_clears_ambiguous_none_owner() {
        use crate::engine::activity;

        let run = "claude-rt2-none-owner";
        let engine = ClaudeEngine::new();
        activity::begin(run, "claude", 1);
        let feed = |engine: &ClaudeEngine, value: serde_json::Value| {
            let mut out = Vec::new();
            engine.parse_line(&value.to_string(), &mut out);
            for ev in &out {
                activity::observe(run, "claude", ev);
            }
            out
        };

        feed(&engine, serde_json::json!({
            "type": "system",
            "subtype": "task_started",
            "task_id": "task1",
            "run_id": "runA",
            "is_backgrounded": true,
        }));
        feed(&engine, serde_json::json!({
            "type": "system",
            "subtype": "background_tasks_changed",
            "tasks": [{ "task_id": "task1" }],
        }));
        assert!(activity::owns_claude_task(run, "task1", None));

        let out = feed(&engine, serde_json::json!({
            "type": "system",
            "subtype": "task_notification",
            "task_id": "task1",
            "status": "completed",
        }));
        let owns_none = activity::owns_claude_task(run, "task1", None);
        let owns_a = activity::owns_claude_task(run, "task1", Some("runA"));
        activity::end(run);

        assert!(out.iter().any(|ev| matches!(
            ev,
            EngineEvent::ClaudeTask { id, status, details }
                if id == "task1" && status == "completed" && details.get("run_id").is_none()
        )), "expected run_id-less terminal, got {out:?}");
        assert!(!owns_none);
        assert!(!owns_a);
    }

    #[test]
    fn roster_run_switch_updates_latest_and_blocks_stale_progress() {
        use crate::engine::activity;

        let run = "claude-rt2-roster-switch";
        let engine = ClaudeEngine::new();
        activity::begin(run, "claude", 1);
        let feed = |engine: &ClaudeEngine, value: serde_json::Value| {
            let mut out = Vec::new();
            engine.parse_line(&value.to_string(), &mut out);
            for ev in &out {
                activity::observe(run, "claude", ev);
            }
            out
        };

        feed(&engine, serde_json::json!({
            "type": "system",
            "subtype": "task_started",
            "task_id": "task1",
            "run_id": "runA",
            "is_backgrounded": true,
        }));
        feed(&engine, serde_json::json!({
            "type": "system",
            "subtype": "background_tasks_changed",
            "tasks": [{ "task_id": "task1", "run_id": "runB" }],
        }));
        let late = feed(&engine, serde_json::json!({
            "type": "system",
            "subtype": "task_progress",
            "task_id": "task1",
            "run_id": "runA",
            "is_backgrounded": true,
        }));
        assert!(late.is_empty(), "late runA progress should be dropped, got {late:?}");

        let done = feed(&engine, serde_json::json!({
            "type": "system",
            "subtype": "task_notification",
            "task_id": "task1",
            "status": "completed",
        }));
        let owns_b = activity::owns_claude_task(run, "task1", Some("runB"));
        activity::end(run);

        assert!(done.iter().any(|ev| matches!(
            ev,
            EngineEvent::ClaudeTask { id, status, details }
                if id == "task1" && status == "completed" && details.get("run_id").and_then(Value::as_str) == Some("runB")
        )), "expected terminal attributed to runB, got {done:?}");
        assert!(!owns_b);
    }
