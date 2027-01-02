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

/// Formal OpenCode 2.x (`2.2.5`, `2.4.0`) `/api/session/:id/prompt` flattens
/// `PromptInput.Prompt.fields` into the top-level body (`{ "text", "files"? }`).
/// 1.18.32's experimental nested `prompt` wrapper is only used by clients that
/// select its `/api/*` surface; `probe()` keeps that dual-surface release on V1.
pub(super) fn v2_prompt_payload(text: &str, files: Vec<Value>) -> Value {
    let mut body = json!({ "text": text });
    if !files.is_empty() {
        body["files"] = Value::Array(files);
    }
    body
}

fn prepare_prompt(
    server: &ServerHandle,
    directory: &str,
    session_id: &str,
    req: &SendRequest,
) -> Result<(String, reqwest::RequestBuilder), String> {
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
            v2_prompt_payload(&req.prompt, files)
        }
    };
    let path = match server.api {
        ApiFlavor::V1 => format!("/session/{session_id}/prompt_async"),
        ApiFlavor::V2 => format!("/api/session/{session_id}/prompt"),
    };

    let request =
        server.prepare_request(reqwest::Method::POST, &path, Some(directory), Some(body))?;
    Ok((path, request))
}

// The server interrupt API addresses a whole session. Once its alias has
// transferred, a delayed cancellation must never target the next turn.
pub(super) async fn stop(
    core: &TurnCore,
    state: &mut TurnState,
    server: &ServerHandle,
    directory: &str,
    session_id: &str,
    killed: &AtomicBool,
) {
    let owns_session = core.registry.get(session_id).is_some_and(|entry| {
        entry.run_id == core.run_id && std::ptr::eq(entry.killed.as_ref(), killed)
    });
    // Leave time for local cleanup before the registry's forced abort.
    if owns_session
        && matches!(
            tokio::time::timeout(
                Duration::from_secs(3),
                interrupt_session(server, directory, session_id)
            )
            .await,
            Ok(Ok(()))
        )
    {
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
    server: &ServerHandle,
    directory: &str,
    session_id: &str,
    req: &SendRequest,
    killed: &AtomicBool,
) -> Result<bool, String> {
    let (path, request) = prepare_prompt(server, directory, session_id, req)?;
    // Image reads may race Stop. Until submission starts, there is nothing
    // owned by this turn to abort on the server.
    if killed.load(Ordering::SeqCst) {
        return Ok(false);
    }
    let error = tokio::select! {
        biased;
        result = request.send() => match result {
            Ok(response) => {
                // A definite rejection (e.g. session busy) is not our turn.
                return ServerHandle::check_post_response(&path, response).await
                    .map(|()| true)
                    .map_err(|e| format!("opencode 任务下发失败:{e}"));
            }
            Err(e) if e.is_connect() || e.is_builder() => {
                return Err(format!("opencode 任务下发失败:{e}"));
            }
            Err(e) => Some(e),
        },
        _ = wait_for_stop(killed) => None,
    };
    // A timeout or dropped connection can hide a successful submission.
    // Do not retry the prompt. Interrupt it before releasing the session.
    stop(core, state, server, directory, session_id, killed).await;
    match error {
        Some(error) if !state.saw_error => Err(format!(
            "CCGUI_OPENCODE_RECEIPT_LOST: {}",
            error.without_url()
        )),
        _ => Ok(false),
    }
}
