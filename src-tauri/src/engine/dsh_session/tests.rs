use super::*;
use crate::engine::ProcessRegistry;
use crate::event_sink::{Emit, EventSink};
use std::sync::Mutex as StdMutex;

mod image_turn;
/// Test emitter collecting flushed event JSON for assertions.
struct CollectingEmitter(StdMutex<Vec<String>>);

impl Emit for CollectingEmitter {
    fn emit_json(&self, _name: &str, raw_json: &str) {
        self.0.lock().unwrap().push(raw_json.to_string());
    }
}

/// A TurnCore with a registry entry under its run id (so question parking
/// has somewhere to land) plus the collected flushes for assertions.
fn test_core() -> (TurnCore, Arc<ProcessRegistry>, Arc<CollectingEmitter>) {
    let emitter = Arc::new(CollectingEmitter(StdMutex::new(Vec::new())));
    let registry = Arc::new(ProcessRegistry::default());
    registry.insert(
        "test-run".to_string(),
        crate::engine::registry::ChildEntry {
            child: None,
            pid: 4_000_000_099,
            run_id: "test-run".to_string(),
            killed: Arc::new(AtomicBool::new(false)),
            reader_abort: Arc::new(std::sync::OnceLock::new()),
            stdin: None,
            questions: Arc::new(StdMutex::new(HashMap::new())),
            plans: Arc::new(StdMutex::new(HashMap::new())),
        },
    );
    let core = TurnCore {
        prompt_suggestions: false,
        sink: EventSink::new(emitter.clone()),
        registry: Arc::clone(&registry),
        engine_id: "dsh".to_string(),
        run_id: "test-run".to_string(),
        db: None,
        followup: None,
    };
    (core, registry, emitter)
}

/// Flatten the sink's batched flushes into (kind, data) pairs.
fn collect_kinds(events: &[String]) -> Vec<(String, Value)> {
    let mut kinds = Vec::new();
    for raw in events {
        let flushed: Value = serde_json::from_str(raw).expect("flushed batch must be JSON");
        let batch = flushed.as_array().cloned().unwrap_or_else(|| vec![flushed]);
        for value in batch {
            kinds.push((
                value
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                value.get("data").cloned().unwrap_or(Value::Null),
            ));
        }
    }
    kinds
}

/// The native session id from the "session" event, or the preseeded one
/// carried by every payload of a resumed turn.
fn announced_session(events: &[String]) -> String {
    for raw in events {
        let flushed: Value = serde_json::from_str(raw).expect("flushed batch must be JSON");
        let batch = flushed.as_array().cloned().unwrap_or_else(|| vec![flushed]);
        for value in batch {
            if value.get("kind").and_then(Value::as_str) == Some("session") {
                return value
                    .pointer("/data")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
            }
            if let Some(id) = value.get("sessionId").and_then(Value::as_str) {
                return id.to_string();
            }
        }
    }
    String::new()
}

mod live;
mod plan;
mod projection;
mod questions;
mod session;
