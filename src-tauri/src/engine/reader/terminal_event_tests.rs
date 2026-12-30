use super::*;

#[derive(Default)]
struct Collector(Mutex<Vec<Value>>);
impl event_sink::Emit for Collector {
    fn emit_json(&self, _: &str, raw: &str) {
        self.0
            .lock()
            .unwrap()
            .extend(serde_json::from_str::<Vec<Value>>(raw).unwrap());
    }
    }

    #[tokio::test]
    async fn terminal_cards_tasks_and_control_replies_coexist_without_reopening_turn() {
        let collector = Arc::new(Collector::default());
        let core = TurnCore {
            sink: event_sink::EventSink::new(collector.clone()),
            registry: Arc::new(ProcessRegistry::default()),
            engine_id: "claude".into(), run_id: "late-cards-tasks".into(), db: None, followup: None,
        };
        let mut state = TurnState::new(Some("session".into()));
        core.dispatch_event(&mut state, EngineEvent::Error("failed".into()));
        core.dispatch_event(&mut state, EngineEvent::QuestionSettled { request_id: "q".into() });
        core.dispatch_event(&mut state, EngineEvent::PlanReviewSettled { plan_id: "p".into(), revision: 1, status: "expired".into() });
        core.dispatch_event(&mut state, EngineEvent::ClaudeTask { id: "bg".into(), status: "stopped".into(), details: Default::default() });
        core.dispatch_event(&mut state, EngineEvent::TaskControlReply { request_id: "stop".into(), result: Ok(serde_json::json!({})) });
        core.sink.flush();
        let events = collector.0.lock().unwrap();
        assert!(events.iter().any(|e| e["kind"] == "question_settled"));
        assert!(events.iter().any(|e| e["kind"] == "plan_review_settled"));
        assert!(events.iter().any(|e| e["data"]["result"]["claudeTask"]["status"] == "stopped"));
        assert!(!events.iter().any(|e| e["kind"] == "turn_resumed"));
}

#[tokio::test]
async fn settled_cards_are_emitted_after_a_terminal_error() {
    let collector = Arc::new(Collector::default());
    let core = TurnCore {
        sink: event_sink::EventSink::new(collector.clone()),
        registry: Arc::new(ProcessRegistry::default()),
        engine_id: "claude".into(),
        run_id: "card-settlement-after-error".into(),
        db: None,
        followup: None,
    };
    let mut state = TurnState::new(Some("session".into()));
    core.dispatch_event(
        &mut state,
        EngineEvent::Question {
            request_id: "question".into(),
            tool_use_id: None,
            input: serde_json::json!({"questions": [{"question": "Continue?"}]}),
        },
    );
    core.dispatch_event(&mut state, EngineEvent::Error("stream failed".into()));
    core.dispatch_event(
        &mut state,
        EngineEvent::QuestionSettled {
            request_id: "question".into(),
        },
    );
    core.sink.flush();
    let events = collector.0.lock().unwrap();
    let kinds: Vec<_> = events
        .iter()
        .filter_map(|event| event["kind"].as_str())
        .collect();
    assert_eq!(kinds, ["question", "error", "question_settled"]);
}

#[tokio::test]
async fn plugin_pi_and_codex_terminals_wait_for_confirmed_exit() {
    for engine in ["pi", "codex"] {
        for fail in [false, true] {
            let collector = Arc::new(Collector::default());
            let core = TurnCore {
                sink: event_sink::EventSink::with_name(
                    collector.clone(),
                    event_sink::PLUGIN_AGENT_EVENT_NAME,
                ),
                registry: Arc::new(ProcessRegistry::default()),
                engine_id: engine.into(),
                run_id: "pa-relay-test".into(),
                db: None,
                followup: None,
            };
            let mut state = TurnState::new(None);
            core.dispatch_event(
                &mut state,
                if fail {
                    EngineEvent::Error("failed".into())
                } else {
                    EngineEvent::Done {
                        session_id: None,
                        usage: None,
                    }
                },
            );
            core.sink.flush();
            assert!(collector.0.lock().unwrap().is_empty());
            state.confirm_exit(&core);
            state.confirm_exit(&core);
            core.sink.flush();
            let events = collector.0.lock().unwrap();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0]["kind"], if fail { "error" } else { "done" });
        }
    }
}

#[tokio::test]
async fn usage_reports_carry_the_measured_generation_window() {
    let collector = Arc::new(Collector::default());
    let core = TurnCore {
        sink: event_sink::EventSink::new(collector.clone()),
        registry: Arc::new(ProcessRegistry::default()),
        engine_id: "pi".into(),
        run_id: "gen-ms-test".into(),
        db: None,
        followup: None,
    };
    let mut state = TurnState::new(Some("session".into()));
    let tool_start = || EngineEvent::Message {
        role: "tool".into(),
        text: "read".into(),
        path: None,
        todos: None,
        args: None,
        result: None,
        patch: false,
        tool_call_id: None,
    };

    // Explicit window: a mid-response tool row (claude streams tool args
    // inside the same message) must not close it.
    core.dispatch_event(&mut state, EngineEvent::Generation { active: true });
    core.dispatch_event(&mut state, EngineEvent::Delta("hi".into()));
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    core.dispatch_event(&mut state, tool_start());
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    core.dispatch_event(
        &mut state,
        EngineEvent::Usage(serde_json::json!({"output_tokens": 3})),
    );

    // Implicit (delta-opened) window: the tool row closes it, so the
    // next usage report only measures what ran before the tool.
    core.dispatch_event(&mut state, EngineEvent::Delta("mid".into()));
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    core.dispatch_event(&mut state, tool_start());
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    core.dispatch_event(
        &mut state,
        EngineEvent::Usage(serde_json::json!({"output_tokens": 3})),
    );

    core.sink.flush();
    let events = collector.0.lock().unwrap();
    let usages: Vec<u64> = events
        .iter()
        .filter(|event| event["kind"] == "usage")
        .filter_map(|event| event.get("genMs").and_then(Value::as_u64))
        .collect();
    assert_eq!(usages.len(), 2, "both usage reports carry genMs");
    assert!(
        usages[0] >= 200,
        "explicit window ignored the tool row: {usages:?}"
    );
    assert!(
        usages[1] < 200,
        "implicit window closed at the tool row: {usages:?}"
    );
}

#[tokio::test]
async fn live_tool_result_images_leave_as_store_references() {
    let collector = Arc::new(Collector::default());
    let core = TurnCore {
        sink: event_sink::EventSink::new(collector.clone()),
        registry: Arc::new(ProcessRegistry::default()),
        engine_id: "claude".into(),
        run_id: "image-payload-test".into(),
        db: None,
        followup: None,
    };
    let mut state = TurnState::new(None);
    core.dispatch_event(
        &mut state,
        EngineEvent::Message {
            role: "tool".into(),
            text: "screenshot".into(),
            path: None,
            todos: None,
            args: None,
            result: Some(serde_json::json!([
                {"type": "text", "text": "ready"},
                {"type": "image", "source": {
                    "type": "base64", "media_type": "image/png", "data": "aGk="
                }}
            ])),
            patch: true,
            tool_call_id: Some("tool-1".into()),
        },
    );
    core.sink.flush();
    let events = collector.0.lock().unwrap();
    let message = events
        .iter()
        .find(|event| event["kind"] == "message")
        .expect("tool event");
    let rendered = message.to_string();
    assert!(
        !rendered.contains("\"data\":\"aGk=\""),
        "base64 leaked: {rendered}"
    );
    assert!(rendered.contains("ccgui-image:"), "{rendered}");
}

#[tokio::test]
async fn terminal_runs_do_not_emit_late_usage_text_or_duplicate_completion() {
    for fail in [false, true] {
        let collector = Arc::new(Collector::default());
        let core = TurnCore {
            sink: event_sink::EventSink::new(collector.clone()),
            registry: Arc::new(ProcessRegistry::default()),
            engine_id: "codex".into(),
            run_id: "terminal-test".into(),
            db: None,
            followup: None,
        };
        let mut state = TurnState::new(Some("session".into()));
        core.dispatch_event(&mut state, EngineEvent::Delta("完成中文与 emoji 🐎".into()));
        core.dispatch_event(
            &mut state,
            EngineEvent::Usage(
                serde_json::json!({"input_tokens": 90000, "model_context_window":1000000}),
            ),
        );
        core.dispatch_event(
            &mut state,
            if fail {
                EngineEvent::Error("failed".into())
            } else {
                EngineEvent::Done {
                    session_id: None,
                    usage: None,
                }
            },
        );
        core.dispatch_event(
            &mut state,
            EngineEvent::Usage(serde_json::json!({"input_tokens":90000})),
        );
        core.dispatch_event(&mut state, EngineEvent::Delta("late".into()));
        core.dispatch_event(
            &mut state,
            EngineEvent::Done {
                session_id: None,
                usage: None,
            },
        );
        core.sink.flush();
        let events = collector.0.lock().unwrap();
        let kinds: Vec<_> = events
            .iter()
            .map(|event| event["kind"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            ["delta", "usage", if fail { "error" } else { "done" }]
        );
        assert_eq!(events[0]["data"], "完成中文与 emoji 🐎");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn plugin_pi_interrupt_emits_terminal_only_after_child_exit() {
    for early_done in [false, true] {
        let mut command = Command::new("sh");
        let delta = r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"ready"}}"#;
        let done = if early_done {
            r#"printf '%s\n' '{"type":"agent_end","messages":[{"role":"assistant","stopReason":"stop"}]}';"#
        } else {
            ""
        };
        command.args([
            "-c",
            &format!("printf '%s\\n' '{delta}'; {done} exec sleep 30"),
        ]);
        command
            .stdout(std::process::Stdio::piped())
            .process_group(0)
            .kill_on_drop(true);
        let mut child = command.spawn().unwrap();
        let pid = child.id().unwrap();
        let stdout = child.stdout.take().unwrap();
        let child = Arc::new(TokioMutex::new(child));
        let collector = Arc::new(Collector::default());
        let sink = event_sink::EventSink::with_name(
            collector.clone(),
            event_sink::PLUGIN_AGENT_EVENT_NAME,
        );
        let registry = Arc::new(ProcessRegistry::default());
        let killed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let run_id = "pa-relay-interrupt";
        registry.insert(
            run_id.into(),
            crate::engine::ChildEntry {
                child: Some(child.clone()),
                pid,
                run_id: run_id.into(),
                killed: killed.clone(),
                reader_abort: Arc::new(std::sync::OnceLock::new()),
                stdin: None,
                questions: Arc::new(Mutex::new(std::collections::HashMap::new())),
                plans: Arc::new(Mutex::new(std::collections::HashMap::new())),
            },
        );
        let context = RunContext {
            core: TurnCore {
                sink: sink.clone(),
                registry: registry.clone(),
                engine_id: "pi".into(),
                run_id: run_id.into(),
                db: None,
                followup: None,
            },
            engine_impl: Box::new(crate::engine::pi_family::pi()),
            pid,
            preassigned_session_id: None,
            initial_model: None,
            comparison_model: None,
            initial_effort: None,
            child: child.clone(),
            killed,
            cleanup_files: vec![],
            mcp_restore: None,
            stderr_buf: Arc::new(Mutex::new(String::new())),
            stdout_plain_buf: Arc::new(Mutex::new(String::new())),
        };
        let reader = tokio::spawn(run_reader(stdout, context));
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                sink.flush();
                if !collector.0.lock().unwrap().is_empty() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        sink.flush();
        assert!(!collector
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event["kind"].as_str(), Some("done" | "error"))));
        assert!(registry.kill(run_id));
        tokio::time::timeout(std::time::Duration::from_secs(3), reader)
            .await
            .unwrap()
            .unwrap();
        assert!(child.lock().await.try_wait().unwrap().is_some());
        assert_eq!(registry.active_run_count(), 0);
        let events = collector.0.lock().unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event["kind"].as_str(), Some("done" | "error")))
                .count(),
            1
        );
        assert_eq!(events.last().unwrap()["kind"], "done");
    }
}

#[tokio::test]
async fn mixed_event_replay_keeps_sequence_and_only_one_terminal() {
    use EngineEvent::*;
    for failed in [false, true] {
        let collector = Arc::new(Collector::default());
        let core = TurnCore {
            sink: event_sink::EventSink::new(collector.clone()),
            registry: Arc::new(ProcessRegistry::default()),
            engine_id: "claude".into(),
            run_id: format!("dispatch-mixed-{failed}"),
            db: None,
            followup: None,
        };
        let mut state = TurnState::new(Some("fixture".into()));
        for event in [
            Launch {
                comparison_model: Some(None),
                model: Some("requested".into()),
                effort: None,
                reports_served: true,
            },
            Model("reported".into()),
            Effort("high".into()),
            Served {
                model: Some("reported".into()),
                effort: Some("high".into()),
            },
            Retry {
                attempt: 1,
                max: 2,
                message: "temporary".into(),
            },
            Block {
                kind: Some("thinking"),
            },
            Generation { active: true },
            Thinking("中".into()),
            Delta("文🙂".into()),
            Generation { active: false },
            Usage(serde_json::json!({"input_tokens": 7})),
            Compaction {
                active: true,
                reason: None,
            },
            Compaction {
                active: false,
                reason: None,
            },
            Warn("notice".into()),
            Question {
                request_id: "choice".into(),
                tool_use_id: None,
                input: serde_json::json!({}),
            },
            QuestionSettled {
                request_id: "choice".into(),
            },
            PlanDraft {
                plan_id: "p".into(),
                text: "draft".into(),
                replace: true,
            },
            AttemptEnd {
                error: failed.then(|| "failed".to_string()),
            },
            AgentSettled,
            Delta("late".into()),
            AgentSettled,
            Done {
                session_id: None,
                usage: None,
            },
            Error("late failure".into()),
        ] {
            core.dispatch_event(&mut state, event);
        }
        core.sink.flush();
        let rows = collector.0.lock().unwrap();
        let expected = [
            "launch",
            "model",
            "effort",
            "served",
            "retry",
            "thinking",
            "delta",
            "usage",
            "compaction",
            "compaction",
            "warn",
            "question",
            "question_settled",
            "plan_draft",
            if failed { "error" } else { "done" },
        ];
        assert_eq!(rows.len(), expected.len());
        for (i, (row, kind)) in rows.iter().zip(expected).enumerate() {
            assert_eq!(row["kind"], kind);
            assert_eq!(row["seq"], i + 1);
            assert_eq!(row["sessionId"], "fixture");
            assert_eq!(row["runId"], core.run_id);
        }
        assert_eq!(rows[5]["data"], "中");
        assert_eq!(rows[6]["data"], "文🙂");
        assert_eq!(rows[7]["data"]["input_tokens"], 7);
        assert_eq!(state.saw_error, failed);
        assert_eq!(state.saw_done, !failed);
    }
}

#[tokio::test]
async fn claude_terminal_can_supply_the_missing_run_without_an_extra_exit_stop() {
    let core = TurnCore {
        sink: event_sink::EventSink::new(Arc::new(Collector::default())),
        registry: Arc::new(ProcessRegistry::default()),
        engine_id: "claude".into(),
        run_id: "claude-terminal-enrichment".into(),
        db: None,
        followup: None,
    };
    let mut state = TurnState::new(None);
    for (status, details) in [
        (
            "running",
            serde_json::json!({"event":"started","tool_use_id":"call"}),
        ),
        (
            "completed",
            serde_json::json!({"run_id":"A","tool_use_id":"call"}),
        ),
    ] {
        core.dispatch_event(
            &mut state,
            EngineEvent::ClaudeTask {
                id: "t".into(),
                status: status.into(),
                details: details.as_object().unwrap().clone(),
            },
        );
    }
    assert!(state.running_claude_tasks.is_empty());
    crate::engine::activity::end(&core.run_id);
}

#[tokio::test]
async fn claude_overlapping_generations_survive_handoff_and_settle_once_on_exit() {
    use crate::engine::{activity, claude::ClaudeEngine, registry::ChildEntry};
    use std::process::Stdio;

    let (old, new) = ("claude-overlap-first", "claude-overlap-second");
    let registry = Arc::new(ProcessRegistry::default());
    let collector = Arc::new(Collector::default());
    let mut child = Command::new(if cfg!(windows) { "sort" } else { "cat" })
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let pid = child.id().unwrap();
    let entry = ChildEntry {
        child: None,
        pid,
        run_id: old.into(),
        killed: Arc::default(),
        reader_abort: Arc::default(),
        stdin: Some(Arc::new(TokioMutex::new(child.stdin.take()))),
        questions: Arc::default(),
        plans: Arc::default(),
    };
    let killed = entry.killed.clone();
    registry.insert(old.into(), entry.clone());
    registry.rekey(old, "session".into());
    registry.insert(
        new.into(),
        ChildEntry {
            run_id: new.into(),
            pid: 0,
            stdin: None,
            killed: Arc::default(),
            ..entry
        },
    );
    let mut ctx = RunContext {
        core: TurnCore {
            sink: event_sink::EventSink::new(collector.clone()),
            registry: registry.clone(),
            engine_id: "claude".into(),
            run_id: old.into(),
            db: None,
            followup: Some(FollowupPrefs {
                workspace: Default::default(),
                bin: "claude".into(),
                signature: Some([0; 32]),
                provider_id: None,
            }),
        },
        engine_impl: Box::new(ClaudeEngine::new()),
        pid,
        preassigned_session_id: Some("session".into()),
        initial_model: None,
        comparison_model: None,
        initial_effort: None,
        child: Arc::new(TokioMutex::new(child)),
        killed,
        cleanup_files: vec![],
        mcp_restore: None,
        stderr_buf: Arc::default(),
        stdout_plain_buf: Arc::default(),
        #[cfg(windows)]
        _tree_guard: None,
    };
    activity::begin(old, "claude", pid);
    let mut state = TurnState::new(Some("session".into()));
    let feed = |ctx: &RunContext, state: &mut TurnState, subtype, run: Option<&str>| {
        let mut events = Vec::new();
        ctx.engine_impl.parse_line(
            &serde_json::json!({
                "type":"system", "subtype":subtype, "task_id":"same", "tool_use_id":"call",
                "run_id":run, "status":"stopped", "is_backgrounded":true,
            })
            .to_string(),
            &mut events,
        );
        for event in events {
            ctx.dispatch_event(state, event);
        }
    };
    feed(&ctx, &mut state, "task_started", None);
    let first = activity::claude_task_owner(old, "same").unwrap();
    feed(&ctx, &mut state, "task_progress", Some("A"));
    assert_eq!(
        activity::claude_task_owner(old, "same").unwrap().generation,
        first.generation
    );
    feed(&ctx, &mut state, "task_started", Some("B"));
    ctx.dispatch_event(&mut state, EngineEvent::BackgroundTasks { pending: 1 });
    ctx.dispatch_event(
        &mut state,
        EngineEvent::Done {
            session_id: None,
            usage: None,
        },
    );
    let parked = registry.awaiting_followup("session").unwrap();
    let send = crate::engine::deliver_to_idle_followup(&registry, &parked, new, Some("{}".into()));
    let accept = async {
        let request = state.followup_rx.take().unwrap().await.unwrap();
        let mut request = stage_claude_frame(request).await;
        let result = accept_claude_turn(&mut ctx, &mut state, &mut request, false).await;
        request.reply.send(result).unwrap();
    };
    assert!(tokio::join!(send, accept).0.unwrap());
    feed(&ctx, &mut state, "task_notification", None);
    assert!(activity::owns_claude_task(new, "same", Some("B")));
    feed(&ctx, &mut state, "task_progress", Some("B"));
    assert_eq!(state.running_claude_tasks.len(), 2);
    registry.close_stdin(new);
    ctx.child.lock().await.wait().await.unwrap();
    ctx.settle_claude_tasks_on_exit(&mut state);
    ctx.settle_claude_tasks_on_exit(&mut state);
    assert!(state.running_claude_tasks.is_empty());
    assert!(activity::unfinished_claude_task(new, "same").is_none());
    ctx.core.sink.flush();
    let events = collector.0.lock().unwrap();
    let mut stopped = Vec::new();
    let mut progress = Vec::new();
    for e in events.iter() {
        let task = &e["data"]["result"]["claudeTask"];
        if task["status"] == "stopped" {
            assert_eq!(e["runId"], new);
            assert_eq!(task["tool_use_id"], "call");
            stopped.push(task["run_id"].as_str().unwrap());
        } else if task["event"] == "progress" {
            progress.push(task["run_id"].as_str().unwrap());
        }
    }
    assert_eq!(progress, ["A", "B"]);
    stopped.sort_unstable();
    assert_eq!(stopped, ["A", "B"]);
    assert_eq!(events.iter().filter(|e| e["kind"] == "done").count(), 1);
    assert!(!events.iter().any(|e| e["kind"] == "turn_resumed"));
}
