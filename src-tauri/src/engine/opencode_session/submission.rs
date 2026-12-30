use super::*;

/// OpenCode can only interrupt a whole session. Wait for the preceding
/// stop to settle before changing that session's agent or sending to it.
pub(super) async fn claim_session(
    core: &TurnCore,
    session_id: &str,
    killed: &AtomicBool,
) -> Result<bool, String> {
    let deadline = tokio::time::Instant::now() + crate::engine::reader::READER_SETTLE_GRACE;
    while !killed.load(Ordering::SeqCst) {
        // rekey never overwrites a live alias and checks the run still exists.
        core.registry.rekey(&core.run_id, session_id.to_owned());
        if let Some(owner) = core.registry.get(session_id) {
            if owner.run_id == core.run_id && std::ptr::eq(owner.killed.as_ref(), killed) {
                return Ok(true);
            }
            if !owner.killed.load(Ordering::SeqCst) {
                return Err("CCGUI_OPENCODE_SESSION_BUSY".into());
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("CCGUI_OPENCODE_SESSION_BUSY".into());
        }
        tokio::time::sleep(KILL_POLL).await;
    }
    Ok(false)
}

fn prepare_prompt(
    server: &ServerHandle,
    directory: &str,
    session_id: &str,
    req: &SendRequest,
) -> Result<reqwest::RequestBuilder, String> {
    let body = match server.api {
        ApiFlavor::V1 => {
            let mut parts = vec![json!({ "type": "text", "text": req.prompt })];
            for raw in &req.images {
                let (mime, data) = crate::engine::images::load_image(raw, &req.workspace)?;
                parts.push(json!({
                    "type": "file",
                    "mime": mime,
                    "url": format!("data:{mime};base64,{data}"),
                }));
            }
            let mut body = json!({ "parts": parts });
            if let Some(model) = req.model.as_deref().and_then(|m| m.split_once('/')) {
                body["model"] = json!({ "providerID": model.0, "modelID": model.1 });
            }
            if req.permission.as_deref() == Some("plan") {
                body["agent"] = json!("plan");
            }
            if let Some(effort) = req
                .effort
                .as_deref()
                .map(str::trim)
                .filter(|e| !e.is_empty())
            {
                body["variant"] = json!(effort);
            }
            body
        }
        ApiFlavor::V2 => {
            let mut files = Vec::new();
            for raw in &req.images {
                let (mime, data) = crate::engine::images::load_image(raw, &req.workspace)?;
                files.push(json!({
                    "uri": format!("data:{mime};base64,{data}"),
                    "source": { "type": "inline" },
                }));
            }
            let mut body = json!({ "text": req.prompt });
            if !files.is_empty() {
                body["files"] = Value::Array(files);
            }
            body
        }
    };
    let path = match server.api {
        ApiFlavor::V1 => format!("/session/{session_id}/prompt_async"),
        ApiFlavor::V2 => format!("/api/session/{session_id}/prompt"),
    };

    server.prepare_request(reqwest::Method::POST, &path, Some(directory), Some(body))
}

// The server interrupt API addresses a whole session. Once its alias has
// transferred, a delayed cancellation must never target the next turn.
pub(super) async fn interrupt_owned(
    core: &TurnCore,
    server: &ServerHandle,
    directory: &str,
    session_id: &str,
    killed: &AtomicBool,
) -> bool {
    let owns_session = core.registry.get(session_id).is_some_and(|entry| {
        entry.run_id == core.run_id && std::ptr::eq(entry.killed.as_ref(), killed)
    });
    // Leave time for local cleanup before the registry's forced abort.
    owns_session
        && matches!(
            tokio::time::timeout(
                Duration::from_secs(3),
                interrupt_session(server, directory, session_id)
            )
            .await,
            Ok(Ok(()))
        )
}

pub(super) async fn stop(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    server: &ServerHandle,
    directory: &str,
    session_id: &str,
    killed: &AtomicBool,
) {
    if interrupt_owned(core, server, directory, session_id, killed).await {
        view.confirm_remote();
        return;
    }
    core.dispatch_event(
        state,
        EngineEvent::Error("CCGUI_OPENCODE_STOP_UNCONFIRMED".into()),
    );
}

pub(super) async fn prompt(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    lifecycle: &OpencodeServerState,
    server: &ServerHandle,
    directory: &str,
    session_id: &str,
    req: &SendRequest,
    killed: &AtomicBool,
) -> Result<bool, String> {
    let request = prepare_prompt(server, directory, session_id, req)?;
    // Image reads may race Stop. Until submission starts, there is nothing
    // owned by this turn to abort on the server.
    if killed.load(Ordering::SeqCst) {
        return Ok(false);
    }
    // The POST may reach the child even if the task is cancelled before
    // reqwest sees any response. The managed generation retains the record.
    view.remote = lifecycle.begin_submission(directory, session_id, &core.run_id)?;
    let error = tokio::select! {
        biased;
        result = request.send() => match result {
            Ok(response) => {
                let status = response.status();
                if status.is_success() {
                    return Ok(true);
                }
                // Validation, authorization and session conflicts occur before
                // admission. A server-side failure may follow admission.
                if matches!(status.as_u16(), 400 | 401 | 403 | 404 | 409 | 422) {
                    view.confirm_remote();
                }
                return Err(format!("opencode 任务下发失败 ({status})"));
            }
            Err(e) if e.is_connect() || e.is_builder() => {
                view.confirm_remote();
                return Err(format!("opencode 任务下发失败:{}", e.without_url()));
            }
            Err(e) => Some(e),
        },
        _ = wait_for_stop(killed) => None,
    };
    // A timeout or dropped connection can hide a successful submission.
    // Do not retry the prompt. Interrupt it before releasing the session.
    stop(core, state, view, server, directory, session_id, killed).await;
    match error {
        Some(error) if !state.saw_error => Err(format!(
            "CCGUI_OPENCODE_RECEIPT_LOST: {}",
            error.without_url()
        )),
        _ => Ok(false),
    }
}
