use super::*;

#[derive(Default)]
struct CollectingEmitter(Mutex<Vec<Value>>);

impl event_sink::Emit for CollectingEmitter {
    fn emit_json(&self, _name: &str, raw_json: &str) {
        self.0
            .lock()
            .unwrap()
            .extend(serde_json::from_str::<Vec<Value>>(raw_json).unwrap());
    }
}

#[tokio::test]
async fn prompt_suggestion_arrives_after_done_without_reopening_the_turn() {
    let emitter = Arc::new(CollectingEmitter::default());
    let registry = Arc::new(ProcessRegistry::default());
    reserve_chat_run(&registry, "claude", None, "prediction-run", false, None).unwrap();
    registry.allow_prompt_suggestions("prediction-run", true);
    let core = TurnCore {
        prompt_suggestions: true,
        sink: event_sink::EventSink::new(emitter.clone()),
        registry,
        engine_id: "claude".into(),
        run_id: "prediction-run".into(),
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
    assert!(state.saw_done);
    core.dispatch_event(
        &mut state,
        EngineEvent::PromptSuggestion {
            text: Some("继续检查😀".into()),
            session_id: None,
        },
    );
    core.dispatch_event(&mut state, EngineEvent::Delta("must not reopen".into()));
    core.sink.flush();
    let events = emitter.0.lock().unwrap();
    let kinds: Vec<_> = events.iter().map(|e| e["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["done", "prompt_suggestion"]);
    assert_eq!(events[1]["data"]["text"], "继续检查😀");
    assert!(state.saw_done);
}

#[tokio::test]
async fn claude_skips_prediction_for_local_commands_and_rejected_initialization() {
    for line in [
        serde_json::json!({"type":"result", "num_turns":0, "subtype":"success"}),
        serde_json::json!({"type":"control_response", "response":{
            "request_id":prompt_suggestions::CLAUDE_INIT_REQUEST_ID, "subtype":"error"
        }}),
    ] {
        let emitter = Arc::new(CollectingEmitter::default());
        let registry = Arc::new(ProcessRegistry::default());
        reserve_chat_run(&registry, "claude", None, "prediction-run", false, None).unwrap();
        registry.allow_prompt_suggestions("prediction-run", true);
        let core = TurnCore {
            prompt_suggestions: true,
            sink: event_sink::EventSink::new(emitter.clone()),
            registry,
            engine_id: "claude".into(),
            run_id: "prediction-run".into(),
            db: None,
            followup: None,
        };
        let mut state = TurnState::new(Some("s1".into()));
        let mut events = Vec::new();
        claude::ClaudeEngine::new().parse_line(&line.to_string(), &mut events);
        for event in events {
            core.dispatch_event(&mut state, event);
        }
        if !state.saw_done {
            core.dispatch_event(
                &mut state,
                EngineEvent::Done {
                    session_id: None,
                    usage: None,
                },
            );
        }
        core.dispatch_event(
            &mut state,
            EngineEvent::PromptSuggestion {
                text: Some("ignore".into()),
                session_id: None,
            },
        );
        core.sink.flush();
        let events = emitter.0.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["kind"], "done");
    }
}

#[tokio::test]
async fn prompt_suggestion_is_ignored_when_disabled_or_after_error() {
    for (enabled, failed) in [(false, false), (true, true)] {
        let emitter = Arc::new(CollectingEmitter::default());
        let registry = Arc::new(ProcessRegistry::default());
        reserve_chat_run(&registry, "claude", None, "prediction-run", false, None).unwrap();
        if enabled {
            registry.allow_prompt_suggestions("prediction-run", true);
        }
        let core = TurnCore {
            prompt_suggestions: enabled,
            sink: event_sink::EventSink::new(emitter.clone()),
            registry,
            engine_id: "claude".into(),
            run_id: "prediction-run".into(),
            db: None,
            followup: None,
        };
        let mut state = TurnState::new(Some("s1".into()));
        let terminal = if failed {
            EngineEvent::Error("failed".into())
        } else {
            EngineEvent::Done {
                session_id: None,
                usage: None,
            }
        };
        core.dispatch_event(&mut state, terminal);
        core.dispatch_event(
            &mut state,
            EngineEvent::PromptSuggestion {
                text: Some("ignore".into()),
                session_id: None,
            },
        );
        core.sink.flush();
        assert_eq!(emitter.0.lock().unwrap().len(), 1);
    }
}

fn test_followup_prefs() -> registry::FollowupPrefs {
    registry::FollowupPrefs {
        workspace: Default::default(),
        bin: "claude".into(),
        signature: Some([0; 32]),
        provider_id: None,
    }
}

async fn replay_cli_output(lines: &[Value]) -> Vec<Value> {
    replay_engine_output("omp", Box::new(pi_family::omp()), lines).await
}

async fn replay_engine_output(
    engine_id: &str,
    engine_impl: Box<dyn Engine>,
    lines: &[Value],
) -> Vec<Value> {
    let path = std::env::temp_dir().join(format!("ccgui-retry-{}.jsonl", uuid::Uuid::new_v4()));
    let mut text = lines
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    text.push('\n');
    std::fs::write(&path, text).unwrap();
    let mut command = tokio::process::Command::new(if cfg!(windows) { "cmd" } else { "cat" });
    if cfg!(windows) {
        command.args(["/d", "/c", "type"]);
    }
    let mut child = command
        .arg(&path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let emitter = Arc::new(CollectingEmitter::default());
    let ctx = RunContext {
        core: TurnCore {
            prompt_suggestions: false,
            sink: event_sink::EventSink::new(emitter.clone()),
            registry: Arc::new(ProcessRegistry::default()),
            engine_id: engine_id.to_string(),
            run_id: "pipe-retry-run".to_string(),
            db: None,
            // Chat-eligible so claude replays exercise follow-up parking.
            followup: Some(test_followup_prefs()),
        },
        engine_impl,
        pid: child.id().unwrap(),
        preassigned_session_id: Some("session".to_string()),
        initial_model: None,
        comparison_model: None,
        initial_effort: None,
        child: Arc::new(TokioMutex::new(child)),
        killed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        cleanup_files: vec![path],
        mcp_restore: None,
        stderr_buf: Arc::new(Mutex::new(String::new())),
        stdout_plain_buf: Arc::new(Mutex::new(String::new())),
        // Windows-only guard field the production constructor fills; this
        // test spawns a plain child, so there is no job object to hold.
        #[cfg(windows)]
        _tree_guard: None,
    };
    reader::run_reader(stdout, ctx).await;
    let events = std::mem::take(&mut *emitter.0.lock().unwrap());
    events
}

fn claude_text_delta(text: &str) -> Value {
    serde_json::json!({"type":"stream_event","event":{
        "type":"content_block_delta","index":0,
        "delta":{"type":"text_delta","text":text}}})
}

fn claude_result() -> Value {
    serde_json::json!({"type":"result","subtype":"success","is_error":false,
        "usage":{"input_tokens":10,"output_tokens":1,"total_tokens":11}})
}

fn claude_tasks_changed(task_ids: &[&str]) -> Value {
    let tasks: Vec<Value> = task_ids
        .iter()
        .map(|id| serde_json::json!({"task_id":id,"task_type":"local_bash"}))
        .collect();
    serde_json::json!({"type":"system","subtype":"background_tasks_changed","tasks":tasks})
}

mod background;
mod parked;
mod terminal;

#[tokio::test]
async fn prompt_suggestion_rejects_foreign_session_without_consuming_slot() {
    for legacy in [false, true] {
        let emitter = Arc::new(CollectingEmitter::default());
        let registry = Arc::new(ProcessRegistry::default());
        reserve_chat_run(&registry, "claude", None, "prediction-run", false, None).unwrap();
        registry.allow_prompt_suggestions("prediction-run", true);
        let core = TurnCore {
            prompt_suggestions: true,
            sink: event_sink::EventSink::new(emitter.clone()),
            registry,
            engine_id: "claude".into(),
            run_id: "prediction-run".into(),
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
        let mut valid = serde_json::json!({"type":"prompt_suggestion","suggestion":"correct"});
        if !legacy {
            valid["session_id"] = serde_json::json!("s1");
        }
        let engine = claude::ClaudeEngine::new();
        for frame in [
            serde_json::json!({"type":"prompt_suggestion","session_id":"other","suggestion":"wrong"}),
            valid,
        ] {
            let mut events = Vec::new();
            engine.parse_line(&frame.to_string(), &mut events);
            for event in events {
                core.dispatch_event(&mut state, event);
            }
        }
        core.sink.flush();
        let events = emitter.0.lock().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[1]["data"]["text"], "correct");
    }
}
