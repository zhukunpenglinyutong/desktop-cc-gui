mod approvals;
mod compaction;
mod handshake;
mod items;
mod notifications;
mod ordering;
mod plan;
mod questions;
mod shutdown;

use super::notifications::route;
use crate::engine::plan_review;
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio::time::{timeout, Instant};

use super::*;
use crate::engine::registry::ChildEntry;
use crate::engine::ProcessRegistry;
use crate::event_sink::{Emit, EventSink};
use std::collections::HashMap;

/// Test emitter collecting flushed event JSON for assertions.
struct CollectingEmitter(Mutex<Vec<String>>);

impl Emit for CollectingEmitter {
    fn emit_json(&self, _name: &str, raw_json: &str) {
        self.0.lock().unwrap().push(raw_json.to_string());
    }
}

/// A TurnCore with a registry entry under its run id (so question parking
/// has somewhere to land) plus the collected flushes for assertions.
fn test_core() -> (TurnCore, Arc<ProcessRegistry>, Arc<CollectingEmitter>) {
    let emitter = Arc::new(CollectingEmitter(Mutex::new(Vec::new())));
    let registry = Arc::new(ProcessRegistry::default());
    registry.insert(
        "test-run".to_string(),
        ChildEntry {
            child: None,
            pid: 4_000_000_099,
            run_id: "test-run".to_string(),
            killed: Arc::new(AtomicBool::new(false)),
            reader_abort: Arc::new(std::sync::OnceLock::new()),
            stdin: None,
            questions: Arc::new(Mutex::new(HashMap::new())),
            plans: Arc::new(Mutex::new(HashMap::new())),
        },
    );
    let core = TurnCore {
        sink: EventSink::new(emitter.clone()),
        registry: Arc::clone(&registry),
        engine_id: "codex".to_string(),
        run_id: "test-run".to_string(),
        db: None,
        followup: None,
    };
    (core, registry, emitter)
}

/// Flush the sink and return `(kind, data)` for every event emitted.
fn flushed(core: &TurnCore, emitter: &Arc<CollectingEmitter>) -> Vec<(String, Value)> {
    core.sink.flush();
    let mut out = Vec::new();
    for raw in emitter.0.lock().unwrap().iter() {
        let parsed: Value = serde_json::from_str(raw).expect("flushed batch must be JSON");
        let batch = parsed.as_array().cloned().unwrap_or_else(|| vec![parsed]);
        for value in batch {
            out.push((
                value
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                value.get("data").cloned().unwrap_or(Value::Null),
            ));
        }
    }
    out
}

fn compact_request() -> SendRequest {
    SendRequest {
        session_id: Some("thread-123".into()),
        workspace: std::env::temp_dir(),
        prompt: "/compact".into(),
        prompt_contributions: Vec::new(),
        native_compact: true,
        images: Vec::new(),
        model: None,
        effort: None,
        service_tier: None,
        permission: Some("auto".into()),
        additional_dirs: Vec::new(),
        provider_id: None,
        computer_use: None,
        memory_bot: None,
        allowed_tools: None,
        no_tools: false,
        workspace_extensions: false,
    }
}
