use super::super::notifications::usage_payload;
use super::*;

fn active_view(core: &TurnCore, state: &mut TurnState) -> TurnView {
    let mut view = TurnView {
        thread_id: Some("t1".into()),
        ..Default::default()
    };
    view.begin_usage(false);
    view.confirm_usage(core, state, Some("turn-current"));
    view
}

#[test]
fn usage_payload_rejects_invalid_counts_without_dropping_independent_zeroes() {
    let usage = json!({"last":{
        "inputTokens":-1, "outputTokens":0, "cachedInputTokens":0.5,
        "cacheWriteInputTokens":"5", "reasoningOutputTokens":9007199254740992_u64,
        "totalTokens":120
    }});
    assert_eq!(
        usage_payload(&usage, Some(&json!(0))),
        Some(json!({"output_tokens":0,"total_tokens":120}))
    );
}

#[tokio::test]
async fn explicit_step_ids_survive_projection_and_are_never_inferred_from_equal_counts() {
    let (core, _, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = active_view(&core, &mut state);
    for (field, id) in [("usageStepId", "one"), ("usage_step_id", "two")] {
        let mut params = json!({"threadId":"t1","turnId":"turn-current",
            "tokenUsage":{"last":{"totalTokens":42}}});
        params["tokenUsage"][field] = json!(id);
        route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "method":"thread/tokenUsage/updated", "params":params
            }),
        );
    }
    let events = flushed(&core, &emitter);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].1["usage_step_id"], "one");
    assert_eq!(events[1].1["usage_step_id"], "two");
    assert_eq!(view.last_usage, Some(events[1].1.clone()));
}

#[tokio::test]
async fn window_only_updates_preserve_the_last_valid_capacity_without_a_zero_step() {
    let (core, _, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = active_view(&core, &mut state);
    for window in [
        json!(1000),
        json!(2000),
        json!(0),
        json!(-1),
        json!(0.5),
        Value::Null,
    ] {
        route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "method":"thread/tokenUsage/updated",
                "params":{"threadId":"t1","turnId":"turn-current",
                    "tokenUsage":{"last":{}, "modelContextWindow":window}}
            }),
        );
    }
    assert!(flushed(&core, &emitter).is_empty());
    assert_eq!(view.last_usage, Some(json!({"model_context_window":2000})));
}

#[tokio::test]
async fn ending_startup_discards_candidates_even_if_their_id_is_later_confirmed() {
    let (core, _, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView {
        thread_id: Some("thread-123".into()),
        ..Default::default()
    };
    view.begin_usage(false);
    let b = super::ordering::usage_frame("current", 230, 10, 20);
    route(&core, &mut state, &mut view, &b);
    view.end_usage();
    view.confirm_usage(&core, &mut state, Some("current"));
    route(&core, &mut state, &mut view, &b);
    assert!(flushed(&core, &emitter).is_empty());
    assert_eq!(view.last_usage, None);
}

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
async fn token_usage_notifications_are_reported_with_their_response_scope() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = active_view(&core, &mut state);
    route(
        &core,
        &mut state,
        &mut view,
        &json!({
            "method": "thread/tokenUsage/updated",
            "params": {
                "threadId": "t1",
                "turnId": "turn-current",
                "tokenUsage": { "last": { "totalTokens": 42 } },
                "modelContextWindow": 1000,
            },
        }),
    );
    assert_eq!(
        view.last_usage,
        Some(json!({ "total_tokens": 42, "model_context_window": 1000 }))
    );
    let events = flushed(&core, &emitter);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].0, "usage");
    assert_eq!(events[0].1["total_tokens"], 42);
}

#[tokio::test]
async fn token_usage_reports_deduplicate_notifications_using_session_totals() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = active_view(&core, &mut state);
    for (turn_id, total, output) in [
        ("turn-current", 42, 12),
        ("turn-current", 84, 25),
        ("turn-old", 42, 12),
    ] {
        route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "method": "thread/tokenUsage/updated",
                "params": {
                    "threadId": "t1", "turnId": turn_id,
                    "tokenUsage": {
                        "last": { "inputTokens": 30, "outputTokens": output, "totalTokens": total },
                        "total": { "totalTokens": total }
                    }
                }
            }),
        );
    }
    let events = flushed(&core, &emitter);
    assert_eq!(events.len(), 2, "{events:?}");
    assert!(events.iter().all(|(kind, _)| kind == "usage"));
    assert_eq!(events[0].1["total_tokens"], 42);
    assert_eq!(events[1].1["total_tokens"], 84);
    assert_eq!(view.last_usage.as_ref().unwrap()["total_tokens"], 84);
}

#[tokio::test]
async fn token_usage_reports_deduplicate_non_adjacent_replays() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = active_view(&core, &mut state);
    // A + B bill 30 output at 50% cache; replaying A would inflate them to
    // 40 output and ~63% cache if its non-adjacent duplicate were emitted.
    let step_a = json!({
        "last": { "inputTokens": 50, "cachedInputTokens": 45, "outputTokens": 10, "totalTokens": 60 },
        "total": { "inputTokens": 50, "cachedInputTokens": 45, "outputTokens": 10, "totalTokens": 60 }
    });
    let step_b = json!({
        "last": { "inputTokens": 50, "cachedInputTokens": 5, "outputTokens": 20, "totalTokens": 70 },
        "total": { "inputTokens": 100, "cachedInputTokens": 50, "outputTokens": 30, "totalTokens": 130 }
    });
    for token_usage in [step_a.clone(), step_b.clone(), step_a.clone()] {
        route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "method": "thread/tokenUsage/updated",
                "params": { "threadId": "t1", "turnId": "turn-current", "tokenUsage": token_usage }
            }),
        );
    }
    let events = flushed(&core, &emitter);
    assert_eq!(events.len(), 2, "{events:?}");
    assert!(events.iter().all(|(kind, _)| kind == "usage"));
    assert_eq!(events[0].1["output_tokens"], 10);
    assert_eq!(events[1].1["output_tokens"], 20);
    assert_eq!(view.last_usage, Some(events[1].1.clone()));
}

#[tokio::test]
async fn token_usage_reports_keep_distinct_steps_with_matching_last_counts() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = active_view(&core, &mut state);
    for total in [
        json!({ "inputTokens": 30, "outputTokens": 12, "totalTokens": 42 }),
        json!({ "inputTokens": 60, "outputTokens": 24, "totalTokens": 84 }),
    ] {
        route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "method": "thread/tokenUsage/updated",
                "params": {
                    "threadId": "t1", "turnId": "turn-current",
                    "tokenUsage": {
                        "last": { "inputTokens": 30, "outputTokens": 12, "totalTokens": 42 },
                        "total": total
                    }
                }
            }),
        );
    }
    let events = flushed(&core, &emitter);
    assert_eq!(events.len(), 2, "{events:?}");
    assert!(events
        .iter()
        .all(|(kind, data)| kind == "usage" && data["output_tokens"] == 12));
}

#[tokio::test]
async fn context_window_changes_refresh_metadata_without_rebilling_tokens() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = active_view(&core, &mut state);
    for window in [1000, 128_000] {
        route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "method": "thread/tokenUsage/updated",
                "params": {
                    "threadId": "t1", "turnId": "turn-current",
                    "tokenUsage": {
                        "last": { "inputTokens": 30, "outputTokens": 12, "totalTokens": 42 },
                        "total": { "totalTokens": 42 },
                        "modelContextWindow": window
                    }
                }
            }),
        );
    }
    let events = flushed(&core, &emitter);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].1["model_context_window"], 1000);
    assert_eq!(
        view.last_usage.as_ref().unwrap()["model_context_window"],
        128_000
    );
    settle(
        &core,
        &mut state,
        &view,
        Ok(()),
        &Arc::new(AtomicBool::new(false)),
        4_000_000_099,
        None,
    )
    .await;
    let events = flushed(&core, &emitter);
    let done = events.iter().find(|(kind, _)| kind == "done").unwrap();
    assert_eq!(done.1["usage"]["model_context_window"], 128_000);
    assert_eq!(done.1["usage"]["output_tokens"], 12);
}

#[tokio::test]
async fn empty_last_updates_the_window_without_erasing_the_response() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = active_view(&core, &mut state);
    for usage in [
        json!({"last":{"inputTokens":10,"outputTokens":5,"cachedInputTokens":0}}),
        json!({"modelContextWindow":128_000,"last":{}}),
    ] {
        route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "method":"thread/tokenUsage/updated","params":{"threadId":"t1","turnId":"turn-current","tokenUsage":usage}
            }),
        );
    }
    assert_eq!(flushed(&core, &emitter).len(), 1);
    let latest = view.last_usage.unwrap();
    assert_eq!(latest["output_tokens"], 5);
    assert_eq!(latest["model_context_window"], 128_000);
}

#[tokio::test]
async fn nested_context_window_wins_and_survives_a_later_counter_only_report() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = active_view(&core, &mut state);
    for token_usage in [
        json!({"last":{"inputTokens":30,"outputTokens":12},"total":{"totalTokens":42},"modelContextWindow":128_000}),
        json!({"last":{"inputTokens":40,"outputTokens":20},"total":{"totalTokens":102}}),
    ] {
        route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "method":"thread/tokenUsage/updated",
                "params":{"threadId":"t1","turnId":"turn-current","tokenUsage":token_usage,"modelContextWindow":1000}
            }),
        );
    }
    let events = flushed(&core, &emitter);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].1["model_context_window"], 128_000);
    assert_eq!(events[1].1["model_context_window"], 1000);
    route(
        &core,
        &mut state,
        &mut view,
        &json!({
            "method":"thread/tokenUsage/updated",
            "params":{"threadId":"t1","turnId":"turn-current","tokenUsage":{"last":{"inputTokens":50,"outputTokens":25},"total":{"totalTokens":177}}}
        }),
    );
    assert_eq!(
        view.last_usage.as_ref().unwrap()["model_context_window"],
        1000
    );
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
