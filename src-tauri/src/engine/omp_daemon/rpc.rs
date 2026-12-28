use super::*;

impl OmpDaemonClient {
    pub(super) async fn write_frame(&self, value: &Value) -> Result<(), String> {
        let bytes = encode_ndjson(value)?;
        let mut guard = self.stdin.lock().await;
        let handle = guard
            .as_mut()
            .ok_or_else(|| "OMP ACP daemon stdin is closed".to_string())?;
        handle
            .write_all(&bytes)
            .await
            .map_err(|error| format!("failed to write OMP ACP daemon request: {error}"))?;
        handle
            .flush()
            .await
            .map_err(|error| format!("failed to flush OMP ACP daemon request: {error}"))?;
        Ok(())
    }

    /// Send a JSON-RPC request and register a oneshot receiver for its reply.
    pub(super) async fn start_rpc(
        &self,
        method: &str,
        params: Value,
    ) -> Result<(String, oneshot::Receiver<Result<Value, AcpRpcError>>), String> {
        if !self.is_alive() {
            return Err(terminal_message(
                "OMP ACP daemon is not running".to_string(),
                &self.stderr_buf,
            ));
        }
        self.touch();
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let id_key = id.to_string();
        let (tx, rx) = oneshot::channel();
        lock_unpoisoned(&self.pending_rpcs).insert(id_key.clone(), tx);
        let frame = jsonrpc_request(id, method, params);
        if let Err(error) = self.write_frame(&frame).await {
            lock_unpoisoned(&self.pending_rpcs).remove(&id_key);
            return Err(error);
        }
        Ok((id_key, rx))
    }

    pub(super) fn cancel_pending_rpc(&self, id_key: &str) {
        lock_unpoisoned(&self.pending_rpcs).remove(id_key);
    }

    pub(super) async fn rpc_call(
        &self,
        method: &str,
        params: Value,
        deadline: Option<Duration>,
    ) -> Result<Value, String> {
        let (id_key, rx) = self.start_rpc(method, params).await?;
        let response = match deadline {
            Some(dur) => match timeout(dur, rx).await {
                Ok(res) => res,
                Err(_) => {
                    self.cancel_pending_rpc(&id_key);
                    return Err(format!(
                        "OMP ACP {method} timed out after {}s",
                        dur.as_secs()
                    ));
                }
            },
            None => rx.await,
        };
        match response {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(rpc_err)) => Err(format!("rpc:{}:{}", rpc_err.code, rpc_err.message)),
            Err(_) => Err(terminal_message(
                format!("OMP ACP daemon closed during {method}"),
                &self.stderr_buf,
            )),
        }
    }

    pub(super) async fn send_cancel(&self, session_id: &str) {
        let frame = jsonrpc_notification("session/cancel", json!({ "sessionId": session_id }));
        let _ = self.write_frame(&frame).await;
    }
}

/// Single stdout multiplexer loop for one `omp --mode acp` daemon process.
pub(super) async fn run_daemon_reader(
    stdout: ChildStdout,
    stdin: Arc<TokioMutex<Option<ChildStdin>>>,
    pending_rpcs: Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value, AcpRpcError>>>>>,
    active_turns: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<DaemonSessionEvent>>>>,
    alive: Arc<AtomicBool>,
    stderr_buf: Arc<Mutex<String>>,
) {
    let mut reader = BufReader::new(stdout);
    let mut line_buf = Vec::new();
    loop {
        line_buf.clear();
        match reader.read_until(b'\n', &mut line_buf).await {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        let line = String::from_utf8_lossy(&line_buf);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        match parse_acp_line(&value) {
            AcpLine::Response { id, result, error } => {
                let Some(key) = jsonrpc_id_key(&id) else {
                    continue;
                };
                let Some(tx) = lock_unpoisoned(&pending_rpcs).remove(&key) else {
                    continue;
                };
                let outcome = match error {
                    Some(err) => Err(err),
                    None => Ok(result.unwrap_or(Value::Null)),
                };
                let _ = tx.send(outcome);
            }
            AcpLine::Notification { method, params } if method == "session/update" => {
                if let Some(sid) = params.get("sessionId").and_then(Value::as_str) {
                    let sender = lock_unpoisoned(&active_turns).get(sid).cloned();
                    if let Some(tx) = sender {
                        let _ = tx.send(DaemonSessionEvent::Update(params));
                    }
                }
            }

            AcpLine::AgentRequest { id, method, params } => {
                route_agent_request(&active_turns, &stdin, id, method, params).await;
            }
            _ => {}
        }
    }

    // Daemon exited: mark dead, fail every pending RPC, and drop all active
    // session channels so every running turn settles promptly.
    alive.store(false, Ordering::SeqCst);
    let reason = terminal_message(
        "OMP ACP daemon exited unexpectedly".to_string(),
        &stderr_buf,
    );
    let mut pending = lock_unpoisoned(&pending_rpcs);
    for (_, tx) in pending.drain() {
        let _ = tx.send(Err(AcpRpcError {
            code: JSONRPC_INTERNAL_ERROR,
            message: reason.clone(),
        }));
    }
    lock_unpoisoned(&active_turns).clear();
}

async fn route_agent_request(
    active_turns: &Mutex<HashMap<String, mpsc::UnboundedSender<DaemonSessionEvent>>>,
    stdin: &TokioMutex<Option<ChildStdin>>,
    id: Value,
    method: String,
    params: Value,
) {
    let sid = params.get("sessionId").and_then(Value::as_str);
    let routed = sid
        .and_then(|s| lock_unpoisoned(active_turns).get(s).cloned())
        .is_some_and(|tx| {
            tx.send(DaemonSessionEvent::AgentRequest {
                id: id.clone(),
                method: method.clone(),
                params: params.clone(),
            })
            .is_ok()
        });

    if routed {
        return;
    }
    // Orphaned request (session already cancelled/closed):
    // reply immediately so the daemon never wedges.
    let reply = if method == ELICITATION_METHOD {
        jsonrpc_result_response(&id, json!({ "action": "cancel" }))
    } else if method == PERMISSION_METHOD {
        permission_cancelled(&id)
    } else {
        jsonrpc_error_response(
            &id,
            JSONRPC_INTERNAL_ERROR,
            "no active turn owns this session request",
        )
    };
    if let Ok(bytes) = encode_ndjson(&reply) {
        let mut guard = stdin.lock().await;
        if let Some(handle) = guard.as_mut() {
            let _ = handle.write_all(&bytes).await;
            let _ = handle.flush().await;
        }
    }
}
