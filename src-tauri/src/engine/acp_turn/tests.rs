use super::*;
use crate::engine::qoder_session::{
    project_session_update as handle_session_update, AcpTurnView as TurnView,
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
fn metrics_acp_preserves_partial_and_disjoint_counters() {
    for driver in [ChatDriver::Grok, ChatDriver::Kimi, ChatDriver::MiniMax] {
        for output in [0, 7] {
            let partial = json!({"_meta":{"outputTokens":output,"inputTokens":-1}});
            assert_eq!(driver.prompt_usage(&partial), Some(json!({"outputTokens":output})));
        }
        let result = json!({"_meta":{
            "inputTokens":5,"outputTokens":7,"cachedReadTokens":12,
            "cachedWriteTokens":3,"reasoningTokens":2
        }});
        let mut bill = driver.prompt_usage(&result).unwrap();
        assert_eq!(bill["cacheWrite"], 3);
        assert_eq!(bill["cacheRead"], 12);
        assert_eq!(bill["reasoningTokens"], 2);
        assert_eq!(bill["totalTokens"], 27);
        bill["totalTokens"] = json!(29);
        let mut with_total = result;
        with_total["_meta"]["totalTokens"] = json!(29);
        assert_eq!(driver.prompt_usage(&with_total), Some(bill));
    }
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

async fn replay_usage(
    driver: ChatDriver,
    updates: &[u64],
    generating: bool,
    result: Value,
) -> Vec<Value> {
    let engine = match driver {
        ChatDriver::Kimi => "kimi",
        ChatDriver::MiniMax => "minimax",
        ChatDriver::Grok => "grok",
    };
    let (core, _, emitter) = test_core(engine);
    let mut state = TurnState::new(Some("s-acp".into()));
    let mut view = TurnView::default();
    if generating {
        driver.session_update(&core, &mut state, &mut view, &json!({
            "update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"reply"}}
        }));
        // TurnState measures with std::time::Instant, independent of Tokio's clock.
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    for used in updates {
        driver.session_update(
            &core,
            &mut state,
            &mut view,
            &json!({
                "update":{"sessionUpdate":"usage_update","used":used,"size":200000}
            }),
        );
    }
    let last = driver.prompt_result(&core, &mut state, view, &result);
    finish_acp_turn(&core, &mut state, &AtomicBool::new(false), Ok(()), last);
    core.sink.flush();
    let events = emitter.0.lock().unwrap();
    events
        .iter()
        .flat_map(|batch| serde_json::from_str::<Vec<Value>>(batch).unwrap())
        .collect()
}

#[tokio::test]
async fn occupancy_updates_only_replace_context_and_done_echoes_the_latest() {
    for driver in [ChatDriver::Kimi, ChatDriver::MiniMax] {
        let events = replay_usage(
            driver,
            &[10_000, 12_000],
            false,
            json!({"stopReason":"end_turn"}),
        )
        .await;
        assert_eq!(events.len(), 3, "{events:?}");
        for (event, used) in events[..2].iter().zip([10_000, 12_000]) {
            assert_eq!(event["kind"], "usage");
            assert_eq!(
                event["data"],
                json!({
                    "model_context_window":200000,
                    "context_usage":{"input_tokens":used,"model_context_window":200000}
                })
            );
        }
        assert_eq!(events[2]["kind"], "done");
        assert_eq!(events[2]["data"]["usage"], events[1]["data"]);
        assert!(events.iter().all(|event| event.get("genMs").is_none()));
    }
}

#[tokio::test]
async fn kimi_keeps_meta_billing_and_grok_ignores_occupancy_updates() {
    let result =
        json!({"_meta":{"inputTokens":4,"outputTokens":3,"cachedReadTokens":0,"totalTokens":7}});
    let bill = json!({"inputTokens":4,"outputTokens":3,"cacheRead":0,"totalTokens":7});
    for driver in [ChatDriver::Kimi, ChatDriver::Grok] {
        let events = replay_usage(driver, &[12_000], false, result.clone()).await;
        let index = usize::from(driver == ChatDriver::Kimi);
        assert_eq!(events.len(), index + 2, "{events:?}");
        let mut expected = bill.clone();
        if driver == ChatDriver::Kimi {
            expected["context_usage"] = json!({"input_tokens":12000,"model_context_window":200000});
            expected["model_context_window"] = json!(200000);
        }
        assert_eq!(events[index]["kind"], "usage");
        assert_eq!(events[index]["data"], expected);
        assert_eq!(events[index + 1]["kind"], "done");
        assert_eq!(events[index + 1]["data"]["usage"], expected);
        assert!(events.iter().all(|event| event.get("genMs").is_none()));
    }
}

#[tokio::test]
async fn context_updates_do_not_report_the_entire_window_as_billed_input() {
    let result = json!({"_meta":{"inputTokens":100,"cacheRead":100,"outputTokens":30}});
    let events = replay_usage(ChatDriver::MiniMax, &[120], false, result).await;
    assert_eq!(events.len(), 3);
    let usage = &events[0]["data"];
    assert_eq!(usage["context_usage"]["input_tokens"], 120);
    assert!(usage.get("input_tokens").is_none());
    let bill = &events[1]["data"];
    assert_eq!(bill["context_usage"]["input_tokens"], 120);
    assert_eq!(bill["model_context_window"], 200000);
    assert_eq!(bill["totalTokens"], 230);
    assert_eq!(events[2]["data"]["usage"], *bill);
    assert!(events.iter().all(|event| event.get("genMs").is_none()));
}

#[tokio::test]
async fn minimax_timed_context_then_meta_output_and_done_preserve_one_span_and_bill() {
    let events = replay_usage(
        ChatDriver::MiniMax,
        &[120],
        true,
        json!({"_meta":{"outputTokens":30}}),
    )
    .await;
    assert_eq!(events.len(), 4, "{events:?}");
    assert_eq!(events[0]["kind"], "delta");
    assert_eq!(events[1]["kind"], "usage");
    let mut context = json!({
        "model_context_window":200000,
        "context_usage":{"input_tokens":120,"model_context_window":200000}
    });
    assert_eq!(events[1]["data"], context);
    assert!(events[1]["genMs"].as_u64().unwrap() > 0);
    context["outputTokens"] = json!(30);
    assert_eq!(events[2]["kind"], "usage");
    assert_eq!(events[2]["data"], context);
    assert_eq!(events[3]["kind"], "done");
    assert_eq!(events[3]["data"]["usage"], context);
    assert!(events[2..].iter().all(|event| event.get("genMs").is_none()));
}

#[test]
fn occupancy_rejects_invalid_counts_and_keeps_an_explicit_zero() {
    let update = |used: Value, size: Value| {
        usage_update(&json!({"update":{"sessionUpdate":"usage_update","used":used,"size":size}}))
    };
    for invalid in [Value::Null, json!(-1), json!(0.5), json!(1_u64 << 53)] {
        assert!(update(invalid.clone(), json!(200000)).is_none());
        assert!(update(json!(0), invalid).is_none());
    }
    assert_eq!(
        update(json!(0), json!(200000)).unwrap()["context_usage"]["input_tokens"],
        0
    );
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
    assert_eq!(
        ChatDriver::MiniMax.prompt_usage(&mixed).unwrap()["cacheRead"],
        2
    );
}
fn assert_edit_results(emitter: &CollectingEmitter) {
    let events: Vec<Value> = emitter
        .0
        .lock()
        .unwrap()
        .iter()
        .flat_map(|raw| serde_json::from_str::<Vec<Value>>(raw).expect("event json"))
        .filter(|event| event["kind"] == "message")
        .map(|event| event["data"].clone())
        .collect();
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
