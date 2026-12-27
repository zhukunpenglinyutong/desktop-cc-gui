use super::*;
use crate::engine::plan_review;
use crate::engine::registry::ChildEntry;
use crate::engine::ProcessRegistry;
use crate::event_sink::{Emit, EventSink};
use std::sync::Mutex as StdMutex;

/// Keeps the raw event JSON: parking is only observable through what the
/// frontend receives and what the registry holds for the answer.
struct CollectingEmitter(StdMutex<Vec<String>>);

impl Emit for CollectingEmitter {
    fn emit_json(&self, _name: &str, raw_json: &str) {
        self.0.lock().unwrap().push(raw_json.to_string());
    }
}

fn test_core() -> (TurnCore, Arc<ProcessRegistry>, Arc<CollectingEmitter>) {
    let emitter = Arc::new(CollectingEmitter(StdMutex::new(Vec::new())));
    let registry = Arc::new(ProcessRegistry::default());
    // A virtual run: the entry exists before the driver task (which then
    // hands over its child's stdin) and carries the shared question map.
    registry.insert(
        "test-run".to_string(),
        ChildEntry {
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
        sink: EventSink::new(emitter.clone()),
        registry: Arc::clone(&registry),
        engine_id: "grok".to_string(),
        run_id: "test-run".to_string(),
        db: None,
        followup: None,
    };
    (core, registry, emitter)
}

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
    let (core, registry, emitter) = test_core();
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
    let (mut core, registry, emitter) = test_core();
    core.engine_id = "kimi".into();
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
    let (mut core, registry, emitter) = test_core();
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
    let (mut core, registry, emitter) = test_core();
    core.engine_id = "kimi".into();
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

#[test]
fn session_id_comes_from_the_handshake_shape_grok_returns() {
    // `session/new` (live): top level. `session/load` (live): only
    // `_meta.sessionId`, and that one is what later resumes must send.
    assert_eq!(
        extract_session_id(&json!({ "sessionId": "s-new", "models": {} })),
        Some("s-new".to_string())
    );
    assert_eq!(
        extract_session_id(&json!({ "_meta": { "sessionId": "s-loaded" } })),
        Some("s-loaded".to_string())
    );
    assert_eq!(extract_session_id(&json!({ "session_id": " " })), None);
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

#[tokio::test]
async fn failed_tool_completion_keeps_the_failure_flag_on_raw_output() {
    let (core, _registry, emitter) = test_core();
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

#[tokio::test]
async fn failed_resume_keeps_a_different_runs_questions() {
    let (core, registry, emitter) = test_core();
    let own = registry.get(&core.run_id).unwrap();
    let mut other = test_core().1.get("test-run").unwrap();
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
fn resume_request() -> SendRequest {
    SendRequest {
        session_id: Some("resumed".into()),
        workspace: std::env::temp_dir(),
        prompt: "测试提问".to_string(),
        prompt_contributions: Vec::new(),
        native_compact: false,
        images: Vec::new(),
        model: None,
        effort: None,
        service_tier: None,
        permission: None,
        additional_dirs: Vec::new(),
        provider_id: None,
        computer_use: None,
        memory_bot: None,
        allowed_tools: None,
        no_tools: false,
        workspace_extensions: false,
    }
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
    for engine in ["grok", "minimax", "omp"] {
        let root = std::env::temp_dir().join(format!("ccgui-acp-drop-{}", uuid::Uuid::new_v4()));
        let stage = root.join("private");
        std::fs::create_dir_all(&stage).unwrap();
        std::fs::write(stage.join("config.toml"), b"fixture=true").unwrap();

        let (mut core, registry, _) = test_core();
        core.engine_id = engine.to_string();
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
        let mut turn = Box::pin(async move {
            if engine == "grok" {
                run_acp_turn(core, req, built, entry.killed, entry.pid).await;
            } else if engine == "omp" {
                crate::engine::pi_family::omp_acp::run_acp_turn(
                    core,
                    req,
                    built,
                    entry.killed,
                    entry.pid,
                )
                .await;
            } else {
                crate::engine::minimax_acp::run_acp_turn(core, req, built, entry.killed, entry.pid)
                    .await;
            }
        });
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
