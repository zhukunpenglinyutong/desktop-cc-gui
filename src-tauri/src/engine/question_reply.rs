use super::*;

pub(super) async fn answer_question(
    state: &crate::AppState,
    session_id: String,
    request_id: String,
    answers: Option<Value>,
) -> Result<(), String> {
    let entry = state
        .processes
        .get(&session_id)
        .ok_or_else(|| "no running session for this answer".to_string())?;
    // Peek, don't remove: a failed write leaves the question parked so the
    // user can retry (or the EOF drain settles the card honestly).
    let input = entry
        .questions
        .lock()
        .map_err(|_| "question state is poisoned".to_string())?
        .get(&request_id)
        .cloned()
        .ok_or_else(|| "question is no longer pending".to_string())?;
    // OMP's shared ACP daemon parks elicitations and permission asks: the
    // reply goes to the daemon instance that issued it, never the registry
    // stdin (the daemon outlives every run).
    let omp_parked = if let Some(context) = input.get("ompAcpElicitation") {
        Some((
            context,
            omp_daemon::answer_frame(context, answers.as_ref())?,
        ))
    } else if let Some(context) = input.get("ompAcpPermission") {
        Some((
            context,
            omp_daemon::permission_answer_frame(context, answers.as_ref())?,
        ))
    } else {
        None
    };
    if let Some((context, frame)) = omp_parked {
        return state
            .omp_daemon
            .answer_parked_question(context, &entry.run_id, request_id, frame, answers.is_some())
            .await;
    }
    if input.get("claudePermission").is_some() || input.get("codexPermission").is_some() {
        return state
            .processes
            .answer_tool_permission(&entry.run_id, request_id, answers.as_ref())
            .await;
    }

    let key = if let Some(frame) = acp_reply(&input, answers.as_ref())? {
        state
            .processes
            .write_line(&session_id, frame.to_string())
            .await?;
        request_id
    } else if let Some(app) = input.get("codexAppAsync") {
        codex_steer(state, &entry, &session_id, app, answers.as_ref()).await?;
        request_id
    } else if let Some(app) = input.get("codexApp") {
        let frame = codex_app::answer_frame(app, answers.as_ref())?;
        state
            .processes
            .write_line(&session_id, frame.to_string())
            .await?;
        request_id
    } else if let Some(extui) = input.get("extui") {
        let method = extui.get("method").and_then(Value::as_str).unwrap_or("");
        let frame = pi_family::extension_ui_answer_frame(method, &request_id, answers.as_ref());
        state
            .processes
            .write_line(&session_id, frame.to_string())
            .await?;
        request_id
    } else if let Some(opencode) = input.get("opencode") {
        // A reply can still be in flight when the SSE stream settles.
        let _reply = state.opencode_server.try_begin_turn()?;
        if !entry.questions.lock().map_err(|_| "question state is poisoned")?.contains_key(&request_id) {
            return Err("question is no longer pending".into());
        }
        opencode_reply(opencode, &request_id, answers.as_ref()).await?
    } else if let Some(dsh) = input.get("dsh") {
        dsh_reply(dsh, answers.as_ref()).await?;
        request_id
    } else {
        let line = if let Some(context) = input.get("codebuddyQuestion") {
            codebuddy::question_response(&request_id, context, answers)?.to_string()
        } else {
            claude_reply(input, &request_id, answers)
        };
        state.processes.write_line(&session_id, line).await?;
        request_id
    };
    if let Ok(mut questions) = entry.questions.lock() {
        questions.remove(&key);
    }
    Ok(())
}

fn acp_reply(input: &Value, answers: Option<&Value>) -> Result<Option<Value>, String> {
    if let Some(context) = input.get("kimiAcp") {
        return kimi_acp::answer_frame(context, answers).map(Some);
    }
    if let Some(context) = input.get("grokAcp") {
        return grok_acp::answer_frame(context, answers).map(Some);
    }
    if let Some(context) = input.get("minimaxAcp") {
        return minimax_acp::answer_frame(context, answers).map(Some);
    }
    Ok(None)
}

// Codex 异步提问附在 AgentMessage 上，不是挂起的 JSON-RPC 服务端请求。
// 将选择发给当前回合，收到 Codex 确认后再收起提问卡。
async fn codex_steer(
    state: &crate::AppState,
    entry: &ChildEntry,
    session_id: &str,
    app: &Value,
    answers: Option<&Value>,
) -> Result<(), String> {
    let rpc_id = codex_app::next_async_question_rpc_id();
    let frame = codex_app::async_answer_request(app, &rpc_id, answers)?;
    let response = state
        .processes
        .register_pending_rpc_reply(&entry.run_id, &rpc_id)?;
    if let Err(error) = state
        .processes
        .write_line(session_id, frame.to_string())
        .await
    {
        state
            .processes
            .remove_pending_rpc_reply(&entry.run_id, &rpc_id);
        return Err(error);
    }
    let reply = tokio::time::timeout(codex_app::ASYNC_QUESTION_REPLY_TIMEOUT, response)
        .await
        .map_err(|_| {
            state
                .processes
                .remove_pending_rpc_reply(&entry.run_id, &rpc_id);
            "Codex did not acknowledge the question answer; it is still available to retry"
                .to_string()
        })?
        .map_err(|_| "Codex app-server stopped before acknowledging the answer".to_string())??;
    if reply.get("turnId").and_then(Value::as_str).is_none() {
        return Err("Codex returned an invalid turn/steer response".to_string());
    }

    Ok(())
}

// opencode attached sessions park an answer context: the reply is an HTTP
// POST to the managed server, not a stdin line.
async fn opencode_reply(
    opencode: &Value,
    form_key: &str,
    answers: Option<&Value>,
) -> Result<String, String> {
    let handle = opencode_server::ServerHandle::from_json(opencode)
        .ok_or_else(|| "question answer context is missing the server endpoint".to_string())?;
    let directory = opencode
        .get("directory")
        .and_then(Value::as_str)
        .unwrap_or("");
    // v2 asks through `form.created`, which is answered field-by-field
    // and cancelled with DELETE; v1 asks through the question routes.
    if let (Some(form), Some(form_id), Some(native_session_id)) = (
        opencode.get("form"),
        opencode.get("formId").and_then(Value::as_str),
        opencode.get("sessionID").and_then(Value::as_str),
    ) {
        let result = match answers {
            None => {
                handle
                    .delete(
                        &format!("/api/session/{native_session_id}/form/{form_id}"),
                        directory,
                    )
                    .await
            }
            Some(answers) => {
                let body = opencode_session::form_reply_body(form, answers)
                    .ok_or_else(|| "question answer context is malformed".to_string())?;
                handle
                    .post(
                        &format!("/api/session/{native_session_id}/form/{form_id}/reply"),
                        directory,
                        Some(body),
                    )
                    .await
            }
        };
        result?;

        return Ok(form_key.to_string());
    }
    let request_id = opencode
        .get("requestId")
        .and_then(Value::as_str)
        .ok_or_else(|| "question answer context is missing the request id".to_string())?;
    let request = opencode.get("request").cloned().unwrap_or(Value::Null);
    // 忽略 = reject(工具侧抛 QuestionRejectedError,模型得到「用户拒绝
    // 回答」并继续);否则 reply,answers 与 questions 同序。
    let result = match answers {
        None => {
            handle
                .post(&format!("/question/{request_id}/reject"), directory, None)
                .await
        }
        Some(answers) => {
            let answers = opencode_session::reply_answers(&request, answers)
                .ok_or_else(|| "question answer context is malformed".to_string())?;
            handle
                .post(
                    &format!("/question/{request_id}/reply"),
                    directory,
                    Some(serde_json::json!({ "answers": answers })),
                )
                .await
        }
    };
    // A failed post must surface: the frontend keeps the card pending on
    // Err instead of falsely marking the question answered.
    result?;

    Ok(request_id.to_string())
}

// dsh host sessions park an answer context instead of a tool input: the
// answer is an HTTP outcome, not a stdin line.
async fn dsh_reply(dsh: &Value, answers: Option<&Value>) -> Result<(), String> {
    let origin = dsh
        .get("origin")
        .and_then(Value::as_str)
        .ok_or_else(|| "question answer context is missing the host origin".to_string())?;
    let client_id = dsh
        .get("clientId")
        .and_then(Value::as_str)
        .ok_or_else(|| "question answer context is missing the events client id".to_string())?;
    let event_id = dsh
        .get("eventId")
        .and_then(Value::as_str)
        .ok_or_else(|| "question answer context is missing the event id".to_string())?;
    let request = dsh.get("request").cloned().unwrap_or(Value::Null);
    let outcome = dsh_session::question_outcome(&request, answers);
    // A failed post must surface: the frontend keeps the card pending on
    // Err instead of falsely marking the question answered.
    crate::dsh_host::host_call(
        origin,
        "$events/result",
        serde_json::json!({
            "clientId": client_id,
            "eventId": event_id,
            "outcome": outcome,
        }),
    )
    .await?;
    // Delivered: drop the parked copy so the turn-end drain skips it.

    Ok(())
}

fn claude_reply(input: Value, request_id: &str, answers: Option<Value>) -> String {
    let input = input.get("claudeQuestion").cloned().unwrap_or(input);
    let mut updated = match input {
        Value::Object(map) => map,
        // Defensive: a non-object input cannot merge answers; rebuild the
        // minimal shape the question reader expects.
        questions => {
            let mut map = serde_json::Map::new();
            map.insert("questions".to_string(), questions);
            map
        }
    };
    if let Some(answers) = answers {
        updated.insert("answers".to_string(), answers);
    }
    serde_json::json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": request_id,
            "response": { "behavior": "allow", "updatedInput": Value::Object(updated) },
        },
    })
    .to_string()
}
