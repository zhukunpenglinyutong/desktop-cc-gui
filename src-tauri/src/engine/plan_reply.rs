use super::*;

pub(super) async fn respond(
    state: &crate::AppState,
    plan_id: String,
    expected_revision: i64,
    decision: plan_review::PlanDecision,
    feedback: Option<String>,
) -> Result<PlanRespondOutcome, String> {
    let claimed = match plan_review::submit_decision(
        &state.db,
        &plan_id,
        expected_revision,
        decision,
        feedback.as_deref(),
    )? {
        plan_review::SubmitOutcome::Conflict(review) => {
            return Ok(PlanRespondOutcome::Conflict { review: *review });
        }
        plan_review::SubmitOutcome::Claimed { previous } => previous,
    };
    let fail = |message: String| -> Result<PlanRespondOutcome, String> {
        // 提交权已抢占但路由/写入失败:退回待审,决策意图留存待恢复。
        plan_review::revert_submission(&state.db, &plan_id, expected_revision, claimed)?;
        Err(message)
    };
    let review = plan_review::get_review(&state.db, &plan_id, expected_revision)?
        .ok_or_else(|| "plan review vanished mid-decision".to_string())?;

    // 暂不执行:任何生命周期都不需要写原生回复;原生等待点保持停着,
    // 用户可回到同一会话继续审批(deferred 允许再次提交)。
    if decision == plan_review::PlanDecision::Defer {
        plan_review::mark_applied(&state.db, &plan_id, expected_revision, decision)?;
        let review = plan_review::get_review(&state.db, &plan_id, expected_revision)?
            .ok_or_else(|| "plan review vanished mid-decision".to_string())?;
        return Ok(PlanRespondOutcome::Applied { review });
    }

    if review.review_kind == plan_review::PlanReviewKind::NextTurn {
        if let Err(message) = deliver_next_turn(state, &review, decision, feedback.as_deref()).await
        {
            return fail(message);
        }
        return mark_delivered(state, &review, decision, None);
    }
    // native_request:取出停住的上下文,校验它属于同一版本、正文未变。
    let session_key = review
        .run_id
        .clone()
        .unwrap_or_else(|| review.session_id.clone());
    let entry = state
        .processes
        .get(&session_key)
        .or_else(|| state.processes.get(&review.session_id))
        .ok_or_else(|| "no running session holds this plan's native request".to_string());
    let entry = match entry {
        Ok(entry) => entry,
        Err(message) => return fail(message),
    };
    let parked = entry
        .plans
        .lock()
        .map_err(|_| "plan state is poisoned".to_string())
        .ok()
        .and_then(|plans| plans.get(&plan_id).cloned());
    let Some(parked) = parked else {
        return fail("the native plan request is no longer parked for this session".to_string());
    };
    if parked.get("revision").and_then(Value::as_i64) != Some(expected_revision) {
        return fail("the parked native request belongs to a different plan revision".to_string());
    }
    if let Some(hash) = parked.get("contentHash").and_then(Value::as_str) {
        if hash != review.content_hash {
            // 正文在审批期间变化:不能让已抢占版本带着旧正文继续执行——
            // 先失效,要求重新审阅(PR §4.2 末条)。
            let _ = plan_review::expire_reviews(&state.db, &[(plan_id.clone(), expected_revision)]);
            return Err(
                "plan content changed while awaiting review; the revision was expired".to_string(),
            );
        }
    }

    let frame = match decision_frame(&parked, decision, feedback.as_deref()) {
        Ok(frame) => frame,
        Err(message) => return fail(message),
    };
    let written = deliver_native(state, &session_key, &parked, frame).await;
    if let Err(message) = written {
        return fail(format!("plan decision was NOT delivered: {message}"));
    }

    mark_delivered(state, &review, decision, Some(&entry))
}

async fn deliver_next_turn(
    state: &crate::AppState,
    review: &PlanReview,
    decision: plan_review::PlanDecision,
    feedback: Option<&str>,
) -> Result<(), String> {
    // next_turn:计划轮次已正常结束,没有停着的原生请求;批准=原子创建
    // 一次 default 执行 turn,修改=新 plan turn 携反馈。执行器核对线程
    // 存在且最终 plan item 未变(stale 由其就地 expire)。今天只有 codex
    // 是 next_turn;其他引擎声明 next_turn 却没有执行器是编程错误,
    // fail-closed 而不是静默无事发生。
    if review.engine != "codex" {
        return Err(format!(
            "no next_turn plan executor is wired for engine {}",
            review.engine
        ));
    }
    if let Err(message) = codex_app::run_plan_decision(state, review, decision, feedback).await {
        return Err(format!("plan decision was NOT delivered: {message}"));
    }

    Ok(())
}

fn decision_frame(
    parked: &Value,
    decision: plan_review::PlanDecision,
    feedback: Option<&str>,
) -> Result<Value, String> {
    let frame_key = match decision {
        plan_review::PlanDecision::Approve => "approve",
        plan_review::PlanDecision::RequestChanges => "changes",
        plan_review::PlanDecision::Defer => unreachable!("defer returned above"),
    };
    let frame = parked
        .get("frames")
        .and_then(|frames| frames.get(frame_key))
        .cloned()
        .ok_or_else(|| {
            "the parked native context carries no reply frame for this decision".to_string()
        })?;

    Ok(substitute_plan_feedback(frame, feedback))
}

async fn deliver_native(
    state: &crate::AppState,
    session_key: &str,
    parked: &Value,
    frame: Value,
) -> Result<(), String> {
    match parked.get("route").and_then(Value::as_str) {
        Some("stdin") => {
            state
                .processes
                .write_line(session_key, frame_to_line(&frame))
                .await
        }
        Some("http") => {
            let origin = parked.get("origin").and_then(Value::as_str).unwrap_or("");
            let path = parked.get("path").and_then(Value::as_str).unwrap_or("");
            if origin.is_empty() || path.is_empty() {
                Err("the parked native context is missing its http origin/path".to_string())
            } else {
                crate::dsh_host::host_call(origin, path, frame)
                    .await
                    .map(|_| ())
            }
        }
        _ => Err("the parked native context does not declare a reply route".to_string()),
    }
}

fn mark_delivered(
    state: &crate::AppState,
    review: &PlanReview,
    decision: plan_review::PlanDecision,
    entry: Option<&ChildEntry>,
) -> Result<PlanRespondOutcome, String> {
    let plan_id = &review.plan_id;
    let expected_revision = review.revision;
    plan_review::mark_applied(&state.db, plan_id, expected_revision, decision)?;
    if decision == plan_review::PlanDecision::Approve {
        // 原生确认已收到,实施开始;approved ≠ 执行成功,完成/失败由后续
        // 运行事件推进。
        plan_review::mark_execution(
            &state.db,
            plan_id,
            expected_revision,
            plan_review::PlanExecution::Starting,
        )?;
    }

    if let Some(entry) = entry {
        if let Ok(mut plans) = entry.plans.lock() {
            plans.remove(plan_id);
        }
    }
    let review = plan_review::get_review(&state.db, plan_id, expected_revision)?
        .ok_or_else(|| "plan review vanished mid-decision".to_string())?;
    Ok(PlanRespondOutcome::Applied { review })
}
fn substitute_plan_feedback(frame: Value, feedback: Option<&str>) -> Value {
    match frame {
        Value::String(text) if text.contains(PLAN_FEEDBACK_PLACEHOLDER) => {
            Value::String(text.replace(PLAN_FEEDBACK_PLACEHOLDER, feedback.unwrap_or("")))
        }
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| substitute_plan_feedback(item, feedback))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, value)| (key, substitute_plan_feedback(value, feedback)))
                .collect(),
        ),
        other => other,
    }
}
fn frame_to_line(frame: &Value) -> String {
    match frame {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}
