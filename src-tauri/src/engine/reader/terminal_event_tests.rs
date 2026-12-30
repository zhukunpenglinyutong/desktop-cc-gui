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
async fn prediction_timeout_stops_its_child_even_while_exit_watcher_holds_lock() {
    let mut command = Command::new("node");
    command
        .args(["-e", "setInterval(() => {}, 1000)"])
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let child = command.spawn().expect("spawn prediction test child");
    let pid = child.id().unwrap();
    let child = Arc::new(TokioMutex::new(child));
    let registry = Arc::new(ProcessRegistry::default());
    registry.allow_prompt_suggestions("prediction-timeout", true);
    let killed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    registry.insert(
        "prediction-timeout".into(),
        super::super::registry::ChildEntry {
            child: Some(Arc::clone(&child)),
            pid,
            run_id: "prediction-timeout".into(),
            killed: Arc::clone(&killed),
            reader_abort: Arc::new(std::sync::OnceLock::new()),
            stdin: None,
            questions: Arc::new(Mutex::new(HashMap::new())),
            plans: Arc::new(Mutex::new(HashMap::new())),
        },
    );
    let collector = Arc::new(Collector::default());
    let core = TurnCore {
        prompt_suggestions: true,
        registry: Arc::clone(&registry),
        sink: event_sink::EventSink::new(collector.clone()),
        engine_id: "claude".into(),
        run_id: "prediction-timeout".into(),
        db: None,
        followup: None,
    };
    let mut state = TurnState::new(None);
    core.dispatch_event(
        &mut state,
        EngineEvent::Done {
            session_id: None,
            usage: None,
        },
    );
    assert!(state.prompt_suggestion_deadline.is_some());
    assert_eq!(registry.active_run_count(), 0);
    let mut watcher_guard = child.lock().await;
    core.expire_prompt_suggestion(&mut state);
    tokio::time::timeout(std::time::Duration::from_secs(3), watcher_guard.wait())
        .await
        .expect("prediction expiry must not wait for the watcher's child lock")
        .expect("reap prediction test child");
    drop(watcher_guard);
    assert!(killed.load(std::sync::atomic::Ordering::SeqCst));
    assert!(state.saw_done && state.prompt_suggestion_received);
    assert!(state.prompt_suggestion_deadline.is_none());
    core.sink.flush();
    let events = collector.0.lock().unwrap();
    assert_eq!(
        events
            .iter()
            .map(|event| event["kind"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["done", "prompt_suggestion"]
    );
    assert!(events[1]["data"]["text"].is_null());
    registry.remove_run_if_pid(&core.run_id, pid);
}

fn insert_prediction_run(
    registry: &Arc<ProcessRegistry>,
    run_id: &str,
) -> Arc<std::sync::atomic::AtomicBool> {
    let killed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    registry.insert(
        run_id.to_string(),
        super::super::registry::ChildEntry {
            child: None,
            pid: 4_242,
            run_id: run_id.to_string(),
            killed: Arc::clone(&killed),
            reader_abort: Arc::new(std::sync::OnceLock::new()),
            stdin: None,
            questions: Arc::new(Mutex::new(HashMap::new())),
            plans: Arc::new(Mutex::new(HashMap::new())),
        },
    );
    killed
}

#[tokio::test]
async fn revoking_prediction_mid_reply_does_not_park_or_forward_late_suggestions() {
    let registry = Arc::new(ProcessRegistry::default());
    // Positive control: with a registered child and the gate still open,
    // Done really enters the bounded prediction wait.
    registry.allow_prompt_suggestions("prediction-control", true);
    insert_prediction_run(&registry, "prediction-control");
    let control = TurnCore {
        prompt_suggestions: true,
        sink: event_sink::EventSink::new(Arc::new(Collector::default())),
        registry: Arc::clone(&registry),
        engine_id: "claude".into(),
        run_id: "prediction-control".into(),
        db: None,
        followup: None,
    };
    let mut control_state = TurnState::new(None);
    control.dispatch_event(
        &mut control_state,
        EngineEvent::Done {
            session_id: None,
            usage: None,
        },
    );
    assert!(control_state.prompt_suggestion_deadline.is_some());
    assert!(registry.prediction("prediction-control").is_some());

    let collector = Arc::new(Collector::default());
    registry.allow_prompt_suggestions("prediction-run", true);
    insert_prediction_run(&registry, "prediction-run");
    let core = TurnCore {
        prompt_suggestions: true,
        sink: event_sink::EventSink::new(collector.clone()),
        registry: Arc::clone(&registry),
        engine_id: "claude".into(),
        run_id: "prediction-run".into(),
        db: None,
        followup: None,
    };
    let mut state = TurnState::new(Some("s1".into()));
    // Turning the setting off clears the per-run gate without touching the
    // active reply; Done then closes stdin instead of parking for prediction.
    registry.cancel_predictions();
    core.dispatch_event(
        &mut state,
        EngineEvent::Done {
            session_id: None,
            usage: None,
        },
    );
    assert!(state.saw_done);
    assert!(state.prompt_suggestion_deadline.is_none());
    assert!(registry.prediction("prediction-run").is_none());
    core.dispatch_event(
        &mut state,
        EngineEvent::PromptSuggestion {
            text: Some("late".into()),
            session_id: None,
        },
    );
    core.sink.flush();
    let events = collector.0.lock().unwrap();
    let kinds: Vec<_> = events.iter().map(|e| e["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["done"]);
}

#[tokio::test]
async fn prediction_timeout_cleans_up_even_after_permission_revoked() {
    let registry = Arc::new(ProcessRegistry::default());
    registry.allow_prompt_suggestions("prediction-revoked", true);
    let killed = insert_prediction_run(&registry, "prediction-revoked");
    let collector = Arc::new(Collector::default());
    let core = TurnCore {
        prompt_suggestions: true,
        sink: event_sink::EventSink::new(collector.clone()),
        registry: Arc::clone(&registry),
        engine_id: "claude".into(),
        run_id: "prediction-revoked".into(),
        db: None,
        followup: None,
    };
    let mut state = TurnState::new(Some("s1".into()));
    core.dispatch_event(
        &mut state,
        EngineEvent::Done {
            session_id: None,
            usage: None,
        },
    );
    assert!(state.prompt_suggestion_deadline.is_some());
    assert!(registry.prediction("prediction-revoked").is_some());

    // Simulate cancellation landing after parking but before timeout. The
    // normal PromptSuggestion(None) event would be filtered; expiry must
    // still clear the deadline and reclaim the parked child.
    registry.allow_prompt_suggestions("prediction-revoked", false);
    core.expire_prompt_suggestion(&mut state);
    assert!(state.prompt_suggestion_deadline.is_none());
    for _ in 0..100 {
        if killed.load(std::sync::atomic::Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(killed.load(std::sync::atomic::Ordering::SeqCst));
    core.sink.flush();
    let events = collector.0.lock().unwrap();
    let kinds: Vec<_> = events.iter().map(|e| e["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["done", "prompt_suggestion"]);
    assert!(events[1]["data"]["text"].is_null());
}

#[tokio::test]
async fn stopped_prediction_cannot_park_or_forward_buffered_text() {
    for before_done in [true, false] {
        let registry = Arc::new(ProcessRegistry::default());
        insert_prediction_run(&registry, "stopped");
        registry.allow_prompt_suggestions("stopped", true);
        let collector = Arc::new(Collector::default());
        let core = TurnCore {
            prompt_suggestions: true,
            sink: event_sink::EventSink::new(collector.clone()),
            registry: Arc::clone(&registry),
            engine_id: "claude".into(),
            run_id: "stopped".into(),
            db: None,
            followup: None,
        };
        let mut state = TurnState::new(None);
        if before_done {
            assert!(registry.kill("stopped"));
        }
        core.dispatch_event(
            &mut state,
            EngineEvent::Done {
                session_id: None,
                usage: None,
            },
        );
        assert_eq!(state.prompt_suggestion_deadline.is_some(), !before_done);
        if !before_done {
            assert!(registry.kill("stopped"));
        }
        core.dispatch_event(
            &mut state,
            EngineEvent::PromptSuggestion {
                text: Some("late".into()),
                session_id: None,
            },
        );
        core.sink.flush();
        let events = collector.0.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["kind"], "done");
    }
}

#[tokio::test]
async fn background_followup_revokes_prediction_gate_before_self_resume() {
    let registry = Arc::new(ProcessRegistry::default());
    registry.allow_prompt_suggestions("bg-resume", true);
    insert_prediction_run(&registry, "bg-resume");
    let collector = Arc::new(Collector::default());
    let core = TurnCore {
        prompt_suggestions: true,
        sink: event_sink::EventSink::new(collector.clone()),
        registry: Arc::clone(&registry),
        engine_id: "claude".into(),
        run_id: "bg-resume".into(),
        db: None,
        followup: Some(super::super::registry::FollowupPrefs {
            workspace: "/workspace".into(),
            bin: "claude".into(),
            signature: Some([0; 32]),
            provider_id: None,
        }),
    };
    let mut state = TurnState::new(Some("s-bg".into()));
    core.dispatch_event(&mut state, EngineEvent::BackgroundTasks { pending: 1 });
    core.dispatch_event(
        &mut state,
        EngineEvent::Done {
            session_id: None,
            usage: None,
        },
    );
    assert!(!state.saw_done);
    assert!(!registry.prompt_suggestions_allowed("bg-resume"));
    let awaiting = registry
        .awaiting_followup("s-bg")
        .expect("run waits for its background task");
    assert_eq!(awaiting.run_id, "bg-resume");
    assert!(awaiting.prompt_suggestions);
    core.dispatch_event(
        &mut state,
        EngineEvent::PromptSuggestion {
            text: Some("late".into()),
            session_id: None,
        },
    );
    core.sink.flush();
    let events = collector.0.lock().unwrap();
    let kinds: Vec<_> = events.iter().map(|e| e["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["done"]);
}

#[tokio::test]
async fn settled_cards_are_emitted_after_a_terminal_error() {
    let collector = Arc::new(Collector::default());
    let core = TurnCore {
        prompt_suggestions: false,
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
                prompt_suggestions: false,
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
        prompt_suggestions: false,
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
        prompt_suggestions: false,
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
            prompt_suggestions: false,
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
                prompt_suggestions: false,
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
            prompt_suggestions: false,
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
