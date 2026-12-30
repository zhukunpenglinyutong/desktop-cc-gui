use super::super::items::{handle_item, pick, settled_command_result, settled_item_result};
use super::*;

    #[tokio::test]
    async fn command_title_is_stable_and_args_keep_the_full_command() {
        let (core, _registry, emitter) = test_core();
        let mut state = TurnState::new(None);
        let mut view = TurnView::default();
        let command = format!("pnpm dev -- {}", "测试".repeat(80));
        handle_item(
            &core,
            &mut state,
            &mut view,
            &json!({
                "id": "dev", "type": "commandExecution", "command": command, "cwd": "/ws"
            }),
            false,
            None,
        );
        handle_item(
            &core,
            &mut state,
            &mut view,
            &json!({ "id": "dev", "type": "commandExecution", "status": "interrupted" }),
            true,
            None,
        );
        let wire = flushed(&core, &emitter);
        assert_eq!(wire.len(), 2);
        for (_, row) in &wire {
            assert_eq!(row["text"], "exec_command");
            assert_eq!(row["toolCallId"], "dev");
        }
        assert_eq!(
            wire[0].1["args"],
            json!({ "command": command, "cwd": "/ws" })
        );
        assert_eq!(wire[1].1["result"]["status"], "interrupted");
    }

    #[tokio::test]
    async fn command_output_stays_with_its_call_and_final_exit_status() {
        let (core, _registry, emitter) = test_core();
        let mut state = TurnState::new(None);
        let mut view = TurnView {
            thread_id: Some("parent".into()),
            ..TurnView::default()
        };
        for id in ["search-1", "search-2"] {
            route(&core, &mut state, &mut view, &json!({
                "method": "item/started",
                "params": { "threadId": "parent", "item": {
                    "id": id, "type": "commandExecution", "command": "rg missing"
                } },
            }));
        }
        let chunk = format!("{}\u{1f9ea}", "x".repeat(64 * 1024));
        route(&core, &mut state, &mut view, &json!({
            "method": "item/commandExecution/outputDelta",
            "params": { "threadId": "parent", "itemId": "search-2", "delta": chunk },
        }));
        route(&core, &mut state, &mut view, &json!({
            "method": "item/completed",
            "params": { "threadId": "parent", "item": {
                "id": "search-2", "type": "commandExecution", "command": "rg missing",
                "status": "failed", "exitCode": 2
            } },
        }));
        let rows = tool_rows(&core, &emitter);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].0, "search-1");
        assert_eq!(rows[1].0, "search-2");
        assert_eq!(rows[2].0, "search-2");
        assert_eq!(rows[2].2["status"], "running");
        let wire = flushed(&core, &emitter);
        assert_eq!(wire[2].1["partialResult"], true);
        assert!(wire[3].1.get("partialResult").is_none());
        let output = rows[2].2["aggregatedOutput"].as_str().unwrap();
        assert_eq!(output.len(), 64 * 1024);
        assert!(output.ends_with('\u{1f9ea}'));
        assert_eq!(rows[3].0, "search-2");
        assert_eq!(rows[3].2["aggregatedOutput"], output);
        assert_eq!(rows[3].2["exitCode"], 2);
        assert_eq!(rows[3].2["status"], "failed");
        assert!(!view.command_output.contains_key("search-2"));
    }

/// Tool rows as the frontend receives them: call id, args, result.
fn tool_rows(core: &TurnCore, emitter: &Arc<CollectingEmitter>) -> Vec<(Value, Value, Value)> {
    flushed(core, emitter)
        .into_iter()
        .filter(|(kind, data)| kind == "message" && data["role"] == "tool")
        .map(|(_, data)| {
            (
                data["toolCallId"].clone(),
                data["args"].clone(),
                data["result"].clone(),
            )
        })
        .collect()
}

fn progress(agent: &str, status: &str) -> Value {
    json!({ "details": { "progress": [{ "index": 0, "id": agent, "status": status }] } })
}

/// What 0.170.0 sent for one spawned sub-agent: the parent thread reports
/// it `started` and later `completed`, each as an item/started +
/// item/completed pair. The agent gets one `spawn_agent` row, and the row
/// result follows the reports.
#[tokio::test]
async fn a_sub_agent_gets_one_row_whose_state_follows_its_reports() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView {
        thread_id: Some("parent".into()),
        ..TurnView::default()
    };
    let report = |id: &str, kind: &str, model: Value| {
        ["item/started", "item/completed"].map(|method| {
            json!({
                "method": method,
                "params": {
                    "threadId": "parent",
                    "item": {
                        "type": "subAgentActivity", "id": id, "kind": kind,
                        "agentThreadId": "agent-1", "agentPath": "/root/alpha", "model": model,
                    },
                },
            })
        })
    };
    for frame in report("call_1", "started", json!("gpt-6-luna")) {
        route(&core, &mut state, &mut view, &frame);
    }
    assert_eq!(
        tool_rows(&core, &emitter),
        [
            (
                json!("subagent-agent-1"),
                json!({ "tasks": [{ "id": "agent-1", "description": "alpha", "agent": "gpt-6-luna" }] }),
                Value::Null,
            ),
            (
                json!("subagent-agent-1"),
                Value::Null,
                progress("agent-1", "running")
            ),
        ]
    );

    // The completion report has an id of its own; it still lands on the
    // row the spawn opened, and opens nothing.
    for frame in report("subagent-completed-turn-1", "completed", Value::Null) {
        route(&core, &mut state, &mut view, &frame);
    }
    let rows = tool_rows(&core, &emitter);
    assert_eq!(
        rows[2..],
        [(
            json!("subagent-agent-1"),
            Value::Null,
            progress("agent-1", "completed")
        )]
    );
}

/// The collab item shape, from the schema: a spawn names the agents it
/// created and what it asked of them; a later call (a wait) reports the
/// states of the agents it targets.
#[tokio::test]
async fn collab_calls_open_spawned_agents_and_update_known_ones() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView {
        thread_id: Some("parent".into()),
        ..TurnView::default()
    };
    let collab = |tool: &str, extra: Value| {
        let mut item = json!({
            "type": "collabAgentToolCall", "id": format!("call-{tool}"), "tool": tool,
            "status": "completed", "senderThreadId": "parent",
        });
        item.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        json!({ "method": "item/completed", "params": { "threadId": "parent", "item": item } })
    };
    route(
        &core,
        &mut state,
        &mut view,
        &collab(
            "spawnAgent",
            json!({
                "receiverThreadIds": ["agent-2"],
                "prompt": "\n Review the diff\nthen report",
                "model": "gpt-5.5",
                "agentsStates": { "agent-2": { "status": "pendingInit" } },
            }),
        ),
    );
    route(
        &core,
        &mut state,
        &mut view,
        &collab(
            "wait",
            json!({
                "receiverThreadIds": [],
                "agentsStates": {
                    "agent-2": { "status": "completed" },
                    "stranger": { "status": "running" },
                },
            }),
        ),
    );
    let row = json!("subagent-agent-2");
    assert_eq!(
        tool_rows(&core, &emitter),
        [
            (
                row.clone(),
                json!({ "tasks": [{
                        "id": "agent-2",
                        "description": "Review the diff",
                        "agent": "gpt-5.5",
                        "task": "Review the diff\nthen report",
                    }] }),
                Value::Null,
            ),
            (row.clone(), Value::Null, progress("agent-2", "running")),
            (row, Value::Null, progress("agent-2", "completed")),
        ]
    );
}

#[tokio::test]
async fn file_changes_settle_each_file_once_even_when_batches_overlap() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView::default();
    for (id, status, paths) in [
        ("a", "inProgress", vec!["a.md", "shared.md"]),
        ("b", "inProgress", vec!["shared.md", "b.md", "omitted.md"]),
        ("b", "completed", vec!["b.md", "shared.md"]),
        ("a", "failed", vec![]),
        ("a", "failed", vec![]),
    ] {
        let changes: Vec<_> = paths
            .iter()
            .map(|p| json!({ "path": p, "diff": "+x" }))
            .collect();
        handle_item(
            &core,
            &mut state,
            &mut view,
            &json!({
                "type": "fileChange", "id": id, "changes": changes, "status": status,
            }),
            status != "inProgress",
            None,
        );
    }
    let rows = tool_rows(&core, &emitter);
    assert_eq!(rows.len(), 10);
    let (starts, receipts) = rows.split_at(5);
    let calls: HashSet<_> = starts.iter().map(|r| r.0.as_str().unwrap()).collect();
    assert_eq!(calls.len(), starts.len());
    for (id, args, _) in starts {
        let result = &receipts.iter().find(|row| &row.0 == id).unwrap().2;
        if id == &starts[0].0 || id == &starts[1].0 || args["path"] == "omitted.md" {
            assert!(result.get("details").is_none());
            assert_eq!(result["isError"], true);
        } else {
            assert_eq!(result["status"], "completed");
            assert_eq!(result["details"]["path"], args["path"]);
        }
    }
}

#[tokio::test]
async fn identical_commands_keep_distinct_ids_and_exit_codes() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView::default();
    for (id, code) in [("a", None), ("b", None), ("b", Some(1)), ("a", Some(2))] {
        handle_item(
            &core,
            &mut state,
            &mut view,
            &json!({
                "type": "commandExecution", "command": "rg missing", "id": id,
                "status": if code.is_some() { "completed" } else { "inProgress" }, "exitCode": code,
            }),
            code.is_some(),
            None,
        );
    }
    let rows = tool_rows(&core, &emitter);
    assert_eq!(
        rows.iter().map(|r| &r.0).collect::<Vec<_>>(),
        ["a", "b", "b", "a"]
    );
    assert!(rows[2].2.get("isError").is_none());
    assert_eq!(rows[2].2["exitCode"], 1);
    assert_eq!(rows[3].2["isError"], true);
}

#[test]
fn settled_item_result_marks_failed_items() {
    // fileChange：failed / declined 标失败，completed 保持原样
    let failed = json!({ "status": "failed" });
    assert_eq!(
        settled_item_result(&failed, pick(&failed, &["status"])),
        json!({ "status": "failed", "isError": true })
    );
    let declined = json!({ "status": "declined" });
    assert_eq!(
        settled_item_result(&declined, pick(&declined, &["status"])),
        json!({ "status": "declined", "isError": true })
    );
    let ok_patch = json!({ "status": "completed" });
    assert_eq!(
        settled_item_result(&ok_patch, pick(&ok_patch, &["status"])),
        json!({ "status": "completed" })
    );

    // mcpToolCall：有效 error 对象标失败；error: null / false / "" / {} 不误标
    let mcp_error = json!({ "status": "failed", "error": { "message": "boom" } });
    let settled = settled_item_result(&mcp_error, pick(&mcp_error, &["result", "error", "status"]));
    assert_eq!(settled["isError"], json!(true));

    for benign_error in [
        json!(null),
        json!(false),
        json!(""),
        json!("   "),
        json!({}),
    ] {
        let item = json!({
            "status": "completed",
            "result": { "content": [] },
            "error": benign_error,
        });
        let settled = settled_item_result(&item, pick(&item, &["result", "error", "status"]));
        assert!(
            settled.get("isError").is_none(),
            "benign error must not fail: {settled}"
        );
    }

    // dynamicToolCall：success=false 标失败，success=true 不标
    let denied = json!({ "status": "completed", "success": false, "contentItems": [] });
    let settled = settled_item_result(&denied, pick(&denied, &["success", "contentItems"]));
    assert_eq!(settled["isError"], json!(true));

    let ok_dyn = json!({ "status": "completed", "success": true, "contentItems": [] });
    let settled = settled_item_result(&ok_dyn, pick(&ok_dyn, &["success", "contentItems"]));
    assert!(settled.get("isError").is_none());

    // imageGeneration：带 failure 载荷标失败
    let img_fail = json!({
        "status": "completed",
        "failure": { "type": "usageLimitExceeded", "limitId": "img" },
    });
    let settled = settled_item_result(
        &img_fail,
        pick(&img_fail, &["status", "savedPath", "failure"]),
    );
    assert_eq!(settled["isError"], json!(true));
}

#[test]
    fn command_receipts_preserve_terminal_evidence_without_inventing_an_exit() {
        for status in ["completed", "stopped", "interrupted", "cancelled", "paused"] {
            let result = settled_command_result(&json!({ "status": status, "exitCode": null }));
            assert_eq!(result, json!({ "status": status }));
        }
        assert_eq!(
            settled_command_result(&json!({ "aggregatedOutput": "ready" })),
            json!({ "aggregatedOutput": "ready" })
        );
        assert_eq!(
            settled_command_result(&json!({ "exit_code": 0, "success": true })),
            json!({ "exitCode": 0, "success": true })
        );
        for failure in [
            json!({ "isError": true }),
            json!({ "is_error": true }),
            json!({ "success": false }),
            json!({ "failure": { "message": "not started" } }),
            json!({ "exit_signal": "SIGTERM" }),
            json!({ "signalCode": 9 }),
            json!({ "status": "timedOut" }),
        ] {
            assert_eq!(settled_command_result(&failure)["isError"], true);
        }
    }

    #[test]
fn settled_command_result_preserves_exit_1_for_no_match_and_marks_real_errors() {
    // 单条 rg 无匹配（status=failed, exitCode=1，无信号/无错误）不抢加 isError，
    // 让前端泳道按命令语义区分无匹配与普通失败（兼容 #1595）。
    let rg_no_match = json!({
        "command": "rg missing src",
        "status": "failed",
        "exitCode": 1,
        "aggregatedOutput": "",
    });
    assert_eq!(
        settled_command_result(&rg_no_match),
        json!({ "aggregatedOutput": "", "exitCode": 1 })
    );

    // 退出码 2（rg 语法错误等）属于明确失败
    let exit_2 = json!({
        "command": "rg --bad",
        "status": "failed",
        "exitCode": 2,
        "aggregatedOutput": "invalid flag",
    });
    assert_eq!(
        settled_command_result(&exit_2),
        json!({ "aggregatedOutput": "invalid flag", "exitCode": 2, "status": "failed", "isError": true })
    );

    // 启动失败（status=failed 但无 exitCode）属于明确失败
    let launch_fail = json!({
        "command": "missing-bin",
        "status": "failed",
        "exitCode": null,
        "aggregatedOutput": "",
    });
    assert_eq!(
        settled_command_result(&launch_fail),
        json!({ "aggregatedOutput": "", "status": "failed", "isError": true })
    );

    // 信号终止 / declined / 显式非空 error 即使 exitCode=1 也是明确失败
    for failing in [
        json!({ "status": "failed", "exitCode": 1, "signal": "SIGKILL" }),
        json!({ "status": "failed", "exitCode": 1, "exitSignal": "SIGTERM" }),
        json!({ "status": "failed", "exitCode": 1, "killed": true }),
        json!({ "status": "failed", "exitCode": 1, "error": "spawn failed" }),
        json!({ "status": "declined", "exitCode": null }),
    ] {
        let settled = settled_command_result(&failing);
        assert_eq!(
            settled["isError"],
            json!(true),
            "expected error for {failing}"
        );
    }

    // 正常完成 + 占位 error: false / "" 不误标
    for ok in [
        json!({ "status": "completed", "aggregatedOutput": "hi", "exitCode": 0 }),
        json!({ "status": "completed", "aggregatedOutput": "hi", "exitCode": 0, "error": false }),
        json!({ "status": "completed", "aggregatedOutput": "hi", "exitCode": 0, "error": "" }),
    ] {
        let settled = settled_command_result(&ok);
        assert!(
            settled.get("isError").is_none(),
            "unexpected error for {ok}"
        );
    }
}
