use super::*;

/// Whether this turn starts a new DSH conversation or continues one.
///
/// `session/create` intentionally reuses a named Session only while it is
/// blank. Once that Session has a turn, it mints a new identity instead. An
/// existing conversation is resumed by `session/prompt`, so a stored id must
/// bypass create entirely.
#[derive(Debug, PartialEq)]
pub(super) enum SessionStart<'a> {
    Create,
    Resume(&'a str),
}

pub(super) fn session_start(session_id: Option<&str>) -> SessionStart<'_> {
    match session_id.map(str::trim).filter(|id| !id.is_empty()) {
        Some(session_id) => SessionStart::Resume(session_id),
        None => SessionStart::Create,
    }
}

/// Sessions with a ccgui run in flight, counted per id. "Send now" stops the
/// running turn and sends at once, but the stopped run only issues
/// `session/cancel` on its next poll. DSH leaves a prompt it admitted behind
/// a live turn in its queue, without a turn, once that turn is cancelled (it
/// latches the wake only for an already-aborted driver). So a send first
/// waits for the previous run on its session to finish.
static SESSION_RUNS: std::sync::LazyLock<std::sync::Mutex<HashMap<String, usize>>> =
    std::sync::LazyLock::new(Default::default);

pub(super) fn session_runs() -> std::sync::MutexGuard<'static, HashMap<String, usize>> {
    SESSION_RUNS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// One run's hold on [`SESSION_RUNS`], released on drop (return, abort or
/// panic alike).
pub(super) struct SessionRun(String);

impl SessionRun {
    /// Wait (bounded by [`PREVIOUS_RUN_WAIT`], cut short by a stop) until no
    /// other run holds `session_id`, then hold it.
    pub(super) async fn enter(session_id: &str, killed: &AtomicBool) -> Self {
        let deadline = tokio::time::Instant::now() + PREVIOUS_RUN_WAIT;
        loop {
            {
                // The idle check and acquisition must be atomic for concurrent sends.
                let mut runs = session_runs();
                if !runs.contains_key(session_id)
                    || killed.load(Ordering::SeqCst)
                    || tokio::time::Instant::now() >= deadline
                {
                    *runs.entry(session_id.to_string()).or_default() += 1;
                    return Self(session_id.to_string());
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

impl Drop for SessionRun {
    fn drop(&mut self) {
        let mut runs = session_runs();
        if let Some(count) = runs.get_mut(&self.0) {
            *count -= 1;
            if *count == 0 {
                runs.remove(&self.0);
            }
        }
    }
}

/// Read-only existence probe: `session/page` cut at `throughSeq: -1` returns
/// an empty page for a stored Session and `session/not-found` otherwise
/// (same contract from 0.1.2 through 0.2.2). Any other failure is left for
/// `session/prompt` to report.
pub(super) async fn session_missing(origin: &str, session_id: &str) -> bool {
    let probe = crate::dsh_host::host_call_rpc(
        origin,
        "session/page",
        json!({ "request": {
            "address": { "kind": "session", "sessionId": session_id },
            "throughSeq": -1,
            "maxMessages": 1,
        } }),
    )
    .await;
    matches!(probe, Err(error) if error.code == "session/not-found")
}

pub(super) async fn open_session(
    core: &TurnCore,
    state: &mut TurnState,
    req: &SendRequest,
    origin: &str,
    killed: &AtomicBool,
) -> Result<Option<String>, String> {
    // Workspace: registered by path so resumed sessions keep their identity.
    let workspace = host_call(
        origin,
        "workspace/create",
        json!({ "request": { "path": req.workspace.to_string_lossy() } }),
    )
    .await?
    .pointer("/workspace/workspaceId")
    .and_then(Value::as_str)
    .map(str::to_string)
    .ok_or("workspace/create 未返回 workspaceId")?;
    if killed.load(Ordering::SeqCst) {
        return Ok(None);
    }
    // Session continuity: codemoss passes back the native id it received via
    // the "session" event. DSH's `session/create` is a new-conversation API:
    // it reuses a named Session only while it is still blank, then mints a
    // replacement once a turn has started. `session/prompt` already resolves
    // (and resumes) an existing id, so calling create here would silently
    // switch conversations on every follow-up turn.
    let mut start = session_start(req.session_id.as_deref());
    if let SessionStart::Resume(session_id) = start {
        let missing = session_missing(origin, session_id).await;
        if killed.load(Ordering::SeqCst) {
            return Ok(None);
        }
        if missing {
            // 宿主已没有这个会话（数据被清、换了 host 地址）：prompt 会回
            // session/not-found，这段对话此后每轮都会失败。改开新会话并明说
            // 上下文没带过去，而不是让用户卡在报错里。
            core.dispatch_event(
                state,
                EngineEvent::Warn(
                    "DSH 中已找不到这段对话的原会话，已开启新会话，之前的上下文不会带入"
                        .to_string(),
                ),
            );
            start = SessionStart::Create;
        }
    }
    let session_id = match start {
        SessionStart::Resume(session_id) => session_id.to_string(),
        SessionStart::Create => host_call(
            origin,
            "session/create",
            json!({ "request": { "workspaceId": workspace } }),
        )
        .await?
        .pointer("/sessionId")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or("session/create 未返回 sessionId")?,
    };
    if killed.load(Ordering::SeqCst) {
        return Ok(None);
    }
    Ok(Some(session_id))
}
