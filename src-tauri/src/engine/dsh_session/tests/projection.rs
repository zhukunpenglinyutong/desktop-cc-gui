use super::*;

use super::super::follow::{handle_assistant_stream, handle_session_event};
#[tokio::test]
async fn metrics_dsh_groups_snapshots_within_each_started_attempt() {
    let (core, _, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView::default();
    let start = json!({"type":"start"});
    let end = json!({"type":"end"});
    let chunk = |n| json!({"type":"chunk","chunk":{"type":"usage","usage":{"outputTokens":n}}});
    for frame in [
        start.clone(), chunk(2), chunk(5), end.clone(),
        start.clone(), end.clone(), start, chunk(5), end,
    ] {
        handle_assistant_stream(&core, &mut state, &mut view, &json!({"frame":frame}));
    }
    core.sink.flush();
    let events = collect_kinds(&emitter.0.lock().unwrap());
    assert_eq!(events.len(), 4);
    assert!(events.iter().all(|(kind, _)| kind == "usage"));
    assert_eq!(events[0].1["usage_step_id"], events[1].1["usage_step_id"]);
    assert_ne!(events[1].1["usage_step_id"], events[3].1["usage_step_id"]);
    assert_eq!(events[2].1, json!({}));
    assert_eq!(view.last_usage.as_ref(), Some(&events[3].1));
}

#[tokio::test]
async fn tool_messages_preserve_call_id_in_emitted_payloads() {
    let emitter = Arc::new(CollectingEmitter(StdMutex::new(Vec::new())));
    let core = TurnCore {
        sink: EventSink::new(emitter.clone()),
        registry: Arc::new(ProcessRegistry::default()),
        engine_id: "dsh".to_string(),
        run_id: "test-run".to_string(),
        db: None,
        followup: None,
    };
    let mut state = TurnState::new(None);
    let mut view = TurnView::default();

    handle_session_event(
        &core,
        &mut state,
        &mut view,
        "tool/call",
        &json!({
            "callId": "call-17",
            "name": "bash",
            "arguments": { "command": "pnpm test" }
        }),
    );
    handle_session_event(
        &core,
        &mut state,
        &mut view,
        "tool/result",
        &json!({
            "message": {
                "source": { "callId": "call-17" },
                "content": [{ "type": "text", "text": "done", "isError": false }]
            }
        }),
    );
    core.sink.flush();

    let events = emitter.0.lock().unwrap().clone();
    let messages: Vec<Value> = collect_kinds(&events)
        .into_iter()
        .filter_map(|(kind, data)| (kind == "message").then_some(data))
        .collect();
    assert_eq!(messages.len(), 2);
    assert!(messages
        .iter()
        .all(|data| data.get("toolCallId").and_then(Value::as_str) == Some("call-17")));
}

fn follow_event(kind: &str, data: Value) -> Value {
    json!({ "type": "event", "event": { "type": kind, "data": data } })
}

fn feed(core: &TurnCore, state: &mut TurnState, view: &mut TurnView, items: &[Value]) {
    for item in items {
        handle_follow(core, state, view, item);
    }
}

fn text_delta(text: &str) -> Value {
    json!({
        "type": "assistant-stream",
        "frame": { "type": "chunk", "chunk": { "type": "text-delta", "text": text } }
    })
}

fn text_message(text: &str) -> Value {
    json!({ "message": { "content": [{ "type": "text", "text": text }] } })
}

/// Resuming one session means the subscription can open while an earlier
/// turn (e.g. one just cancelled) is still closing. Its tail (live text,
/// durable message and its `turn/end`) must neither render into nor settle
/// this send.
#[tokio::test]
async fn tail_of_a_turn_open_at_subscribe_time_is_not_this_send() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(Some("session-1".to_string()));
    let mut view = TurnView::default(); // follow was ready before the prompt

    let stale_end = json!({ "turn": 3, "reason": { "kind": "cancelled" } });
    let stale = [
        text_delta("旧一轮的流式片段"),
        follow_event("assistant/message", text_message("旧一轮的回复")),
        follow_event("turn/end", stale_end),
    ];
    feed(&core, &mut state, &mut view, &stale);
    assert!(
        !view.turn_ended,
        "an earlier turn's end must not settle this send"
    );
    assert!(view.stale_turn_ended_at.is_some());

    let own_end = json!({ "turn": 4, "reason": { "kind": "completed" } });
    let own = [
        follow_event("turn/start", json!({ "turn": 4 })),
        text_delta("本轮回复"),
        follow_event("turn/end", own_end),
    ];
    feed(&core, &mut state, &mut view, &own);
    assert!(view.turn_ended);

    core.sink.flush();
    let events = emitter.0.lock().unwrap().join("\n");
    assert!(events.contains("本轮回复"), "{events}");
    assert!(!events.contains("旧一轮"), "{events}");
    assert!(!events.contains("cancelled"), "{events}");
}

/// A follow snapshot that only lands after the prompt may already contain
/// this turn's `turn/start`; filtering would then wait forever.
#[test]
fn late_follow_snapshot_turns_the_filter_off() {
    let (core, _registry, _emitter) = test_core();
    let mut state = TurnState::new(Some("session-1".to_string()));
    let mut view = TurnView::default();

    handle_follow(&core, &mut state, &mut view, &json!({ "type": "snapshot" }));
    let end = json!({ "turn": 4, "reason": { "kind": "completed" } });
    handle_follow(&core, &mut state, &mut view, &follow_event("turn/end", end));
    assert!(view.turn_ended);
}

/// The gate never waits forever: once the stale turn has ended, a turn
/// that does not start within the limit is reported.
#[test]
fn a_turn_that_never_starts_after_the_stale_end_is_reported() {
    let ended = |ago: Duration| TurnView {
        stale_turn_ended_at: std::time::Instant::now().checked_sub(ago),
        ..TurnView::default()
    };
    assert!(!TurnView::default().queued_turn_stranded());
    assert!(!ended(Duration::from_secs(1)).queued_turn_stranded());
    assert!(ended(QUEUED_TURN_START_TIMEOUT).queued_turn_stranded());
    let started = TurnView {
        turn_started: true,
        ..ended(QUEUED_TURN_START_TIMEOUT)
    };
    assert!(!started.queued_turn_stranded());
}

/// The host announces the request's real window on `request/context`
/// (`RequestContext { provider, model, contextWindow? }` — the only carrier
/// of a window in DSH's published session events; `session/modelCatalog`
/// entries and `TokenUsage` both carry none). Dropping it left the UI on
/// the 200k assumed fallback, so a 1M-capable provider (mify's
/// `tongyi/deepseek-v4.1-flash`, contextWindow: 1000000) read as 200k.
#[tokio::test]
async fn request_context_window_reaches_usage_events() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView::default();

    // The host's window announcement, before the turn's usage chunk.
    handle_session_event(
        &core,
        &mut state,
        &mut view,
        "request/context",
        &json!({
            "provider": "mify",
            "model": "tongyi/deepseek-v4.1-flash",
            "contextWindow": 1_000_000
        }),
    );
    handle_assistant_stream(
        &core,
        &mut state,
        &mut view,
        &json!({
            "type": "assistant-stream",
            "frame": {
                "type": "chunk",
                "chunk": {
                    "type": "usage",
                    "usage": { "inputTokens": 900_000, "outputTokens": 50 }
                }
            }
        }),
    );
    core.sink.flush();

    let events = emitter.0.lock().unwrap().clone();
    let usage = collect_kinds(&events)
        .into_iter()
        .find(|(kind, _)| kind == "usage")
        .map(|(_, data)| data)
        .expect("a usage event must be emitted for the chunk");
    assert_eq!(
        usage.get("model_context_window").and_then(Value::as_i64),
        Some(1_000_000),
        "the window announced by request/context must reach the usage event: {usage}"
    );
}

/// Windows pair per request: a `request/context` without a window clears
/// the previous announcement instead of lending it to the next request
/// (e.g. a subagent on a different model mid-turn).
#[tokio::test]
async fn request_context_without_window_clears_the_previous_one() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView::default();

    handle_session_event(
        &core,
        &mut state,
        &mut view,
        "request/context",
        &json!({ "provider": "mify", "model": "m", "contextWindow": 1_000_000 }),
    );
    // The next request announces no window: the cached 1M must not leak.
    handle_session_event(
        &core,
        &mut state,
        &mut view,
        "request/context",
        &json!({ "provider": "mify", "model": "m-small" }),
    );
    handle_assistant_stream(
        &core,
        &mut state,
        &mut view,
        &json!({
            "type": "assistant-stream",
            "frame": {
                "type": "chunk",
                "chunk": {
                    "type": "usage",
                    "usage": { "inputTokens": 100, "outputTokens": 5 }
                }
            }
        }),
    );
    core.sink.flush();

    let events = emitter.0.lock().unwrap().clone();
    let usage = collect_kinds(&events)
        .into_iter()
        .find(|(kind, _)| kind == "usage")
        .map(|(_, data)| data)
        .expect("a usage event must be emitted for the chunk");
    assert_eq!(
        usage.get("model_context_window"),
        None,
        "a window-less request/context must clear the cached window: {usage}"
    );
}
