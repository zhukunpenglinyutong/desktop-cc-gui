use super::*;

#[test]
fn adjacent_commands_in_other_transcripts_do_not_imply_a_pair() {
    for engine in ["claude", "pi", "omp"] {
        let (user, marker) = if engine == "claude" {
            (
                claude_user("/compact", false),
                claude_compact_summary("摘要"),
            )
        } else {
            (
                serde_json::json!({"type":"message","message":{"role":"user","content":"/compact"}}),
                serde_json::json!({"type":"compaction","summary":"摘要"}),
            )
        };
        let input = format!("{user}\n{marker}");
        let parsed = collect_session(
            input.as_bytes(),
            &extractor_for(engine, ImageMode::Collect),
            &HashSet::new(),
        );
        assert_eq!(parsed.messages.len(), 2, "{engine}");
        assert_eq!(parsed.messages[0].role, "user");
        assert_eq!(parsed.messages[1].role, COMPACT_SUMMARY_ROLE);
        assert_eq!(parsed.messages[1].compact_command_seq, None);
    }
}

#[test]
fn claude_line_extracts_thinking_and_tool_in_order() {
    let line: Value = serde_json::json!({
        "type": "assistant",
        "timestamp": "2026-09-05T11:12:16.469Z",
        "message": {
            "role": "assistant",
            "content": [
                {"type": "thinking", "thinking": "ponder", "signature": "sig"},
                {"type": "text", "text": "reply"},
                {"type": "tool_use", "name": "Bash", "input": {"command": "ls"}}
            ]
        }
    });
    let rows = extract_claude_line(&line, ImageMode::Collect);
    let roles: Vec<&str> = rows.iter().map(|r| r.role.as_str()).collect();
    assert_eq!(roles, ["thinking", "assistant", "tool"]);
    assert_eq!(rows[0].text, "ponder");
    assert_eq!(rows[1].text, "reply");
    assert_eq!(rows[2].text, "Bash");
    assert_eq!(rows[2].args, Some(serde_json::json!({"command": "ls"})));
}

#[test]
fn claude_tool_use_row_carries_todowrite_snapshot() {
    let line: Value = serde_json::json!({
        "type": "assistant",
        "timestamp": "2026-09-05T11:12:16.469Z",
        "message": {
            "role": "assistant",
            "content": [
                {"type": "tool_use", "name": "TodoWrite", "input": {"todos": [
                    {"content": "scan files", "status": "completed"},
                    {"content": "write code", "status": "in_progress"},
                    {"content": "run tests", "status": "pending"},
                    {"content": "deploy", "status": "blocked"}
                ]}}
            ]
        }
    });
    let rows = extract_claude_line(&line, ImageMode::Collect);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].role, "tool");
    let todos = rows[0].todos.as_ref().expect("todos payload");
    assert!(todos.replace);
    let statuses: Vec<&str> = todos.items.iter().map(|i| i.status.as_str()).collect();
    assert_eq!(statuses, ["complete", "active", "pending", "blocked"]);
    assert_eq!(todos.items[1].content, "write code");
}

/// A batch of parallel TaskCreate calls
/// settles by id. Pairing on "the latest unanswered row" instead hands
/// every result to the last call of the batch, which is what left the
/// run-status task list stuck on "pending".
#[test]
fn claude_parallel_tool_results_pair_with_their_call_ids() {
    let call = |id: &str, subject: &str| {
        serde_json::json!({
            "type": "assistant", "timestamp": "2026-10-21T08:10:10Z",
            "message": {"role": "assistant", "content": [
                {"type": "tool_use", "id": id, "name": "TaskCreate",
                 "input": {"subject": subject, "description": "", "activeForm": subject}}
            ]}
        })
    };
    let result = |call_id: &str, text: &str| {
        serde_json::json!({
            "type": "user", "timestamp": "2026-10-21T08:10:11Z",
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": call_id, "content": text}
            ]}
        })
    };
    let lines = vec![
        call("call-a", "实测 Python 版"),
        call("call-b", "打包 exe"),
        // Results arrive in completion order, not call order.
        result("call-b", "Task #2 created successfully: 打包 exe"),
        result("call-a", "Task #1 created successfully: 实测 Python 版"),
    ];
    let input = lines
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    let extractor: LineExtractor<'_> =
        Box::new(|value: &Value| extract_claude_line(value, ImageMode::Collect));
    let parsed = collect_session(std::io::Cursor::new(input), &extractor, &HashSet::new());

    assert_eq!(parsed.messages.len(), 2);
    let (first, second) = (&parsed.messages[0], &parsed.messages[1]);
    assert_eq!(first.text, "TaskCreate");
    assert_eq!(
        first.result,
        Some(serde_json::json!(
            "Task #1 created successfully: 实测 Python 版"
        ))
    );
    assert_eq!(
        second.result,
        Some(serde_json::json!("Task #2 created successfully: 打包 exe"))
    );
    // The result also teaches the row the id every later TaskUpdate names.
    let first_todos = first.todos.as_ref().expect("create payload");
    assert_eq!(first_todos.items[0].id.as_deref(), Some("1"));
    let second_todos = second.todos.as_ref().expect("create payload");
    assert_eq!(second_todos.items[0].id.as_deref(), Some("2"));
}

    #[test]
    fn claude_failure_keeps_its_receipt_position_and_unqualified_reuse_stays_unbound() {
        let rows = [
            serde_json::json!({"type":"assistant","message":{"role":"assistant","content":[
                {"type":"tool_use","name":"Bash","id":"a","input":{"command":"sleep 3"}}
            ]}}),
            serde_json::json!({"type":"system","subtype":"task_started","task_id":"t","run_id":"A","tool_use_id":"a"}),
            serde_json::json!({"type":"user","message":{"role":"user","content":[
                {"type":"tool_result","tool_use_id":"a","is_error":true,"content":"launch failed"}
            ]}}),
            serde_json::json!({"type":"system","subtype":"task_started","task_id":"t","run_id":"B","tool_use_id":"b"}),
            serde_json::json!({"type":"system","subtype":"task_notification","task_id":"t","status":"failed"}),
        ];
        let body = rows.iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
        let parsed = collect_session(std::io::Cursor::new(body), &extractor_for("claude", ImageMode::Collect), &HashSet::new());
        let messages = parsed.messages;
        assert_eq!(messages[0].seq, 1);
        assert_eq!(messages[0].result.as_ref().unwrap()["receiptOrder"], 3);
        assert_eq!(messages[1].result.as_ref().unwrap()["claudeTask"]["run_id"], "A");
        assert_eq!(messages[2].result.as_ref().unwrap()["claudeTask"]["run_id"], "B");
        assert!(messages[3].result.as_ref().unwrap()["claudeTask"].get("run_id").is_none());
    }

/// Reading a task back (TaskGet) is not an update: its row carries no todo
/// patch, so replaying history cannot reset a finished task to pending.
    #[test]
    fn claude_history_retains_failures_task_notifications_and_call_bindings() {
        let lines = [
            serde_json::json!({ "type": "assistant", "message": { "role": "assistant", "content": [
                { "type": "tool_use", "id": "failed-call", "name": "Bash", "input": { "command": "exit 2" } },
                { "type": "tool_use", "id": "bg-call", "name": "Bash", "input": { "command": "sleep 120", "run_in_background": true } }
            ] } }),
            serde_json::json!({ "type": "user", "message": { "role": "user", "content": [
                { "type": "tool_result", "tool_use_id": "failed-call", "is_error": true, "content": "Exit code 2" },
                { "type": "tool_result", "tool_use_id": "bg-call", "content": "Command running in background with ID: bg" }
            ] } }),
            serde_json::json!({ "type": "system", "subtype": "task_started", "task_id": "bg", "tool_use_id": "bg-call", "is_backgrounded": true }),
            serde_json::json!({ "type": "system", "subtype": "task_notification", "task_id": "bg", "status": "completed" }),
        ];
        let body = lines.iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
        let parsed = collect_session(std::io::Cursor::new(body), &extractor_for("claude", ImageMode::Collect), &HashSet::new());
        assert_eq!(parsed.messages[0].tool_call_id.as_deref(), Some("failed-call"));
        assert_eq!(parsed.messages[0].result.as_ref().unwrap()["isError"], true);
        assert_eq!(parsed.messages[0].result.as_ref().unwrap()["aggregatedOutput"], "Exit code 2");
        assert_eq!(parsed.messages[2].result.as_ref().unwrap()["claudeTask"]["tool_use_id"], "bg-call");
        assert_eq!(parsed.messages[3].result.as_ref().unwrap()["claudeTask"]["status"], "completed");
        let json = serde_json::to_value(&parsed.messages).unwrap();
        assert_eq!(json[1]["toolCallId"], "bg-call");
    }

#[test]
fn claude_task_get_row_carries_no_todo_patch() {
    let call = |id: &str, name: &str, input: Value| {
        serde_json::json!({
            "type": "assistant", "timestamp": "2026-10-21T08:10:10Z",
            "message": {"role": "assistant", "content": [
                {"type": "tool_use", "id": id, "name": name, "input": input}
            ]}
        })
    };
    let result = |call_id: &str, text: &str| {
        serde_json::json!({
            "type": "user", "timestamp": "2026-10-21T08:10:11Z",
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": call_id, "content": text}
            ]}
        })
    };
    let lines = vec![
        call(
            "call-c",
            "TaskCreate",
            serde_json::json!({"subject": "A", "description": ""}),
        ),
        result("call-c", "Task #1 created successfully: A"),
        call(
            "call-u",
            "TaskUpdate",
            serde_json::json!({"taskId": "1", "status": "completed"}),
        ),
        result("call-u", "Updated task #1 status"),
        call("call-g", "TaskGet", serde_json::json!({"taskId": "1"})),
        result("call-g", "Task #1: A\nStatus: completed\nDescription: "),
    ];
    let input = lines
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    let extractor: LineExtractor<'_> =
        Box::new(|value: &Value| extract_claude_line(value, ImageMode::Collect));
    let parsed = collect_session(std::io::Cursor::new(input), &extractor, &HashSet::new());

    assert_eq!(parsed.messages.len(), 3);
    assert_eq!(
        parsed.messages[0].todos.as_ref().unwrap().items[0]
            .id
            .as_deref(),
        Some("1")
    );
    assert_eq!(
        parsed.messages[1].todos.as_ref().unwrap().items[0].status,
        "complete"
    );
    assert_eq!(parsed.messages[2].text, "TaskGet");
    assert!(parsed.messages[2].todos.is_none());
}

#[test]
fn claude_line_drops_is_meta_command_expansion() {
    let expansion: Value = serde_json::json!({
        "type": "user",
        "isMeta": true,
        "timestamp": "2026-09-08T10:00:00.000Z",
        "message": {
            "role": "user",
            "content": [{"type": "text", "text": "# 代码审查\n对未提交更改进行全面的安全和质量审查"}]
        }
    });
    assert!(extract_claude_line(&expansion, ImageMode::Collect).is_empty());
}

fn claude_user(text: &str, is_meta: bool) -> Value {
    serde_json::json!({
        "type": "user",
        "isMeta": is_meta,
        "timestamp": "2026-09-28T11:51:19.751Z",
        "message": {
            "role": "user",
            "content": [{"type": "text", "text": text}]
        }
    })
}

fn claude_texts(lines: &[Value]) -> Vec<String> {
    let input = lines
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    let extractor = extractor_for("claude", ImageMode::Collect);
    collect_session(std::io::Cursor::new(input), &extractor, &HashSet::new())
        .messages
        .into_iter()
        .map(|m| m.text)
        .collect()
}

/// The summary line exactly as Claude Code 2.1.337 writes it: an ordinary
/// `user` turn (string content) plus the CLI's own marker. The marker is the
/// identity; its body is never matched.
fn claude_compact_summary(text: &str) -> Value {
    serde_json::json!({
        "type": "user",
        "isCompactSummary": true,
        "isVisibleInTranscriptOnly": true,
        "timestamp": "2026-12-11T10:00:00.000Z",
        "message": {"role": "user", "content": text}
    })
}

fn claude_summary_body() -> String {
    "This session is being continued from a previous conversation that ran out of context. The summary below covers the earlier portion of the conversation.".to_string()
}

#[test]
fn claude_local_commands_stay_out_of_the_conversation() {
    let caveat = "<local-command-caveat>Caveat: The messages below were generated by the user while running local commands.</local-command-caveat>";
    let model = "<command-name>/model</command-name>\n            <command-message>model</command-message>\n            <command-args></command-args>";
    let stdout = "<local-command-stdout>Set model to `Opus 5.5` and saved as your default for new sessions</local-command-stdout>";
    let login = "<command-name>/login</command-name>\n            <command-message>login</command-message>\n            <command-args></command-args>";
    let lines = vec![
        claude_user(caveat, true),
        claude_user(model, false),
        claude_user(stdout, false),
        claude_user("review下本地代码", false),
        serde_json::json!({
            "type": "assistant",
            "timestamp": "2026-09-28T12:00:25.817Z",
            "message": {"role": "assistant", "content": [{"type": "text", "text": "看过了"}]}
        }),
        claude_user(caveat, true),
        claude_user(login, false),
        claude_user(
            "<local-command-stdout>Login successful</local-command-stdout>",
            false,
        ),
        claude_user("你能干啥", false),
    ];
    assert_eq!(
        claude_texts(&lines),
        ["review下本地代码", "看过了", "你能干啥"]
    );

    let input = lines
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    let mut acc = ScanAcc::default();
    walk_lines(
        std::io::Cursor::new(input),
        &extractor_for("claude", ImageMode::SkipDataUrls),
        &HashSet::new(),
        |_, row| acc.accept(row),
    )
    .unwrap();
    assert_eq!(acc.finish().title, "review下本地代码");
}

#[test]
fn claude_skill_command_without_caveat_stays_visible() {
    let text = "<command-message>aimax:code-review</command-message>\n<command-name>/aimax:code-review</command-name>\n<command-args>审查1772</command-args>";
    assert_eq!(
        claude_texts(&[claude_user(text, false)]),
        ["/aimax:code-review 审查1772"]
    );
}

/// 分叉切点用的「可见 user 行号」必须与提取器同源：列出的行号就是
/// `parse_session_file` 里那些 user 消息所在的原始行，末尾再加一个"文件
/// 末尾"哨兵。会话分叉整条链路都压在这上面（切点 = 第 n+1 条可见 user 行），
/// 所以把每种形状钉在确切行号上：CLI chrome（caveat / 窗内信封 / stdout）、
/// 工具结果轮、`isMeta` 展开都不占行号；真实提问、窗外的 skill 信封、纯图片轮
/// 各占一行。行号一旦与解析口径分家，分叉就会静默少复制若干轮。
#[test]
fn claude_user_row_lines_match_the_visible_rows() {
    let caveat = "<local-command-caveat>Caveat: local command.</local-command-caveat>";
    let model = "<command-name>/model</command-name>\n<command-message>model</command-message>\n<command-args></command-args>";
    let skill = "<command-message>aimax:code-review</command-message>\n<command-name>/aimax:code-review</command-name>\n<command-args>审查1772</command-args>";
    let image = serde_json::json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "aGk="}}
            ]
        }
    });
    let tool_result = serde_json::json!({
        "type": "user",
        "message": {"role": "user", "content": [{"type": "tool_result", "content": "输出"}]}
    });
    let lines = vec![
        claude_user(caveat, true), // 0 CLI chrome：开窗
        claude_user(model, false), // 1 CLI chrome：窗内信封
        claude_user(
            "<local-command-stdout>Set model to Opus</local-command-stdout>",
            false,
        ), // 2 CLI chrome：stdout
        claude_user("先看一眼仓库结构", false), // 3 可见（同时关掉上面的窗口）
        tool_result,               // 4 工具结果轮：不占行号
        claude_user(skill, false), // 5 可见：窗口已关，信封按 `命令 参数` 显示
        claude_user("被展开的命令", true), // 6 isMeta 展开：不占行号
        image,                     // 7 可见：纯图片轮（文本为空）
        claude_user("你能干啥", false), // 8 可见
    ];
    let input = lines
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");

    let cursor = || std::io::Cursor::new(input.clone());
    assert_eq!(
        user_row_lines("claude", cursor(), &HashSet::new()),
        [3, 5, 7, 8, usize::MAX],
        "可见 user 行的行号（0 起）+ 末尾哨兵"
    );
    // 与解析同源：去掉哨兵后的条数必须等于解析出的 user 消息数。
    let parsed = collect_session(
        cursor(),
        &extractor_for("claude", ImageMode::Collect),
        &HashSet::new(),
    );
    let texts: Vec<String> = parsed
        .messages
        .iter()
        .filter(|m| m.role == "user")
        .map(|m| m.text.clone())
        .collect();
    assert_eq!(
        texts,
        [
            "先看一眼仓库结构",
            "/aimax:code-review 审查1772",
            "",
            "你能干啥"
        ],
        "行号表与解析结果必须是同一批 user 轮"
    );
}

#[test]
fn claude_local_command_string_content_is_dropped() {
    let lines = vec![
        serde_json::json!({
            "type": "user",
            "isMeta": true,
            "message": {"role": "user", "content": "<local-command-caveat>Caveat: local command.</local-command-caveat>"}
        }),
        serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": "<command-name>/effort</command-name>\n            <command-message>effort</command-message>\n            <command-args></command-args>"}
        }),
        serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": "<local-command-stdout>Set effort level to xhigh</local-command-stdout>"}
        }),
        serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": "你再设计下看看"}
        }),
    ];
    assert_eq!(claude_texts(&lines), ["你再设计下看看"]);
}

#[test]
fn claude_clear_without_stdout_does_not_become_the_title() {
    let caveat = "<local-command-caveat>Caveat: local command.</local-command-caveat>";
    let clear = "<command-name>/clear</command-name>\n            <command-message>clear</command-message>\n            <command-args></command-args>";
    let lines = vec![
        claude_user(caveat, true),
        claude_user(clear, false),
        claude_user("你好", false),
    ];
    assert_eq!(claude_texts(&lines), ["你好"]);
}

#[test]
fn claude_compact_boundary_extracts_post_tokens_into_usage() {
    let line: Value = serde_json::json!({
        "type": "system",
        "subtype": "compact_boundary",
        "timestamp": "2026-09-10T05:55:55.956Z",
        "compactMetadata": {
            "preTokens": 30190,
            "postTokens": 8038,
            "durationMs": 4207
        }
    });
    let rows = extract_claude_line(&line, ImageMode::Collect);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].role, "__usage__");
    let usage = rows[0].usage.as_ref().expect("usage object");
    assert_eq!(
        usage.get("input_tokens").and_then(Value::as_i64),
        Some(8038)
    );
    assert_eq!(
        usage.get("total_tokens").and_then(Value::as_i64),
        Some(8038)
    );
}

/// Issue #1603: history reload turns the CLI's compaction summary into a
/// plain `user` row, so it used to render as a user bubble. The marker
/// retags it for the timeline's grey line.
#[test]
fn claude_compact_summary_row_is_tagged_not_a_user_turn() {
    let lines = vec![
        claude_compact_summary(&claude_summary_body()),
        claude_user("继续之前的任务", false),
    ];
    let input = lines
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    let extractor = extractor_for("claude", ImageMode::Collect);
    let parsed = collect_session(std::io::Cursor::new(input), &extractor, &HashSet::new());

    assert_eq!(parsed.messages[0].role, COMPACT_SUMMARY_ROLE);
    assert_eq!(parsed.messages[0].text, claude_summary_body());
    // A user turn without the marker keeps its role and its text.
    assert_eq!(parsed.messages[1].role, "user");
    assert_eq!(parsed.messages[1].text, "继续之前的任务");
}

/// The summary is no longer a user turn: the fork cut's row table and the
/// anchor's candidate set (`role == "user"`, matched by user-text SHA-256
/// in `engine::fork::anchor::anchor_hit_index`) both keep only the real
/// prompts, so an ordinary anchor still lands on its own turn.
#[test]
fn claude_compact_summary_never_counts_as_a_user_turn() {
    let lines = vec![
        claude_user("第一轮", false),
        claude_compact_summary(&claude_summary_body()),
        claude_user("第二轮", false),
    ];
    let input = lines
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");

    assert_eq!(
        user_row_lines(
            "claude",
            std::io::Cursor::new(input.clone()),
            &HashSet::new()
        ),
        [0, 2, usize::MAX],
        "摘要行不占 user 行号，切点仍落在两条真实提问上"
    );

    let extractor = extractor_for("claude", ImageMode::Collect);
    let parsed = collect_session(std::io::Cursor::new(input), &extractor, &HashSet::new());
    let anchors: Vec<&str> = parsed
        .messages
        .iter()
        .filter(|m| m.role == "user")
        .map(|m| m.text.as_str())
        .collect();
    assert_eq!(anchors, ["第一轮", "第二轮"], "分叉锚点候选集不变");
}

/// `ScanAcc::accept` counts every text-bearing row regardless of role and
/// draws titles only from `user` rows: the summary still adds the same 1 to
/// the sidebar count, and can no longer become a session title.
#[test]
fn claude_compact_summary_keeps_the_sidebar_count() {
    let dir = std::env::temp_dir().join(format!("ccgui-extract-summary-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("session.jsonl");
    let lines = vec![
        claude_user("第一轮", false),
        claude_compact_summary(&claude_summary_body()),
        claude_user("第二轮", false),
    ];
    std::fs::write(
        &path,
        lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .expect("write transcript");

    let scan = scan_summary_file("claude", &path, &HashSet::new()).expect("scan");
    assert_eq!(scan.message_count, 3, "摘要行文本非空，计数口径不变");
    assert_eq!(scan.title, "第一轮", "标题仍取第一条真实提问");

    std::fs::remove_dir_all(&dir).ok();
}
