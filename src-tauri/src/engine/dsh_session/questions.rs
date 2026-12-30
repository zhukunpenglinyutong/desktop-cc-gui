use super::*;

pub(super) async fn handle_events_frame(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    value: &Value,
    origin: &str,
) {
    match value.get("type").and_then(Value::as_str) {
        // The events client id, required on every $events/result answer.
        Some("ready") => {
            if let Some(client_id) = value.get("clientId").and_then(Value::as_str) {
                view.events_client_id = Some(client_id.to_string());
            }
        }
        Some("waterfall") => {
            let Some(event_id) = value.get("eventId").and_then(Value::as_str) else {
                return;
            };
            let kind = value.get("event").and_then(Value::as_str).unwrap_or("");
            let Some(client_id) = view.events_client_id.clone() else {
                core.dispatch_event(
                    state,
                    EngineEvent::Warn("收到审批/提问请求但事件通道未就绪，已跳过".to_string()),
                );
                return;
            };
            // Questions park host-side until the user answers from the card
            // (answer_question posts the outcome); approvals keep the v1
            // auto-allow policy; unknown waterfall kinds reject as before.
            if kind == "user-questions/request" {
                park_question(core, state, view, value, origin, &client_id, event_id).await;
                return;
            }
            // v1 policy: approvals auto-allow — API-created sessions already
            // run tools without a permission flow (the headless engine had
            // the same implicit behavior), and codemoss has no approval UI
            // for host sessions yet.
            let (outcome, notice) = if kind == "approval/request" {
                (json!({ "kind": "result", "value": "allowed-once" }), None)
            } else {
                (
                    json!({
                        "kind": "rejected",
                        "error": { "code": "cancelled", "message": "the user cancelled ask_user_question" },
                    }),
                    Some("已取消一个未识别的交互请求".to_string()),
                )
            };
            let answered = host_call(
                origin,
                "$events/result",
                json!({ "clientId": client_id, "eventId": event_id, "outcome": outcome }),
            )
            .await;
            match (answered, notice) {
                (Err(_), _) => core.dispatch_event(
                    state,
                    EngineEvent::Warn("审批/提问应答失败，本轮可能被阻塞".to_string()),
                ),
                (Ok(_), Some(notice)) => {
                    core.dispatch_event(state, EngineEvent::Warn(notice));
                }
                (Ok(_), None) => {}
            }
        }
        // Cancellation of a pending waterfall previously delivered under the
        // same id: settle the card so it never stays answerable against a
        // request the host already withdrew.
        Some("cancel") => {
            if let Some(event_id) = value.get("eventId").and_then(Value::as_str) {
                core.dispatch_event(
                    state,
                    EngineEvent::QuestionSettled {
                        request_id: event_id.to_string(),
                    },
                );
            }
        }
        _ => {}
    }
}

/// Park a `user-questions/request` waterfall: surface the question card and
/// stash the answer context under the same request id. `$events/result` needs
/// the origin + clientId + eventId triple plus the original request (question
/// ids), none of which the UI projection carries — so the parked value is the
/// answer context, not the render input.
async fn park_question(
    core: &TurnCore,
    state: &mut TurnState,
    view: &TurnView,
    value: &Value,
    origin: &str,
    client_id: &str,
    event_id: &str,
) {
    let request = value.get("request").cloned().unwrap_or(Value::Null);
    // plan-review presentation intent（PRD §5-DSH.6：仅以 intent.kind 识别
    // 计划）走类型化审批主干，不再折叠进普通问题卡。
    if let Some(question) = plan_review_question(&request) {
        park_plan_review(core, state, view, &question, origin, client_id, event_id).await;
        return;
    }
    let questions = render_questions(&request);
    if questions.is_empty() {
        // A question nobody can see must not park the host forever: reject
        // the waterfall and say so.
        reject_waterfall(origin, client_id, event_id, "empty question request").await;
        core.dispatch_event(
            state,
            EngineEvent::Warn("收到空的提问请求，已跳过".to_string()),
        );
        return;
    }
    core.dispatch_event(
        state,
        EngineEvent::Question {
            request_id: event_id.to_string(),
            tool_use_id: None,
            input: json!({ "questions": questions }),
        },
    );
    // dispatch_event parked the render input under this request id; overwrite
    // it with the answer context the answer command actually needs.
    if let Some(entry) = core.registry.get(&core.run_id) {
        if let Ok(mut parked) = entry.questions.lock() {
            parked.insert(
                event_id.to_string(),
                json!({
                    "dsh": {
                        "origin": origin,
                        "clientId": client_id,
                        "eventId": event_id,
                        "request": request,
                    }
                }),
            );
        }
    }
}
/// Reject a waterfall the UI can never answer, so the host does not park
/// forever on a request we refuse to surface.
async fn reject_waterfall(origin: &str, client_id: &str, event_id: &str, message: &str) {
    let _ = host_call(
        origin,
        "$events/result",
        json!({
            "clientId": client_id,
            "eventId": event_id,
            "outcome": {
                "kind": "rejected",
                "error": { "name": "UserQuestionError", "code": "cancelled", "message": message },
            },
        }),
    )
    .await;
}

/// plan-review intent 识别（PRD §5-DSH.6：仅以 intent.kind=="plan-review"
/// 识别计划；P0 取证的结构里它是 questions[0]）。
pub(super) fn plan_review_question(request: &Value) -> Option<Value> {
    request
        .get("questions")?
        .as_array()?
        .first()
        .filter(|question| {
            question.pointer("/intent/kind").and_then(Value::as_str) == Some("plan-review")
        })
        .cloned()
}

/// 正文首个 markdown 标题（与 dsh-plan-mode firstHeading 同规则：行首
/// 1-6 个 # + 空白 + 非空文本）；无标题返回 None，调用方给默认名。
pub(super) fn first_heading(plan: &str) -> Option<String> {
    plan.lines().find_map(|line| {
        let line = line.trim_end();
        let hashes = line.chars().take_while(|c| *c == '#').count();
        if !(1..=6).contains(&hashes) {
            return None;
        }
        let rest = &line[hashes..];
        if !rest.starts_with(char::is_whitespace) {
            return None;
        }
        let title = rest.trim();
        (!title.is_empty()).then(|| title.to_string())
    })
}

/// plan-review presentation intent（P0 取证：dsh-plan-mode exit_plan_mode
/// 经 userQuestions.ask 下行，questions[0] 的 detail 是完整 markdown、
/// intent.approve 是原生批准标签）：构造类型化 PlanReview 并 dispatch
/// PlanReviewReady——落盘赋 revision、native_request 停车由 reader 统一
/// 处理。原生回复上下文（$events/result 帧）随 context 停在后端注册表，
/// 事件载荷永不含它。
async fn park_plan_review(
    core: &TurnCore,
    state: &mut TurnState,
    view: &TurnView,
    question: &Value,
    origin: &str,
    client_id: &str,
    event_id: &str,
) {
    let content = question
        .get("detail")
        .and_then(Value::as_str)
        .filter(|detail| !detail.trim().is_empty());
    let approve = question
        .pointer("/intent/approve")
        .and_then(Value::as_str)
        .filter(|label| !label.is_empty());
    let question_id = question
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty());
    let (Some(content), Some(approve), Some(question_id)) = (content, approve, question_id) else {
        // fail-closed：正文/批准标签/问题 id 缺一都无法构造忠实于原生语义
        // 的审批——拒绝该 waterfall 让 host 解除阻塞并警告，绝不降级为普通
        // 问题卡（那会丢失审批语义）。
        reject_waterfall(origin, client_id, event_id, "malformed plan-review request").await;
        core.dispatch_event(
            state,
            EngineEvent::Warn(
                "收到残缺的计划评审请求（缺正文/批准标签/问题 id），已拒绝".to_string(),
            ),
        );
        return;
    };
    let title = first_heading(content).unwrap_or_else(|| "计划评审".to_string());
    let content_hash = crate::engine::plan_review::content_hash(content);
    // 回复帧照 question_outcome/answer_question 的既有 $events/result 形状
    // （{clientId, eventId, outcome:{kind:"result", value:{answers:[…]}}}）。
    // 批准帧：selected=[intent.approve 的真实标签] 且绝不携带 custom 键
    // （Host 严格判定 selected.length===1 && selected[0]===approve &&
    // custom===void 0）；反馈帧：selected:[] + custom 占位符，发送时由
    // respond_plan_review 把占位符替换为用户反馈文本。
    let outcome = |answers: Value| {
        json!({
            "clientId": client_id,
            "eventId": event_id,
            "outcome": { "kind": "result", "value": { "answers": [answers] } },
        })
    };
    let approve_frame = outcome(json!({ "id": question_id, "selected": [approve] }));
    let changes_frame = outcome(
        json!({ "id": question_id, "selected": [], "custom": crate::engine::PLAN_FEEDBACK_PLACEHOLDER }),
    );
    let now = crate::engine::plan_review::now_ms();
    let record = crate::engine::plan_review::PlanReview {
        plan_id: format!("dsh-plan-{event_id}"),
        engine: core.engine_id.clone(),
        session_id: state.native_session_id.clone().unwrap_or_default(),
        workspace_path: view.workspace.clone(),
        run_id: Some(core.run_id.clone()),
        revision: 0, // dispatch 落盘时赋 revision，适配器不自带
        title,
        content: content.to_string(),
        content_hash: content_hash.clone(),
        complete: true,
        review_kind: crate::engine::plan_review::PlanReviewKind::NativeRequest,
        native_plan_id: Some(question_id.to_string()),
        // plan 是软行为引导：批准后 plan mode 退出，工具调用回到 host 会话
        // 既有策略（v1 auto-allow），审批本身不改变执行权限。
        exec_permission: "auto".to_string(),
        status: crate::engine::plan_review::PlanStatus::AwaitingReview,
        execution: crate::engine::plan_review::PlanExecution::NotStarted,
        decision: None,
        decision_intent_at: None,
        applied_at: None,
        created_at: now,
        updated_at: now,
        superseded_by: None,
    };
    // 停车上下文（respond_plan_review 的读取约定）：route/origin/path/
    // contentHash/frames 顶层平铺；revision 键由 dispatch 注入，适配器不占。
    let context = json!({
        "route": "http",
        "origin": origin,
        "path": "$events/result",
        "contentHash": content_hash,
        "frames": { "approve": approve_frame, "changes": changes_frame },
    });
    core.dispatch_event(
        state,
        EngineEvent::PlanReviewReady {
            record: Box::new(record),
            context,
        },
    );
}

/// Project a dsh `user-questions/request` payload onto the QuestionSpec shape
/// the UI renders (the claude control-protocol shape): `header` defaults,
/// `detail` folds into the question text, options pass through unchanged.
/// (plan-review intent 的请求在 park_question 入口就被拦截去审批主干，
/// 永不经过这个映射。) The answer command
/// re-derives answer keys from the parked original request through this same
/// mapping, so the two must never drift apart.
pub(crate) fn render_questions(request: &Value) -> Vec<Value> {
    let Some(questions) = request.get("questions").and_then(Value::as_array) else {
        return Vec::new();
    };
    questions
        .iter()
        .map(|question| {
            let mut text = question
                .get("question")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if let Some(detail) = question
                .get("detail")
                .and_then(Value::as_str)
                .filter(|detail| !detail.trim().is_empty())
            {
                text = format!("{text}\n\n{detail}");
            }
            json!({
                "question": text,
                "header": question.get("header").and_then(Value::as_str).unwrap_or("提问"),
                "multiSelect": question.get("multiSelect").and_then(Value::as_bool).unwrap_or(false),
                "options": question.get("options").cloned().unwrap_or_else(|| json!([])),
            })
        })
        .collect()
}

/// Build the `$events/result` outcome for a parked dsh question. `answers` is
/// the UI's map (rendered question text → picked label(s)); a free-form
/// string matching no option label travels as `custom`. `None` (or a
/// non-object) means the user dismissed the card.
pub(crate) fn question_outcome(request: &Value, answers: Option<&Value>) -> Value {
    let Some(answers) = answers.and_then(Value::as_object) else {
        return json!({
            "kind": "rejected",
            "error": { "name": "UserQuestionError", "code": "cancelled", "message": "the user cancelled ask_user_question" },
        });
    };
    let rendered = render_questions(request);
    let questions = request
        .get("questions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut items = Vec::new();
    for (index, question) in questions.iter().enumerate() {
        let id = question
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        // Answers key on the rendered question text (detail folded in), so
        // re-derive the same key rather than trusting the raw question.
        let key = rendered
            .get(index)
            .and_then(|r| r.get("question"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let known_labels: Vec<&str> = question
            .get("options")
            .and_then(Value::as_array)
            .map(|options| {
                options
                    .iter()
                    .filter_map(|o| o.get("label").and_then(Value::as_str))
                    .collect()
            })
            .unwrap_or_default();
        let item = match answers.get(key) {
            Some(Value::Array(labels)) => json!({ "id": id, "selected": labels }),
            Some(Value::String(text)) if known_labels.contains(&text.as_str()) => {
                json!({ "id": id, "selected": [text] })
            }
            Some(Value::String(text)) => {
                json!({ "id": id, "selected": [], "custom": text })
            }
            _ => json!({ "id": id, "selected": [] }),
        };
        items.push(item);
    }
    json!({ "kind": "result", "value": { "answers": items } })
}
