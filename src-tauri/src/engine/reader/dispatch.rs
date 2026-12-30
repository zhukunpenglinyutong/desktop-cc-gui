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
        // Terminal state is monotonic, even if a CLI or its usage tail emits
        // more data before exiting: no late retry/content/warn event may
        // revive a settled run. Late identity announcements, card settlements,
        // control replies and native task updates still belong to this turn and
        // must reach attached clients without starting another one. SessionId
        // also handles a done racing the CLI session announcement.
        let settled = state.saw_error || (state.saw_done && !state.awaiting_followup);
        if (settled || (state.saw_done && matches!(event, EngineEvent::Done { .. })))
            && !matches!(
                event,
                EngineEvent::SessionId(_)
                    | EngineEvent::TaskControlReply { .. }
                    | EngineEvent::ClaudeTask { .. }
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
        crate::engine::activity::observe(&self.run_id, &self.engine_id, &event);
        // A parked CLI can report background status both before and after its
        // visible turn settles. Reopen only when conversational output starts.
        let starts_followup = matches!(event, EngineEvent::Delta(_) | EngineEvent::Thinking(_) | EngineEvent::Message { .. });
        if state.awaiting_followup && starts_followup {
            state.saw_done = false;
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
            | EngineEvent::ClaudeTask { .. }
            | EngineEvent::ToolOutput { .. }
            | EngineEvent::Retry { .. } => self.status_event(state, event, keep_stdin),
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
            | EngineEvent::TaskControlReply { .. }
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

    fn status_event(&self, state: &mut TurnState, event: EngineEvent, keep_stdin: bool) {
        match event {
            EngineEvent::ToolOutput { tool_call_id, output } => {
                state.push(
                    &self.sink,
                    &self.run_id,
                    &self.engine_id,
                    "message",
                    serde_json::json!({
                        "role": "tool",
                        "text": "shell",
                        "toolCallId": tool_call_id,
                        "patch": true,
                        "partialResult": true,
                        "result": { "aggregatedOutput": output, "status": "running" },
                    }),
                );
            }
            EngineEvent::ClaudeTask { id, status, mut details } => {
                // Keep the canonical identity (including paused work) for a
                // synthetic terminal report if this process exits first.
                if matches!(status.as_str(), "running" | "paused") {
                    if !crate::engine::activity::track_claude_task(
                        &self.run_id, &id, &mut state.running_claude_tasks,
                    ) {
                        return;
                    }
                } else {
                    let run = details.get("run_id").and_then(Value::as_str);
                    let call = details.get("tool_use_id").and_then(Value::as_str);
                    state.finish_claude_task(&id, run, call);
                    if details.get("event").and_then(Value::as_str) == Some("inferred_stop") {
                        details.remove("event");
                    } else if status == "stopped" {
                        self.reopen_after_manual_stop(state, keep_stdin);
                    }
                }
                details.insert("id".into(), Value::String(id));
                details.insert("status".into(), Value::String(status));
                state.push(
                    &self.sink,
                    &self.run_id,
                    &self.engine_id,
                    "message",
                    serde_json::json!({
                        "role": AGENT_STATUS_ROLE, "text": "", "result": { "claudeTask": details },
                    }),
                );
            }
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
            EngineEvent::TaskControlReply { request_id, result } => {
                // Reconcile before waking the caller. A send immediately
                // after an ACK must see the new input availability.
                if let Some(reply) = self.registry.take_pending_rpc_reply(&self.run_id, &request_id) {
                    if result.is_ok() && !reply.is_closed() {
                        crate::engine::activity::acknowledge_claude_stop(&self.run_id, &request_id);
                        self.reopen_after_manual_stop(state, keep_stdin);
                    } else {
                        crate::engine::activity::cancel_claude_stop(&self.run_id, &request_id);
                    }
                    let _ = reply.send(result);
                }
            }
            EngineEvent::BackgroundTasks { pending } => {
                state.pending_background_tasks = pending;
                if !state.awaiting_followup {
                    return;
                }
                if pending == 0 {
                    if !self.reopen_after_manual_stop(state, keep_stdin) {
                        state.followup_rx = None;
                        self.registry.close_followup_input(&self.run_id);
                        state.followup_deadline.get_or_insert_with(|| {
                            tokio::time::Instant::now() + FOLLOWUP_START_TIMEOUT
                        });
                    }
                } else {
                    state.saw_done = false;
                    state.followup_deadline = None;
                    if state.followup_rx.is_none() && !keep_stdin {
                        self.park_input(state);
                    }
                }
            }
            _ => unreachable!("dispatch routes only metadata_event variants here"),
        }
    }

    // The visible turn already published done. With no automatic reply
    // outstanding, it is safe to commit the next frame immediately. Keep
    // the existing sender if a send has already claimed it.
    fn reopen_after_manual_stop(&self, state: &mut TurnState, keep_stdin: bool) -> bool {
        if !state.awaiting_followup
            || state.saw_error
            || !crate::engine::activity::confirm_claude_roster_stop(&self.run_id)
        {
            return false;
        }
        // The stopped evidence may precede the empty roster. The next
        // prompt must not inherit work we already know has ended.
        state.pending_background_tasks = 0;
        state.saw_done = true;
        state.followup_deadline = None;
        if state.followup_rx.is_none() && !keep_stdin {
            self.park_input(state);
        }
        true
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
                self.registry.close_stdin(&self.run_id);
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
