//! PlanReviewReady 的 dispatch 契约:落盘赋 revision、停车上下文顶层
//! 平铺 {revision, route, frames, ...}(respond_plan_review 按此读取)、
//! 事件载荷不含原生上下文;审批事实源写失败则转 Error 落定、不停车。
use super::*;
use crate::engine::ChildEntry;
use std::collections::HashMap;

#[derive(Default)]
struct Collector(Mutex<Vec<Value>>);
impl event_sink::Emit for Collector {
    fn emit_json(&self, _: &str, raw: &str) {
        self.0
            .lock()
            .unwrap()
            .extend(serde_json::from_str::<Vec<Value>>(raw).unwrap());
    }
}

fn ready_core(tag: &str, drop_table: bool) -> (TurnCore, Arc<Collector>, Arc<crate::db::Db>) {
    let dir = std::env::temp_dir().join(format!(
        "ccgui-plan-dispatch-{tag}-{}-{}",
        std::process::id(),
        plan_review::now_ms()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let db = Arc::new(crate::db::Db::open_at(&dir.join("app.db")).unwrap());
    if drop_table {
        db.0.lock().execute("DROP TABLE plan_reviews", []).unwrap();
    }
    let collector = Arc::new(Collector::default());
    let core = TurnCore {
        sink: event_sink::EventSink::new(collector.clone()),
        registry: Arc::new(ProcessRegistry::default()),
        engine_id: "dsh".into(),
        run_id: "run-plan".into(),
        db: Some(Arc::clone(&db)),
        followup: None,
    };
    core.registry.insert(
        "run-plan".into(),
        ChildEntry {
            child: None,
            pid: 4242,
            run_id: "run-plan".into(),
            killed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            reader_abort: Arc::new(std::sync::OnceLock::new()),
            stdin: None,
            questions: Arc::new(Mutex::new(HashMap::new())),
            plans: Arc::new(Mutex::new(HashMap::new())),
        },
    );
    (core, collector, db)
}

fn review(plan_id: &str) -> plan_review::PlanReview {
    plan_review::PlanReview {
        plan_id: plan_id.into(),
        engine: "dsh".into(),
        session_id: "sess-plan".into(),
        workspace_path: "/tmp/ccgui-plan-dispatch-ws".into(),
        run_id: Some("run-plan".into()),
        revision: 0,
        title: "Dispatch plan".into(),
        content: "# Plan\n\nbody".into(),
        content_hash: plan_review::content_hash("# Plan\n\nbody"),
        complete: true,
        review_kind: plan_review::PlanReviewKind::NativeRequest,
        native_plan_id: Some("native-1".into()),
        exec_permission: "auto".into(),
        status: plan_review::PlanStatus::AwaitingReview,
        execution: plan_review::PlanExecution::NotStarted,
        decision: None,
        decision_intent_at: None,
        applied_at: None,
        created_at: 0,
        updated_at: 0,
        superseded_by: None,
    }
}

#[tokio::test]
async fn plan_review_ready_persists_parks_flat_and_emits_without_context() {
    let (core, collector, db) = ready_core("ok", false);
    let mut state = TurnState::new(Some("sess-plan".into()));
    core.dispatch_event(
        &mut state,
        EngineEvent::PlanReviewReady {
            record: Box::new(review("plan-x")),
            context: serde_json::json!({
                "route": "stdin",
                "frames": {"approve": {"ok": true}},
            }),
        },
    );
    core.sink.flush();

    // 落盘:revision 由后端赋值。
    let stored = plan_review::get_review(&db, "plan-x", 1)
        .unwrap()
        .expect("record persisted");
    assert_eq!(stored.revision, 1);
    assert_eq!(stored.status, plan_review::PlanStatus::AwaitingReview);

    // 停车:context 顶层平铺 + 后端注入的 revision,供 respond 直接读。
    let entry = core.registry.get("run-plan").unwrap();
    let parked = entry.plans.lock().unwrap().get("plan-x").cloned().unwrap();
    assert_eq!(parked["revision"], 1);
    assert_eq!(parked["route"], "stdin");
    assert!(parked["frames"]["approve"]["ok"].as_bool().unwrap());

    // 事件:camelCase record,永不含原生回复上下文。
    let events = collector.0.lock().unwrap();
    let payload = events
        .iter()
        .find(|event| event["kind"].as_str() == Some("plan_review"))
        .expect("plan_review event emitted");
    assert_eq!(payload["data"]["planId"], "plan-x");
    assert_eq!(payload["data"]["revision"], 1);
    assert_eq!(payload["sessionId"], "sess-plan");
    assert!(payload["data"].get("context").is_none(), "{payload}");
    assert!(payload["data"].get("frames").is_none(), "{payload}");
}

#[tokio::test]
async fn a_persistence_failure_settles_as_error_without_parking() {
    let (core, collector, _db) = ready_core("fail", true);
    let mut state = TurnState::new(Some("sess-plan".into()));
    core.dispatch_event(
        &mut state,
        EngineEvent::PlanReviewReady {
            record: Box::new(review("plan-y")),
            context: serde_json::json!({"route": "stdin"}),
        },
    );
    core.sink.flush();

    // 审批事实源写不进去:不停车、不推 plan_review,按 Error 落定——
    // 绝不假装这个计划可以审批。
    let entry = core.registry.get("run-plan").unwrap();
    assert!(entry.plans.lock().unwrap().is_empty());
    let events = collector.0.lock().unwrap();
    assert!(
        events
            .iter()
            .all(|event| event["kind"].as_str() != Some("plan_review")),
        "{events:?}"
    );
    let error = events
        .iter()
        .find(|event| event["kind"].as_str() == Some("error"))
        .expect("persistence failure surfaces as error");
    assert!(
        error["data"]
            .as_str()
            .unwrap()
            .contains("could not be persisted"),
        "{error}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn stage_claude_frame_closes_stdin_on_write_timeout() {
    let mut child = tokio::process::Command::new("sh")
        .args(["-c", "exec sleep 30"])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let stdin = Arc::new(tokio::sync::Mutex::new(child.stdin.take()));
    let guard = Arc::clone(&stdin).lock_owned().await;
    let (reply, _rx) = tokio::sync::oneshot::channel();
    let request = crate::engine::registry::FollowupRequest {
        run_id: "r-timeout".into(),
        payload: Some("x".repeat(512 * 1024)),
        stdin: Some(guard),
        committed: Default::default(),
        reply,
    };
    let returned = stage_claude_frame(request).await;
    assert!(returned.stdin.is_none());
    assert!(
        stdin.lock().await.is_none(),
        "timed-out partial frame must close stdin so later control replies cannot splice"
    );
    let _ = child.kill().await;
}

#[tokio::test]
async fn drained_card_notifications_do_not_clear_a_same_id_successor() {
    let (core, collector, db) = ready_core("reused", false);
    let mut state = TurnState::new(Some("sess-plan".into()));
    core.dispatch_event(
        &mut state,
        EngineEvent::PlanReviewReady {
            record: Box::new(review("plan-reused")),
            context: serde_json::json!({"route":"stdin"}),
        },
    );
    let first = core
        .registry
        .entry_for_run(&core.run_id, 4242, Some("sess-plan"))
        .unwrap();
    first
        .questions
        .lock()
        .unwrap()
        .insert("same".into(), Value::Null);

    // Deterministic interleaving: replacement after lookup, before the old
    // task dispatches notifications for its own cards.
    let successor = ChildEntry {
        pid: 4243,
        questions: Default::default(),
        plans: Default::default(),
        ..first.clone()
    };
    successor
        .questions
        .lock()
        .unwrap()
        .insert("same".into(), Value::Null);
    successor
        .plans
        .lock()
        .unwrap()
        .insert("plan-reused".into(), serde_json::json!({"revision":2}));
    core.registry.insert(core.run_id.clone(), successor.clone());
    let settled = settle_entry_cards(&core, &mut state, &first);
    core.sink.flush();

    assert!(settled.contains("same"));
    assert!(first.questions.lock().unwrap().is_empty());
    assert!(first.plans.lock().unwrap().is_empty());
    assert!(successor.questions.lock().unwrap().contains_key("same"));
    assert_eq!(
        successor.plans.lock().unwrap()["plan-reused"]["revision"],
        2
    );
    let stored = plan_review::get_review(&db, "plan-reused", 1)
        .unwrap()
        .unwrap();
    assert_eq!(stored.status, plan_review::PlanStatus::Expired);
    let events = collector.0.lock().unwrap();
    let kinds = events
        .iter()
        .map(|event| event["kind"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        ["plan_review", "question_settled", "plan_review_settled"]
    );
    assert_eq!(events[2]["data"]["revision"], 1);
}

#[tokio::test]
async fn cancelled_dsh_resume_preserves_the_current_runs_question_and_plan() {
    let (core, collector, db) = ready_core("cancel-dsh", false);
    let mut state = TurnState::new(Some("sess-plan".into()));
    core.registry.rekey(&core.run_id, "sess-plan".into());
    core.dispatch_event(
        &mut state,
        EngineEvent::PlanReviewReady {
            record: Box::new(review("plan-live")),
            context: serde_json::json!({"route":"http"}),
        },
    );
    let live = core.registry.get("sess-plan").unwrap();
    live.questions
        .lock()
        .unwrap()
        .insert("q".into(), Value::Null);
    let next = ChildEntry {
        pid: 4243,
        run_id: "cancelled".into(),
        killed: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        questions: Default::default(),
        plans: Default::default(),
        ..live.clone()
    };
    let registry = Arc::clone(&core.registry);
    registry.insert(next.run_id.clone(), next.clone());
    let req = crate::engine::SendRequest {
        session_id: Some("sess-plan".into()),
        workspace: std::env::temp_dir(),
        prompt: "fixture".into(),
        images: vec![],
        model: None,
        prompt_contributions: vec![],
        native_compact: false,
        effort: None,
        service_tier: None,
        permission: None,
        additional_dirs: vec![],
        provider_id: None,
        computer_use: None,
        memory_bot: None,
        allowed_tools: None,
        no_tools: false,
        workspace_extensions: false,
    };
    // A cancelled resume exits before reading settings or contacting a host.
    crate::engine::dsh_session::run_host_turn(
        TurnCore {
            run_id: next.run_id,
            ..core
        },
        req,
        Arc::new(crate::dsh_host::DshHostState::default()),
        next.killed,
        next.pid,
    )
    .await;
    let stored = plan_review::get_review(&db, "plan-live", 1)
        .unwrap()
        .unwrap();
    assert_eq!(stored.status, plan_review::PlanStatus::AwaitingReview);
    assert!(live.questions.lock().unwrap().contains_key("q"));
    assert!(live.plans.lock().unwrap().contains_key("plan-live"));
    assert_eq!(registry.active_run_count(), 1);
    let events = collector.0.lock().unwrap();
    assert_eq!(
        events
            .iter()
            .map(|event| event["kind"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["plan_review", "done"]
    );
}
