//! Single-flight ACP routing. The per-request timers and reply belong to
//! one RPC. Partial line bytes stay on AcpProcess across read timeouts.
use super::{
    is_session_progress, jsonrpc_id_key, jsonrpc_request, parse_acp_line, parse_jsonrpc_line,
    AcpLine, AcpProcess, AcpRpcError, LineRouter, QoderLoginWatch, CANCELLED,
    CANCEL_SETTLE_TIMEOUT, KILL_POLL, OAUTH_LOGIN_TIMEOUT_MESSAGE, PROMPT_TRAILING_CAP,
    PROMPT_TRAILING_IDLE,
};
use crate::engine::{read_line_capped, LineRead, MAX_LINE_BYTES};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::time::{timeout, Instant};

struct PendingRpc<'a> {
    method: &'a str,
    expected_key: String,
    deadline: Option<Instant>,
    oauth_deadline: Option<Instant>,
    cancel_sent_at: Option<Instant>,
    // The first prompt result is final, but notifications can follow it.
    settled: Option<(Value, Instant)>,
}

impl PendingRpc<'_> {
    fn accept_response(
        &mut self,
        id: &Value,
        result: Option<Value>,
        error: Option<AcpRpcError>,
    ) -> Result<Option<Value>, String> {
        if self.settled.is_some() || jsonrpc_id_key(id).as_deref() != Some(&self.expected_key) {
            return Ok(None);
        }
        if let Some(error) = error {
            return Err(format!(
                "rpc:{}:{}: {}",
                error.code, self.method, error.message
            ));
        }
        let result = result.unwrap_or(Value::Null);
        if self.method != "session/prompt" {
            return Ok(Some(result));
        }
        self.settled = Some((result, Instant::now() + PROMPT_TRAILING_CAP));
        Ok(None)
    }

    fn next_wait(&mut self, process: &AcpProcess) -> Result<Duration, String> {
        let now = Instant::now();
        if let Some((_, until)) = &self.settled {
            return Ok(PROMPT_TRAILING_IDLE.min(until.saturating_duration_since(now)));
        }
        if self.method == "session/prompt"
            && self.cancel_sent_at.is_none()
            && process.qoder_login == QoderLoginWatch::NoticeSeen
            && *self
                .oauth_deadline
                .get_or_insert_with(|| now + process.oauth_login_timeout())
                <= now
        {
            return Err(OAUTH_LOGIN_TIMEOUT_MESSAGE.to_string());
        }
        let remaining = self
            .deadline
            .map(|until| until.saturating_duration_since(now));
        if remaining == Some(Duration::ZERO) {
            return Err(format!("{} timed out", self.method));
        }
        Ok(remaining.map_or(KILL_POLL, |remaining| remaining.min(KILL_POLL)))
    }

    async fn interrupt(
        &mut self,
        process: &mut AcpProcess,
        session: Option<&str>,
        cancel_frames: &mut (dyn FnMut() -> Vec<Value> + Send),
    ) -> Result<(), String> {
        match (self.cancel_sent_at, session) {
            (None, Some(session_id)) => {
                // Per ACP prompt-turn cancellation spec, reply `cancelled` to
                // every pending permission request before/alongside `session/cancel`.
                for frame in cancel_frames() {
                    let _ = process.write_line(&frame).await;
                }
                let _ = process
                    .notify("session/cancel", json!({ "sessionId": session_id }))
                    .await;
                self.cancel_sent_at = Some(Instant::now());
            }
            (None, None) => return Err(CANCELLED.to_string()),
            (Some(sent), _) if sent.elapsed() > CANCEL_SETTLE_TIMEOUT => {
                return Err(CANCELLED.to_string());
            }
            (Some(_), _) => {}
        }
        Ok(())
    }
}

enum ReadStep {
    Frame(AcpLine),
    Retry,
    Settled(Value),
}

impl AcpProcess {
    /// The read loop behind [`AcpProcess::request`]: session/update
    /// notifications stream through `router`, which answers an agent request
    /// by returning the frame to write — or returns `None` when the driver
    /// answers it out of band (a question parked for the user).
    ///
    /// The read wait is capped at KILL_POLL so an interrupt lands even
    /// mid-handshake: with a `cancel_session_id` (prompt phase) the loop
    /// first sends session/cancel and grants the CLI CANCEL_SETTLE_TIMEOUT to
    /// answer typed; without one the call aborts immediately. A `None`
    /// timeout waits as long as the CLI keeps the request open.
    pub(crate) async fn routed(
        &mut self,
        method: &str,
        params: Value,
        timeout_dur: impl Into<Option<Duration>>,
        killed: &AtomicBool,
        cancel_session_id: Option<&str>,
        router: &mut LineRouter<'_>,
    ) -> Result<Value, String> {
        let mut no_cancel_frames = Vec::new;
        self.routed_with_cancel(
            method,
            params,
            timeout_dur,
            killed,
            cancel_session_id,
            router,
            &mut no_cancel_frames,
        )
        .await
    }

    /// Same as [`Self::routed`], plus a hook that supplies JSON-RPC frames
    /// (such as `cancelled` replies for pending `session/request_permission`
    /// requests) to emit right when `session/cancel` is triggered.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn routed_with_cancel(
        &mut self,
        method: &str,
        params: Value,
        timeout_dur: impl Into<Option<Duration>>,
        killed: &AtomicBool,
        cancel_session_id: Option<&str>,
        router: &mut LineRouter<'_>,
        cancel_frames: &mut (dyn FnMut() -> Vec<Value> + Send),
    ) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        self.write_frame(&jsonrpc_request(id, method, params), Some(killed))
            .await?;
        let mut pending = PendingRpc {
            method,
            expected_key: id.to_string(),
            deadline: timeout_dur.into().map(|limit| Instant::now() + limit),
            oauth_deadline: None,
            cancel_sent_at: None,
            settled: None,
        };
        loop {
            if killed.load(Ordering::SeqCst) {
                pending
                    .interrupt(self, cancel_session_id, cancel_frames)
                    .await?;
            }
            match self.read_step(&mut pending).await? {
                ReadStep::Retry => continue,
                ReadStep::Settled(result) => return Ok(result),
                ReadStep::Frame(AcpLine::Response { id, result, error }) => {
                    if let Some(reply) = pending.accept_response(&id, result, error)? {
                        return Ok(reply);
                    }
                }
                ReadStep::Frame(other) => {
                    self.route_event(method, cancel_session_id, &other, router)
                        .await?;
                }
            }
        }
    }

    async fn read_step(&mut self, pending: &mut PendingRpc<'_>) -> Result<ReadStep, String> {
        let wait = pending.next_wait(self)?;
        if wait.is_zero() {
            if let Some((reply, _)) = pending.settled.take() {
                return Ok(ReadStep::Settled(reply));
            }
        }
        let previous_len = self.line_buf.len();
        let read = timeout(wait, read_line_capped(&mut self.reader, &mut self.line_buf)).await;
        let method = pending.method;
        let bytes = match read {
            Ok(Ok(LineRead::Line(bytes))) => bytes,
            Ok(Ok(LineRead::TooLong)) => {
                return Err(format!(
                    "{method} emitted a line over {} MiB without a newline; run terminated",
                    MAX_LINE_BYTES / (1024 * 1024),
                ))
            }
            _ if pending.settled.is_some() => {
                let (reply, _) = pending.settled.take().expect("checked above");
                return Ok(ReadStep::Settled(reply));
            }
            Ok(Ok(LineRead::Eof)) => return Err(format!("{method} ended: ACP stdout closed")),
            Ok(Err(error)) => return Err(format!("{method} stdout error: {error}")),
            Err(_) => {
                // A login notice may be printed without a terminating newline.
                if self.line_buf.len() != previous_len {
                    self.qoder_login.observe_stdout(&self.line_buf);
                }
                return Ok(ReadStep::Retry);
            }
        };
        self.qoder_login.observe_stdout(&bytes);
        let text = String::from_utf8_lossy(&bytes);
        let Some(value) = parse_jsonrpc_line(text.trim()) else {
            return Ok(ReadStep::Retry);
        };
        Ok(ReadStep::Frame(parse_acp_line(value)))
    }

    async fn route_event(
        &mut self,
        method: &str,
        cancel_session_id: Option<&str>,
        line: &AcpLine,
        router: &mut LineRouter<'_>,
    ) -> Result<(), String> {
        if method == "session/prompt"
            && self.qoder_login != QoderLoginWatch::Inactive
            && cancel_session_id.is_some_and(|id| is_session_progress(line, id))
        {
            // The CLI accepted this turn, even if another login banner follows.
            self.qoder_login = QoderLoginWatch::Inactive;
        }
        if let Some(response) = router(line) {
            self.write_line(&response).await?;
        }
        Ok(())
    }
}
