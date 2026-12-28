use super::*;

#[test]
fn render_questions_maps_the_dsh_shape_onto_the_card_spec() {
    let request = json!({
        "questions": [
            {
                "id": "q1",
                "question": "选哪个？",
                "header": "方案",
                "multiSelect": true,
                "options": [{ "label": "A", "description": "a" }, { "label": "B" }],
            },
            {
                "id": "q2",
                "question": "为什么选这个方案？",
                "detail": "背景：上一轮评审要求收紧范围",
                // no header / options: defaults kick in
            },
        ]
    });
    let rendered = render_questions(&request);
    assert_eq!(rendered.len(), 2);
    assert_eq!(rendered[0]["question"], "选哪个？");
    assert_eq!(rendered[0]["header"], "方案");
    assert_eq!(rendered[0]["multiSelect"], true);
    assert_eq!(rendered[0]["options"][0]["label"], "A");
    // 普通问题的 detail 仍折叠进问题文本；plan-review intent 的请求不
    // 走这个映射（park_question 入口拦截，见审批主干测试）。
    assert_eq!(
        rendered[1]["question"],
        "为什么选这个方案？\n\n背景：上一轮评审要求收紧范围"
    );
    assert_eq!(rendered[1]["header"], "提问");
    assert_eq!(rendered[1]["multiSelect"], false);
    assert_eq!(rendered[1]["options"], json!([]));
    assert_eq!(render_questions(&json!({})), Vec::<Value>::new());
    // 仅 intent.kind=="plan-review" 被识别为计划评审；普通 intent 或缺
    // intent 的请求仍走旧问题路径。
    assert!(plan_review_question(&request).is_none());
    let review_request = json!({
        "questions": [{
            "id": "plan-review",
            "question": "Approve this plan and leave plan mode?",
            "detail": "# 计划\nstep 1",
            "intent": { "kind": "plan-review", "approve": "Approve" },
        }]
    });
    assert!(plan_review_question(&review_request).is_some());
    let other_intent = json!({
        "questions": [{ "id": "q", "question": "x", "intent": { "kind": "confirm" } }]
    });
    assert!(plan_review_question(&other_intent).is_none());
}

#[test]
fn question_outcome_maps_labels_custom_and_dismiss() {
    let request = json!({
        "questions": [
            { "id": "q1", "question": "单选", "options": [{ "label": "A" }, { "label": "B" }] },
            { "id": "q2", "question": "多选", "multiSelect": true,
              "options": [{ "label": "x" }, { "label": "y" }] },
            { "id": "q3", "question": "自由", "options": [{ "label": "A" }] },
        ]
    });
    let answers = json!({ "单选": "A", "多选": ["x", "y"], "自由": "随便写写" });
    let outcome = question_outcome(&request, Some(&answers));
    assert_eq!(outcome["kind"], "result");
    assert_eq!(
        outcome["value"]["answers"][0],
        json!({ "id": "q1", "selected": ["A"] })
    );
    assert_eq!(
        outcome["value"]["answers"][1],
        json!({ "id": "q2", "selected": ["x", "y"] })
    );
    // Free-form text matching no option label travels as custom.
    assert_eq!(
        outcome["value"]["answers"][2],
        json!({ "id": "q3", "selected": [], "custom": "随便写写" })
    );
    // Dismissed card → cancelled rejection.
    let dismissed = question_outcome(&request, None);
    assert_eq!(dismissed["kind"], "rejected");
    assert_eq!(dismissed["error"]["code"], "cancelled");
    // An unanswered question still echoes its id with an empty selection.
    let partial = question_outcome(&request, Some(&json!({})));
    assert_eq!(
        partial["value"]["answers"][0],
        json!({ "id": "q1", "selected": [] })
    );
}

#[tokio::test]
async fn question_waterfall_emits_card_and_parks_answer_context() {
    let (core, registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView {
        events_client_id: Some("client-1".to_string()),
        ..TurnView::default()
    };
    let frame = json!({
        "type": "waterfall",
        "event": "user-questions/request",
        "eventId": "evt-1",
        "agentId": "agent-1",
        "request": {
            "questions": [
                { "id": "q1", "question": "选哪个？", "options": [{ "label": "A" }, { "label": "B" }] }
            ]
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

    // Card pushed to the UI…
    let kinds = collect_kinds(&emitter.0.lock().unwrap());
    let question = kinds
        .iter()
        .find(|(kind, _)| kind == "question")
        .map(|(_, data)| data.clone())
        .expect("no question event pushed");
    assert_eq!(question["requestId"], "evt-1");
    assert_eq!(question["input"]["questions"][0]["question"], "选哪个？");
    // …and the answer context parked under the same request id.
    let parked = registry
        .get("test-run")
        .and_then(|entry| {
            entry
                .questions
                .lock()
                .ok()
                .and_then(|q| q.get("evt-1").cloned())
        })
        .expect("answer context not parked");
    assert_eq!(parked["dsh"]["origin"], "http://127.0.0.1:3080");
    assert_eq!(parked["dsh"]["clientId"], "client-1");
    assert_eq!(parked["dsh"]["eventId"], "evt-1");
    assert_eq!(parked["dsh"]["request"]["questions"][0]["id"], "q1");
}

#[tokio::test]
async fn waterfall_without_events_channel_warns_and_parks_nothing() {
    let (core, registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView::default(); // no events_client_id
    let frame = json!({
        "type": "waterfall",
        "event": "user-questions/request",
        "eventId": "evt-2",
        "request": { "questions": [{ "id": "q1", "question": "x" }] },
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
        !kinds.iter().any(|(kind, _)| kind == "question"),
        "{kinds:?}"
    );
    let empty = registry
        .get("test-run")
        .map(|entry| entry.questions.lock().map(|q| q.is_empty()).unwrap_or(true));
    assert_eq!(empty, Some(true));
}

#[tokio::test]
async fn waterfall_cancel_frame_settles_the_card() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView {
        events_client_id: Some("client-1".to_string()),
        ..TurnView::default()
    };
    let frame = json!({
        "type": "waterfall",
        "event": "user-questions/request",
        "eventId": "evt-3",
        "request": { "questions": [{ "id": "q1", "question": "x", "options": [{ "label": "A" }] }] },
    });
    handle_events_frame(
        &core,
        &mut state,
        &mut view,
        &frame,
        "http://127.0.0.1:3080",
    )
    .await;
    handle_events_frame(
        &core,
        &mut state,
        &mut view,
        &json!({ "type": "cancel", "eventId": "evt-3" }),
        "http://127.0.0.1:3080",
    )
    .await;
    core.sink.flush();
    let kinds = collect_kinds(&emitter.0.lock().unwrap());
    assert!(
        kinds
            .iter()
            .any(|(kind, data)| kind == "question_settled" && data["requestId"] == "evt-3"),
        "{kinds:?}"
    );
}
