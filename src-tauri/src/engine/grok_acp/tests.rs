use super::*;
use crate::engine::acp_turn::{
    run_acp_turn,
    tests::{self as acp_tests, resume_request, test_core},
};
use crate::engine::plan_review;
use crate::engine::qoder_session::{acp_terminal_message as terminal_message, finish_acp_turn};
use crate::engine::BuiltCommand;
use std::sync::{atomic::AtomicBool, Arc, Mutex as StdMutex};
use tokio::process::Command;
fn ask_params() -> Value {
    // The live shape: no `header`, and an explicit null `multiSelect`.
    json!({
        "sessionId": "s-1",
        "toolCallId": "call-1",
        "questions": [{
            "question": "Which drink?",
            "options": [
                { "label": "Coffee", "description": "Espresso" },
                { "label": "Tea", "description": "Green tea" },
            ],
            "multiSelect": null,
        }],
        "mode": "default",
    })
}

#[test]
fn normalizes_questions_onto_the_card_contract() {
    let questions = normalize_questions(&ask_params());
    assert_eq!(
        questions,
        vec![json!({
            "question": "Which drink?",
            "header": "Q1",
            "multiSelect": false,
            "options": [
                { "label": "Coffee", "description": "Espresso" },
                { "label": "Tea", "description": "Green tea" },
            ],
        })]
    );
    // A protocol-sent header wins; multi-select and the first/second index
    // are honoured; an options-less question still renders an empty list.
    let questions = normalize_questions(&json!({
        "questions": [
            { "question": "a", "header": " Scope ", "multiSelect": true, "options": [] },
            { "question": "b" },
        ]
    }));
    assert_eq!(questions[0]["header"], json!("Scope"));
    assert_eq!(questions[0]["multiSelect"], json!(true));
    assert_eq!(questions[1]["header"], json!("Q2"));
    assert_eq!(questions[1]["options"], json!([]));
    assert!(normalize_questions(&json!({})).is_empty());
}

#[test]
fn answer_frame_round_trips_the_request_id() {
    let parked = json!({ "rpcId": 7 });
    let answers = json!({ "Which drink?": "Coffee" });
    assert_eq!(
        answer_frame(&parked, Some(&answers)).unwrap(),
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "result": { "outcome": "accepted", "answers": { "Which drink?": "Coffee" } },
        })
    );
    // Multi-select answers ride as an array, and a string id round-trips
    // with its kind intact.
    let parked = json!({ "rpcId": "req-9" });
    let answers = json!({ "Which drinks?": ["Coffee", "Tea"] });
    let frame = answer_frame(&parked, Some(&answers)).unwrap();
    assert_eq!(frame["id"], json!("req-9"));
    assert_eq!(
        frame["result"]["answers"]["Which drinks?"],
        json!(["Coffee", "Tea"])
    );
    // The CLI accepts an accepted outcome with no answers at all.
    let frame = answer_frame(&json!({ "rpcId": 1 }), Some(&json!({}))).unwrap();
    assert_eq!(
        frame["result"],
        json!({ "outcome": "accepted", "answers": {} })
    );
}

#[test]
fn answer_frame_dismisses_and_rejects_malformed_answers() {
    let parked = json!({ "rpcId": 3 });
    assert_eq!(
        answer_frame(&parked, None).unwrap(),
        json!({ "jsonrpc": "2.0", "id": 3, "result": { "outcome": "cancelled" } })
    );
    // A dismissal must never fail the command: the user just wants the
    // card gone, and `cancelled` is the protocol's way to say so.
    assert!(answer_frame(&json!({}), None).is_err());
    assert!(answer_frame(&json!({ "rpcId": 3 }), Some(&json!(["Coffee"]))).is_err());
    assert!(answer_frame(&parked, Some(&json!({ "Which drink?": 2 }))).is_err());
    assert!(answer_frame(&parked, Some(&json!({ "Which drink?": [1] }))).is_err());
}

/// The sink schedules its flush on the runtime, so this one needs a reactor.
#[tokio::test]
async fn parked_question_answers_through_the_registry_context() {
    let (core, registry, emitter) = test_core("grok");
    let mut state = TurnState::new(None);
    assert!(park_question(&core, &mut state, &json!(7), &ask_params()).is_none());
    let parked = registry
        .get("test-run")
        .unwrap()
        .questions
        .lock()
        .unwrap()
        .get("7")
        .cloned()
        .expect("the ask stays parked until the user answers");
    // The card payload the frontend renders, plus the context the answer
    // command reads (`input.get("grokAcp")`).
    assert_eq!(
        parked["questions"],
        json!(normalize_questions(&ask_params()))
    );
    // The sink batches; flush first or the event would still be pending.
    core.sink.flush();
    let emitted = emitter.0.lock().unwrap().join(" ");
    assert!(emitted.contains("\"question\"") && emitted.contains("\"grokAcp\""));
    let acp = parked.get("grokAcp").unwrap();
    let frame = answer_frame(acp, Some(&json!({ "Which drink?": "Tea" }))).unwrap();
    assert_eq!(frame["id"], json!(7));
    assert_eq!(frame["result"]["answers"]["Which drink?"], json!("Tea"));
    // An ask with nothing to render answers itself instead of parking a
    // card the CLI would wait on until the prompt times out.
    assert!(park_question(&core, &mut state, &json!(8), &json!({ "questions": [] })).is_some());
    assert_eq!(
        registry
            .get("test-run")
            .unwrap()
            .questions
            .lock()
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn kimi_form_parks_all_questions_with_reply_context() {
    let (core, registry, emitter) = test_core("kimi");
    let mut state = TurnState::new(None);
    let params = json!({"mode": "form", "toolCallId": "ask-1", "message": "选哪种？", "requestedSchema": {
        "required": ["q0"], "properties": {"q0": {
            "type": "string", "title": "选择", "oneOf": [{"const": "A"}, {"const": "B"}]
        }}
    }});
    assert!(super::super::kimi_acp::park_question(&core, &mut state, &json!(8), &params).is_none());
    let entry = registry.get("test-run").unwrap();
    let parked = entry.questions.lock().unwrap()["8"].clone();
    assert_eq!(parked["questions"][0]["allowOther"], false);
    let frame =
        super::super::kimi_acp::answer_frame(&parked["kimiAcp"], Some(&json!({"选哪种？": "B"})))
            .unwrap();
    assert_eq!(frame["result"]["content"], json!({"q0": "B"}));
    core.sink.flush();
    assert!(emitter.0.lock().unwrap().join(" ").contains("kimiAcp"));
    let decline =
        super::super::kimi_acp::park_question(&core, &mut state, &json!(9), &json!({})).unwrap();
    assert_eq!(decline["result"]["action"], "decline");
    assert_eq!(entry.questions.lock().unwrap().len(), 1);
}

/// A parked plan review must expire when its run settles: the native
/// exit_plan_mode request is gone with the child, so the record flips to
/// `expired` and the frontend is told (P1 收尾义务, PRD §8 防线 3).
#[tokio::test]
async fn settle_parked_expires_plan_reviews_under_every_run_key() {
    let dir = std::env::temp_dir().join(format!(
        "ccgui-grok-acp-settle-{}-{}",
        std::process::id(),
        plan_review::now_ms()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let db = crate::db::Db::open_at(&dir.join("test.db")).unwrap();
    let review = plan_review::PlanReview {
        plan_id: "plan-1".into(),
        engine: "grok".into(),
        session_id: "s-1".into(),
        workspace_path: "/tmp/ws".into(),
        run_id: Some("test-run".into()),
        revision: 0,
        title: "计划".into(),
        content: "# 步骤".into(),
        content_hash: plan_review::content_hash("# 步骤"),
        complete: true,
        review_kind: plan_review::PlanReviewKind::NativeRequest,
        native_plan_id: Some("7".into()),
        exec_permission: "plan".into(),
        status: plan_review::PlanStatus::AwaitingReview,
        execution: plan_review::PlanExecution::NotStarted,
        decision: None,
        decision_intent_at: None,
        applied_at: None,
        created_at: 0,
        updated_at: 0,
        superseded_by: None,
    };
    let revision = plan_review::record_review(&db, &review).unwrap();
    let (mut core, registry, emitter) = test_core("grok");
    core.db = Some(Arc::new(db));
    let mut state = TurnState::new(None);
    // Park the review under the run-id key exactly as the reader's
    // PlanReviewReady dispatch does (revision injected at the top level).
    registry
        .get("test-run")
        .unwrap()
        .plans
        .lock()
        .unwrap()
        .insert(
            "plan-1".to_string(),
            json!({ "revision": revision, "route": "stdin" }),
        );
    crate::engine::reader::settle_pending_cards(&core, &mut state, 4_000_000_099);
    assert!(
        registry
            .get("test-run")
            .unwrap()
            .plans
            .lock()
            .unwrap()
            .is_empty(),
        "the parked context leaves the registry with the run"
    );
    let settled = plan_review::get_review(core.db.as_ref().unwrap(), "plan-1", revision)
        .unwrap()
        .unwrap();
    assert_eq!(settled.status, plan_review::PlanStatus::Expired);
    core.sink.flush();
    let emitted = emitter.0.lock().unwrap().join(" ");
    assert!(emitted.contains("plan_review_settled") && emitted.contains("expired"));
    std::fs::remove_dir_all(&dir).ok();
}

/// The same settle call still drains pending question cards first and is
/// a strict no-op for a run with nothing parked — the kimi path only ever
/// exercises this branch.
#[tokio::test]
async fn settle_parked_keeps_the_question_contract_and_no_ops_when_empty() {
    let (core, registry, emitter) = test_core("kimi");
    let mut state = TurnState::new(None);
    assert!(park_question(&core, &mut state, &json!(7), &ask_params()).is_none());
    crate::engine::reader::settle_pending_cards(&core, &mut state, 4_000_000_099);
    assert!(
        registry
            .get("test-run")
            .unwrap()
            .questions
            .lock()
            .unwrap()
            .is_empty(),
        "the ask is drained by the settle, not left parked"
    );
    core.sink.flush();
    assert!(emitter
        .0
        .lock()
        .unwrap()
        .join(" ")
        .contains("question_settled"));
    // Nothing parked, no db: settling again must not emit or fail.
    crate::engine::reader::settle_pending_cards(&core, &mut state, 4_000_000_099);
}

#[tokio::test]
async fn failed_tool_completion_keeps_the_failure_flag_on_raw_output() {
    acp_tests::check_failed_tool_completion("grok").await;
}

#[tokio::test]
async fn failed_resume_keeps_a_different_runs_questions() {
    acp_tests::check_failed_resume("grok").await;
}
/// Launch this test binary as a blocked ACP peer. Its only action is to
/// drain stdin. No user CLI, startup files, or workspace scripts are used.
#[tokio::test]
async fn abort_after_first_poll_discards_acp_private_staging() {
    const CHILD: &str = "CCGUI_TEST_BLOCKED_ACP_PEER";
    if std::env::var_os(CHILD).is_some() {
        std::io::copy(&mut std::io::stdin(), &mut std::io::sink()).unwrap();
        return;
    }
    let mut leftovers = Vec::new();
    for engine in ["grok", "kimi", "minimax", "omp"] {
        let root = std::env::temp_dir().join(format!("ccgui-acp-drop-{}", uuid::Uuid::new_v4()));
        let stage = root.join("private");
        std::fs::create_dir_all(&stage).unwrap();
        std::fs::write(stage.join("config.toml"), b"fixture=true").unwrap();

        let (core, registry, _) = test_core(engine);
        let entry = registry.get(&core.run_id).unwrap();
        let mut req = resume_request();
        if engine == "omp" {
            req.session_id = None;
            req.permission = Some("plan".into());
        }
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .arg("--exact")
            .arg("engine::grok_acp::tests::abort_after_first_poll_discards_acp_private_staging")
            .env(CHILD, "1");
        let built = BuiltCommand {
            command,
            keep_stdin_open: true,
            stdin_payload: None,
            cleanup_files: vec![stage.clone()],
            mcp_restore: None,
            preassigned_session_id: req.session_id.clone(),
        };
        let mut turn = Box::pin(run_acp_turn(core, req, built, entry.killed, entry.pid));
        assert!(futures_util::poll!(&mut turn).is_pending());
        assert!(registry.get("test-run").unwrap().stdin.is_some());
        assert!(stage.is_dir());
        drop(turn);
        assert!(registry.get("test-run").is_none());
        if stage.exists() {
            leftovers.push(engine);
        }
        std::fs::remove_dir_all(root).unwrap();
    }
    assert!(
        leftovers.is_empty(),
        "private staging survived abort: {leftovers:?}"
    );
}

#[test]
fn terminal_message_prioritizes_rpc_then_stderr_then_raw() {
    let err = Arc::new(StdMutex::new("  fatal  \n".into()));
    assert_eq!(
        terminal_message("rpc:1:  bad: value ".into(), &err),
        "bad: value"
    );
    for raw in ["rpc:1: ", "rpc:incomplete", "plain"] {
        assert_eq!(terminal_message(raw.into(), &err), "fatal");
    }
    err.lock().unwrap().clear();
    assert_eq!(terminal_message("rpc:1: ".into(), &err), "rpc:1: ");
}

#[tokio::test]
async fn acp_terminal_keeps_usage_only_on_success_and_emits_once() {
    for (cancelled, failed, kind) in [
        (false, false, "done"),
        (false, true, "error"),
        (true, true, "done"),
        (true, false, "done"),
    ] {
        let (core, _, emitter) = test_core("grok");
        let mut state = TurnState::new(None);
        let usage = json!({"input_tokens": 456});
        let killed = AtomicBool::new(cancelled);
        let result = if failed { Err("broken".into()) } else { Ok(()) };
        finish_acp_turn(&core, &mut state, &killed, result, Some(usage.clone()));
        finish_acp_turn(&core, &mut state, &killed, Ok(()), None);
        core.sink.flush();
        let raw = emitter.0.lock().unwrap();
        let events: Vec<Value> = raw
            .iter()
            .flat_map(|s| serde_json::from_str::<Vec<Value>>(s).unwrap())
            .collect();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["kind"], kind);
        if kind == "done" {
            assert_eq!(
                events[0]["data"]["usage"],
                if cancelled { Value::Null } else { usage }
            );
        }
    }
}
