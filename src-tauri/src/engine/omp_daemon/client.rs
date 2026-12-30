use super::*;

impl OmpDaemonClient {
    pub(super) async fn spawn_and_initialize(spec: OmpDaemonSpec) -> Result<Arc<Self>, String> {
        let client = Self::spawn(spec)?;
        // Initialize handshake once per daemon lifetime.
        let init = omp_initialize_params();
        if !elicitation_form_declared(&init) {
            client.shutdown_sync();
            return Err(
                "OMP ACP 守护进程握手缺少 clientCapabilities.elicitation.form 声明".to_string(),
            );
        }
        if let Err(error) = client
            .rpc_call("initialize", init, Some(DAEMON_INIT_TIMEOUT))
            .await
        {
            let message = terminal_message(error, &client.stderr_buf);
            client.shutdown_sync();
            return Err(format!("OMP ACP 守护进程初始化失败: {message}"));
        }
        Self::spawn_idle_reaper(&client);
        Ok(client)
    }

    fn spawn(spec: OmpDaemonSpec) -> Result<Arc<Self>, String> {
        let mut command = command_for_binary(&spec.bin);
        command.args(["--mode", "acp"]);
        if spec.auto_approve {
            command.arg("--auto-approve");
        }
        if let Some(tier) = spec.service_tier.as_deref() {
            command.args(["--service-tier", tier]);
        }
        if let Some(path) = spec.search_path.as_deref() {
            command.env("PATH", path);
        }
        for (key, value) in &spec.extra_env {
            command.env(key, value);
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        #[cfg(windows)]
        crate::engine::hide_console(&mut command);

        let mut child = command
            .spawn()
            .map_err(|error| format!("failed to spawn OMP ACP daemon ({}): {error}", spec.bin))?;
        let pid = child.id().unwrap_or(0);
        #[cfg(windows)]
        let tree_guard = crate::engine::job::assign_kill_on_close(&child);

        let (stdin, stdout, stderr) =
            match (child.stdin.take(), child.stdout.take(), child.stderr.take()) {
                (Some(stdin), Some(stdout), Some(stderr)) => (stdin, stdout, stderr),
                _ => {
                    let _ = child.start_kill();
                    return Err("OMP ACP daemon missing stdio pipe after spawn".to_string());
                }
            };

        let stdin = Arc::new(TokioMutex::new(Some(stdin)));
        let stderr_buf = spawn_stderr_capture(stderr);
        let pending_rpcs: Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value, AcpRpcError>>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let active_turns: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<DaemonSessionEvent>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let alive = Arc::new(AtomicBool::new(true));

        let client = Arc::new(Self {
            daemon_id: NEXT_DAEMON_ID.fetch_add(1, Ordering::Relaxed),
            spec,
            stdin: Arc::clone(&stdin),
            child: Mutex::new(Some(child)),
            pid,
            #[cfg(windows)]
            tree_guard: Mutex::new(tree_guard),
            stderr_buf: Arc::clone(&stderr_buf),
            next_id: AtomicU64::new(1),
            pending_rpcs: Arc::clone(&pending_rpcs),
            active_turns: Arc::clone(&active_turns),
            loaded_sessions: Mutex::new(HashMap::new()),
            setup_locks: Mutex::new(HashMap::new()),
            active_turn_count: AtomicUsize::new(0),
            draining: AtomicBool::new(false),
            alive: Arc::clone(&alive),
            reader_abort: Mutex::new(None),
            settling: Mutex::new(HashSet::new()),
            last_activity: Mutex::new(std::time::Instant::now()),
        });

        let reader_handle = tokio::spawn(run_daemon_reader(
            stdout,
            stdin,
            pending_rpcs,
            active_turns,
            alive,
            stderr_buf,
        ));
        *lock_unpoisoned(&client.reader_abort) = Some(reader_handle.abort_handle());

        Ok(client)
    }

    pub(crate) fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    pub(super) fn mark_draining(&self) {
        self.draining.store(true, Ordering::SeqCst);
    }

    pub(super) fn is_draining(&self) -> bool {
        self.draining.load(Ordering::SeqCst)
    }

    pub(super) fn drained(&self) -> bool {
        self.is_draining() && self.active_turn_count() == 0 && !self.has_any_settling()
    }

    pub(super) fn shutdown_if_drained(&self) {
        if self.drained() {
            self.shutdown_sync();
        }
    }

    pub(super) fn active_turn_count(&self) -> usize {
        self.active_turn_count.load(Ordering::SeqCst)
    }

    pub(super) fn has_active_turn(&self, session_id: &str) -> bool {
        lock_unpoisoned(&self.active_turns).contains_key(session_id) || self.is_settling(session_id)
    }

    /// Hand this daemon to a caller and refresh its idle clock; false once the
    /// idle reaper retired it. Both sides hold `last_activity`, so a daemon a
    /// caller just obtained is never reaped underneath it.
    pub(super) fn claim(&self) -> bool {
        let mut last = lock_unpoisoned(&self.last_activity);
        if !self.is_alive() {
            return false;
        }
        *last = std::time::Instant::now();
        true
    }

    pub(super) fn touch(&self) {
        *lock_unpoisoned(&self.last_activity) = std::time::Instant::now();
    }

    pub(super) fn is_settling(&self, session_id: &str) -> bool {
        lock_unpoisoned(&self.settling).contains(session_id)
    }

    pub(super) fn has_any_settling(&self) -> bool {
        !lock_unpoisoned(&self.settling).is_empty()
    }

    pub(super) fn has_loaded_session(&self, session_id: &str) -> bool {
        lock_unpoisoned(&self.loaded_sessions).contains_key(session_id)
    }

    /// True when `session_id` is currently loaded in this daemon and its
    /// transcript on disk no longer matches the size+mtime recorded when the
    /// daemon last touched it (e.g. edited externally or resumed from a CLI).
    pub(super) fn is_session_externally_modified(&self, session_id: &str) -> bool {
        let sessions = lock_unpoisoned(&self.loaded_sessions);
        let Some(meta) = sessions.get(session_id) else {
            return false;
        };
        match (&meta.session_file, &meta.session_file_stamp) {
            (Some(path), Some(expected)) => session_file_stamp(path).as_ref() != Some(expected),
            _ => false,
        }
    }
    /// Wait for a cancelled prompt on `session_id` that OMP is still ending.
    /// `Ok(false)`: the waiting send was stopped itself.
    pub(super) async fn wait_prompt_settled(
        &self,
        session_id: &str,
        killed: &AtomicBool,
    ) -> Result<bool, String> {
        let deadline = tokio::time::Instant::now() + PREVIOUS_TURN_SETTLE_TIMEOUT;
        while self.is_settling(session_id) {
            if killed.load(Ordering::SeqCst) {
                return Ok(false);
            }
            if tokio::time::Instant::now() >= deadline {
                return Err("该 OMP 会话的上一轮仍在停止中，请稍后再发送".to_string());
            }
            tokio::time::sleep(KILL_POLL).await;
        }
        Ok(true)
    }

    /// Keep listening for a prompt whose cancel OMP has not confirmed: the
    /// session stays busy (`has_active_turn`) until the response lands, the
    /// daemon exits, or [`CANCELLED_PROMPT_WATCH`] passes.
    pub(super) fn watch_cancelled_prompt(
        self: &Arc<Self>,
        session_id: &str,
        workspace: &Path,
        rpc_key: String,
        prompt_rx: oneshot::Receiver<Result<Value, AcpRpcError>>,
    ) {
        lock_unpoisoned(&self.settling).insert(session_id.to_string());
        let client = Arc::clone(self);
        let session_id = session_id.to_string();
        let workspace = workspace.to_path_buf();
        tokio::spawn(async move {
            if timeout(CANCELLED_PROMPT_WATCH, prompt_rx).await.is_err() {
                client.cancel_pending_rpc(&rpc_key);
            }
            client.restamp_after_cancel(&session_id, &workspace).await;
            lock_unpoisoned(&client.settling).remove(&session_id);
            client.touch();
            client.shutdown_if_drained();
        });
    }

    /// After a Stop whose cancel OMP answered: keeps the session settling
    /// while [`Self::restamp_after_cancel`] runs, so a send right after the
    /// Stop waits for the fresh stamp instead of reading a stale one.
    pub(super) fn settle_cancelled_transcript(
        self: &Arc<Self>,
        session_id: &str,
        workspace: &Path,
    ) {
        lock_unpoisoned(&self.settling).insert(session_id.to_string());
        let client = Arc::clone(self);
        let session_id = session_id.to_string();
        let workspace = workspace.to_path_buf();
        tokio::spawn(async move {
            client.restamp_after_cancel(&session_id, &workspace).await;
            lock_unpoisoned(&client.settling).remove(&session_id);
            client.touch();
            client.shutdown_if_drained();
        });
    }

    /// Re-stamps the transcript once OMP's aborted assistant line is its
    /// last entry; stops waiting after [`CANCELLED_TRANSCRIPT_SETTLE`] and
    /// stamps what is there.
    async fn restamp_after_cancel(&self, session_id: &str, workspace: &Path) {
        let known = lock_unpoisoned(&self.loaded_sessions)
            .get(session_id)
            .and_then(|meta| meta.session_file.clone());
        if let Some(path) =
            known.or_else(|| super::session::locate_session_file(workspace, session_id))
        {
            let deadline = tokio::time::Instant::now() + CANCELLED_TRANSCRIPT_SETTLE;
            while !ends_with_aborted_entry(&path) && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(TRANSCRIPT_POLL).await;
            }
        }
        self.refresh_session_file_stamp(session_id, workspace);
    }

    /// Exit after [`DAEMON_IDLE_EXIT`] without turns, so closing every OMP tab
    /// does not leave the process resident.
    fn spawn_idle_reaper(client: &Arc<Self>) {
        let weak = Arc::downgrade(client);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(IDLE_CHECK_INTERVAL).await;
                let Some(client) = weak.upgrade() else {
                    break;
                };
                if !client.is_alive() {
                    break;
                }
                let idle = {
                    let last = lock_unpoisoned(&client.last_activity);
                    let idle = client.active_turn_count() == 0
                        && lock_unpoisoned(&client.settling).is_empty()
                        && last.elapsed() >= DAEMON_IDLE_EXIT;
                    if idle {
                        client.alive.store(false, Ordering::SeqCst);
                    }
                    idle
                };
                if idle {
                    client.shutdown_sync();
                    break;
                }
            }
        });
    }

    pub(super) fn session_setup_lock(&self, session_id: &str) -> Arc<TokioMutex<()>> {
        let mut locks = lock_unpoisoned(&self.setup_locks);
        Arc::clone(
            locks
                .entry(session_id.to_string())
                .or_insert_with(|| Arc::new(TokioMutex::new(()))),
        )
    }

    pub(super) fn shutdown_sync(&self) {
        self.alive.store(false, Ordering::SeqCst);
        if let Some(abort) = lock_unpoisoned(&self.reader_abort).take() {
            abort.abort();
        }
        // Terminate the process tree BEFORE closing stdin: stdin EOF can cause
        // OMP to exit gracefully and append `custom/session_exit` pointing at
        // a stale in-memory leaf, whereas SIGKILL / Job Object close exits
        // without writing the transcript.
        #[cfg(windows)]
        {
            *lock_unpoisoned(&self.tree_guard) = None;
        }
        if let Some(mut child) = lock_unpoisoned(&self.child).take() {
            if self.pid > 0 {
                kill_process_group(self.pid);
            }
            let _ = child.start_kill();
        }
        if let Ok(mut guard) = self.stdin.try_lock() {
            *guard = None;
        }
        // Wake any remaining waiters so nothing hangs on shutdown.
        let mut pending = lock_unpoisoned(&self.pending_rpcs);
        for (_, tx) in pending.drain() {
            let _ = tx.send(Err(AcpRpcError {
                code: JSONRPC_INTERNAL_ERROR,
                message: "OMP ACP daemon stopped".to_string(),
            }));
        }
        lock_unpoisoned(&self.active_turns).clear();
    }
}

impl Drop for OmpDaemonClient {
    fn drop(&mut self) {
        self.shutdown_sync();
    }
}
