use super::*;
use crate::engine::events::{
    tool_call_message_with_id, tool_call_patch_with_id, tool_result_patch_with_id,
};
use serde_json::json;

#[test]
fn retry_classification_separates_network_from_service() {
    assert_eq!(
        classify_retry("API error (HTTP 529: overloaded_error); retrying (3/10) in 32.0s"),
        (Some(529), "overloaded")
    );
    assert_eq!(
        classify_retry("API error (HTTP 429); retrying (1/10) in 1.0s"),
        (Some(429), "rate_limit")
    );
    assert_eq!(
        classify_retry("API error (HTTP 502)"),
        (Some(502), "server")
    );
    assert_eq!(
        classify_retry("API error (HTTP 503: overloaded)"),
        (Some(503), "overloaded")
    );
    assert_eq!(
        classify_retry("API error (HTTP 401: authentication_error)"),
        (Some(401), "auth")
    );
    assert_eq!(
        classify_retry("API error: Connection error.; retrying (2/10) in 2.0s"),
        (None, "network")
    );
    assert_eq!(
        classify_retry("stream disconnected before completion: error sending request"),
        (None, "network")
    );
    assert_eq!(classify_retry("read ECONNRESET"), (None, "network"));
    assert_eq!(classify_retry("Request timed out"), (None, "network"));
    assert_eq!(classify_retry("Overloaded"), (None, "overloaded"));
    assert_eq!(classify_retry("rate limit exceeded"), (None, "rate_limit"));
    assert_eq!(classify_retry("Internal server error"), (None, "server"));
    // codex wraps a provider-side failure in its stream-disconnect text:
    // the service failed, not the user's network.
    assert_eq!(
        classify_retry("stream disconnected before completion: {\"type\":\"server_error\"}"),
        (None, "server")
    );
    assert_eq!(classify_retry(""), (None, "unknown"));
    // A bare number that is not a status must not be read as one.
    assert_eq!(classify_retry("retrying (500 ms)").0, None);
}

#[test]
fn response_and_block_markers_track_silent_thinking() {
    let mut a = RunActivity::new("r", "claude", 0);
    a.apply(&EngineEvent::Generation { active: true }, 10);
    assert_eq!(a.response_since_ms, Some(10));
    assert!(
        !a.response_has_output,
        "an open response with nothing in it yet"
    );
    a.apply(
        &EngineEvent::Block {
            kind: Some("thinking"),
        },
        20,
    );
    assert_eq!(a.block, Some("thinking"));
    assert_eq!(a.block_since_ms, Some(20));
    assert!(a.response_has_output);
    a.apply(&EngineEvent::Block { kind: None }, 30);
    assert_eq!(a.block, None);
    a.apply(&EngineEvent::Generation { active: false }, 40);
    assert_eq!(a.response_since_ms, None);
    assert_eq!(a.last_event, Some("response_end"));
    assert_eq!(a.last_event_at_ms, Some(40));
}

#[test]
fn tools_open_on_call_get_detail_on_patch_and_close_on_result() {
    let mut a = RunActivity::new("r", "claude", 0);
    a.apply(
        &tool_call_message_with_id("Bash", Some(&json!({})), Some("t1")),
        5,
    );
    assert_eq!(a.tools.len(), 1);
    assert_eq!(a.tools[0].detail, None);
    a.apply(
        &tool_call_patch_with_id(
            "Bash",
            Some(&json!({"command": "pnpm build\n--verbose"})),
            Some("t1"),
        ),
        6,
    );
    assert_eq!(a.tools[0].detail.as_deref(), Some("pnpm build"));
    assert_eq!(
        a.tools[0].since_ms, 5,
        "the call's start time survives its arg patch"
    );
    a.apply(
        &tool_call_message_with_id("Read", Some(&json!({"file_path": "/a"})), Some("t2")),
        7,
    );
    a.apply(
        &tool_result_patch_with_id("Bash", Some(&json!("ok")), Some("t1")),
        9,
    );
    assert_eq!(a.tools.len(), 1);
    assert_eq!(a.tools[0].name, "Read");
    assert_eq!(a.last_event, Some("tool_result"));
}

#[test]
fn retries_are_recorded_and_content_ends_the_backoff() {
    let mut a = RunActivity::new("r", "claude", 0);
    a.apply(&EngineEvent::Generation { active: true }, 1);
    a.apply(
        &EngineEvent::Retry {
            attempt: 2,
            max: 10,
            message: "API error (HTTP 529)".into(),
        },
        2,
    );
    assert!(a.retrying);
    assert_eq!(a.response_since_ms, None, "the failed response is over");
    assert_eq!(a.retries.len(), 1);
    assert_eq!(a.retries[0].category, "overloaded");
    assert_eq!(a.retries[0].status, Some(529));
    a.apply(&EngineEvent::Delta("hi".into()), 3);
    assert!(!a.retrying);
    assert_eq!(a.retries.len(), 1, "history outlives the backoff");
    for attempt in 1..=30 {
        a.apply(
            &EngineEvent::Retry {
                attempt,
                max: 0,
                message: "socket".into(),
            },
            4,
        );
    }
    assert_eq!(a.retries.len(), MAX_RETRIES);
    assert_eq!(a.retries.last().map(|r| r.attempt), Some(30));
}

#[test]
fn usage_report_ends_a_start_only_response() {
    // pi / omp: message_start, deltas, message_end (usage), then the tool.
    let mut a = RunActivity::new("r", "omp", 0);
    a.apply(&EngineEvent::Generation { active: true }, 1);
    a.apply(&EngineEvent::Delta("Running build".into()), 2);
    a.apply(&EngineEvent::Usage(json!({"output_tokens": 5})), 3);
    assert_eq!(
        a.response_since_ms, None,
        "the response ended with its usage report"
    );
    a.apply(
        &tool_call_message_with_id("bash", Some(&json!({"command": "sleep 300"})), Some("c1")),
        4,
    );
    assert_eq!(a.tools.len(), 1);
}

#[test]
fn settle_marker_ends_a_call_without_a_result() {
    let mut a = RunActivity::new("r", "claude", 0);
    a.apply(
        &tool_call_message_with_id("Bash", Some(&json!({"command": "pnpm test"})), Some("t1")),
        1,
    );
    a.apply(
        &tool_call_message_with_id("Bash", Some(&json!({"command": "pnpm build"})), Some("t2")),
        2,
    );
    a.apply(&crate::engine::events::tool_settled("Bash", Some("t1")), 3);
    assert_eq!(a.tools.len(), 1);
    assert_eq!(
        a.tools[0].detail.as_deref(),
        Some("pnpm build"),
        "only the settled call ends"
    );
    assert_eq!(a.last_event, Some("tool_result"));
}

#[test]
fn global_map_lifecycle_and_snapshot() {
    let id = "activity-test-run-lifecycle";
    begin(id, "claude", 4242);
    output(id, "claude");
    observe(id, "claude", &EngineEvent::Delta("x".into()));
    let snap = snapshot(&[id.to_string(), "activity-test-missing".to_string()]);
    assert_eq!(snap.len(), 1);
    assert_eq!(snap[0].pid, Some(4242));
    assert!(snap[0].last_output_at_ms.is_some());
    assert_eq!(snap[0].last_event, Some("text"));
    let wire = serde_json::to_value(&snap[0]).unwrap();
    assert!(wire.get("lastOutputAtMs").is_some(), "camelCase wire shape");
    assert!(
        wire.get("touchedMs").is_none(),
        "internal field stays private"
    );
    end(id);
    assert!(snapshot(&[id.to_string()]).is_empty());
}


    #[test]
    fn claude_task_new_run_start_takes_ownership_and_terminal_run_is_not_revived() {
        let task = |status: &str, event: Option<&str>, run: &str| {
            let mut details = serde_json::Map::new();
            if let Some(event) = event {
                details.insert("event".into(), Value::String(event.into()));
            }
            details.insert("run_id".into(), Value::String(run.into()));
            EngineEvent::ClaudeTask {
                id: "task1".into(),
                status: status.into(),
                details,
            }
        };

        let mut a = RunActivity::new("r", "claude", 0);
        a.apply(&task("running", Some("started"), "runA"), 1);
        a.apply(&task("running", Some("started"), "runB"), 2);
        assert_eq!(
            a.claude_tasks.running("task1").and_then(|o| o.task_run_id.as_deref()),
            Some("runB"),
            "task_started with a new run must take ownership"
        );
        a.apply(&task("running", Some("progress"), "runA"), 3);
        assert_eq!(
            a.claude_tasks.running("task1").and_then(|o| o.task_run_id.as_deref()),
            Some("runB"),
            "stale runA progress must not overwrite runB ownership"
        );
        a.apply(&task("failed", None, "runA"), 4);
        assert_eq!(
            a.claude_tasks.running("task1").and_then(|o| o.task_run_id.as_deref()),
            Some("runB"),
            "stale runA terminal must not clear runB ownership"
        );
        assert!(a.claude_tasks.retired.iter().any(|o| o.task_id == "task1" && o.task_run_id.as_deref() == Some("runA")));
        a.apply(&task("running", Some("started"), "runA"), 5);
        assert_eq!(
            a.claude_tasks.running("task1").and_then(|o| o.task_run_id.as_deref()),
            Some("runB"),
            "terminal runA must not be revived or displace runB"
        );
        a.apply(&task("running", Some("progress"), "runA"), 6);
        assert_eq!(
            a.claude_tasks.running("task1").and_then(|o| o.task_run_id.as_deref()),
            Some("runB"),
            "terminal runA must not be revived by stale progress"
        );

        a.apply(&task("failed", None, "runB"), 7);
        assert!(a.claude_tasks.running("task1").is_none());
        assert!(a.claude_tasks.retired.iter().any(|o| o.task_id == "task1" && o.task_run_id.as_deref() == Some("runB")));
        a.apply(&task("running", Some("started"), "runB"), 8);
        assert!(a.claude_tasks.running("task1").is_none(), "terminal runB must not be revived by a late start");
        a.apply(&task("running", Some("progress"), "runB"), 9);
        assert!(a.claude_tasks.running("task1").is_none(), "terminal runB must not be revived by late progress");
    }

#[test]
fn claude_same_call_late_stop_cannot_take_the_next_run() {
    let mut tasks = ClaudeOwnership::default();
    let report = |event: &str, run: &str| {
        serde_json::json!({"event":event, "run_id":run, "tool_use_id":"call"})
            .as_object()
            .unwrap()
            .clone()
    };
    tasks.observe("t", "running", &report("started", ""));
    let first = tasks.running("t").unwrap().generation;
    tasks.observe("t", "running", &report("progress", "A"));
    assert_eq!(tasks.running("t").unwrap().generation, first);
    assert_eq!(
        tasks.running("t").unwrap().task_run_id.as_deref(),
        Some("A")
    );
    tasks.observe("t", "running", &report("started", "B"));
    let second = tasks.running("t").unwrap().clone();
    assert_ne!(second.generation, first);
    tasks.observe("t", "stopped", &report("notification", ""));
    assert_eq!(tasks.running("t"), Some(&second));
    tasks.observe("t", "running", &report("progress", "B"));
    assert_eq!(tasks.running("t"), Some(&second));
    tasks.observe("t", "failed", &report("notification", "B"));
    assert!(tasks.running("t").is_none());
}

#[test]
fn claude_complementary_sparse_sightings_require_confirmation_in_either_order() {
    for (first, second) in [("tool_use_id", "run_id"), ("run_id", "tool_use_id")] {
        let mut tasks = ClaudeOwnership::default();
        let row = |field: &str| serde_json::Map::from_iter([(field.into(), Value::from("one"))]);
        tasks.observe("t", "running", &row(first));
        let old = tasks.running("t").unwrap().clone();
        tasks.observe("t", "running", &row(second));
        assert!(tasks.running("t").is_none());
        let mut confirmed = row(second);
        confirmed.insert(first.into(), Value::from("two"));
        confirmed.insert("event".into(), Value::from("started"));
        tasks.observe("t", "running", &confirmed);
        let new = tasks.running("t").unwrap();
        assert_ne!(new.generation, old.generation);
        assert_eq!(new.identity_details()[first], "two");
        assert_eq!(new.identity_details()[second], "one");
    }
}
