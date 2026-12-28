use super::super::notifications::usage_payload;
use super::*;

#[test]
fn usage_payload_projects_the_protocol_fields_onto_snake_case() {
    let usage = json!({
        "last": {
            "inputTokens": 120,
            "cachedInputTokens": 100,
            "cacheWriteInputTokens": 5,
            "outputTokens": 30,
            "reasoningOutputTokens": 7,
            "totalTokens": 150,
        },
        "total": { "inputTokens": 1, "outputTokens": 2, "totalTokens": 3 },
    });
    let payload = usage_payload(&usage, Some(&json!(128_000))).unwrap();
    assert_eq!(payload["input_tokens"], json!(120));
    assert_eq!(payload["cached_input_tokens"], json!(100));
    assert_eq!(payload["cache_write_input_tokens"], json!(5));
    assert_eq!(payload["output_tokens"], json!(30));
    assert_eq!(payload["reasoning_output_tokens"], json!(7));
    assert_eq!(payload["total_tokens"], json!(150));
    assert_eq!(payload["model_context_window"], json!(128_000));
}

#[test]
fn usage_payload_omits_what_the_report_does_not_carry() {
    assert!(usage_payload(&json!({ "total": { "totalTokens": 3 } }), None).is_none());
    assert!(usage_payload(&json!({ "last": {} }), None).is_none());
    let payload = usage_payload(&json!({ "last": { "totalTokens": 3 } }), None).unwrap();
    assert_eq!(payload, json!({ "total_tokens": 3 }));
}

// Every test below drives the router, so each needs a runtime: the sink
// schedules its batch flush with `tokio::spawn`, and an error dispatch
// kills the run through `spawn_blocking`.

#[tokio::test]
async fn model_reroute_reports_the_served_model() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView::default();
    route(
        &core,
        &mut state,
        &mut view,
        &json!({
            "jsonrpc": "2.0",
            "method": "model/rerouted",
            "params": {
                "fromModel": "gpt-5.6-luna",
                "reason": "highRiskCyberActivity",
                "threadId": "t-1",
                "toModel": "gpt-5.6-cyber",
                "turnId": "u-1",
            },
        }),
    );
    let events = flushed(&core, &emitter);
    assert!(
        events.iter().any(|(kind, data)| {
            kind == "served" && data.get("model").and_then(Value::as_str) == Some("gpt-5.6-cyber")
        }),
        "{events:?}"
    );
}

#[tokio::test]
async fn codex_message_phase_follows_item_lifecycle() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView::default();
    let frames = [
        json!({ "method": "item/started", "params": { "item": { "id": "m1", "type": "agentMessage", "phase": "commentary" } } }),
        json!({ "method": "item/agentMessage/delta", "params": { "itemId": "m1", "delta": "Checking" } }),
        json!({ "method": "item/started", "params": { "item": { "id": "m2", "type": "agentMessage" } } }),
        json!({ "method": "item/agentMessage/delta", "params": { "itemId": "m2", "delta": "Answer" } }),
        json!({ "method": "item/completed", "params": { "item": { "id": "m1", "type": "agentMessage", "text": "Checking", "phase": "commentary" } } }),
        json!({ "method": "item/completed", "params": { "item": { "id": "m2", "type": "agentMessage", "text": "Answer", "phase": "final_answer" } } }),
        json!({ "method": "item/completed", "params": { "item": { "id": "m1", "type": "agentMessage", "text": "Checking", "phase": "commentary" } } }),
        json!({ "method": "item/completed", "params": { "item": { "id": "m2", "type": "agentMessage", "text": "Answer", "phase": "final_answer" } } }),
        json!({ "method": "item/completed", "params": { "item": { "id": "m3", "type": "agentMessage", "text": "Snapshot", "phase": "final_answer" } } }),
        json!({ "method": "item/completed", "params": { "item": { "id": "m3", "type": "agentMessage", "text": "Snapshot", "phase": "final_answer" } } }),
    ];
    for frame in frames {
        route(&core, &mut state, &mut view, &frame);
    }
    core.sink.flush();
    let events: Vec<Value> = emitter
        .0
        .lock()
        .unwrap()
        .iter()
        .flat_map(|raw| serde_json::from_str::<Vec<Value>>(raw).unwrap())
        .collect();

    assert_eq!(events.len(), 5, "{events:?}");
    assert_eq!(events[0]["kind"], "delta");
    assert_eq!(events[0]["data"], "Checking");
    assert_eq!(events[0]["assistantItemId"], "m1");
    assert_eq!(events[0]["assistantPhase"], "commentary");
    assert_eq!(events[1]["kind"], "delta");
    assert_eq!(events[1]["data"], "Answer");
    assert_eq!(events[1]["assistantItemId"], "m2");
    assert!(events[1].get("assistantPhase").is_none());
    assert_eq!(events[2]["kind"], "assistant_phase");
    assert_eq!(
        events[2]["data"],
        json!({ "itemId": "m1", "phase": "commentary" })
    );
    assert_eq!(events[3]["kind"], "assistant_phase");
    assert_eq!(
        events[3]["data"],
        json!({ "itemId": "m2", "phase": "final_answer" })
    );
    assert_eq!(events[4]["kind"], "message");
    assert_eq!(
        events[4]["data"],
        json!({ "role": "assistant", "text": "Snapshot" })
    );
    assert_eq!(events[4]["assistantItemId"], "m3");
    assert_eq!(events[4]["assistantPhase"], "final_answer");
}

#[tokio::test]
async fn codex_memory_citations_follow_streamed_and_complete_items() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView::default();
    let citation = |path: &str| {
        json!({
            "entries": [{ "path": path, "lineStart": 2, "lineEnd": 4, "note": "note" }],
            "threadIds": ["11111111-1111-4111-8111-111111111111"],
        })
    };
    let answer_source = citation("MEMORY.md");
    let other_source = citation("rollout_summaries/other.md");
    let completed = |id: &str, text: &str, phase: Option<&str>, source: &Value| {
        let mut item = json!({
            "id": id, "type": "agentMessage", "text": text, "memoryCitation": source,
        });
        if let Some(phase) = phase {
            item["phase"] = json!(phase);
        }
        json!({ "method": "item/completed", "params": { "item": item } })
    };

    for (id, text) in [("answer", "Answer"), ("other", "Other")] {
        let delta = json!({
            "method": "item/agentMessage/delta", "params": { "itemId": id, "delta": text },
        });
        route(&core, &mut state, &mut view, &delta);
    }
    let completions = [
        completed("other", "Other", None, &other_source),
        completed("answer", "Answer", Some("final_answer"), &answer_source),
        completed("snapshot", "Snapshot", Some("final_answer"), &answer_source),
        completed("sources", "", None, &other_source),
    ];
    for event in completions.iter().chain(completions.iter()) {
        route(&core, &mut state, &mut view, event);
    }
    core.sink.flush();
    let events: Vec<Value> = emitter
        .0
        .lock()
        .unwrap()
        .iter()
        .flat_map(|batch| serde_json::from_str::<Vec<Value>>(batch).unwrap())
        .collect();

    assert_eq!(events.len(), 6, "{events:?}");
    for (event, (id, text)) in events[..2]
        .iter()
        .zip([("answer", "Answer"), ("other", "Other")])
    {
        assert_eq!(event["kind"], "delta");
        assert_eq!(event["assistantItemId"], id);
        assert_eq!(event["data"], text);
    }
    for (event, (id, source)) in events[2..4]
        .iter()
        .zip([("other", &other_source), ("answer", &answer_source)])
    {
        assert_eq!(event["kind"], "assistant_phase");
        assert_eq!(event["data"]["itemId"], id);
        assert_eq!(&event["data"]["memoryCitation"], source);
    }
    assert!(events[2]["data"]["phase"].is_null());
    assert_eq!(events[3]["data"]["phase"], "final_answer");
    for (event, (id, text, source)) in events[4..].iter().zip([
        ("snapshot", "Snapshot", &answer_source),
        ("sources", "", &other_source),
    ]) {
        assert_eq!(event["kind"], "message");
        assert_eq!(event["assistantItemId"], id);
        assert_eq!(event["data"]["role"], "assistant");
        assert_eq!(event["data"]["text"], text);
        assert_eq!(&event["data"]["memoryCitation"], source);
    }
    assert_eq!(events[4]["assistantPhase"], "final_answer");
    assert!(events[5]["assistantPhase"].is_null());
}

#[tokio::test]
async fn a_streamed_message_is_not_repeated_by_its_completed_item() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView::default();
    route(
        &core,
        &mut state,
        &mut view,
        &json!({
            "method": "item/agentMessage/delta",
            "params": { "itemId": "m1", "delta": "Hel" },
        }),
    );
    route(
        &core,
        &mut state,
        &mut view,
        &json!({
            "method": "item/completed",
            "params": { "item": { "id": "m1", "type": "agentMessage", "text": "Hello" } },
        }),
    );
    let events = flushed(&core, &emitter);
    assert_eq!(
        events
            .iter()
            .map(|(kind, _)| kind.as_str())
            .collect::<Vec<_>>(),
        ["delta"]
    );
    assert_eq!(events[0].1, json!("Hel"));
}

#[tokio::test]
async fn an_unstreamed_message_still_arrives_from_its_completed_item() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView::default();
    route(
        &core,
        &mut state,
        &mut view,
        &json!({
            "method": "item/completed",
            "params": { "item": { "id": "m2", "type": "agentMessage", "text": "Hello" } },
        }),
    );
    let events = flushed(&core, &emitter);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].0, "message");
    assert_eq!(events[0].1["role"], json!("assistant"));
    assert_eq!(events[0].1["text"], json!("Hello"));
}

#[tokio::test]
async fn a_token_usage_notification_is_held_for_the_turn_end() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView::default();
    route(
        &core,
        &mut state,
        &mut view,
        &json!({
            "method": "thread/tokenUsage/updated",
            "params": {
                "threadId": "t1",
                "turnId": "turn-1",
                "tokenUsage": { "last": { "totalTokens": 42 } },
                "modelContextWindow": 1000,
            },
        }),
    );
    assert_eq!(
        view.last_usage,
        Some(json!({ "total_tokens": 42, "model_context_window": 1000 }))
    );
    // The run reports usage once, with its Done: a mid-turn frame would
    // make the UI's context meter jump between turns.
    assert!(flushed(&core, &emitter).is_empty());
}

#[tokio::test]
async fn a_failed_turn_settles_the_run_with_the_engines_own_message() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView::default();
    let handled = route(
        &core,
        &mut state,
        &mut view,
        &json!({
            "method": "turn/completed",
            "params": {
                "threadId": "t1",
                "turn": {
                    "id": "turn-1",
                    "status": "failed",
                    "error": { "message": "stream disconnected" },
                },
            },
        }),
    );
    assert!(matches!(handled, Handled::Ended));
    let events = flushed(&core, &emitter);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].0, "error");
    assert_eq!(events[0].1, json!("stream disconnected"));
}

#[tokio::test]
async fn a_clean_turn_ends_without_erroring() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView::default();
    let handled = route(
        &core,
        &mut state,
        &mut view,
        &json!({
            "method": "turn/completed",
            "params": { "threadId": "t1", "turn": { "id": "turn-1", "status": "completed" } },
        }),
    );
    assert!(matches!(handled, Handled::Ended));
    // The driver settles the turn itself; a mid-turn error here would make
    // a perfectly good run look failed.
    assert!(flushed(&core, &emitter).is_empty());
}

/// The field failure: a sub-agent's `turn/completed` (its own threadId,
/// same pipe) ended the parent's pump, and the teardown killed the parent
/// turn mid-tool-call. Nothing the sub-agent's thread streams belongs to
/// this run; only the run's own completion ends it.
#[tokio::test]
async fn a_sub_agent_thread_neither_ends_nor_feeds_the_run() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView {
        thread_id: Some("parent".into()),
        ..TurnView::default()
    };
    for frame in [
        json!({ "method": "thread/started", "params": { "thread": { "id": "sub" } } }),
        json!({
            "method": "turn/started",
            "params": { "threadId": "sub", "turn": { "id": "sub-turn", "status": "inProgress" } },
        }),
        json!({
            "method": "item/agentMessage/delta",
            "params": { "threadId": "sub", "itemId": "s1", "delta": "PONG" },
        }),
        json!({
            "method": "item/completed",
            "params": { "threadId": "sub", "item": { "id": "s1", "type": "agentMessage", "text": "PONG" } },
        }),
        json!({
            "method": "item/started",
            "params": { "threadId": "sub", "item": { "id": "s2", "type": "commandExecution", "command": "echo sub" } },
        }),
        json!({
            "method": "thread/tokenUsage/updated",
            "params": { "threadId": "sub", "tokenUsage": { "last": { "totalTokens": 7 } } },
        }),
        json!({
            "method": "error",
            "params": { "threadId": "sub", "error": { "message": "sub retry" }, "willRetry": true },
        }),
        json!({
            "method": "turn/completed",
            "params": {
                "threadId": "sub",
                "turn": { "id": "sub-turn", "status": "failed", "error": { "message": "sub failed" } },
            },
        }),
    ] {
        assert!(
            matches!(route(&core, &mut state, &mut view, &frame), Handled::Ignore),
            "{frame}"
        );
    }
    assert!(flushed(&core, &emitter).is_empty());
    assert_eq!(view.last_usage, None);
    assert_eq!(state.native_session_id, None);
    let handled = route(
        &core,
        &mut state,
        &mut view,
        &json!({
            "method": "turn/completed",
            "params": { "threadId": "parent", "turn": { "id": "parent-turn", "status": "completed" } },
        }),
    );
    assert!(matches!(handled, Handled::Ended));
}

/// The same failure over the real pipe and handshake: the run learns its
/// thread from `thread/start`, then the peer streams a sub-agent's whole
/// turn, completion included, ahead of the parent's. The pump must read
/// on to the parent's own completion.
#[tokio::test]
async fn the_turn_pump_reads_past_a_sub_agents_completion() {
    let peer = r#"
const send = value => process.stdout.write(JSON.stringify(value) + '\n');
require('node:readline').createInterface({input: process.stdin}).on('line', line => {
  const {id, method} = JSON.parse(line);
  if (method === 'initialize') return send({jsonrpc: '2.0', id, result: {}});
  if (method === 'thread/start') return send({jsonrpc: '2.0', id, result: {thread: {id: 'parent'}}});
  if (method !== 'turn/start') return;
  send({jsonrpc: '2.0', id, result: {turn: {id: 'parent-turn'}}});
  send({method: 'turn/started', params: {threadId: 'sub', turn: {id: 'sub-turn', status: 'inProgress'}}});
  send({method: 'item/completed', params: {threadId: 'sub', item: {id: 's1', type: 'agentMessage', text: 'PONG'}}});
  send({method: 'turn/completed', params: {threadId: 'sub', turn: {id: 'sub-turn', status: 'completed'}}});
  send({method: 'item/completed', params: {threadId: 'parent', item: {id: 'p1', type: 'agentMessage', text: 'parent done'}}});
  send({method: 'turn/completed', params: {threadId: 'parent', turn: {id: 'parent-turn', status: 'completed'}}});
});
"#;
    let mut child = Command::new("node")
        .args(["-e", peer])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("protocol test requires the project's Node runtime");
    let stdin = Arc::new(TokioMutex::new(child.stdin.take()));
    let mut server = AppServer::new(stdin, child.stdout.take().unwrap());
    let req = SendRequest {
        workspace: std::env::temp_dir(),
        prompt: "Delegate to a sub-agent".into(),
        permission: Some("auto".into()),
        ..Default::default()
    };
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView::default();
    let result = timeout(
        Duration::from_secs(10),
        handshake_and_turn(
            &mut server,
            &core,
            &mut state,
            &mut view,
            &req,
            &Arc::new(AtomicBool::new(false)),
            None,
        ),
    )
    .await
    .expect("the parent's own completion must end the pump");
    let _ = child.kill().await;
    result.unwrap();
    let messages: Vec<Value> = flushed(&core, &emitter)
        .into_iter()
        .filter(|(kind, _)| kind == "message")
        .map(|(_, data)| data["text"].clone())
        .collect();
    assert_eq!(messages, [json!("parent done")]);
    assert_eq!(state.native_session_id.as_deref(), Some("parent"));
}

#[tokio::test]
async fn a_retryable_error_does_not_settle_the_turn() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView::default();
    assert!(matches!(
        route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "method": "error",
                "params": { "error": { "message": "upstream 502" }, "willRetry": true },
            }),
        ),
        Handled::Ignore
    ));
    let events = flushed(&core, &emitter);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].0, "warn");
    assert_eq!(events[0].1, json!("upstream 502"));
    assert!(!state.saw_error, "a retry must not settle the run");
}
