use super::*;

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
    assert_eq!(kinds, ["delta", "done", "turn_resumed", "delta", "done"]);
    assert_eq!(events[0]["data"], "parent started");
    assert_eq!(events[3]["data"], "parent reply");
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
        ["delta", "done", "turn_resumed", "delta", "done"],
        "{events:?}"
    );
    assert_eq!(events[3]["data"], "background task finished");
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
        ["delta", "done", "turn_resumed", "delta", "done"],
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
    let events =
        replay_engine_output("claude", Box::new(claude::ClaudeEngine::new()), &lines).await;
    let kinds: Vec<_> = events
        .iter()
        .map(|event| event["kind"].as_str().unwrap())
        .collect();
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
