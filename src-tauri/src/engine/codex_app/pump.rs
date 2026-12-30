//! Single-reader NDJSON loop. Stop shares a single budget across the
//! interrupt request, its reply and the terminal notification.
use super::{
    approvals, non_blank, notifications::route, AppServer, Expect, Handled, TurnStarted, TurnView,
    CANCELLED, INTERRUPT_ID_TIMEOUT, INTERRUPT_SETTLE_TIMEOUT, PROVIDER_MISSING,
};
use crate::engine::qoder_session::{encode_ndjson, jsonrpc_id_key, jsonrpc_request, KILL_POLL};
use crate::engine::{read_line_capped, LineRead, TurnCore, TurnState, MAX_LINE_BYTES};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, ChildStdout};
use tokio::sync::Mutex as TokioMutex;
use tokio::time::{timeout, Instant};

#[derive(Default)]
struct StopWindow {
    since: Option<Instant>,
    interrupted: bool,
}

impl StopWindow {
    async fn poll_deadline(
        &mut self,
        server: &mut AppServer,
        deadline: Option<Instant>,
        target: Option<&TurnStarted>,
    ) -> Result<Instant, String> {
        // Ordinary handshakes have no turn to settle. Once compact
        // has been sent, its notification can race both Stop and ack.
        let Some(target) = target else {
            return Err(CANCELLED.to_string());
        };
        let since = *self.since.get_or_insert_with(Instant::now);
        let budget = if target.turn_id.is_some() {
            INTERRUPT_SETTLE_TIMEOUT
        } else {
            INTERRUPT_ID_TIMEOUT
        };
        let until = deadline.map_or(since + budget, |d| d.min(since + budget));
        // Codex ignores bare interrupt notifications. Send exactly
        // one RPC, then read through its reply to the terminal event.
        if let Some((thread_id, turn_id)) = target.interrupt_target().filter(|_| !self.interrupted)
        {
            self.interrupted = true;
            let request = server.request(
                "turn/interrupt",
                json!({ "threadId": thread_id, "turnId": turn_id }),
            );
            tokio::time::timeout_at(until, request)
                .await
                .map_err(|_| CANCELLED.to_string())??;
        }

        Ok(until)
    }
}

impl AppServer {
    pub(super) fn new(stdin: Arc<TokioMutex<Option<ChildStdin>>>, stdout: ChildStdout) -> Self {
        Self {
            stdin,
            stdout: BufReader::new(stdout),
            line_buf: Vec::new(),
            next_id: 1,
        }
    }

    pub(super) async fn write(&self, value: &Value) -> Result<(), String> {
        self.write_checked(value, None).await
    }

    pub(super) async fn write_checked(
        &self,
        value: &Value,
        killed: Option<&AtomicBool>,
    ) -> Result<(), String> {
        let bytes = encode_ndjson(value)?;
        let mut guard = self.stdin.lock().await;
        // A queued decision may have waited behind a question answer.
        if killed.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
            return Err(CANCELLED.to_string());
        }
        let Some(stdin) = guard.as_mut() else {
            return Err("codex stdin is already closed".to_string());
        };
        stdin
            .write_all(&bytes)
            .await
            .map_err(|error| format!("codex stdin write failed: {error}"))?;
        stdin
            .flush()
            .await
            .map_err(|error| format!("codex stdin flush failed: {error}"))
    }

    /// Send a request and return the id key its reply will carry.
    pub(super) async fn request(&mut self, method: &str, params: Value) -> Result<String, String> {
        self.request_checked(method, params, None).await
    }

    pub(super) async fn request_checked(
        &mut self,
        method: &str,
        params: Value,
        killed: Option<&AtomicBool>,
    ) -> Result<String, String> {
        let id = self.next_id;
        self.next_id += 1;
        self.write_checked(&jsonrpc_request(id, method, params), killed)
            .await?;
        Ok(id.to_string())
    }

    /// Read until this pump's expectation is met.
    ///
    /// `Ok(Some(result))` is the awaited reply; `Ok(None)` means the turn ended
    /// first — a fast turn can finish before its `turn/start` reply is read, and
    /// the turn pump ends on `turn/completed` rather than on any reply. Lines
    /// are classified locally (method+id is a server→client request, method
    /// alone a notification, id alone a reply) because codex speaks plain
    /// JSON-RPC, unlike the ACP framing the sibling drivers parse. A `None`
    /// deadline reads on until the expectation, the CLI's EOF, or a kill.
    pub(super) async fn pump(
        &mut self,
        label: &str,
        expect: Expect<'_>,
        deadline: impl Into<Option<Instant>>,
        killed: &AtomicBool,
        mut interrupt: Option<&mut TurnStarted>,
        (core, state, view): (&TurnCore, &mut TurnState, &mut TurnView),
    ) -> Result<Option<Value>, String> {
        let mut stop = StopWindow::default();
        let deadline: Option<Instant> = deadline.into();
        loop {
            let mut wait_until = deadline;
            if killed.load(Ordering::SeqCst) {
                // Stop accepting decisions immediately, even while waiting for
                // the interrupt acknowledgement. Settle expires the cards.
                view.approvals.take();
                view.end_usage();

                wait_until = Some(
                    stop.poll_deadline(self, deadline, interrupt.as_deref())
                        .await?,
                );
            }
            // Poll in short slices instead of blocking on the socket, so a kill
            // is honored within KILL_POLL rather than at the next line.
            let remaining = wait_until.map(|until| until.saturating_duration_since(Instant::now()));
            if remaining == Some(Duration::ZERO) {
                return Err(if stop.since.is_some() {
                    CANCELLED.to_string()
                } else {
                    format!("{label} timed out")
                });
            }

            let Some(value) = self
                .read_frame(label, remaining, expect, killed, (core, state, view))
                .await?
            else {
                continue;
            };
            // Stop can race a frame already being read, including the start
            // acknowledgement. Do not release queued reports after cancellation.
            if killed.load(Ordering::SeqCst) {
                view.end_usage();
                if interrupt.is_none() {
                    return Err(CANCELLED.into());
                }
            }
            let id = value.get("id").filter(|id| !id.is_null());
            if value.get("method").is_none() {
                // 当前 pump 可能在等待另一个请求或回合结束，因此也要转发未匹配的
                // 回复；答题命令等待的 turn/steer 确认由这个循环读取 stdout。
                let expected = matches!(expect, Expect::Reply(key) | Expect::StartReply(key)
                    if jsonrpc_id_key(id.unwrap_or(&Value::Null)).as_deref() == Some(key));
                // A compact turn can start before its empty acknowledgement.
                // Stay in this pump once Stop has begun. Returning on an ack
                // would restart the time budget or send a second interrupt.
                if !expected || stop.since.is_some() {
                    let _ = route(core, state, view, &value);
                    continue;
                }

                return rpc_result(label, &value).map(Some);
            }
            if id.is_none()
                && value["method"] == "turn/started"
                && (interrupt.is_some() || matches!(expect, Expect::StartReply(_)))
                && !super::notifications::is_foreign_thread(view, &value["params"])
                && !super::notifications::conflicting_turn_ids(&value["params"])
                && view
                    .thread_id
                    .as_deref()
                    .is_some_and(|id| value["params"]["threadId"] == id)
                && view.turn_id.is_none()
            {
                if let Some(turn) = non_blank(value.pointer("/params/turn/id")) {
                    // Compact may learn its id on either side of the empty
                    // ack. Stop still needs the id even after usage is closed.
                    view.confirm_usage(core, state, Some(turn));
                    if let Some(target) = interrupt.as_deref_mut() {
                        target.turn_id.clone_from(&view.turn_id);
                    }
                }
            }
            match route(core, state, view, &value) {
                Handled::Ended => return Ok(None),
                // Only a request (method + id) expects a response; a
                // notification that routed to an answer has no peer waiting.
                Handled::Answer(frame) if id.is_some() => self.write(&frame).await?,
                // Parked (the user answers later) or nothing to do.
                _ => {}
            }
        }
    }

    /// A partial line, a banner or an approval action leaves this pump live.
    async fn read_frame(
        &mut self,
        label: &str,
        remaining: Option<Duration>,
        expect: Expect<'_>,
        killed: &AtomicBool,
        (core, state, view): (&TurnCore, &mut TurnState, &mut TurnView),
    ) -> Result<Option<Value>, String> {
        let read = timeout(
            remaining.map_or(KILL_POLL, |remaining| remaining.min(KILL_POLL)),
            read_line_capped(&mut self.stdout, &mut self.line_buf),
        );
        // A parked request blocks the server, not this pump. Keep reading
        // sibling requests, cancellations and partial lines while waiting.
        let received = if let Some(approvals) = view.approvals.as_mut() {
            // Expiration cannot starve under continuous output. Read any
            // buffered withdrawals or patch updates before a queued click.
            // A request arriving before turn/start is acknowledged can be
            // displayed, but must wait for a matching turn id to proceed.
            let result = tokio::select! {
                biased;
                Some(expired) = approvals.expiration(state) => Err(expired),
                line = read => Ok(line),
                Some(answer) = approvals.decisions.recv(), if matches!(expect, Expect::Turn) => {
                    Err(approvals::Action::Answer(answer))
                }
            };
            match result {
                Ok(line) => line,
                Err(action) => {
                    approvals.resolve(action, self, core, state, killed).await?;
                    return Ok(None);
                }
            }
        } else {
            read.await
        };
        let line = match received {
            // Idle tick with no complete line yet.
            Err(_) => return Ok(None),
            Ok(Err(error)) => return Err(format!("{label}: reading codex stdout: {error}")),
            Ok(Ok(LineRead::Eof)) => {
                return Err(format!("{label}: the codex app-server closed stdout"))
            }
            Ok(Ok(LineRead::TooLong)) => {
                // Mirrors the host reader's own terminal message: a line
                // this large is a stuck CLI, not an event.
                return Err(format!(
                    "codex emitted a line over {} MiB without a newline; run terminated",
                    MAX_LINE_BYTES / (1024 * 1024),
                ));
            }
            Ok(Ok(LineRead::Line(line))) => line,
        };
        let text = String::from_utf8_lossy(&line);
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            // Not JSON-RPC at all (a stray banner): nothing to answer, and
            // no peer is blocked on it.
            return Ok(None);
        };

        Ok(Some(value))
    }
}

fn rpc_result(method: &str, value: &Value) -> Result<Value, String> {
    if let Some(error) = value.get("error") {
        if method == "thread/resume" && error["data"]["type"] == "modelProviderNotConfigured" {
            if let Some(provider) = non_blank(error.pointer("/data/modelProvider")) {
                return Err(format!("{PROVIDER_MISSING}{provider}"));
            }
        }
        // Label-free so `terminal_message` surfaces the CLI's own
        // words instead of this driver's.
        return Err(format!(
            "rpc:{}:{}",
            error.get("code").and_then(Value::as_i64).unwrap_or(0),
            error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("codex reported an error"),
        ));
    }

    Ok(value.get("result").cloned().unwrap_or(Value::Null))
}
