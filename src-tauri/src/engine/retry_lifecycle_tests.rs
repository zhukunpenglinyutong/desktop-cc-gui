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
