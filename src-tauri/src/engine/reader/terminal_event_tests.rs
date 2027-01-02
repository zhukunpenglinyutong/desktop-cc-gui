use super::*;

mod remote_review;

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

#[test]
fn remote_turn_shares_desktop_text_without_local_paths_or_private_inputs() {
    use super::super::ChatInput;
    let images = [String::from("D:/private/image.png")];
    let input = |source: ChatInput| {
        source.observed_turn("request", "work", Some("thread"), "question", Some(&images))
    };
    assert!(input(ChatInput::Private).is_none());
    let registry = ProcessRegistry::default();
    registry.track_remote_turn("run", input(ChatInput::Desktop).unwrap());
    let mut first = serde_json::json!({});
    registry.project_remote_turn("run", "launch", &mut first);
    assert_eq!(first["remotePrompt"]["text"], "question");
    assert!(first["remotePrompt"]["images"].is_null());
    let mut last = serde_json::json!({});
    registry.project_remote_turn("run", "done", &mut last);
    assert_eq!(last["remoteTurnStartedAt"], first["remotePrompt"]["ts"]);
    assert_eq!(last["remoteRequestId"], "request");
    assert!(last.get("remotePrompt").is_none());
}

#[tokio::test]
async fn remote_turn_projects_plain_input_once_when_codex_session_is_known() {
    for resume in [None, Some("native-thread")] {
        let collector = Arc::new(Collector::default());
        let core = TurnCore {
            sink: event_sink::EventSink::new(collector.clone()),
            registry: Arc::new(ProcessRegistry::default()),
            engine_id: "codex".into(),
            run_id: "mobile-run".into(),
            db: None,
            followup: None,
        };
        core.registry.track_remote_turn(
            &core.run_id,
            super::super::registry::RemoteTurnInput::new(
                &core.run_id,
                "shared-workspace",
                resume,
                "手机输入 🌱",
                None,
            ),
        );
        let mut state = TurnState::new(resume.map(str::to_string));
        core.dispatch_event(&mut state, EngineEvent::Model("codex-model".into()));
        core.dispatch_event(&mut state, EngineEvent::SessionId("native-thread".into()));
        core.dispatch_event(&mut state, EngineEvent::Delta("streaming".into()));
        core.dispatch_event(
            &mut state,
            EngineEvent::Done {
                session_id: None,
                usage: None,
            },
        );
        core.sink.flush();

        let events = collector.0.lock().unwrap();
        let prompts: Vec<_> = events
            .iter()
            .filter(|event| event.get("remotePrompt").is_some())
            .collect();
        assert_eq!(prompts.len(), 1);
        let prompt = prompts[0];
        assert_eq!(prompt["sessionId"], "native-thread");
        assert_eq!(prompt["remoteRequestId"], "mobile-run");
        assert_eq!(prompt["workspacePath"], "shared-workspace");
        assert_eq!(prompt["remotePrompt"]["text"], "手机输入 🌱");
        assert_eq!(
            prompt["kind"],
            if resume.is_some() { "model" } else { "session" }
        );
        assert_eq!(events[events.len() - 2]["kind"], "delta");
        assert_eq!(events.last().unwrap()["remoteRequestId"], "mobile-run");
        assert!(core.registry.take_remote_turn(&core.run_id).is_none());
    }
}

fn assert_prompt_after_late_id(terminal: EngineEvent, kind: &str) {
    let collector = Arc::new(Collector::default());
    let core = TurnCore {
        sink: event_sink::EventSink::new(collector.clone()),
        registry: Arc::new(ProcessRegistry::default()),
        engine_id: "codex".into(),
        run_id: format!("remote-late-session-{kind}"),
        db: None,
        followup: None,
    };
    let images = vec!["D:/shared/screenshot.png".to_string()];
    core.registry.track_remote_turn(
        &core.run_id,
        super::super::registry::RemoteTurnInput::new(
            &core.run_id,
            "D:/shared",
            None,
            "Describe this screenshot",
            Some(&images),
        ),
    );
    let mut state = TurnState::new(None);
    core.dispatch_event(&mut state, EngineEvent::Delta("answer".into()));
    core.dispatch_event(&mut state, terminal);
    core.dispatch_event(&mut state, EngineEvent::SessionId("native-thread".into()));
    core.sink.flush();

    let events = collector.0.lock().unwrap();
    let prompts: Vec<_> = events
        .iter()
        .filter(|event| event.get("remotePrompt").is_some())
        .collect();
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0]["sessionId"], "native-thread");
    assert_eq!(prompts[0]["remoteRequestId"], core.run_id);
    assert_eq!(prompts[0]["workspacePath"], "D:/shared");
    assert_eq!(
        prompts[0]["remotePrompt"]["text"],
        "Describe this screenshot"
    );
    assert_eq!(
        prompts[0]["remotePrompt"]["images"],
        serde_json::json!(images)
    );
    assert_eq!(
        events.iter().filter(|event| event["kind"] == kind).count(),
        1
    );
    assert!(core.registry.take_remote_turn(&core.run_id).is_none());
}

#[tokio::test]
async fn remote_turn_publishes_input_when_the_first_session_id_follows_done() {
    assert_prompt_after_late_id(
        EngineEvent::Done {
            session_id: None,
            usage: None,
        },
        "done",
    );
}

#[tokio::test]
async fn remote_turn_publishes_input_when_the_first_session_id_follows_error() {
    assert_prompt_after_late_id(EngineEvent::Error("turn failed".into()), "error");
}

#[test]
fn remote_turn_waiting_for_a_session_id_is_removed_only_by_its_pid() {
    use super::super::registry::{ChildEntry, RemoteTurnInput};
    for remove in [
        ProcessRegistry::remove_if_pid,
        ProcessRegistry::remove_run_if_pid,
    ] {
        let registry = ProcessRegistry::default();
        let run = "remote-no-session-id";
        let pid = super::super::registry::next_virtual_pid();
        registry.insert(
            run.into(),
            ChildEntry {
                child: None,
                pid,
                run_id: run.into(),
                killed: Default::default(),
                reader_abort: Default::default(),
                stdin: None,
                questions: Default::default(),
                plans: Default::default(),
            },
        );
        registry.track_remote_turn(
            run,
            RemoteTurnInput::new(run, "D:/shared", None, "Input", None),
        );
        let mut terminal = serde_json::json!({ "sessionId": null });
        registry.project_remote_turn(run, "done", &mut terminal);

        remove(&registry, run, pid - 1);
        let mut pending = serde_json::json!({ "sessionId": null });
        registry.project_remote_turn(run, "model", &mut pending);
        assert_eq!(pending["remoteRequestId"], run);
        assert!(registry.get(run).is_some());

        remove(&registry, run, pid);
        assert!(registry.get(run).is_none());
        assert!(registry.take_remote_turn(run).is_none());
    }
}

#[tokio::test]
async fn remote_turn_on_parked_claude_run_waits_for_turn_resumed() {
    let collector = Arc::new(Collector::default());
    let core = TurnCore {
        sink: event_sink::EventSink::new(collector.clone()),
        registry: Arc::new(ProcessRegistry::default()),
        engine_id: "claude".into(),
        run_id: "parked-run".into(),
        db: None,
        followup: None,
    };
    let mut input = super::super::registry::RemoteTurnInput::new(
        "new-request",
        "shared-workspace",
        Some("native-thread"),
        "Follow up",
        None,
    );
    input.wait_for_resume = true;
    core.registry.track_remote_turn(&core.run_id, input);
    let mut state = TurnState::new(Some("native-thread".into()));
    state.awaiting_followup = true;
    core.dispatch_event(&mut state, EngineEvent::Model("claude-model".into()));
    core.dispatch_event(&mut state, EngineEvent::Delta("reply".into()));
    core.sink.flush();

    let events = collector.0.lock().unwrap();
    assert!(events[0].get("remotePrompt").is_none());
    assert_eq!(events[1]["kind"], "turn_resumed");
    assert_eq!(events[1]["runId"], "parked-run");
    assert_eq!(events[1]["remoteRequestId"], "new-request");
    assert_eq!(events[1]["remotePrompt"]["text"], "Follow up");
    assert!(events[2].get("remotePrompt").is_none());
}
