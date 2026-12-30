use super::*;
use crate::engine::qoder_session::{
    project_session_update as handle_session_update, usage_update, AcpTurnView as TurnView,
};
use crate::engine::{ChildEntry, ProcessRegistry};
use crate::event_sink::{Emit, EventSink};
use std::sync::Mutex as StdMutex;

/// Keeps the raw event JSON: parking is only observable through what the
/// frontend receives and what the registry holds for the answer.
pub(in crate::engine) struct CollectingEmitter(pub(in crate::engine) StdMutex<Vec<String>>);

impl Emit for CollectingEmitter {
    fn emit_json(&self, _name: &str, raw_json: &str) {
        self.0.lock().unwrap().push(raw_json.to_string());
    }
}

pub(in crate::engine) fn test_core(
    engine: &str,
) -> (TurnCore, Arc<ProcessRegistry>, Arc<CollectingEmitter>) {
    let emitter = Arc::new(CollectingEmitter(StdMutex::new(Vec::new())));
    let registry = Arc::new(ProcessRegistry::default());
    // A virtual run: the entry exists before the driver task (which then
    // hands over its child's stdin) and carries the shared question map.
    registry.insert(
        "test-run".to_string(),
        ChildEntry {
            child: None,
            pid: match engine {
                "omp" => 4_000_000_077,
                "minimax" => 4_000_000_421,
                _ => 4_000_000_099,
            },
            run_id: "test-run".to_string(),
            killed: Arc::new(AtomicBool::new(false)),
            reader_abort: Default::default(),
            stdin: None,
            questions: Default::default(),
            plans: Default::default(),
        },
    );
    let core = TurnCore {
        sink: EventSink::new(emitter.clone()),
        registry: Arc::clone(&registry),
        engine_id: engine.to_string(),
        run_id: "test-run".to_string(),
        db: None,
        followup: None,
    };
    (core, registry, emitter)
}

#[test]
fn session_id_comes_from_the_handshake_shape_grok_returns() {
    // `session/new` (live): top level. `session/load` (live): only
    // `_meta.sessionId`, and that one is what later resumes must send.
    assert_eq!(
        ChatDriver::Grok
            .session_id(&json!({ "sessionId": "s-new", "models": {} }), None)
            .ok(),
        Some("s-new".to_string())
    );
    assert_eq!(
        ChatDriver::Grok
            .session_id(&json!({ "_meta": { "sessionId": "s-loaded" } }), None)
            .ok(),
        Some("s-loaded".to_string())
    );
    assert_eq!(
        ChatDriver::Grok
            .session_id(&json!({ "session_id": " " }), None)
            .ok(),
        None
    );
}

#[test]
fn session_id_survives_both_handshake_shapes() {
    assert_eq!(
        ChatDriver::MiniMax
            .session_id(&json!({ "sessionId": "mvs_a", "modes": {} }), None)
            .ok(),
        Some("mvs_a".to_string())
    );
    assert_eq!(
        ChatDriver::MiniMax
            .session_id(&json!({ "_meta": { "sessionId": "mvs_b" } }), None)
            .ok(),
        Some("mvs_b".to_string())
    );
    assert_eq!(
        ChatDriver::MiniMax
            .session_id(&json!({ "session_id": " " }), None)
            .ok(),
        None
    );
}

#[test]
fn usage_and_updates_project_onto_frontend_keys() {
    let usage = ChatDriver::MiniMax
        .prompt_usage(&json!({ "_meta": { "inputTokens": 10, "outputTokens": 5 } }))
        .unwrap();
    assert_eq!(usage["totalTokens"], json!(15));
    assert_eq!(
        usage_update(
            &json!({"update": {"sessionUpdate": "usage_update", "used": 100, "size": 200000}})
        )
        .unwrap()["model_context_window"],
        json!(200000)
    );
    assert!(usage_update(&json!({"update": {"sessionUpdate": "agent_message_chunk"}})).is_none());
    assert!(ChatDriver::MiniMax.prompt_usage(&json!({})).is_none());
}

#[test]
fn session_aliases_and_cache_reads_are_dialect_specific() {
    let mixed =
        json!({"id":"grok","_meta":{"sessionId":"mini","totalTokens":3,"cachedReadTokens":2}});
    assert_eq!(ChatDriver::Grok.session_id(&mixed, None).unwrap(), "grok");
    assert_eq!(
        ChatDriver::MiniMax.session_id(&mixed, None).unwrap(),
        "mini"
    );
    assert!(ChatDriver::Kimi.session_id(&mixed, None).is_err());
    assert_eq!(
        ChatDriver::Kimi.session_id(&mixed, Some("resume")).unwrap(),
        "resume"
    );
    for driver in [ChatDriver::Grok, ChatDriver::Kimi] {
        assert_eq!(driver.prompt_usage(&mixed).unwrap()["cacheRead"], 2);
    }
    assert!(ChatDriver::MiniMax
        .prompt_usage(&mixed)
        .unwrap()
        .get("cacheRead")
        .is_none());
}
fn tool_messages(emitter: &CollectingEmitter) -> Vec<Value> {
    emitter
        .0
        .lock()
        .unwrap()
        .iter()
        .flat_map(|raw| serde_json::from_str::<Vec<Value>>(raw).expect("event json"))
        .filter(|event| event["kind"] == "message")
        .map(|event| event["data"].clone())
        .collect()
}

#[tokio::test]
async fn swimlane_acp_snapshots_open_once_and_keep_the_final_input() {
    for engine in ["kimi", "minimax", "grok", "qoder", "omp"] {
        let (core, _, emitter) = test_core(engine);
        let mut state = TurnState::new(None);
        let mut view = TurnView::default();
        for update in [
            json!({"sessionUpdate":"tool_call","toolCallId":"a","name":"Task","status":"pending"}),
            json!({"sessionUpdate":"tool_call","toolCallID":"a","name":"Task","status":"in_progress"}),
            json!({"sessionUpdate":"tool_call_update","tool_call_id":"a","rawInput":{"prompt":"first"}}),
            json!({"sessionUpdate":"tool_call","toolCallId":"b","name":"Task","status":"failed",
                "rawInput":{"prompt":"second"},"rawOutput":"failed"}),
            json!({"sessionUpdate":"tool_call_update","toolCallId":"a","status":"completed"}),
        ] {
            handle_session_update(&core, &mut state, &mut view, &json!({"update":update}));
        }
        core.sink.flush();
        let rows = tool_messages(&emitter);
        let starts: Vec<_> = rows.iter().filter(|row| row["patch"] != true).collect();
        assert_eq!(starts.len(), 2, "{engine}");
        assert_eq!(starts[0]["toolCallId"], "a");
        assert_eq!(starts[1]["toolCallId"], "b");
        assert_eq!(starts[1]["args"]["prompt"], "second");
        assert!(rows.iter().any(|row| row["toolCallId"] == "a"
            && row["patch"] == true
            && row["args"]["prompt"] == "first"));
        assert!(rows
            .iter()
            .any(|row| row["toolCallId"] == "b" && row["result"]["isError"] == true));
        let last = rows.last().unwrap();
        assert_eq!(last["text"], "Task");
        assert_eq!(last.get("result"), Some(&Value::Null));
    }
}

fn assert_edit_results(emitter: &CollectingEmitter) {
    let events = tool_messages(emitter);
    let ids: Vec<_> = events
        .iter()
        .map(|event| event["toolCallId"].as_str())
        .collect();
    assert_eq!(
        ids,
        ["call-1", "call-ok", "call-2", "call-1", "call-2", "call-ok"].map(Some)
    );
    let results: Vec<_> = events
        .iter()
        .filter_map(|event| event.get("result"))
        .collect();
    assert_eq!(
        results.len(),
        3,
        "expected 3 tool result events: {results:?}"
    );
    assert_eq!(results[0]["isError"], json!(true));
    assert_eq!(results[0]["details"]["isError"], json!(true));
    assert_eq!(results[1], &json!({ "isError": true }));
    assert!(results[2].get("isError").is_none());
    assert_eq!(results[2]["details"]["path"], json!("ok.md"));
}

pub(in crate::engine) async fn check_failed_tool_completion(engine: &str) {
    let (core, _registry, emitter) = test_core(engine);
    let mut state = TurnState::new(None);
    let mut view = TurnView::default();

    // Start all three edits before any of the same-name receipts arrives.
    for id in ["call-1", "call-ok", "call-2"] {
        handle_session_update(
            &core,
            &mut state,
            &mut view,
            &json!({
                "update": { "sessionUpdate": "tool_call", "toolCallId": id,
                    "name": "edit", "status": "pending", "rawInput": { "path": id } }
            }),
        );
    }
    // 1. failed 带 rawOutput（含 details.isError）。
    handle_session_update(
        &core,
        &mut state,
        &mut view,
        &json!({
            "sessionId": "s-acp",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call-1",
                "name": "edit",
                "status": "failed",
                "content": [{ "type": "content", "content": { "type": "text", "text": "Validation failed" } }],
                "rawOutput": {
                    "content": [{ "type": "text", "text": "Validation failed" }],
                    "details": { "isError": true, "error": "Validation failed" }
                }
            }
        }),
    );
    // 2. 仅 status=failed（无文本、无 rawOutput）。
    handle_session_update(
        &core,
        &mut state,
        &mut view,
        &json!({
            "sessionId": "s-acp",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call-2",
                "name": "edit",
                "status": "failed"
            }
        }),
    );
    // 3. 成功对照：正常完成不打失败标记。
    handle_session_update(
        &core,
        &mut state,
        &mut view,
        &json!({
            "sessionId": "s-acp",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call-ok",
                "name": "edit",
                "status": "completed",
                "rawOutput": { "details": { "path": "ok.md" } }
            }
        }),
    );
    core.sink.flush();
    assert_edit_results(&emitter);
}

pub(in crate::engine) async fn check_failed_resume(engine: &str) {
    let (core, registry, emitter) = test_core(engine);
    let own = registry.get(&core.run_id).unwrap();
    let mut other = test_core(engine).1.get("test-run").unwrap();
    other.run_id = "other-run".into();
    other.pid += 1;
    other
        .questions
        .lock()
        .unwrap()
        .insert("other-question".into(), json!({}));
    other
        .plans
        .lock()
        .unwrap()
        .insert("other-plan".into(), json!({"revision":1}));
    registry.insert_alias("resumed".into(), other.clone());
    own.questions
        .lock()
        .unwrap()
        .insert("own-question".into(), json!({}));
    let req = resume_request();

    // A path under a non-existent directory forces spawn failure without
    // executing an installed engine or consulting the user's configuration.
    let missing = req
        .workspace
        .join(uuid::Uuid::new_v4().to_string())
        .join("missing-cli");
    let built = BuiltCommand {
        command: tokio::process::Command::new(missing),
        keep_stdin_open: true,
        stdin_payload: None,
        cleanup_files: Vec::new(),
        mcp_restore: None,
        preassigned_session_id: req.session_id.clone(),
    };
    run_acp_turn(core, req, built, own.killed, own.pid).await;
    assert!(own.questions.lock().unwrap().is_empty());
    assert!(registry.get("test-run").is_none());
    assert_eq!(registry.get("resumed").unwrap().run_id, "other-run");
    assert!(other
        .questions
        .lock()
        .unwrap()
        .contains_key("other-question"));
    assert!(other.plans.lock().unwrap().contains_key("other-plan"));
    let emitted = emitter.0.lock().unwrap().join(" ");
    assert!(emitted.contains("own-question") && emitted.contains("failed to spawn"));
    assert!(!emitted.contains("other-question"));
}
pub(in crate::engine) fn resume_request() -> SendRequest {
    SendRequest {
        session_id: Some("resumed".into()),
        workspace: std::env::temp_dir(),
        prompt: "测试提问".to_string(),
        ..Default::default()
    }
}
