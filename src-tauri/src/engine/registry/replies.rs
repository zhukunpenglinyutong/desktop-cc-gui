use super::*;

use tokio::io::AsyncWriteExt;
impl ProcessRegistry {
    /// 注册答题命令需要等待的 JSON-RPC 回复，并按运行 id 隔离 app-server 连接。
    pub(crate) fn register_pending_rpc_reply(
        &self,
        run_id: &str,
        request_id: &str,
    ) -> Result<oneshot::Receiver<Result<Value, String>>, String> {
        let (sender, receiver) = oneshot::channel();
        let mut pending = self
            .1
            .lock()
            .map_err(|_| "pending RPC reply state is poisoned".to_string())?;
        let key = (run_id.to_string(), request_id.to_string());
        if pending.contains_key(&key) {
            return Err("a reply is already pending for this RPC request".to_string());
        }
        pending.insert(key, sender);
        Ok(receiver)
    }

    /// 处理 app-server 读取循环收到的回复。
    pub(crate) fn resolve_pending_rpc_reply(
        &self,
        run_id: &str,
        request_id: &str,
        result: Result<Value, String>,
    ) -> bool {
        match self.take_pending_rpc_reply(run_id, request_id) {
            Some(sender) => sender.send(result).is_ok(),
            None => false,
        }
    }

    pub(in crate::engine) fn take_pending_rpc_reply(
        &self,
        run_id: &str,
        request_id: &str,
    ) -> Option<oneshot::Sender<Result<Value, String>>> {
        self.1.lock().ok()?.remove(&(run_id.into(), request_id.into()))
    }

    /// 移除写入失败或等待超时的答题请求。
    pub(crate) fn remove_pending_rpc_reply(&self, run_id: &str, request_id: &str) {
        if let Ok(mut pending) = self.1.lock() {
            pending.remove(&(run_id.to_string(), request_id.to_string()));
        }
    }

    /// app-server 回合在回复前结束时，唤醒仍在等待的答题命令。
    pub(crate) fn settle_pending_rpc_replies(&self, run_id: &str) {
        self.reject_pending_rpc_replies(run_id, "Codex turn ended before the answer was acknowledged");
    }

    pub(in crate::engine) fn reject_pending_rpc_replies(&self, run_id: &str, reason: &str) {
        let pending = match self.1.lock() {
            Ok(mut pending) => {
                let keys: Vec<_> = pending
                    .keys()
                    .filter(|(pending_run, _)| pending_run.as_str() == run_id)
                    .cloned()
                    .collect();
                keys.into_iter()
                    .filter_map(|key| pending.remove(&key))
                    .collect::<Vec<_>>()
            }
            Err(_) => return,
        };
        for sender in pending {
            let _ = sender.send(Err(reason.to_string()));
        }
    }

    pub(crate) async fn answer_tool_permission(
        &self,
        run_id: &str,
        request_id: String,
        answer: Option<&Value>,
    ) -> Result<(), String> {
        let allow = match answer {
            None => false,
            Some(value) if *value == serde_json::json!({ "decision": "allow" }) => true,
            Some(_) => return Err("invalid tool permission decision".into()),
        };
        let sender = self
            .5
            .lock()
            .map_err(|_| "tool permission state is poisoned".to_string())?
            .get(run_id)
            .cloned()
            .ok_or_else(|| "tool permission request has ended".to_string())?;
        let (reply, response) = oneshot::channel();
        sender
            .send(ToolPermissionDecision {
                request_id,
                allow,
                reply,
            })
            .await
            .map_err(|_| "tool permission request has ended".to_string())?;
        response
            .await
            .map_err(|_| "tool permission request has ended".to_string())?
    }

    /// Write one NDJSON control line to a live run's interactive stdin.
    /// Err when the run is unknown, its stdin is already closed, or the
    /// pipe refuses the write — a swallowed failure would leave the CLI
    /// parked while the caller believes the answer landed.
    // Capture the pipe before spawning a reply. A turn switch can retire its
    // run id while the previous frame still holds the write lock.
    pub(crate) fn write_line(
        &self,
        key: &str,
        line: String,
    ) -> impl std::future::Future<Output = Result<(), String>> + Send + 'static {
        let stdin = self.get(key).and_then(|entry| entry.stdin);
        async move {
            let stdin =
                stdin.ok_or_else(|| "the session is no longer accepting input".to_string())?;
            let mut guard = stdin.lock().await;
            let handle = guard
                .as_mut()
                .ok_or_else(|| "the session's stdin is already closed".to_string())?;
            handle
                .write_all(line.as_bytes())
                .await
                .map_err(|e| format!("write to the session's stdin: {e}"))?;
            handle
                .write_all(b"\n")
                .await
                .map_err(|e| format!("write to the session's stdin: {e}"))
        }
    }

    /// Acquire the pipe first. On every poll (including after backpressure),
    /// serialize the actual write with both alias changes and task events.
    /// No synchronous guard survives a Pending, or the wait for an RPC reply.
    pub(crate) async fn write_claude_task_if_owned(
        &self,
        session_id: &str,
        expected: &ChildEntry,
        owner: &ClaudeTaskOwner,
        mut line: String,
    ) -> Result<(), String> {
        use std::pin::Pin;
        use std::task::Poll;
        use tokio::io::AsyncWrite;

        // A cancelled or failed short write must never leave an unterminated
        // request for a later writer to complete.
        struct Frame<'a> {
            pipe: &'a mut Option<tokio::process::ChildStdin>,
            partial: bool,
        }
        impl Drop for Frame<'_> {
            fn drop(&mut self) {
                if self.partial {
                    self.pipe.take();
                }
            }
        }

        let stdin = expected.stdin.as_ref().ok_or("the session is no longer accepting input")?;
        let mut guard = stdin.lock().await;
        let mut frame = Frame { pipe: &mut guard, partial: false };
        line.push('\n');
        let mut bytes = line.as_bytes();
        let matches = |entry: &ChildEntry| {
            entry.run_id == expected.run_id
                && entry.pid == expected.pid
                && Arc::ptr_eq(&entry.killed, &expected.killed)
                && entry.stdin.as_ref().is_some_and(|s| Arc::ptr_eq(s, stdin))
                && match (&entry.child, &expected.child) {
                    (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                    (None, None) => true,
                    _ => false,
                }
        };
        while !bytes.is_empty() {
            let written = std::future::poll_fn(|cx| {
                let ended = || Poll::Ready(Err("The CLI task has ended".to_string()));
                let Ok(map) = self.0.lock() else { return ended() };
                if !map.get(session_id).is_some_and(matches)
                    || !map.get(&expected.run_id).is_some_and(matches)
                    || expected.killed.load(std::sync::atomic::Ordering::SeqCst)
                {
                    return ended();
                }
                activity::with_claude_owner(&expected.run_id, owner, || {
                    let Some(handle) = frame.pipe.as_mut() else {
                        return Poll::Ready(Err("the session's stdin is already closed".into()));
                    };
                    Pin::new(handle).poll_write(cx, bytes)
                        .map_err(|e| format!("write to the session's stdin: {e}"))
                }).unwrap_or_else(ended)
            }).await?;
            if written == 0 {
                return Err("write to the session's stdin: failed to write whole buffer".into());
            }
            bytes = &bytes[written..];
            frame.partial = !bytes.is_empty();
        }
        Ok(())
    }

    /// Close a run's interactive stdin: the CLI treats EOF as the end of the
    /// session and exits once the current turn is done.
    pub(crate) fn close_stdin(&self, key: &str) {
        let Some(stdin) = self.get(key).and_then(|entry| entry.stdin) else {
            return;
        };
        tokio::spawn(async move {
            *stdin.lock().await = None;
        });
    }
    /// Hand a host-stream driver's interactive stdin to the registry. Those
    /// drivers spawn their own child (the entry has `child: None`), but an
    /// answer to a parked question still rides that child's stdin, so
    /// `write_line` has to find it. One run is keyed twice (run id + session
    /// alias) and the alias was cloned before the child existed: both copies
    /// get the same handle or answering by session id would miss.
    pub(crate) fn set_stdin(
        &self,
        key: &str,
        stdin: Arc<TokioMutex<Option<tokio::process::ChildStdin>>>,
    ) {
        if let Ok(mut map) = self.0.lock() {
            let Some(run_id) = map.get(key).map(|entry| entry.run_id.clone()) else {
                return;
            };
            for entry in map.values_mut().filter(|entry| entry.run_id == run_id) {
                entry.stdin = Some(Arc::clone(&stdin));
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn take_questions(&self, key: &str) -> Vec<String> {
        self.get(key)
            .map(|entry| entry.take_questions())
            .unwrap_or_default()
    }
}

impl ChildEntry {
    /// Drain and return the request ids of a run's pending questions.
    pub(crate) fn take_questions(&self) -> Vec<String> {
        let Ok(mut questions) = self.questions.lock() else {
            return Vec::new();
        };
        let ids: Vec<String> = questions.keys().cloned().collect();
        questions.clear();
        ids
    }
    /// Drain and return a run's parked plan-review contexts as
    /// (plan_id, revision, context): the native request dies with the run, so
    /// the settle path expires every record still open for approval.
    pub(crate) fn take_plans(&self) -> Vec<(String, i64, Value)> {
        let Ok(mut plans) = self.plans.lock() else {
            return Vec::new();
        };
        plans
            .drain()
            .map(|(plan_id, context)| {
                let revision = context.get("revision").and_then(Value::as_i64).unwrap_or(0);
                (plan_id, revision, context)
            })
            .collect()
    }
}
