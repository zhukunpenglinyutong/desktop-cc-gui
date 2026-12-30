use super::*;

// The shared pipe fixture uses one fixed run id. Concurrent replays would
// overwrite each other's process ownership between dispatch and exit.
async fn replay_engine_output(
    engine_id: &str,
    engine: Box<dyn Engine>,
    lines: &[Value],
) -> Vec<Value> {
    static PIPE: TokioMutex<()> = TokioMutex::const_new(());
    let _guard = PIPE.lock().await;
    super::replay_engine_output(engine_id, engine, lines).await
}

#[tokio::test]
async fn claude_background_subagent_does_not_resume_parent_turn() {
    use serde_json::json;

    let mut followup = claude_text_delta("parent reply");
    followup["parent_tool_use_id"] = Value::Null;
    let events = replay_engine_output(
        "claude",
        Box::new(claude::ClaudeEngine::new()),
        &[
            json!({"type":"system","subtype":"background_tasks_changed",
                "tasks":[{"task_id":"bg1","task_type":"local_agent"}]}),
            claude_text_delta("parent started"),
            claude_result(),
            // CLI 2.1.346 sends child tool results as full user messages.
            json!({"type":"assistant","parent_tool_use_id":"agent1",
                "message":{"model":"child-model","content":[{"type":"tool_use","id":"read1","name":"Read"}]}}),
            json!({"type":"user","parent_tool_use_id":"agent1","message":{"content":[
                {"type":"tool_result","tool_use_id":"read1","content":"child output"}]}}),
            json!({"type":"stream_event","parent_tool_use_id":"agent1","event":{
                "type":"content_block_delta","index":0,
                "delta":{"type":"text_delta","text":"child output"}}}),
            json!({"type":"system","subtype":"task_notification","task_id":"bg1","status":"completed"}),
            claude_tasks_changed(&[]),
            followup,
            claude_result(),
        ],
    )
    .await;
    let kinds: Vec<_> = events.iter().map(|e| e["kind"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["message", "delta", "done", "message", "turn_resumed", "delta", "done"]);
        assert_eq!(events[1]["data"], "parent started");
        assert_eq!(events[5]["data"], "parent reply");
    let output = json!(events).to_string();
    assert!(!output.contains("read1") && !output.contains("child output"));
}

/// Event order captured from the real CLI (`run_in_background` Bash):
/// result #1 lands while the task still runs, the CLI then starts a
/// second turn on its own when the task completes and reports there.
#[tokio::test]
async fn claude_background_task_followup_turn_is_not_dropped() {
    let events = replay_engine_output(
        "claude",
        Box::new(claude::ClaudeEngine::new()),
        &[
            serde_json::json!({"type":"system","subtype":"init"}),
            claude_tasks_changed(&["bg1"]),
            serde_json::json!({"type":"system","subtype":"task_started","task_id":"bg1"}),
            claude_text_delta("started"),
            claude_result(),
            serde_json::json!({"type":"system","subtype":"task_notification","task_id":"bg1","status":"completed"}),
            claude_tasks_changed(&[]),
            serde_json::json!({"type":"system","subtype":"init"}),
            claude_text_delta("background task finished"),
            claude_result(),
        ],
    )
    .await;
    let kinds: Vec<_> = events
        .iter()
        .map(|event| event["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
            ["message", "message", "delta", "done", "message", "turn_resumed", "delta", "done"],
        "{events:?}"
    );
        assert_eq!(events[4]["data"]["result"]["claudeTask"]["status"], "completed");
        assert_eq!(events[6]["data"], "background task finished");
    }

    #[tokio::test]
    async fn claude_stopped_resident_task_settles_without_a_turn_result() {
        let events = replay_engine_output(
            "claude",
            Box::new(claude::ClaudeEngine::new()),
            &[
                claude_tasks_changed(&["bg1"]),
                claude_text_delta("started"),
                claude_result(),
                serde_json::json!({"type":"system","subtype":"task_progress","task_id":"bg1","last_tool_name":"Bash"}),
                serde_json::json!({"type":"control_response","response":{"request_id":"ccgui-task-stop","subtype":"success"}}),
                serde_json::json!({"type":"system","subtype":"task_notification","task_id":"bg1","status":"stopped"}),
                claude_tasks_changed(&[]),
            ],
        )
        .await;
        let kinds: Vec<_> = events.iter().map(|event| event["kind"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["message", "delta", "done", "message", "message"], "{events:?}");
        assert_eq!(events[3]["data"]["result"]["claudeTask"]["status"], "running");
        assert_eq!(events[4]["data"]["result"]["claudeTask"], serde_json::json!({
            "id": "bg1", "status": "stopped",
        }));
    }

    #[tokio::test]
    async fn claude_stop_reply_keeps_the_resident_process_eligible_for_followup() {
        let emitter = Arc::new(CollectingEmitter::default());
        let registry = Arc::new(ProcessRegistry::default());
        let core = TurnCore {
            sink: event_sink::EventSink::new(emitter.clone()),
            registry: Arc::clone(&registry),
            engine_id: "claude".into(),
            run_id: "claude-task-control".into(),
            db: None,
            followup: Some(test_followup_prefs()),
        };
        let engine = claude::ClaudeEngine::new();
        let mut state = TurnState::new(Some("claude-task-session".into()));
        let mut feed = |frame: Value| {
            let mut events = Vec::new();
            engine.parse_line(&frame.to_string(), &mut events);
            for event in events {
                core.dispatch_event(&mut state, event);
            }
        };
        feed(claude_tasks_changed(&["bg1", "bg2"]));
        feed(claude_result());
        assert!(activity::owns_claude_task(&core.run_id, "bg1", None));
        let mut reply = registry
            .register_pending_rpc_reply(&core.run_id, "ccgui-task-stop")
            .unwrap();
        feed(serde_json::json!({"type":"control_response","response":{
            "request_id":"ccgui-task-stop","subtype":"success","response":{}
        }}));
        feed(serde_json::json!({"type":"system","subtype":"task_notification","task_id":"bg1","status":"stopped"}));
        feed(claude_tasks_changed(&["bg2"]));
        assert!(reply.try_recv().expect("stop request was acknowledged").is_ok());
        assert!(!activity::owns_claude_task(&core.run_id, "bg1", None));
        assert!(activity::owns_claude_task(&core.run_id, "bg2", None));
        let parked = registry
            .awaiting_followup("claude-task-session")
            .expect("stopped sibling keeps the parked process eligible for follow-up");
        assert_eq!(parked.run_id, core.run_id);
        assert!(registry.take_awaiting_followup(&parked).is_some());

        feed(serde_json::json!({"type":"system","subtype":"task_notification","task_id":"bg2","status":"completed"}));
        feed(claude_tasks_changed(&[]));
        feed(claude_text_delta("sibling finished"));
        feed(claude_result());
        core.sink.flush();
        let events = emitter.0.lock().unwrap();
        let resumed: Vec<_> = events.iter().enumerate()
            .filter(|(_, event)| event["kind"] == "turn_resumed")
            .map(|(index, _)| index).collect();
        assert_eq!(resumed, [events.len() - 3], "{events:?}");
        assert_eq!(events[resumed[0] + 1]["data"], "sibling finished");
        assert_eq!(events.last().unwrap()["kind"], "done");
        activity::end(&core.run_id);
    }

    #[tokio::test]
    async fn claude_control_rechecks_both_requests_at_the_pipe_and_keeps_tasks_across_turns() {
        use std::future::Future;
        use tokio::io::AsyncBufReadExt;

        let engine = claude::ClaudeEngine::new();
        let activity_run = "claude-task-registry-run";
        let feed = |frame: Value| {
            let mut events = Vec::new();
            engine.parse_line(&frame.to_string(), &mut events);
            for event in &events {
                activity::observe(activity_run, "claude", event);
            }
        };
        let mut command = if cfg!(windows) {
            let mut command = tokio::process::Command::new("cmd");
            command.args(["/C", "more"]);
            command
        } else {
            tokio::process::Command::new("cat")
        };
        let mut child = command
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pid = child.id().unwrap();
        let stdout = child.stdout.take().unwrap();
        let registry = Arc::new(ProcessRegistry::default());
        let entry = ChildEntry {
            child: None,
            pid,
            run_id: activity_run.into(),
            killed: Arc::default(),
            reader_abort: Arc::default(),
            stdin: Some(Arc::new(TokioMutex::new(child.stdin.take()))),
            questions: Arc::default(),
            plans: Arc::default(),
        };
        registry.insert("claude-task-session".into(), entry.clone());
        registry.insert(activity_run.into(), entry.clone());
        activity::begin(activity_run, "claude", pid);
        let control = |stop, run, call| control_claude_task_in_registry(
            &registry, "claude-task-session", "task1", run, stop, call,
        );
        feed(serde_json::json!({"type":"system","subtype":"task_started","task_id":"task1",
            "tool_use_id":"legacy","is_backgrounded":true}));
        let permit = entry.stdin.as_ref().unwrap().lock().await;
        let mut call_only = Box::pin(control(false, None, Some("legacy")));
        std::future::poll_fn(|cx| {
            assert!(call_only.as_mut().poll(cx).is_pending());
            std::task::Poll::Ready(())
        }).await;
        feed(serde_json::json!({"type":"system","subtype":"task_started","task_id":"task1",
            "run_id":"runA","tool_use_id":"callA","is_backgrounded":true}));
        let mut read = Box::pin(control(false, Some("runA"), Some("callA")));
        let mut stop = Box::pin(control(true, Some("runA"), Some("callA")));
        let mut run_only = Box::pin(control(true, Some("runA"), None));
        std::future::poll_fn(|cx| {
            assert!(read.as_mut().poll(cx).is_pending());
            assert!(stop.as_mut().poll(cx).is_pending());
            assert!(run_only.as_mut().poll(cx).is_pending());
            std::task::Poll::Ready(())
        }).await;
        feed(serde_json::json!({"type":"system","subtype":"task_notification","task_id":"task1",
            "tool_use_id":"callA","status":"failed"}));
        feed(serde_json::json!({"type":"system","subtype":"task_started","task_id":"task1",
            "run_id":"runB","tool_use_id":"callA","is_backgrounded":true}));
        feed(serde_json::json!({"type":"system","subtype":"task_progress","task_id":"task1","run_id":"runA"}));
        assert!(!activity::owns_claude_task(activity_run, "task1", Some("runA")));
        assert!(activity::owns_claude_task(activity_run, "task1", Some("runB")));
        drop(permit);
        let (legacy, read, stop, run_only) = tokio::join!(call_only, read, stop, run_only);
        for result in [legacy, read, stop, run_only] {
            assert_eq!(result.unwrap_err(), "The CLI task has ended");
        }

        // The same call id now denotes a different run. Even a request
        // submitted after the switch must not target it by call alone.
        for (run, call) in [
            (None, None), (Some(" "), Some("")), (None, Some("callA")),
            (Some(""), Some("callA")), (Some("runB"), Some(" ")),
            (Some("runA"), Some("callA")), (Some("runB"), Some("callB")),
        ] {
            assert_eq!(control(true, run, call).await.unwrap_err(), "The CLI task has ended");
        }

        // A stale frame in the pipe would have an unresolvable request id.
        let next = "claude-task-registry-next";
        let mut lines = tokio::io::BufReader::new(stdout).lines();
        for (turn, stop) in [(activity_run, false), (next, false), (next, true)] {
            if turn == next && !stop {
                let pending = registry.register_pending_rpc_reply(activity_run, "outstanding").unwrap();
                registry.insert(next.into(), ChildEntry {
                    run_id: next.into(), pid: 0, killed: Arc::default(), stdin: None, ..entry.clone()
                });
                registry.switch_claude_turn("claude-task-session", activity_run, next, true).unwrap();
                assert_eq!(pending.await.unwrap().unwrap_err(), "The CLI stopped accepting task requests");
                assert!(!registry.resolve_pending_rpc_reply(activity_run, "outstanding", Ok(Value::Null)));
            }
            let reply = if stop { serde_json::json!({"stopped":true}) } else { serde_json::json!({"output":"OK"}) };
            let mut request = Box::pin(control(stop, Some("runB"), (turn == next).then_some("callA")));
            let line = tokio::select! {
                result = &mut request => panic!("control failed before frame: {result:?}"),
                line = lines.next_line() => line.unwrap().expect("control request line"),
            };
            let frame: Value = serde_json::from_str(&line).unwrap();
            let subtype = if stop { "stop_task" } else { "get_task_output" };
            assert_eq!(frame["request"], serde_json::json!({"subtype":subtype,"task_id":"task1"}));
            assert!(registry.resolve_pending_rpc_reply(turn, frame["request_id"].as_str().unwrap(), Ok(reply.clone())));
            assert_eq!(request.await.unwrap(), reply);
        }
        activity::end(next);
}

/// 后台 subagent 的输出（带 `parent_tool_use_id`）在主轮次 result 之后
/// 到达时，不得被当成主轮次 follow-up 补发 `turn_resumed`，也不得把它
/// 的工具行混进主时间线；只有真正的主轮次 follow-up 才重新打开 run
/// （issue #1641）。
#[tokio::test]
async fn claude_background_subagent_stream_does_not_resume_main_turn() {
    let sub = |line: Value| {
        let mut line = line;
        line["parent_tool_use_id"] = serde_json::json!("toolu_bg_agent");
        line
    };
    let events = replay_engine_output(
        "claude",
        Box::new(claude::ClaudeEngine::new()),
        &[
            serde_json::json!({"type":"system","subtype":"init"}),
            claude_tasks_changed(&["bg-agent"]),
            claude_text_delta("main started"),
            claude_result(),
            sub(serde_json::json!({
                "type":"stream_event",
                "event":{"type":"message_start","message":{"id":"msg_sub"}}
            })),
            sub(serde_json::json!({
                "type":"stream_event",
                "event":{"type":"content_block_start","index":0,"content_block":{
                    "type":"tool_use","id":"toolu_sub_bash","name":"Bash"
                }}
            })),
            sub(serde_json::json!({
                "type":"stream_event",
                "event":{"type":"content_block_delta","index":0,"delta":{
                    "type":"input_json_delta",
                    "partial_json":"{\"command\":\"echo sub\"}"
                }}
            })),
            sub(serde_json::json!({
                "type":"stream_event",
                "event":{"type":"content_block_stop","index":0}
            })),
            sub(serde_json::json!({
                "type":"user",
                "message":{"role":"user","content":[{
                    "type":"tool_result","tool_use_id":"toolu_sub_bash","content":"sub output"
                }]}
            })),
            sub(serde_json::json!({
                "type":"stream_event",
                "event":{"type":"content_block_delta","index":1,"delta":{
                    "type":"text_delta","text":"subagent working"
                }}
            })),
            serde_json::json!({
                "type":"system","subtype":"task_notification",
                "task_id":"bg-agent","status":"completed"
            }),
            claude_tasks_changed(&[]),
            serde_json::json!({"type":"system","subtype":"init"}),
            claude_text_delta("background agent finished"),
            claude_result(),
        ],
    )
    .await;
    let kinds: Vec<_> = events
        .iter()
        .map(|event| event["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
            ["message", "delta", "done", "message", "turn_resumed", "delta", "done"],
        "{events:?}"
    );
    let text: String = events
        .iter()
        .filter(|event| event["kind"] == "delta")
        .filter_map(|event| event["data"].as_str())
        .collect();
    assert_eq!(text, "main startedbackground agent finished", "{events:?}");
    assert!(
        !events
            .iter()
            .any(|event| event.to_string().contains("toolu_sub_bash")
                || event.to_string().contains("subagent working")),
        "subagent activity leaked into the main timeline: {events:?}"
    );
}

/// CodeBuddy 2.179.2 的真实样本（脱敏）：前台 `Agent`
/// （`run_in_background: false`）在子代理里 `Write` 建 child.txt。CodeBuddy
/// 与 Claude 共用同一份解析逻辑，但只有 Claude 过滤 `parent_tool_use_id`；
/// 过滤一旦漏到 CodeBuddy，子代理的写文件会连同行记录、`file-changed`
/// 通知和会话归属一起消失（#1647）。
#[tokio::test]
async fn codebuddy_foreground_subagent_write_stays_in_the_main_timeline() {
    let lines: Vec<Value> = include_str!("../testdata/codebuddy_foreground_subagent.jsonl")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let events = replay_engine_output(
        "codebuddy",
        Box::new(codebuddy::CodeBuddyEngine::new()),
        &lines,
    )
    .await;

    // 文件记录：Write 的开始 / 参数更新 / 结果三行都要落在主时间线。
    let write_rows: Vec<&Value> = events
        .iter()
        .filter(|event| event["kind"] == "message" && event["data"]["text"] == "Write")
        .collect();
    assert_eq!(write_rows.len(), 3, "Write 开始/参数/结果缺行: {events:?}");
    // 前端把带 path 的参数行挂到 toolCallId 上，再用同 id 的结果行结算，
    // 所以这两行各出现一次 = 插件只收到一次 `file-changed`。
    let pending: Vec<&Value> = write_rows
        .iter()
        .copied()
        .filter(|event| event["data"]["path"] == "/tmp/ws/child.txt")
        .collect();
    assert_eq!(pending.len(), 1, "child.txt 只应记录一次: {events:?}");
    assert_eq!(pending[0]["data"]["toolCallId"], "toolu_child");
    let settled: Vec<&Value> = write_rows
        .iter()
        .copied()
        .filter(|event| event["data"].get("result").is_some())
        .collect();
    assert_eq!(settled.len(), 1, "file-changed 只能触发一次: {events:?}");
    assert_eq!(settled[0]["data"]["toolCallId"], "toolu_child");

    // 会话归属：子代理 init 把当前会话切到 child，父工具结束（`user`
    // tool_result）和主回复首个增量都必须已经切回 main。若过滤误用在这里，
    // main 只在结尾的完整 assistant 快照上才回来，中途一直是 child。
    fn session_of(event: &Value) -> Option<&str> {
        event["sessionId"].as_str()
    }
    let parent_result = events
        .iter()
        .find(|event| event.to_string().contains("Agent completed"))
        .expect("父工具结束缺失");
    assert_eq!(
        session_of(parent_result),
        Some("main"),
        "父工具结束归属错误: {events:?}"
    );
    let followup_delta = events
        .iter()
        .find(|event| event["kind"] == "delta" && event["data"] == "MAIN_FOLLOWUP")
        .expect("主回复首个增量缺失");
    assert_eq!(
        session_of(followup_delta),
        Some("main"),
        "主回复增量归属错误: {events:?}"
    );
    let sessions: Vec<&str> = events
        .iter()
        .filter(|event| event["kind"] == "session")
        .filter_map(session_of)
        .collect();
    assert_eq!(sessions, ["main", "child", "main"], "{events:?}");
}

/// Raw stream captured from the real CLI (`run_in_background` Bash,
/// `sleep 8`): the first result fires while the task runs, the follow-up
/// turn arrives after `task_notification` and must reach the user.
#[tokio::test]
async fn claude_real_cli_background_capture_delivers_followup_text() {
    let lines: Vec<Value> = include_str!("../testdata/claude_background_task.jsonl")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let events =
        replay_engine_output("claude", Box::new(claude::ClaudeEngine::new()), &lines).await;
    let kinds: Vec<_> = events
        .iter()
        .map(|event| event["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds.iter().filter(|kind| **kind == "done").count(),
        2,
        "{events:?}"
    );
    assert_eq!(
        kinds.iter().filter(|kind| **kind == "turn_resumed").count(),
        1,
        "{events:?}"
    );
    assert_eq!(kinds.last(), Some(&"done"), "{events:?}");
    let first_done = kinds.iter().position(|kind| *kind == "done").unwrap();
    let resumed = kinds
        .iter()
        .position(|kind| *kind == "turn_resumed")
        .unwrap();
    assert!(first_done < resumed, "{events:?}");
    let text: String = events
        .iter()
        .filter(|event| event["kind"] == "delta")
        .filter_map(|event| event["data"].as_str())
        .collect();
    assert!(
        text.contains("BGFINISHED"),
        "follow-up turn text lost: {text:?}"
    );
}

/// Raw stream captured from a real `--resume` process started while a
/// background task of the previous process was still pending: the CLI
/// stops that task and emits an empty `num_turns: 0` result before it
/// answers the new message. That result is not the end of the user's turn.
#[tokio::test]
async fn claude_resume_after_background_task_keeps_the_reply() {
    let lines: Vec<Value> = include_str!("../testdata/claude_resume_after_background.jsonl")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_resumed_reply(&lines).await;

    let stopped = &lines[0];
    assert_eq!(stopped["status"], "stopped");
    let mut removed = vec![
        serde_json::json!({
            "type":"system", "subtype":"task_started", "is_backgrounded":true,
            "task_id":stopped["task_id"], "tool_use_id":stopped["tool_use_id"]
        }),
        claude_tasks_changed(&[]),
    ];
    removed.extend(lines);
    assert_resumed_reply(&removed).await;
}

async fn assert_resumed_reply(lines: &[Value]) {
    let events = replay_engine_output("claude", Box::new(claude::ClaudeEngine::new()), lines).await;
    let kinds: Vec<_> = events
        .iter()
        .map(|event| event["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds.iter().filter(|kind| **kind == "delta").count(), 1);
    assert!(!kinds.contains(&"turn_resumed"));
    let text: String = events
        .iter()
        .filter(|event| event["kind"] == "delta")
        .filter_map(|event| event["data"].as_str())
        .collect();
    assert_eq!(text, "PONG2", "{events:?}");
    assert_eq!(
        kinds.iter().filter(|kind| **kind == "done").count(),
        1,
        "{events:?}"
    );
    assert_eq!(kinds.last(), Some(&"done"), "{events:?}");
}

/// Raw stream captured from one real process that got a second user
/// message while its background task was still running: both replies
/// arrive in order, the task is never stopped, and the run is reopened for
/// each turn that follows a settled one.
#[tokio::test]
async fn claude_message_during_background_task_gets_its_own_reply() {
    let lines: Vec<Value> = include_str!("../testdata/claude_message_during_background.jsonl")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let events =
        replay_engine_output("claude", Box::new(claude::ClaudeEngine::new()), &lines).await;
    let kinds: Vec<_> = events
        .iter()
        .map(|event| event["kind"].as_str().unwrap())
        .collect();
    let replies: Vec<String> = events
        .iter()
        .fold(vec![String::new()], |mut replies, event| {
            match event["kind"].as_str().unwrap() {
                "delta" => replies
                    .last_mut()
                    .unwrap()
                    .push_str(event["data"].as_str().unwrap()),
                "done" => replies.push(String::new()),
                _ => {}
            }
            replies
        })
        .into_iter()
        .filter(|reply| !reply.is_empty())
        .collect();
    assert_eq!(replies, ["started", "PONG2", "BGFINISHED"], "{events:?}");
    assert_eq!(
        kinds.iter().filter(|kind| **kind == "done").count(),
        3,
        "{events:?}"
    );
    assert_eq!(
        kinds.iter().filter(|kind| **kind == "turn_resumed").count(),
        2,
        "{events:?}"
    );
    assert_eq!(kinds.last(), Some(&"done"), "{events:?}");
}

#[test]
fn claude_notification_can_finish_a_sparse_identity_after_roster_removal() {
    for missing in ["run_id", "tool_use_id"] {
        let run = format!("claude-removed-{missing}");
        let engine = claude::ClaudeEngine::new();
        activity::begin(&run, "claude", 21);
        let feed = |frame: Value| {
            let mut events = Vec::new();
            engine.parse_line(&frame.to_string(), &mut events);
            for event in &events {
                activity::observe(&run, "claude", event);
            }
            events
        };
        let mut task = serde_json::json!({"type":"system","subtype":"task_started",
            "task_id":"t","run_id":"A","tool_use_id":"call","is_backgrounded":true});
        let mut start = task.clone();
        start.as_object_mut().unwrap().remove(missing);
        feed(start);
        feed(claude_tasks_changed(&[]));
        assert!(activity::claude_task_owner(&run, "t").is_none());
        let mut stopped = task.clone();
        stopped["subtype"] = Value::from("task_notification");
        stopped["status"] = Value::from("stopped");
        feed(stopped);
        let empty = serde_json::json!({"type":"result","num_turns":0,"task_id":"t",
            "run_id":"A","tool_use_id":"call","result":""});
        assert!(feed(empty.clone()).is_empty(), "{missing}");
        assert!(matches!(feed(empty).as_slice(), [EngineEvent::Done { .. }]));
        task["run_id"] = Value::from("B");
        feed(task);
        assert!(activity::owns_claude_task(&run, "t", Some("B")));
        activity::end(&run);
    }
}

#[test]
fn claude_reuse_rejects_a_runless_stop_even_after_the_old_run_completed() {
    let engine = claude::ClaudeEngine::new();
    let parse = |line: Value| {
        let mut events = Vec::new();
        engine.parse_line(&line.to_string(), &mut events);
        events
    };
    for (run, subtype, status) in [
        ("A", "task_started", "running"),
        ("A", "task_notification", "completed"),
        ("B", "task_started", "running"),
    ] {
        parse(
            serde_json::json!({"type":"system","subtype":subtype,"status":status,
            "task_id":"task","tool_use_id":"same","run_id":run}),
        );
    }
    for call in [Some("same"), None] {
        assert!(parse(
            serde_json::json!({"type":"system","subtype":"task_notification",
            "task_id":"task","tool_use_id":call,"status":"stopped"})
        )
        .is_empty());
    }
    let progress = parse(
        serde_json::json!({"type":"system","subtype":"task_progress",
        "task_id":"task","run_id":"B"}),
    );
    assert!(
        matches!(progress.as_slice(), [EngineEvent::ClaudeTask { status, details, .. }]
        if status == "running" && details["run_id"] == "B" && details["tool_use_id"] == "same")
    );
    assert!(matches!(
        parse(serde_json::json!({"type":"result","num_turns":0,"result":""})).as_slice(),
        [EngineEvent::Done { .. }]
    ));
}

#[test]
fn claude_stopped_receipt_is_single_use_and_preserves_actual_results() {
    let parse = |engine: &claude::ClaudeEngine, value: Value| {
        let mut events = Vec::new();
        engine.parse_line(&value.to_string(), &mut events);
        events
    };
    let stopped = serde_json::json!({"type":"system","subtype":"task_notification",
        "task_id":"t","tool_use_id":"call","status":"stopped"});
    let empty = serde_json::json!({"type":"result","subtype":"success","num_turns":0,"result":""});
    let engine = claude::ClaudeEngine::new();
    parse(&engine, stopped.clone());
    assert!(parse(&engine, empty.clone()).is_empty());
    parse(&engine, stopped.clone());
    assert!(matches!(
        parse(&engine, empty.clone()).as_slice(),
        [EngineEvent::Done { .. }]
    ));

    for result in [
        serde_json::json!({"type":"result","subtype":"error_during_execution","num_turns":0}),
        serde_json::json!({"type":"result","is_error":true,"num_turns":0,"result":""}),
        serde_json::json!({"type":"result","num_turns":0,"result":"actual reply"}),
        serde_json::json!({"type":"result","num_turns":1,"result":""}),
        serde_json::json!({"type":"result","task_id":"other","num_turns":0,"result":""}),
    ] {
        let engine = claude::ClaudeEngine::new();
        parse(&engine, stopped.clone());
        let events = parse(&engine, result.clone());
        if result["is_error"] == true || result["subtype"] == "error_during_execution" {
            assert!(matches!(events.as_slice(), [EngineEvent::Error(_)]));
        } else if result["result"] == "actual reply" {
            assert!(
                matches!(events.as_slice(), [EngineEvent::Message { text, .. }, EngineEvent::Done { .. }] if text == "actual reply")
            );
        } else {
            assert!(matches!(events.as_slice(), [EngineEvent::Done { .. }]));
        }
        assert!(matches!(
            parse(&engine, empty.clone()).as_slice(),
            [EngineEvent::Done { .. }]
        ));
    }
}

#[tokio::test]
async fn claude_followup_requires_a_matching_accepted_stop_for_the_last_roster() {
    for case in [
        "natural",
        "ack-only",
        "metadata",
        "rejected",
        "timeout",
        "sibling",
        "replaced",
        "empty-first",
        "ack-last",
        "before-empty",
        "both-stopped",
    ] {
        let registry = Arc::new(ProcessRegistry::default());
        let emitter = Arc::new(CollectingEmitter::default());
        let core = TurnCore {
            sink: event_sink::EventSink::new(emitter.clone()),
            registry: registry.clone(),
            engine_id: "claude".into(),
            run_id: format!("claude-stop-evidence-{case}"),
            db: None,
            followup: Some(test_followup_prefs()),
        };
        let run = &core.run_id;
        activity::begin(run, "claude", 17);
        let mut state = TurnState::new(Some("session".into()));
        let engine = claude::ClaudeEngine::new();
        let mut feed = |frame: Value| {
            let mut events = Vec::new();
            engine.parse_line(&frame.to_string(), &mut events);
            for event in events {
                core.dispatch_event(&mut state, event);
            }
        };
        let a = serde_json::json!({"task_id":"t","run_id":"A","tool_use_id":"call"});
        let b = serde_json::json!({"task_id":"other","run_id":"B","tool_use_id":"b"});
        let roster = |tasks: Vec<Value>| {
            serde_json::json!({
                "type":"system","subtype":"background_tasks_changed","tasks":tasks
            })
        };
        let notify = |mut task: Value, status: &str| {
            task["type"] = Value::from("system");
            task["subtype"] = Value::from("task_notification");
            task["status"] = Value::from(status);
            task
        };
        feed(roster(if matches!(case, "sibling" | "both-stopped") {
            vec![a.clone(), b.clone()]
        } else {
            vec![a.clone()]
        }));
        feed(claude_result());
        let open = || registry.awaiting_followup("session").is_some();
        assert!(open());
        let id = "ccgui-task-stop";
        let reply = |subtype: &str| {
            serde_json::json!({"type":"control_response","response":{
                "request_id":id,"subtype":subtype,"response":{}
            }})
        };
        let mut rx = None;
        if case != "natural" {
            let owner = activity::claude_task_owner(run, "t").unwrap();
            assert!(activity::register_claude_stop(run, id, &owner));
            rx = Some(registry.register_pending_rpc_reply(run, id).unwrap());
            if case == "timeout" {
                registry.remove_pending_rpc_reply(run, id);
                activity::cancel_claude_stop(run, id);
            }
            if case != "ack-last" {
                feed(reply(if case == "rejected" {
                    "error"
                } else {
                    "success"
                }));
            }
        }
        if case == "replaced" {
            feed(roster(vec![
                serde_json::json!({"task_id":"t","run_id":"B","tool_use_id":"call"}),
            ]));
        }
        if case == "empty-first" {
            feed(roster(vec![]));
            assert!(!open(), "an empty roster cannot confirm a stop");
        }
        if !matches!(case, "ack-only" | "metadata") {
            feed(notify(
                a.clone(),
                if case == "natural" {
                    "completed"
                } else {
                    "stopped"
                },
            ));
        }
        if case == "both-stopped" {
            assert!(open());
            let second = "ccgui-task-other";
            let owner = activity::claude_task_owner(run, "other").unwrap();
            assert!(activity::register_claude_stop(run, second, &owner));
            let mut response = registry.register_pending_rpc_reply(run, second).unwrap();
            feed(roster(vec![]));
            feed(notify(b.clone(), "stopped"));
            assert!(!open());
            let mut ack = reply("success");
            ack["response"]["request_id"] = Value::from(second);
            feed(ack);
            assert!(response.try_recv().unwrap().is_ok());
            assert!(open());
        }
        if case == "before-empty" {
            // A send can win the race with the CLI's next roster. Do not
            // carry a phantom task into its new turn.
            assert!(open());
            assert!(state.saw_done);
            assert_eq!(activity::snapshot(&[run.clone()])[0].background_tasks, 0);
            activity::end(run);
            continue;
        }
        if case == "sibling" {
            feed(roster(vec![b.clone()]));
            assert!(open());
            assert!(activity::owns_claude_task(run, "other", Some("B")));
            feed(notify(b, "completed"));
        }
        feed(roster(vec![]));
        if case == "metadata" {
            feed(serde_json::json!({"type":"system","subtype":"task_updated",
                "task_id":"t","run_id":"A","tool_use_id":"call","patch":{"description":"late"}}));
        }
        if case == "ack-last" {
            assert!(!open());
            feed(reply("success"));
        }
        if let Some(mut rx) = rx {
            if case != "timeout" {
                assert_eq!(rx.try_recv().unwrap().is_ok(), case != "rejected");
            }
        }
        feed(reply("success"));
        feed(roster(vec![]));
        let manual = matches!(case, "empty-first" | "ack-last" | "both-stopped");
        assert_eq!(open(), manual, "{case}");
        if manual {
            let parked = registry.awaiting_followup("session").unwrap();
            let _claimed = registry.take_awaiting_followup(&parked).unwrap();
            feed(notify(a, "stopped"));
            feed(roster(vec![]));
            assert!(!open(), "duplicate notices must not offer another sender");
        } else {
            feed(claude_text_delta("automatic follow-up"));
            feed(claude_result());
        }
        core.sink.flush();
        let events = emitter.0.lock().unwrap();
        let turns = events
            .iter()
            .filter_map(|e| match e["kind"].as_str()? {
                kind @ ("done" | "delta" | "turn_resumed" | "error") => Some(kind),
                _ => None,
            })
            .collect::<Vec<_>>();
        if manual {
            assert_eq!(turns, ["done"]);
            assert!(state.followup_deadline.is_none());
        } else {
            assert_eq!(turns, ["done", "turn_resumed", "delta", "done"], "{case}");
        }
        activity::end(run);
    }
}

#[tokio::test]
async fn claude_id_only_roster_after_retry_reopens_input_without_control_rights() {
    let registry = Arc::new(ProcessRegistry::default());
    let core = TurnCore {
        sink: event_sink::EventSink::new(Arc::new(CollectingEmitter::default())),
        registry: registry.clone(),
        engine_id: "claude".into(),
        run_id: "claude-legacy-reopen".into(),
        db: None,
        followup: Some(test_followup_prefs()),
    };
    let engine = claude::ClaudeEngine::new();
    let mut state = TurnState::new(Some("session".into()));
    let listed = serde_json::json!({"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"a1"}]});
    for (line, open) in [
        (listed.clone(), false),
        (claude_result(), true),
        (claude_tasks_changed(&[]), false),
        (
            serde_json::json!({"type":"system","subtype":"api_retry","attempt":1,"max_retries":8,"retry_delay_ms":180000}),
            false,
        ),
        (listed, true),
    ] {
        let mut events = Vec::new();
        engine.parse_line(&line.to_string(), &mut events);
        for event in events {
            core.dispatch_event(&mut state, event);
        }
        assert_eq!(
            registry.awaiting_followup("session").is_some(),
            open,
            "{line}"
        );
    }
    assert!(state.followup_deadline.is_none());
    assert!(activity::claude_task_owner(&core.run_id, "a1").is_none());
    assert!(registry
        .take_awaiting_followup(&registry.awaiting_followup("session").unwrap())
        .is_some());
    activity::end(&core.run_id);
}
