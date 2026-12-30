use super::*;

use crate::engine::reader::settle_pending_cards;

// ==================== Turn execution ====================

/// Drive one normal OMP send on the shared [`OmpDaemonState`].
pub(crate) async fn run_daemon_turn(
    core: TurnCore,
    req: SendRequest,
    spec: OmpDaemonSpec,
    daemon_state: Arc<OmpDaemonState>,
    killed: Arc<AtomicBool>,
    virtual_pid: u32,
) {
    let _registry_guard =
        VirtualRunGuard::new(Arc::clone(&core.registry), core.run_id.clone(), virtual_pid);

    let mut turn = DaemonTurn {
        core: &core,
        req: &req,
        killed: &killed,
        state: TurnState::new(req.session_id.clone()),
        view: TurnView::default(),
        client: None,
        open_requests: Vec::new(),
        session_ready: false,
    };
    let result = turn.execute(&spec, &daemon_state).await;
    turn.finish(result, virtual_pid).await;
}

struct DaemonTurn<'a> {
    core: &'a TurnCore,
    req: &'a SendRequest,
    killed: &'a AtomicBool,
    state: TurnState,
    view: TurnView,
    client: Option<Arc<OmpDaemonClient>>,
    // Parked question cards still open in OMP: request id + the reply that
    // releases OMP if the turn ends before the user answers.
    open_requests: Vec<(String, Value)>,
    // Set once the session is loaded in the daemon and matches disk: only
    // then are later transcript writes OMP's own and safe to stamp.
    session_ready: bool,
}

impl DaemonTurn<'_> {
    async fn execute(
        &mut self,
        spec: &OmpDaemonSpec,
        daemon_state: &Arc<OmpDaemonState>,
    ) -> Result<(), String> {
        let Some(client) = start_daemon(spec, daemon_state, self.killed).await? else {
            return Ok(());
        };
        self.client = Some(Arc::clone(&client));
        if self.killed.load(Ordering::SeqCst) {
            return Ok(());
        }
        let Some((client, session_id, meta)) = self.attach(spec, daemon_state, client).await?
        else {
            return Ok(());
        };
        self.session_ready = true;
        if !self.configure(&client, &session_id, &meta).await? {
            return Ok(());
        }
        self.prompt(client, session_id).await
    }

    async fn attach(
        &mut self,
        spec: &OmpDaemonSpec,
        daemon_state: &Arc<OmpDaemonState>,
        client: Arc<OmpDaemonClient>,
    ) -> Result<Option<(Arc<OmpDaemonClient>, String, LoadedSessionMeta)>, String> {
        let req = self.req;
        let killed = self.killed;
        let (client, session_id, meta) = match req.session_id.as_deref() {
            Some(existing) => {
                // A real user send ends any pending edit hold so future prewarms
                // work normally once the turn settles.
                daemon_state.finish_session_edit(existing);
                // A Stop that outlived its settle window leaves OMP ending the
                // cancelled prompt; a new prompt on the same session waits for
                // that instead of colliding with it.
                if !client.wait_prompt_settled(existing, killed).await? {
                    return Ok(None);
                }
                // If this session's transcript was modified externally while cached
                // in `client`, do NOT send `session/close` (which appends a
                // `custom/session_exit` record pointing at OMP's stale in-memory
                // leaf). Hard-kill the daemon when idle so it exits without writing
                // the file, then spawn a fresh daemon to resume from disk.
                let client = if client.is_session_externally_modified(existing) {
                    daemon_state
                        .kill_idle_daemon_for_external_edit(&client)
                        .await?;
                    let fresh = daemon_state.ensure_daemon(spec).await?;
                    self.client = Some(Arc::clone(&fresh));
                    fresh
                } else {
                    client
                };
                // One session, one daemon: after a rotation the draining daemon
                // may still hold this session; resuming it here as well would let
                // both processes append to the same transcript.
                daemon_state
                    .release_session_elsewhere(existing, &client)
                    .await?;
                let fallback = qualified_model(req.model.as_deref(), req.provider_id.as_deref());
                let meta = race_with_kill(
                    client.ensure_session_resumed(existing, &req.workspace, fallback.as_deref()),
                    killed,
                )
                .await?;
                let Some(meta) = meta else {
                    return Ok(None);
                };
                (client, existing.to_string(), meta)
            }
            None => {
                let created = race_with_kill(client.create_session(&req.workspace), killed).await?;
                let Some((sid, meta)) = created else {
                    return Ok(None);
                };
                self.core
                    .dispatch_event(&mut self.state, EngineEvent::SessionId(sid.clone()));
                (client, sid, meta)
            }
        };

        Ok(Some((client, session_id, meta)))
    }

    async fn configure(
        &mut self,
        client: &OmpDaemonClient,
        session_id: &str,
        meta: &LoadedSessionMeta,
    ) -> Result<bool, String> {
        let req = self.req;
        let killed = self.killed;
        let core = self.core;
        let state = &mut self.state;
        if killed.load(Ordering::SeqCst) {
            return Ok(false);
        }

        let options = race_with_kill(
            client.apply_session_options(
                session_id,
                meta,
                req.model.as_deref(),
                req.effort.as_deref(),
                req.provider_id.as_deref(),
            ),
            killed,
        )
        .await?;
        let Some((effective_model, effective_effort)) = options else {
            return Ok(false);
        };
        if req.model.is_some() || req.effort.is_some() {
            core.dispatch_event(
                state,
                EngineEvent::Launch {
                    comparison_model: None,
                    model: req.model.clone(),
                    effort: req.effort.clone(),
                    reports_served: false,
                },
            );
        }
        if let Some(model) = effective_model {
            core.dispatch_event(state, EngineEvent::Model(model));
        }
        if let Some(effort) = effective_effort {
            core.dispatch_event(state, EngineEvent::Effort(effort));
        }

        Ok(true)
    }

    async fn prompt(
        &mut self,
        client: Arc<OmpDaemonClient>,
        session_id: String,
    ) -> Result<(), String> {
        let req = self.req;
        let killed = self.killed;
        let prompt_text = if req.native_compact && req.images.is_empty() {
            "/compact"
        } else {
            req.prompt.as_str()
        };
        let blocks = prompt_blocks(prompt_text, &req.images, &req.workspace)?;

        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        client.active_turn_count.fetch_add(1, Ordering::SeqCst);
        lock_unpoisoned(&client.active_turns).insert(session_id.clone(), event_tx);
        let _turn_guard = ActiveTurnGuard {
            client: Arc::clone(&client),
            session_id: session_id.clone(),
        };

        let (rpc_key, mut prompt_rx) = client
            .start_rpc(
                "session/prompt",
                json!({ "sessionId": session_id, "prompt": blocks }),
            )
            .await?;

        let mut cancel_sent = false;
        let mut cancel_deadline: Option<tokio::time::Instant> = None;
        let mut abandoned = false;
        let mut kill_tick = tokio::time::interval(KILL_POLL);
        kill_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        let prompt_result = loop {
            tokio::select! {
                biased;
                res = &mut prompt_rx => {
                    // Drain any session/update notifications already queued before
                    // the prompt response settled.
                    while let Ok(ev) = event_rx.try_recv() {
                        if let DaemonSessionEvent::Update(params) = ev {
                            handle_session_update(self.core, &mut self.state, &mut self.view, &params);
                        }
                    }
                    break match res {
                        Ok(Ok(value)) => Ok(value),
                        Ok(Err(rpc_err)) => Err(format!("rpc:{}:{}", rpc_err.code, rpc_err.message)),
                        Err(_) => Err("OMP ACP daemon exited before turn finished".to_string()),
                    };
                }
                maybe_ev = event_rx.recv() => {
                    let Some(ev) = maybe_ev else {
                        client.cancel_pending_rpc(&rpc_key);
                        break Err("OMP ACP daemon stream closed mid-turn".to_string());
                    };

                    self.handle_event(&client, &session_id, ev).await;
                }
                _ = kill_tick.tick() => {
                    if killed.load(Ordering::SeqCst) {
                        if !cancel_sent {
                            cancel_sent = true;
                            cancel_deadline = Some(tokio::time::Instant::now() + CANCEL_SETTLE_TIMEOUT);
                            client.send_cancel(&session_id).await;
                        } else if cancel_deadline.is_some_and(|d| tokio::time::Instant::now() >= d) {
                            // OMP has not confirmed the cancel yet: settle the UI
                            // now, but keep watching the prompt so the next send
                            // on this session waits for it to end.
                            abandoned = true;
                            break Ok(Value::Null);
                        }
                    }
                }
            }
        };
        let cancelled = matches!(
            &prompt_result,
            Ok(value) if value.get("stopReason").and_then(Value::as_str) == Some("cancelled")
        );
        if abandoned {
            client.watch_cancelled_prompt(&session_id, &req.workspace, rpc_key, prompt_rx);
        } else if cancelled {
            // Marked before the turn guard drops, so nothing sees the session
            // idle with a stamp that OMP's aborted line is about to break.
            client.settle_cancelled_transcript(&session_id, &req.workspace);
        }
        let prompt_result = prompt_result?;

        finalize_turn_usage(self.core, &mut self.state, &mut self.view, &prompt_result);
        Ok(())
    }

    async fn handle_event(
        &mut self,
        client: &OmpDaemonClient,
        session_id: &str,
        ev: DaemonSessionEvent,
    ) {
        let core = self.core;
        let state = &mut self.state;
        let open_requests = &mut self.open_requests;
        match ev {
            DaemonSessionEvent::Update(params) => {
                handle_session_update(core, state, &mut self.view, &params);
            }
            DaemonSessionEvent::Answer {
                run_id,
                request_id,
                frame,
                answered,
                reply,
            } => {
                // The turn serializes replies with stop/EOF and competing clients.
                let result = if core.run_id != run_id
                    || self.killed.load(Ordering::SeqCst)
                    || !open_requests.iter().any(|(id, _)| id == &request_id)
                {
                    Err("OMP question is no longer pending".to_owned())
                } else {
                    client.write_frame(&frame).await.map(|()| {
                        open_requests.retain(|(id, _)| id != &request_id);
                        core.settle_answered_question(state, &request_id, answered);
                    })
                };
                let _ = reply.send(result);
            }
            DaemonSessionEvent::AgentRequest { id, method, params } => {
                self.handle_agent_request(client, session_id, id, method, params)
                    .await;
            }
        }
    }

    async fn handle_agent_request(
        &mut self,
        client: &OmpDaemonClient,
        session_id: &str,
        id: Value,
        method: String,
        params: Value,
    ) {
        let core = self.core;
        let state = &mut self.state;
        let open_requests = &mut self.open_requests;
        if method == ELICITATION_METHOD {
            if let Some((request_id, mut input)) = elicitation_to_question(&id, &params) {
                if let Some(ctx) = input
                    .get_mut("ompAcpElicitation")
                    .and_then(Value::as_object_mut)
                {
                    ctx.insert("daemonId".to_string(), json!(client.daemon_id));
                    ctx.insert("sessionId".to_string(), json!(&session_id));
                }
                open_requests.push((
                    request_id.clone(),
                    jsonrpc_result_response(&id, json!({ "action": "cancel" })),
                ));
                core.dispatch_event(
                    state,
                    EngineEvent::Question {
                        request_id,
                        tool_use_id: None,
                        input,
                    },
                );
            } else {
                let cancel = jsonrpc_result_response(&id, json!({ "action": "cancel" }));
                let _ = client.write_frame(&cancel).await;
            }
        } else if method == PERMISSION_METHOD && !client.spec.auto_approve {
            // Outside bypass the user decides: OMP asks only
            // for tools its own config wants confirmed.
            match permission_to_question(&id, &params, client.daemon_id) {
                Ok((request_id, mut input, tool_use_id)) => {
                    input["ompAcpPermission"]["sessionId"] = json!(&session_id);
                    open_requests.push((request_id.clone(), permission_cancelled(&id)));
                    core.dispatch_event(
                        state,
                        EngineEvent::Question {
                            request_id,
                            tool_use_id,
                            input,
                        },
                    );
                }
                Err(release) => {
                    let _ = client.write_frame(&release).await;
                }
            }
        } else {
            let reply = answer_agent_request(&self.req.workspace, &id, &method, &params, &core.run_id);
            let _ = client.write_frame(&reply).await;
        }
    }

    async fn finish(self, result: Result<(), String>, virtual_pid: u32) {
        let Self {
            core,
            req,
            killed,
            mut state,
            view,
            client: daemon_client,
            open_requests,
            session_ready,
        } = self;
        // Settle parked questions & plans; release any still-open CLI asks so the
        // long-lived OMP session never stays blocked after Stop or error.

        let still_pending_ids = settle_pending_cards(core, &mut state, virtual_pid);
        if let Some(client) = &daemon_client {
            for (req_id, release) in open_requests {
                if still_pending_ids.contains(&req_id) {
                    let _ = client.write_frame(&release).await;
                }
            }
            if let Some(sid) = state.native_session_id.as_deref() {
                // Never before the session was ready: a turn refused or stopped
                // before that would bless an outside edit as our own. A cancelled
                // prompt is still settling and re-stamps itself.
                if session_ready && !client.is_settling(sid) {
                    client.refresh_session_file_stamp(sid, &req.workspace);
                }
            }
        }

        if let Err(error) = result {
            if !killed.load(Ordering::SeqCst) {
                let message = match &daemon_client {
                    Some(client) => terminal_message(error, &client.stderr_buf),
                    None => error,
                };
                core.dispatch_event(&mut state, EngineEvent::Error(message));
            }
        }
        if !state.saw_done && !state.saw_error {
            let usage = if killed.load(Ordering::SeqCst) {
                None
            } else {
                view.last_usage.clone()
            };
            let session_id = state.native_session_id.clone();
            core.dispatch_event(&mut state, EngineEvent::Done { session_id, usage });
        }

        core.registry.remove_run_if_pid(&core.run_id, virtual_pid);
        core.sink.flush();
    }
}

async fn start_daemon(
    spec: &OmpDaemonSpec,
    daemon_state: &Arc<OmpDaemonState>,
    killed: &AtomicBool,
) -> Result<Option<Arc<OmpDaemonClient>>, String> {
    if killed.load(Ordering::SeqCst) {
        return Ok(None);
    }
    // Spawn daemon startup detached so Stop settles immediately while the
    // daemon finishes initializing in the background for the next send.
    let state_for_spawn = Arc::clone(daemon_state);
    let spec_for_spawn = spec.clone();
    let mut ensure_task =
        tokio::spawn(async move { state_for_spawn.ensure_daemon(&spec_for_spawn).await });
    let mut startup_tick = tokio::time::interval(KILL_POLL);
    startup_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let client = loop {
        tokio::select! {
            biased;
            res = &mut ensure_task => {
                break res.map_err(|e| format!("OMP ACP daemon startup task failed: {e}"))??;
            }
            _ = startup_tick.tick() => {
                if killed.load(Ordering::SeqCst) {
                    return Ok(None);
                }
            }
        }
    };

    Ok(Some(client))
}

/// Poll `killed` while awaiting a setup RPC so Stop settles immediately even
/// if `session/new` or `session/resume` takes several seconds.
async fn race_with_kill<F, T>(fut: F, killed: &AtomicBool) -> Result<Option<T>, String>
where
    F: std::future::Future<Output = Result<T, String>>,
{
    tokio::pin!(fut);
    let mut tick = tokio::time::interval(KILL_POLL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            res = &mut fut => return res.map(Some),
            _ = tick.tick() => {
                if killed.load(Ordering::SeqCst) {
                    return Ok(None);
                }
            }
        }
    }
}
