use super::*;

impl OmpDaemonState {
    /// Return the live daemon matching `spec`, spawning or gracefully rotating
    /// when none is alive or the launch fingerprint drifted.
    pub(super) async fn ensure_daemon(&self, spec: &OmpDaemonSpec) -> Result<DaemonLease, String> {
        if let Some(client) = self.matching_live_client(spec) {
            return Ok(client);
        }
        let _guard = self.ensure.lock().await;
        if let Some(client) = self.matching_live_client(spec) {
            return Ok(client);
        }

        self.retire_current();
        let client = OmpDaemonClient::spawn_and_initialize(spec.clone()).await?;
        let lease = DaemonLease::new(&client);
        lock_unpoisoned(&self.holder).current = Some(client);
        Ok(lease)
    }

    /// A binary replacement leaves the launch fingerprint unchanged. Wait
    /// for any cold start to publish before detaching the old generation.
    pub(crate) async fn retire_after_update(&self) {
        let _guard = self.ensure.lock().await;
        self.retire_current();
    }

    /// Called under ensure. Move the old daemon atomically, so a reply can
    /// always find the daemon that issued its question, even during rotation.
    fn retire_current(&self) {
        let idle_draining = {
            let mut holder = lock_unpoisoned(&self.holder);
            if let Some(old) = holder.current.take() {
                old.mark_draining();
                holder.draining.push(old);
            }
            let mut idle = Vec::new();
            holder.draining.retain(|client| {
                if !client.is_alive() {
                    return false;
                }
                if client.drained() {
                    idle.push(Arc::clone(client));
                    return false;
                }
                true
            });
            idle
        };
        for client in idle_draining {
            client.shutdown_sync();
        }
    }

    /// True while the current daemon is alive and running at least one turn.
    fn current_is_busy(&self) -> bool {
        let holder = lock_unpoisoned(&self.holder);
        holder
            .current
            .as_ref()
            .is_some_and(|client| client.is_alive() && client.active_turn_count() > 0)
    }

    /// Make `owner` the only daemon holding `session_id`: a session loaded in
    /// two `omp --mode acp` processes forks its transcript (both append to the
    /// same file). Idle copies elsewhere are closed; a turn still running on
    /// this session in another (draining) daemon refuses the move instead of
    /// racing it.
    pub(crate) async fn release_session_elsewhere(
        &self,
        session_id: &str,
        owner: &Arc<OmpDaemonClient>,
    ) -> Result<(), String> {
        let others: Vec<Arc<OmpDaemonClient>> = {
            let holder = lock_unpoisoned(&self.holder);
            holder
                .current
                .iter()
                .chain(holder.draining.iter())
                .filter(|client| !Arc::ptr_eq(client, owner) && client.is_alive())
                .cloned()
                .collect()
        };
        for client in others {
            if client.has_active_turn(session_id) {
                return Err(
                    "该 OMP 会话的上一轮仍在旧守护进程中运行，请等待本轮结束或先停止后再发送"
                        .to_string(),
                );
            }
            self.release_idle_session(&client, session_id).await?;
        }
        Ok(())
    }

    pub(super) fn matching_live_client(&self, spec: &OmpDaemonSpec) -> Option<DaemonLease> {
        let holder = lock_unpoisoned(&self.holder);
        let client = holder.current.as_ref()?;
        (client.spec == *spec && client.claim()).then(|| DaemonLease::new(client))
    }

    /// Write a JSON-RPC reply for a parked elicitation or permission ask to
    /// the exact daemon instance that issued it (even if that daemon is
    /// currently draining after a config rotation). We intentionally never
    /// attach the shared daemon stdin to `ProcessRegistry::set_stdin`, because
    /// `TurnCore::dispatch(Done)` calls `close_stdin` on turn completion.
    pub(crate) async fn answer_parked_question(
        &self,
        parked: &Value,
        run_id: &str,
        request_id: String,
        frame: Value,
        answered: bool,
    ) -> Result<(), String> {
        let daemon_id = parked
            .get("daemonId")
            .and_then(Value::as_u64)
            .ok_or_else(|| "OMP ACP question context missing daemonId".to_string())?;
        let target = {
            let holder = lock_unpoisoned(&self.holder);
            holder
                .current
                .iter()
                .chain(holder.draining.iter())
                .find(|client| client.daemon_id == daemon_id && client.is_alive())
                .cloned()
        }
        .ok_or_else(|| "OMP ACP daemon for this question is no longer running".to_string())?;
        let sid = parked["sessionId"]
            .as_str()
            .ok_or("missing OMP session id")?;
        let sender = lock_unpoisoned(&target.active_turns)
            .get(sid)
            .cloned()
            .ok_or("OMP question is no longer pending")?;
        let (reply, response) = oneshot::channel();
        sender
            .send(DaemonSessionEvent::Answer {
                run_id: run_id.to_owned(),
                request_id,
                frame,
                answered,
                reply,
            })
            .map_err(|_| "OMP turn has ended")?;
        response.await.map_err(|_| "OMP turn has ended")?
    }

    /// Close a loaded session inside the daemon (tab closed) without
    /// disturbing the daemon or any active turn.
    pub(crate) async fn close_session(&self, session_id: &str) {
        let session_id = session_id.trim();
        if session_id.is_empty() {
            return;
        }
        self.cancel_prewarms(session_id);
        for client in self.live_clients() {
            // Closing a tab is best-effort. Never interrupt a running turn.
            let _ = self.release_idle_session(&client, session_id).await;
        }
    }

    fn cancel_prewarms(&self, session_id: &str) {
        lock_unpoisoned(&self.pending_prewarms).retain(|id| id.as_ref() != session_id);
        lock_unpoisoned(&self.editing_sessions).remove(session_id);
    }

    async fn release_idle_session(
        &self,
        client: &Arc<OmpDaemonClient>,
        session_id: &str,
    ) -> Result<(), String> {
        if client.is_session_externally_modified(session_id) {
            // Never append session_exit to an externally edited transcript.
            self.kill_idle_daemon_for_external_edit(client).await
        } else {
            client.close_idle_session(session_id).await
        }
    }

    /// An isolated resume needs exclusive ownership of the transcript. Stop
    /// can finish in the UI before the daemon has acknowledged cancellation.
    pub(crate) async fn release_for_send(
        &self,
        session_id: &str,
        killed: &AtomicBool,
    ) -> Result<(), String> {
        self.cancel_prewarms(session_id);
        for client in self.live_clients() {
            if !client.wait_prompt_settled(session_id, killed).await?
                || killed.load(Ordering::SeqCst)
            {
                return Err("OMP 发送已取消".into());
            }
            self.release_idle_session(&client, session_id).await?;
        }
        if killed.load(Ordering::SeqCst) {
            return Err("OMP 发送已取消".into());
        }
        Ok(())
    }

    /// Release `session_id` BEFORE opening its transcript for editing, and hold
    /// off background prewarm until editing finishes or the next send runs.
    ///
    /// OMP appends a `custom/session_exit` record pointing at its in-memory
    /// leaf when `session/close` runs. Closing *before* the editor reads the
    /// file ensures that record (if written) is part of the snapshot the
    /// editor sees and `expected_version` matches — and crucially that no
    /// `session/close` ever fires *after* the user writes the edited file,
    /// which would orphan the leaf if the edit trimmed the tail.
    pub(crate) async fn release_session_for_edit(&self, session_id: &str) -> Result<(), String> {
        let session_id = session_id.trim();
        if session_id.is_empty() {
            return Ok(());
        }
        lock_unpoisoned(&self.editing_sessions).insert(session_id.to_string());
        for client in self.live_clients() {
            if client.has_active_turn(session_id) {
                lock_unpoisoned(&self.editing_sessions).remove(session_id);
                return Err(
                    "native session cannot be edited while a turn is running or launching"
                        .to_string(),
                );
            }
            if let Err(err) = self.release_idle_session(&client, session_id).await {
                lock_unpoisoned(&self.editing_sessions).remove(session_id);
                return Err(err);
            }
        }
        Ok(())
    }

    /// Guard right before writing an edited transcript to disk. Never sends
    /// `session/close` (which would append `session_exit` and both break
    /// `expected_version` and orphan the leaf if the edit trims the tail).
    /// Normally `release_session_for_edit` already unloaded the session on
    /// read; if a send reloaded it in the meantime, hard-kill the idle daemon
    /// (or refuse while busy).
    pub(crate) async fn ensure_session_unloaded_for_write(
        &self,
        session_id: &str,
    ) -> Result<(), String> {
        let session_id = session_id.trim();
        if session_id.is_empty() {
            return Ok(());
        }
        lock_unpoisoned(&self.editing_sessions).insert(session_id.to_string());
        for client in self.live_clients() {
            if client.has_active_turn(session_id) {
                return Err(
                    "native session cannot be edited while a turn is running or launching"
                        .to_string(),
                );
            }
            if client.has_loaded_session(session_id) {
                self.kill_idle_daemon_for_external_edit(&client).await?;
            }
        }
        Ok(())
    }

    /// Clear the edit hold after saving an edited transcript. Never sends
    /// `session/close` onto the already-edited file.
    pub(crate) fn finish_session_edit(&self, session_id: &str) {
        let session_id = session_id.trim();
        if session_id.is_empty() {
            return;
        }
        lock_unpoisoned(&self.editing_sessions).remove(session_id);
    }

    fn is_editing(&self, session_id: &str) -> bool {
        lock_unpoisoned(&self.editing_sessions).contains(session_id)
    }

    pub(super) fn live_clients(&self) -> Vec<Arc<OmpDaemonClient>> {
        let holder = lock_unpoisoned(&self.holder);
        let mut list = Vec::new();
        if let Some(client) = &holder.current {
            if client.is_alive() {
                list.push(Arc::clone(client));
            }
        }
        for client in &holder.draining {
            if client.is_alive() {
                list.push(Arc::clone(client));
            }
        }
        list
    }

    /// Hard-kill `client` (`SIGKILL` / `taskkill /T /F`, never `session/close`
    /// or `SIGTERM`) when it is idle so OMP exits without appending a
    /// `session_exit` record to an externally modified transcript. Returns
    /// `Err` if the daemon is busy serving another turn.
    pub(super) async fn kill_idle_daemon_for_external_edit(
        &self,
        client: &Arc<OmpDaemonClient>,
    ) -> Result<(), String> {
        let _guard = self.ensure.lock().await;
        if client.active_turn_count() > 0 || client.has_any_settling() {
            return Err(
                "该 OMP 会话文件已被外部修改，但守护进程正在运行其他会话，请等待当前回合结束后重试"
                    .to_string(),
            );
        }
        {
            let mut holder = lock_unpoisoned(&self.holder);
            if holder
                .current
                .as_ref()
                .is_some_and(|c| Arc::ptr_eq(c, client))
            {
                holder.current = None;
            }
            holder.draining.retain(|c| !Arc::ptr_eq(c, client));
        }
        client.shutdown_sync();
        Ok(())
    }
    /// Kill every daemon we spawned (app exit).
    pub fn kill_spawned(&self) {
        let clients = {
            let mut holder = lock_unpoisoned(&self.holder);
            let mut list = Vec::new();
            if let Some(client) = holder.current.take() {
                list.push(client);
            }
            list.extend(holder.draining.drain(..));
            list
        };
        for client in clients {
            client.shutdown_sync();
        }
    }

    pub(crate) fn prewarm_ticket(&self, session_id: Option<&str>) -> Option<PrewarmTicket<'_>> {
        let session = Arc::<str>::from(session_id.map(str::trim).filter(|s| !s.is_empty())?);
        let pending = &self.pending_prewarms;
        lock_unpoisoned(pending).push(Arc::clone(&session));
        Some(PrewarmTicket { pending, session })
    }

    /// Background prewarm: ensures the daemon is running and, when an existing
    /// `session_id` is supplied, pre-loads it via `session/resume` so the next
    /// user send starts immediately. Model and effort are left to that send:
    /// `session/set_config_option` can make OMP record a `model_change` in the
    /// transcript, and a background prewarm must never rewrite it.
    pub(crate) async fn prewarm(
        &self,
        spec: &OmpDaemonSpec,
        workspace: &Path,
        ticket: Option<PrewarmTicket<'_>>,
    ) -> Result<(), String> {
        if ticket.as_ref().is_some_and(PrewarmTicket::cancelled) {
            return Ok(());
        }
        // A background prewarm must never rotate a daemon that is running a
        // turn (another tab's permission/channel can differ from the busy
        // one): the user's live turn and its parked questions would move to
        // `draining` for nothing. The next real send rotates if still needed.
        if self.matching_live_client(spec).is_none() && self.current_is_busy() {
            return Ok(());
        }
        let lease = self.ensure_daemon(spec).await?;
        let client = &lease.client;
        let Some(ticket) = ticket else {
            return Ok(());
        };
        let sid = ticket.session.as_ref();
        if ticket.cancelled() || self.is_editing(sid) {
            return Ok(());
        }
        // Never race a session that already has an active turn running.
        if client.has_active_turn(sid) {
            return Ok(());
        }
        if self.release_session_elsewhere(sid, client).await.is_err() {
            return Ok(());
        }
        // Pair with close_idle_session: either close invalidated our ticket
        // first, or it will wait for this resume and release the loaded handle.
        let lock = client.session_setup_lock(sid);
        let _guard = lock.lock().await;
        if ticket.cancelled() || client.has_active_turn(sid) || self.is_editing(sid) {
            return Ok(());
        }
        // If the file changed externally while cached, skip silently here; the
        // real send will recycle the idle daemon safely without `session/close`.
        if client.is_session_externally_modified(sid) {
            return Ok(());
        }
        // A session whose recorded model was deleted simply stays unloaded
        // until a real send (no fallback model, so no transcript append).
        client.resume_locked(sid, workspace, None).await?;
        Ok(())
    }
}
