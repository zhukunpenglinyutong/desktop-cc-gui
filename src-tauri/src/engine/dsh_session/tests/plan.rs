use super::*;

use super::super::{
    plan::{plan_command_listed, plan_execute_outcome, plan_off_outcome},
    transport::plan_engaged,
};
#[test]
fn plan_off_accepts_only_a_success_result() {
    let success =
        json!({ "commandId": "c1", "result": { "kind": "success", "text": "Plan mode off." } });
    assert_eq!(plan_off_outcome(&success), Ok(()));
    let failed = json!({ "commandId": "c2", "result": { "kind": "error", "text": "boom" } });
    assert_eq!(plan_off_outcome(&failed), Err("boom".to_string()));
    assert_eq!(
        plan_off_outcome(&Value::Null),
        Err("host 未确认 /plan off".to_string())
    );
}

#[test]
fn plan_counts_as_engaged_when_active_or_pending() {
    let frame = |plan: Value| json!({ "value": { "type": "snapshot", "projections": { "values": { "plan": plan } } } });
    assert!(plan_engaged(&frame(
        json!({ "active": true, "pending": false })
    )));
    assert!(plan_engaged(&frame(
        json!({ "active": false, "pending": true })
    )));
    assert!(!plan_engaged(&frame(
        json!({ "active": false, "pending": false })
    )));
    let absent = json!({ "value": { "type": "snapshot", "projections": { "values": {} } } });
    assert!(!plan_engaged(&absent));
}

/// plan-review intent（P0 取证结构）→ 类型化 PlanReview 记录 + 停车的
/// 原生回复帧：批准帧 selected=[intent.approve] 且无 custom 键，反馈帧
/// selected:[] + custom 占位符；批准标签来自 intent.approve（这里故意
/// 用非英文标签），标题取正文首个 markdown 标题。
#[tokio::test]
async fn plan_review_intent_builds_record_and_parks_native_frames() {
    let (core, registry, emitter) = test_core();
    let mut state = TurnState::new(Some("session-1".to_string()));
    let mut view = TurnView {
        events_client_id: Some("client-1".to_string()),
        workspace: "/tmp/ws".to_string(),
        ..TurnView::default()
    };
    let content = "# 上线计划\n\n1. 迁移数据库\n2. 灰度发布";
    let frame = json!({
        "type": "waterfall",
        "event": "user-questions/request",
        "eventId": "evt-plan-1",
        "agentId": "session-1",
        "request": {
            "questions": [{
                "id": "plan-review",
                "header": "Plan review",
                "question": "Approve this plan and leave plan mode?",
                "detail": content,
                "options": [
                    { "label": "批准执行", "description": "Leave plan mode" },
                    { "label": "继续规划", "description": "Stay in plan mode" },
                ],
                "intent": { "kind": "plan-review", "approve": "批准执行" },
            }]
        },
    });
    handle_events_frame(
        &core,
        &mut state,
        &mut view,
        &frame,
        "http://127.0.0.1:3080",
    )
    .await;
    core.sink.flush();

    // 走审批主干：有 plan_review 事件，没有普通 question 卡。
    let kinds = collect_kinds(&emitter.0.lock().unwrap());
    assert!(
        !kinds.iter().any(|(kind, _)| kind == "question"),
        "plan-review 不得走普通问题路径: {kinds:?}"
    );
    let record = kinds
        .iter()
        .find(|(kind, _)| kind == "plan_review")
        .map(|(_, data)| data.clone())
        .expect("no plan_review event pushed");
    assert_eq!(record["planId"], "dsh-plan-evt-plan-1");
    assert_eq!(record["engine"], "dsh");
    assert_eq!(record["sessionId"], "session-1");
    assert_eq!(record["workspacePath"], "/tmp/ws");
    assert_eq!(record["title"], "上线计划");
    assert_eq!(record["content"], content);
    assert_eq!(
        record["contentHash"],
        crate::engine::plan_review::content_hash(content)
    );
    assert_eq!(record["complete"], true);
    assert_eq!(record["reviewKind"], "native_request");
    assert_eq!(record["nativePlanId"], "plan-review");
    assert_eq!(record["status"], "awaiting_review");
    // 事件载荷永不含原生回复上下文。
    assert!(record.get("frames").is_none(), "{record}");
    assert!(record.get("context").is_none(), "{record}");

    // 停车上下文：{revision, route, origin, path, contentHash, frames}
    // 顶层平铺（revision 由 dispatch 注入；测试无 db，保持 0）。
    let parked = registry
        .get("test-run")
        .and_then(|entry| {
            entry
                .plans
                .lock()
                .ok()
                .and_then(|plans| plans.get("dsh-plan-evt-plan-1").cloned())
        })
        .expect("native reply context not parked");
    assert_eq!(parked["revision"], 0);
    assert_eq!(parked["route"], "http");
    assert_eq!(parked["origin"], "http://127.0.0.1:3080");
    assert_eq!(parked["path"], "$events/result");
    assert_eq!(
        parked["contentHash"],
        crate::engine::plan_review::content_hash(content)
    );
    // 批准帧：$events/result 既有形状，selected=[intent.approve 的真实
    // 标签]，且绝不携带 custom 键（Host 严格判定 custom===void 0）。
    let approve = &parked["frames"]["approve"];
    assert_eq!(approve["clientId"], "client-1");
    assert_eq!(approve["eventId"], "evt-plan-1");
    assert_eq!(
        approve["outcome"],
        json!({
            "kind": "result",
            "value": { "answers": [{ "id": "plan-review", "selected": ["批准执行"] }] },
        })
    );
    assert!(
        !approve.to_string().contains("custom"),
        "approve frame must not carry a custom key: {approve}"
    );
    // 反馈帧：selected:[] + custom 占位符（发送时替换为用户反馈）。
    let changes = &parked["frames"]["changes"];
    assert_eq!(
        changes["outcome"],
        json!({
            "kind": "result",
            "value": { "answers": [{
                "id": "plan-review",
                "selected": [],
                "custom": crate::engine::PLAN_FEEDBACK_PLACEHOLDER,
            }] },
        })
    );
}

/// 残缺的 plan-review 请求（缺 intent.approve）fail-closed：拒绝
/// waterfall + 警告，不落 plan_review 事件、不停车、不降级为问题卡。
#[tokio::test]
async fn malformed_plan_review_is_rejected_fail_closed() {
    let (core, registry, emitter) = test_core();
    let mut state = TurnState::new(Some("session-1".to_string()));
    let mut view = TurnView {
        events_client_id: Some("client-1".to_string()),
        ..TurnView::default()
    };
    let frame = json!({
        "type": "waterfall",
        "event": "user-questions/request",
        "eventId": "evt-plan-2",
        "request": {
            "questions": [{
                "id": "plan-review",
                "question": "Approve?",
                "detail": "# 计划\nstep 1",
                "intent": { "kind": "plan-review" },
            }]
        },
    });
    handle_events_frame(
        &core,
        &mut state,
        &mut view,
        &frame,
        "http://127.0.0.1:3080",
    )
    .await;
    core.sink.flush();
    let kinds = collect_kinds(&emitter.0.lock().unwrap());
    assert!(kinds.iter().any(|(kind, _)| kind == "warn"), "{kinds:?}");
    assert!(
        !kinds
            .iter()
            .any(|(kind, _)| kind == "plan_review" || kind == "question"),
        "{kinds:?}"
    );
    let empty = registry.get("test-run").map(|entry| {
        entry
            .plans
            .lock()
            .map(|plans| plans.is_empty())
            .unwrap_or(true)
    });
    assert_eq!(empty, Some(true));
}

/// commands 应答分类：undefined（线上 null/缺 commandId）≠ 成功；
/// handler 级 error 同样拒绝；commands/list 的 plan 探测。
#[test]
fn commands_results_are_not_http_success() {
    // 未知命令 → undefined → 线上 null：HTTP 200 也不算成功。
    assert!(plan_execute_outcome(&Value::Null).is_err());
    assert!(plan_execute_outcome(&json!({})).is_err());
    assert!(plan_execute_outcome(&json!({ "result": { "kind": "success" } })).is_err());
    // handler 级错误（如 /plan off 携带附件）受控拒绝并带原文。
    let error = plan_execute_outcome(
        &json!({ "commandId": "cmd-1", "result": { "kind": "error", "text": "boom" } }),
    )
    .unwrap_err();
    assert!(error.contains("boom"), "{error}");
    assert!(plan_execute_outcome(
        &json!({ "commandId": "cmd-1", "result": { "kind": "success", "text": "Plan mode on." } }),
    )
    .is_ok());
    // commands/list：无 plan = 插件未组合。
    assert!(plan_command_listed(
        &json!([{ "name": "plan", "description": "Enter or leave plan mode" }])
    ));
    assert!(!plan_command_listed(&json!([{ "name": "compact" }])));
    assert!(!plan_command_listed(&json!([])));
    assert!(!plan_command_listed(&Value::Null));
}

/// 标题取正文首个 markdown 标题（与 dsh-plan-mode firstHeading 同
/// 规则）；无标题时记录标题回退为「计划评审」。
#[test]
fn first_heading_matches_the_native_rule() {
    assert_eq!(first_heading("# 标题\nbody"), Some("标题".to_string()));
    assert_eq!(first_heading("前言\n## 二节"), Some("二节".to_string()));
    assert_eq!(first_heading("###### 六级"), Some("六级".to_string()));
    assert_eq!(first_heading("####### 七级"), None);
    assert_eq!(first_heading("#no-space"), None);
    assert_eq!(first_heading("# "), None);
    assert_eq!(first_heading("no heading at all"), None);
}
