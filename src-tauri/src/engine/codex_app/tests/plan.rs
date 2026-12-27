use super::super::decision::reserve_plan_decision;
use super::super::plan::{
    check_plan_item, collaboration_mode, decision_collaboration, decision_spec, plan_collaboration,
    plan_title, DEFAULT_PLAN_TITLE, EXECUTE_PLAN_PROMPT, PLAN_STALE_PREFIX,
};
use super::*;
use crate::engine::plan_review::{PlanDecision, PlanReview, PlanReviewKind};
use base64::Engine as _;
// ==================== plan approval (next_turn) ====================
fn plan_view() -> TurnView {
    TurnView {
        plan_mode: true,
        workspace: "/tmp/ws".to_string(),
        ..TurnView::default()
    }
}

fn next_turn_review() -> PlanReview {
    PlanReview {
        plan_id: "thread-1/plan".into(),
        engine: "codex".into(),
        session_id: "thread-1".into(),
        workspace_path: "/tmp/ws".into(),
        run_id: Some("run-1".into()),
        revision: 1,
        title: "Plan".into(),
        content: "# Plan\n- a".into(),
        content_hash: plan_review::content_hash("# Plan\n- a"),
        complete: true,
        review_kind: PlanReviewKind::NextTurn,
        native_plan_id: Some("item-9".into()),
        exec_permission: "auto".into(),
        status: plan_review::PlanStatus::Submitting,
        execution: plan_review::PlanExecution::NotStarted,
        decision: None,
        decision_intent_at: None,
        applied_at: None,
        created_at: 0,
        updated_at: 0,
        superseded_by: None,
    }
}

#[test]
fn collaboration_mode_carries_only_the_fields_that_have_values() {
    assert_eq!(
        collaboration_mode("plan", "gpt-5", Some("high")),
        json!({"mode": "plan", "settings": {"model": "gpt-5", "reasoning_effort": "high"}})
    );
    // 没有 effort:settings 只带 schema 必填的 model。
    assert_eq!(
        collaboration_mode("default", "gpt-5", None),
        json!({"mode": "default", "settings": {"model": "gpt-5"}})
    );
    // 空白 effort 等同于没有。
    assert_eq!(
        collaboration_mode("plan", "gpt-5", Some("  ")),
        json!({"mode": "plan", "settings": {"model": "gpt-5"}})
    );
}

#[test]
fn plan_collaboration_prefers_the_request_and_fails_closed_without_a_model() {
    // 显式模型优先于线程报告值;effort 仅在有值时携带。
    assert_eq!(
        plan_collaboration(Some("gpt-5"), Some("thread-model"), Some("low")).unwrap(),
        json!({"mode": "plan", "settings": {"model": "gpt-5", "reasoning_effort": "low"}})
    );
    // 请求没选模型:沿用线程当前模型。
    assert_eq!(
        plan_collaboration(None, Some("thread-model"), None).unwrap(),
        json!({"mode": "plan", "settings": {"model": "thread-model"}})
    );
    // 两者都没有:settings.model 是必填,缺了就是 schema 级非法参数。
    let error = plan_collaboration(None, None, None).unwrap_err();
    assert!(error.contains("model"), "{error}");
    let error = plan_collaboration(Some("  "), Some(" "), None).unwrap_err();
    assert!(error.contains("model"), "{error}");
}

#[test]
fn decision_collaboration_restates_mode_and_inherits_thread_settings() {
    assert_eq!(
        decision_collaboration("default", Some("thread-model"), Some("high")).unwrap(),
        json!({"mode": "default", "settings": {"model": "thread-model", "reasoning_effort": "high"}})
    );
    assert_eq!(
        decision_collaboration("plan", Some("thread-model"), None).unwrap(),
        json!({"mode": "plan", "settings": {"model": "thread-model"}})
    );
    // 线程模型未知就不能重建 settings——恢复后必须显式断言模式。
    assert!(decision_collaboration("default", None, None).is_err());
}

#[tokio::test]
async fn plan_deltas_stream_as_drafts_only_in_a_plan_run() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(Some("thread-1".into()));
    let mut view = plan_view();
    for delta in ["# Dra", "ft"] {
        route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "method": "item/plan/delta",
                "params": {"threadId": "thread-1", "turnId": "turn-1", "itemId": "item-9", "delta": delta},
            }),
        );
    }
    let events = flushed(&core, &emitter);
    assert_eq!(
        events,
        vec![
            (
                "plan_draft".to_string(),
                json!({"planId": "thread-1/plan", "text": "# Dra", "replace": false})
            ),
            (
                "plan_draft".to_string(),
                json!({"planId": "thread-1/plan", "text": "ft", "replace": false})
            ),
        ]
    );
    // 非计划轮:同样的 delta 一律忽略,永不进入审批主干。
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(Some("thread-1".into()));
    let mut view = TurnView::default();
    route(
        &core,
        &mut state,
        &mut view,
        &json!({
            "method": "item/plan/delta",
            "params": {"threadId": "thread-1", "turnId": "turn-1", "itemId": "item-9", "delta": "# Dra"},
        }),
    );
    assert!(flushed(&core, &emitter).is_empty());
}

#[tokio::test]
async fn the_completed_plan_item_is_the_authoritative_review_content() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(Some("thread-1".into()));
    let mut view = plan_view();
    route(
        &core,
        &mut state,
        &mut view,
        &json!({
            "method": "item/plan/delta",
            "params": {"threadId": "thread-1", "turnId": "turn-1", "itemId": "item-9", "delta": "# Draft that does not match"},
        }),
    );
    route(
        &core,
        &mut state,
        &mut view,
        &json!({
            "method": "item/completed",
            "params": {
                "threadId": "thread-1",
                "turnId": "turn-1",
                "completedAtMs": 1,
                "item": {"id": "item-9", "type": "plan", "text": "# Final plan\n- step one"},
            },
        }),
    );
    let events = flushed(&core, &emitter);
    let kinds: Vec<&str> = events.iter().map(|(kind, _)| kind.as_str()).collect();
    assert_eq!(kinds, ["plan_draft", "plan_review"]);
    let review = &events[1].1;
    // 最终 item 权威替换:正文不是 delta 拼接,而是 completed item 的全文。
    assert_eq!(review["content"], json!("# Final plan\n- step one"));
    assert_eq!(
        review["contentHash"],
        json!(plan_review::content_hash("# Final plan\n- step one"))
    );
    assert_eq!(review["complete"], json!(true));
    assert_eq!(review["reviewKind"], json!("next_turn"));
    assert_eq!(review["planId"], json!("thread-1/plan"));
    assert_eq!(review["sessionId"], json!("thread-1"));
    assert_eq!(review["nativePlanId"], json!("item-9"));
    assert_eq!(review["title"], json!("Final plan"));
    assert_eq!(review["status"], json!("awaiting_review"));
    assert_eq!(review["execPermission"], json!("auto"));
    assert_eq!(review["workspacePath"], json!("/tmp/ws"));
    assert_eq!(review["engine"], json!("codex"));
    assert_eq!(review["runId"], json!("test-run"));
}

#[tokio::test]
async fn a_plan_item_outside_a_plan_run_never_becomes_a_review() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(Some("thread-1".into()));
    let mut view = TurnView::default();
    view.workspace = "/tmp/ws".into();
    route(
        &core,
        &mut state,
        &mut view,
        &json!({
            "method": "item/completed",
            "params": {
                "threadId": "thread-1",
                "turnId": "turn-1",
                "completedAtMs": 1,
                "item": {"id": "item-9", "type": "plan", "text": "# Plan"},
            },
        }),
    );
    assert!(flushed(&core, &emitter).is_empty());
}

#[tokio::test]
async fn non_plan_items_and_the_task_checklist_never_trigger_a_review() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(Some("thread-1".into()));
    let mut view = plan_view();
    // turn/plan/updated:update_plan 工具的任务清单(步骤状态),不是方案正文。
    route(
        &core,
        &mut state,
        &mut view,
        &json!({
            "method": "turn/plan/updated",
            "params": {
                "threadId": "thread-1",
                "turnId": "turn-1",
                "plan": [{"step": "do a", "status": "inProgress"}],
            },
        }),
    );
    // 普通 agentMessage 完成项:走消息投影,与审批无关。
    route(
        &core,
        &mut state,
        &mut view,
        &json!({
            "method": "item/completed",
            "params": {
                "threadId": "thread-1",
                "turnId": "turn-1",
                "completedAtMs": 1,
                "item": {"id": "m1", "type": "agentMessage", "text": "working on it"},
            },
        }),
    );
    let events = flushed(&core, &emitter);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].0, "message");
    assert_eq!(events[0].1["text"], json!("working on it"));
}

#[tokio::test]
async fn an_empty_or_idless_plan_item_is_not_a_review() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(Some("thread-1".into()));
    let mut view = plan_view();
    for item in [
        json!({"id": "item-9", "type": "plan", "text": "   "}),
        json!({"type": "plan", "text": "# Plan"}),
    ] {
        route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "method": "item/completed",
                "params": {"threadId": "thread-1", "turnId": "turn-1", "completedAtMs": 1, "item": item},
            }),
        );
    }
    assert!(flushed(&core, &emitter).is_empty());
}

#[test]
fn check_plan_item_accepts_only_the_unchanged_final_item() {
    let page = json!({"data": [
            {"id": "turn-1", "itemsView": "full", "status": "completed", "items": [
                {"id": "m1", "type": "agentMessage", "text": "done"},
                {"id": "item-9", "type": "plan", "text": "# Plan\n- a"},
            ]},
        ], "nextCursor": null});
    let hash = plan_review::content_hash("# Plan\n- a");
    assert!(check_plan_item(&page, "item-9", &hash).is_ok());
    // 正文变了:staleness,版本必须 expire。
    let error = check_plan_item(&page, "item-9", "0123456789abcdef").unwrap_err();
    assert!(error.starts_with(PLAN_STALE_PREFIX), "{error}");
    // item 没了:同上。
    let error = check_plan_item(&page, "item-404", &hash).unwrap_err();
    assert!(error.starts_with(PLAN_STALE_PREFIX), "{error}");
    // 空页找不到 item 也是 staleness。
    let error = check_plan_item(&json!({"data": []}), "item-9", &hash).unwrap_err();
    assert!(error.starts_with(PLAN_STALE_PREFIX), "{error}");
    // 畸形响应不是 staleness:普通错误,提交回退、版本保留。
    let error = check_plan_item(&json!({}), "item-9", &hash).unwrap_err();
    assert!(!error.starts_with(PLAN_STALE_PREFIX), "{error}");
}

#[test]
fn plan_title_takes_the_first_atx_heading() {
    assert_eq!(plan_title("# 实施方案\n- a"), "实施方案");
    assert_eq!(plan_title("intro\n## Steps\n- a"), "Steps");
    // `#` 后不跟空白不是标题。
    assert_eq!(plan_title("#tag\nbody"), DEFAULT_PLAN_TITLE);
    assert_eq!(plan_title("no heading here"), DEFAULT_PLAN_TITLE);
    assert_eq!(plan_title(""), DEFAULT_PLAN_TITLE);
}

#[test]
fn decision_spec_builds_the_turn_from_the_record() {
    let review = next_turn_review();
    let spec = decision_spec(&review, PlanDecision::Approve, None).unwrap();
    assert_eq!(spec.mode, "default");
    assert_eq!(spec.prompt, EXECUTE_PLAN_PROMPT);
    assert_eq!(spec.permission, "auto");
    assert_eq!(spec.native_plan_id, "item-9");

    let spec = decision_spec(&review, PlanDecision::RequestChanges, Some("  收紧范围 ")).unwrap();
    assert_eq!(spec.mode, "plan");
    assert_eq!(spec.prompt, "收紧范围");
    assert_eq!(spec.permission, "plan");
}

#[test]
fn decision_spec_rejects_before_touching_the_transport() {
    let review = next_turn_review();
    // 修改必须带非空反馈(CAS 已保证,这里是传输层之前的最后一道)。
    assert!(decision_spec(&review, PlanDecision::RequestChanges, None).is_err());
    assert!(decision_spec(&review, PlanDecision::RequestChanges, Some("  ")).is_err());
    // Defer 是本地落定,从不创建 turn。
    assert!(decision_spec(&review, PlanDecision::Defer, None).is_err());
    // 非 next_turn 记录不该走到这里。
    let mut wrong_kind = next_turn_review();
    wrong_kind.review_kind = PlanReviewKind::NativeRequest;
    assert!(decision_spec(&wrong_kind, PlanDecision::Approve, None).is_err());
    // 缺原生 item id / 执行权限快照:没法核对、没法沿用,拒绝。
    let mut no_item = next_turn_review();
    no_item.native_plan_id = None;
    assert!(decision_spec(&no_item, PlanDecision::Approve, None).is_err());
    let mut no_permission = next_turn_review();
    no_permission.exec_permission = "  ".into();
    assert!(decision_spec(&no_permission, PlanDecision::Approve, None).is_err());
    // 批准携带的固定执行指令不含任何用户文本。
    let spec = decision_spec(&review, PlanDecision::Approve, Some("ignored")).unwrap();
    assert_eq!(spec.prompt, EXECUTE_PLAN_PROMPT);
}

fn image_rollout(thread: &str) -> String {
    use image::{Rgb, RgbImage};
    use std::io::Cursor;
    let mut text = serde_json::json!({
        "type":"session_meta", "payload":{"id":thread}
    })
    .to_string()
        + "\n";
    for seed in 0..4u32 {
        let image = RgbImage::from_fn(640, 480, |x, y| {
            Rgb([
                ((x * 17 + y * 31 + seed * 13) % 256) as u8,
                ((x * 29 + y * 7 + seed * 47) % 256) as u8,
                ((x * 3 + y * 19 + seed * 61) % 256) as u8,
            ])
        });
        let mut png = Vec::new();
        let mut cursor = Cursor::new(&mut png);
        image
            .write_to(&mut cursor, image::ImageFormat::Png)
            .unwrap();
        let url = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(png)
        );
        text.push_str(
            &serde_json::json!({
                "type": "response_item",
                "payload": {
                    "type": "function_call_output",
                    "output": [{ "type": "input_image", "image_url": url }]
                }
            })
            .to_string(),
        );
        text.push('\n');
    }

    text
}

#[tokio::test]
async fn rejected_plan_decisions_leave_the_rollout_and_backups_untouched() {
    let home = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("ccgui-plan-budget-reject-{}", uuid::Uuid::new_v4()));
    let day = home.join("sessions/2026/11/24");
    std::fs::create_dir_all(&day).unwrap();
    let thread = "01a20d5d-210d-7ed1-a3b7-94e3fd25bb2b";
    let rollout = day.join(format!("rollout-2026-11-24T13-21-15-{thread}.jsonl"));

    let text = image_rollout(thread);
    std::fs::write(&rollout, &text).unwrap();

    let mut command = Command::new("codex");
    command.env("CODEX_HOME", &home);
    // Keep the base64 payload aligned independently of its URL prefix.
    let huge = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(vec![0u8; 5_175_000])
    );
    let req = SendRequest {
        session_id: Some(thread.to_string()),
        workspace: home.clone(),
        prompt: "approve plan".into(),
        prompt_contributions: Vec::new(),
        native_compact: false,
        images: vec![huge.clone(), huge],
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
    };
    let entry = |run_id: &str, pid: u32| ChildEntry {
        child: None,
        pid,
        run_id: run_id.to_string(),
        killed: Arc::new(AtomicBool::new(false)),
        reader_abort: Arc::new(std::sync::OnceLock::new()),
        stdin: None,
        questions: Arc::new(Mutex::new(HashMap::new())),
        plans: Arc::new(Mutex::new(HashMap::new())),
    };

    let processes = Arc::new(ProcessRegistry::default());
    let sidecars = || {
        std::fs::read_dir(rollout.parent().unwrap())
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .contains(".ccgui-originals-")
            })
            .count()
    };
    let edit = processes.begin_session_edit(thread).unwrap();
    assert!(
        reserve_plan_decision(&processes, thread, entry("edit-reject", 90), &command, &req)
            .await
            .is_err()
    );
    drop(edit);
    assert_eq!(std::fs::read_to_string(&rollout).unwrap(), text);
    assert_eq!(sidecars(), 0);

    let processes = Arc::new(ProcessRegistry::default());
    for n in 0..crate::engine::MAX_CONCURRENT_RUNS {
        processes.insert(
            format!("busy-{n}"),
            entry(&format!("busy-{n}"), 100 + n as u32),
        );
    }
    assert!(reserve_plan_decision(
        &processes,
        thread,
        entry("busy-reject", 999),
        &command,
        &req
    )
    .await
    .is_err());
    assert_eq!(std::fs::read_to_string(&rollout).unwrap(), text);
    assert_eq!(sidecars(), 0);
    // The same fixture must actually exercise the writer on acceptance.
    let processes = Arc::new(ProcessRegistry::default());
    reserve_plan_decision(&processes, thread, entry("accepted", 1000), &command, &req)
        .await
        .unwrap();
    assert!(std::fs::read_to_string(&rollout).unwrap() != text);
    assert_eq!(sidecars(), 1);
    std::fs::remove_dir_all(home).ok();
}
