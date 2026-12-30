use super::*;

impl TurnCore {
    fn settle_permissions(&self, state: &mut TurnState) {
        state.resolved_denials.clear();
        if state.permission_deadlines.is_empty() {
            return;
        }
        let expired = self
            .registry
            .get(&self.run_id)
            .map_or_else(Vec::new, |entry| {
                let Ok(mut questions) = entry.questions.lock() else {
                    return Vec::new();
                };
                state
                    .permission_deadlines
                    .drain()
                    .filter_map(|(id, _)| questions.remove(&id).map(|_| id))
                    .collect()
            });
        for request_id in expired {
            self.dispatch_event(state, EngineEvent::QuestionSettled { request_id });
        }
    }

    pub(super) fn dispatch(&self, state: &mut TurnState, event: EngineEvent, keep_stdin: bool) {
        let prediction_event = matches!(
            event,
            EngineEvent::PromptSuggestion { .. } | EngineEvent::PromptSuggestionInitRejected
        );
        // Terminal state is monotonic, even if a CLI or its usage tail emits
        // more data before exiting: no late retry/content/warn event may
        // revive a settled run. Late identity announcements and card settlements
        // still belong to this turn and must reach attached clients.
        if (state.saw_done || state.saw_error)
            && !(prediction_event && state.saw_done && !state.saw_error)
            && !matches!(
                event,
                EngineEvent::SessionId(_)
                    | EngineEvent::QuestionSettled { .. }
                    | EngineEvent::PlanReviewSettled { .. }
            )
        {
            return;
        }
        if matches!(event, EngineEvent::Done { .. } | EngineEvent::Error(_)) {
            self.settle_permissions(state);
        }
        // Side record for the run-activity panel (pulled on demand, never
        // streamed): when the CLI last spoke and what the run is doing.
        if !prediction_event {
            crate::engine::activity::observe(&self.run_id, &self.engine_id, &event);
        }
        // The CLI's follow-up turn (after a background task) streams under a
        // run the UI already settled: tell it to reopen the run first.
        if state.awaiting_followup
            && matches!(
                event,
                EngineEvent::Delta(_) | EngineEvent::Thinking(_) | EngineEvent::Message { .. }
            )
        {
            state.awaiting_followup = false;
            state.followup_deadline = None;
            state.followup_rx = None;
            self.registry.close_followup_input(&self.run_id);
            state.push(
                &self.sink,
                &self.run_id,
                &self.engine_id,
                "turn_resumed",
                Value::Null,
            );
            self.sink.flush();
            self.registry.clear_awaiting_followup(&self.run_id);
        }
        match event {
            EngineEvent::PromptSuggestionInitRejected => {
                state.prediction_init_rejected = true;
                self.dispatch_event(
                    state,
                    EngineEvent::PromptSuggestion {
                        text: None,
                        session_id: None,
                    },
                );
            }
            EngineEvent::PromptSuggestion { text, session_id } => {
                // 旧 CLI 可能不带来源。明确的来源必须与当前会话一致，不能抢占唯一名额。
                if session_id.is_some() && session_id != state.native_session_id {
                    return;
                }
                if !state.saw_done && !state.saw_error && text.is_none() {
                    state.prompt_suggestion_disabled = true;
                } else if self.prompt_suggestions_active()
                    && state.saw_done
                    && !state.saw_error
                    && !state.prompt_suggestion_disabled
                    && !state.prompt_suggestion_received
                    && self.registry.prediction(&self.run_id).is_some_and(|entry| {
                        !entry.killed.load(std::sync::atomic::Ordering::SeqCst)
                    })
                {
                    state.prompt_suggestion_received = true;
                    state.push(
                        &self.sink,
                        &self.run_id,
                        &self.engine_id,
                        "prompt_suggestion",
                        serde_json::json!({ "text": text }),
                    );
                    if state.prompt_suggestion_deadline.take().is_some() {
                        self.finish_claude_prediction();
                    }
                }
            }
            EngineEvent::Delta(..)
            | EngineEvent::Thinking(..)
            | EngineEvent::Block { .. }
            | EngineEvent::ToolSettled { .. }
            | EngineEvent::Generation { .. }
            | EngineEvent::Message { .. }
            | EngineEvent::AttemptEnd { .. }
            | EngineEvent::SessionId(..)
            | EngineEvent::Usage(..) => self.output_event(state, event),
            EngineEvent::Error(..)
            | EngineEvent::Compaction { .. }
            | EngineEvent::Warn(..)
            | EngineEvent::Retry { .. } => self.status_event(state, event),
            EngineEvent::PermissionDenied { .. }
            | EngineEvent::Question { .. }
            | EngineEvent::PlanDraft { .. }
            | EngineEvent::PlanReviewReady { .. }
            | EngineEvent::PlanReviewSettled { .. }
            | EngineEvent::AgentSettled
            | EngineEvent::QuestionSettled { .. }
            | EngineEvent::ControlPermission { .. }
            | EngineEvent::ElicitationDecline { .. }
            | EngineEvent::ControlRequestError { .. } => {
                self.control_event(state, event, keep_stdin)
            }
            EngineEvent::Model(..)
            | EngineEvent::Effort(..)
            | EngineEvent::Launch { .. }
            | EngineEvent::Served { .. }
            | EngineEvent::McpServers { .. }
            | EngineEvent::SlashCommands(..)
            | EngineEvent::BackgroundTasks { .. } => self.metadata_event(state, event, keep_stdin),
            EngineEvent::Done { session_id, usage } => {
                self.complete(state, session_id, usage, keep_stdin)
            }
        }
    }
    fn output_event(&self, state: &mut TurnState, event: EngineEvent) {
        match event {
            EngineEvent::Delta(text) => {
                state.gen_begin(false);
                state.push(
                    &self.sink,
                    &self.run_id,
                    &self.engine_id,
                    "delta",
                    Value::String(text),
                )
            }
            EngineEvent::Thinking(text) => {
                state.gen_begin(false);
                state.push(
                    &self.sink,
                    &self.run_id,
                    &self.engine_id,
                    "thinking",
                    Value::String(text),
                )
            }
            // Activity-panel markers only (recorded above).
            EngineEvent::Block { .. } | EngineEvent::ToolSettled { .. } => {}
            EngineEvent::Generation { active } => {
                // Internal marker: never streamed, only folded into genMs.
                if active {
                    state.gen_begin(true);
                } else {
                    state.gen_end();
                }
            }
            EngineEvent::Message { .. } => self.message(state, event),
            EngineEvent::AttemptEnd { error } => state.attempt_error = error,
            EngineEvent::SessionId(id) => self.adopt_session_id(state, &id, true),
            EngineEvent::Usage(usage) => {
                let gen_ms = state.take_gen_ms();
                state.push_with_gen_ms(
                    &self.sink,
                    &self.run_id,
                    &self.engine_id,
                    "usage",
                    usage,
                    gen_ms,
                )
            }
            _ => unreachable!("dispatch routes only output_event variants here"),
        }
    }

    fn message(&self, state: &mut TurnState, event: EngineEvent) {
        let EngineEvent::Message {
            role,
            text,
            path,
            todos,
            args,
            result,
            patch,
            tool_call_id,
        } = event
        else {
            unreachable!("expected a message")
        };
        // A tool row opening (or its arg patch), or a completed
        // assistant snapshot (codex/kimi report whole messages), ends
        // the response stream that preceded it. Windows opened by an
        // explicit start marker keep running: claude streams tool
        // arguments inside the same response and closes it at
        // message_stop.
        let response_end = role == "assistant" || (role == "tool" && result.is_none());
        if response_end && !state.gen_explicit {
            state.gen_end();
        }
        let mut payload = serde_json::json!({ "role": role, "text": text });
        if let Some(path) = path {
            payload["path"] = Value::String(path);
        }
        if let Some(todos) = todos {
            if let Ok(value) = serde_json::to_value(todos) {
                payload["todos"] = value;
            }
        }
        if let Some(args) = args {
            let mut args = args;
            crate::history::images::externalize_value(&mut args);
            payload["args"] = args;
        }
        if let Some(result) = result {
            // A live tool result can carry the same inline screenshots
            // as the transcript (Claude `tool_result` content, pi
            // details). The event crosses the same IPC / WebSocket
            // boundary as a history page, so the bytes must not ride
            // along here either; `load_session_image` resolves the
            // reference. `text` is deliberately untouched: assistant
            // Markdown may legitimately contain a data URL and is not
            // resolved through the image store.
            let mut result = result;
            crate::history::images::externalize_value(&mut result);
            payload["result"] = result;
        }
        // The engine's own call id, when it reported one: the
        // frontend pairs a result with its call on this rather than
        // on the tool name, which collides across parallel calls.
        if let Some(tool_call_id) = tool_call_id {
            payload["toolCallId"] = Value::String(tool_call_id);
        }
        if patch {
            payload["patch"] = Value::Bool(true);
        }
        state.push(
            &self.sink,
            &self.run_id,
            &self.engine_id,
            "message",
            payload,
        )
    }

    fn status_event(&self, state: &mut TurnState, event: EngineEvent) {
        match event {
            EngineEvent::Error(error) => {
                state.gen_end();
                state.saw_error = true;
                crate::mcp::mark_run_ended(&self.run_id);
                state.push(
                    &self.sink,
                    &self.run_id,
                    &self.engine_id,
                    "error",
                    Value::String(error),
                );
                if self.followup.is_some() {
                    state.followup_rx = None;
                    if state.awaiting_followup {
                        self.sink.flush();
                    }
                    self.registry.clear_awaiting_followup(&self.run_id);
                    if let Some(id) = state.native_session_id.as_deref() {
                        self.registry.release_claude_session(id, &self.run_id);
                    }
                }
                // The turn failed terminally: the frontend settles (send
                // button back to idle) on this event, so a still-running
                // CLI process would keep burning tokens invisibly while the
                // UI claims the session ended. Kill the process tree now —
                // the killed flag makes the runner's EOF path a no-op
                // (saw_error already settled the turn) and the registry
                // entry drains as usual.
                //
                // Off the reader thread: the kill blocks on the Windows tree
                // walk, and stalling this task would also stall the stdout
                // drain it owns. saw_error already settled the turn, so
                // nothing here depends on the kill completing first.
                let registry = Arc::clone(&self.registry);
                let run_id = self.run_id.clone();
                tokio::task::spawn_blocking(move || registry.kill(&run_id));
            }
            EngineEvent::Compaction { active, reason } => {
                // Not terminal: compaction is a mid-turn pause while the CLI
                // summarizes; the UI swaps its status label until the end
                // event (or turn settle) clears it.
                state.gen_end();
                state.push(
                    &self.sink,
                    &self.run_id,
                    &self.engine_id,
                    "compaction",
                    serde_json::json!({ "active": active, "reason": reason }),
                );
            }
            EngineEvent::Warn(error) => {
                // Not terminal: no saw_error — EOF settle still decides the
                // turn's fate if the CLI gives up after this notice.
                state.gen_end();
                state.push(
                    &self.sink,
                    &self.run_id,
                    &self.engine_id,
                    "warn",
                    Value::String(error),
                );
            }
            EngineEvent::Retry {
                attempt,
                max,
                message,
            } => {
                // Not terminal: the CLI is backing off and will re-issue the
                // request. The frontend renders it as live progress in the
                // run status line (not as an error banner) and clears it on
                // the next content event.
                state.gen_end();
                state.push(
                    &self.sink,
                    &self.run_id,
                    &self.engine_id,
                    "retry",
                    serde_json::json!({ "attempt": attempt, "max": max, "message": message }),
                );
            }
            _ => unreachable!("dispatch routes only status_event variants here"),
        }
    }

    fn control_event(&self, state: &mut TurnState, event: EngineEvent, keep_stdin: bool) {
        match event {
            EngineEvent::PermissionDenied {
                tool,
                path,
                message,
                tool_use_id,
            } => self.denied(state, tool, path, message, tool_use_id),
            EngineEvent::Question {
                request_id,
                tool_use_id,
                input,
            } => self.question(state, request_id, tool_use_id, input),
            EngineEvent::PlanDraft {
                plan_id,
                text,
                replace,
            } => self.plan_draft(state, plan_id, text, replace),
            EngineEvent::PlanReviewReady { record, context } => {
                self.plan_ready(state, record, context)
            }
            EngineEvent::PlanReviewSettled {
                plan_id,
                revision,
                status,
            } => self.plan_settled(state, plan_id, revision, status),
            EngineEvent::AgentSettled => self.agent_settled(state),
            EngineEvent::QuestionSettled { request_id } => self.question_settled(state, request_id),
            EngineEvent::ControlPermission {
                request_id,
                tool_name,
                tool_use_id,
                input,
            } => self.permission(state, request_id, tool_name, tool_use_id, input, keep_stdin),
            EngineEvent::ElicitationDecline { request_id } => self.decline_elicitation(request_id),
            EngineEvent::ControlRequestError {
                request_id,
                subtype,
            } => self.request_error(request_id, subtype),
            _ => unreachable!("dispatch routes only control_event variants here"),
        }
    }

    fn metadata_event(&self, state: &mut TurnState, event: EngineEvent, keep_stdin: bool) {
        match event {
            EngineEvent::Model(model) => {
                state.push(
                    &self.sink,
                    &self.run_id,
                    &self.engine_id,
                    "model",
                    Value::String(model),
                );
            }
            EngineEvent::Effort(effort) => {
                state.push(
                    &self.sink,
                    &self.run_id,
                    &self.engine_id,
                    "effort",
                    Value::String(effort),
                );
            }
            EngineEvent::Launch {
                model,
                effort,
                comparison_model,
                reports_served,
            } => {
                let mut payload = selection_payload(model, effort);
                if let Some(model) = comparison_model {
                    payload["comparisonModel"] = model.map(Value::String).unwrap_or(Value::Null);
                }
                if reports_served {
                    payload["reportsServed"] = Value::Bool(true);
                }
                state.push(&self.sink, &self.run_id, &self.engine_id, "launch", payload);
            }
            EngineEvent::Served { model, effort } => {
                state.push(
                    &self.sink,
                    &self.run_id,
                    &self.engine_id,
                    "served",
                    selection_payload(model, effort),
                );
            }
            EngineEvent::McpServers { servers, tools } => {
                // Not a chat event: the MCP settings page reads this snapshot
                // (workspace-scoped, timestamped) instead of the stream.
                crate::mcp::record_from_run(
                    &self.run_id,
                    state.native_session_id.as_deref(),
                    servers,
                    tools,
                );
            }
            EngineEvent::SlashCommands(commands) => {
                // CodeBuddy shares the parser, but the picker only exposes
                // Claude's built-ins and plugins. Never mix the two catalogs.
                if self.engine_id == "claude" {
                    if let Some(catalog) = &state.slash_catalog {
                        catalog.record(commands);
                    }
                }
            }
            EngineEvent::BackgroundTasks { pending } => {
                state.pending_background_tasks = pending;
                if pending == 0 && state.awaiting_followup {
                    state.followup_rx = None;
                    self.registry.close_followup_input(&self.run_id);
                    state.followup_deadline.get_or_insert_with(|| {
                        tokio::time::Instant::now() + FOLLOWUP_START_TIMEOUT
                    });
                } else if pending > 0
                    && state.followup_deadline.take().is_some()
                    && state.awaiting_followup
                    && !keep_stdin
                {
                    self.park_input(state);
                }
            }
            _ => unreachable!("dispatch routes only metadata_event variants here"),
        }
    }

    fn complete(
        &self,
        state: &mut TurnState,
        session_id: Option<String>,
        usage: Option<Value>,
        keep_stdin: bool,
    ) {
        state.followup_deadline = None;
        let gen_ms = state.take_gen_ms();
        if let Some(id) = session_id {
            self.adopt_session_id(state, &id, false);
        }
        if state.pending_background_tasks > 0 && self.followup.is_some() {
            // A background task is still running: the CLI opens a
            // follow-up turn by itself when it finishes. Settle the
            // visible turn now so the UI is usable, but keep stdin and
            // the reader alive (saw_done stays false) so that turn is
            // still received; `turn_resumed` reopens the run for it.
            state.awaiting_followup = true;
            // The CLI's self-started follow-up is not an explicit
            // user send. Revoke this run's prediction gate now so a
            // late suggestion cannot ride the previous user turn.
            self.registry.activate_prediction(&self.run_id, None);
            if !keep_stdin {
                self.park_input(state);
            }
        } else {
            state.saw_done = true;
            state.awaiting_followup = false;
            state.followup_rx = None;
            if !keep_stdin && self.followup.is_some() {
                if let Some(id) = state.native_session_id.as_deref() {
                    self.registry.release_claude_session(id, &self.run_id);
                }
            }
            self.registry.clear_awaiting_followup(&self.run_id);
            crate::mcp::mark_run_ended(&self.run_id);
            // The turn is over: EOF the interactive stdin so the CLI
            // exits instead of waiting for a next message forever.
            if !keep_stdin {
                if self.prompt_suggestions_active()
                    && self.engine_id == "claude"
                    && !state.prompt_suggestion_disabled
                    && self.registry.park_prediction(
                        &self.engine_id,
                        &self.run_id,
                        state.native_session_id.as_deref(),
                    )
                {
                    state.prompt_suggestion_deadline = Some(
                        tokio::time::Instant::now() + crate::engine::prompt_suggestions::TIMEOUT,
                    );
                } else {
                    self.registry.close_stdin(&self.run_id);
                }
            }
        }
        state.push_with_gen_ms(
            &self.sink,
            &self.run_id,
            &self.engine_id,
            "done",
            if state.awaiting_followup {
                serde_json::json!({ "usage": usage, "awaitingFollowup":true })
            } else {
                serde_json::json!({ "usage": usage })
            },
            gen_ms,
        );
    }
}
