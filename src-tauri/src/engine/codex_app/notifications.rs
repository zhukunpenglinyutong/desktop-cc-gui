//! Route matched notifications, server requests, and deferred answer replies.
use super::items::handle_item;
use super::plan::plan_id_for;
use super::questions::{park_question, question_cards};
use super::{non_blank, Handled, TurnView};
use crate::engine::qoder_session::jsonrpc_result_response;
use crate::engine::{codex_approval, EngineEvent, TurnCore, TurnState};
use crate::event_sink::{Emit, EventSink};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Classify and project one decoded frame.
pub(super) fn route(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    value: &Value,
) -> Handled {
    let Some(method) = value.get("method").and_then(Value::as_str) else {
        if let Some(request_id) = value.get("id").and_then(Value::as_str) {
            let result = if let Some(error) = value.get("error") {
                let message = error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("Codex rejected the question answer");
                Err(format!(
                    "Codex did not accept the question answer: {}",
                    crate::engine::reader::redact_secrets(message)
                ))
            } else {
                Ok(value.get("result").cloned().unwrap_or(Value::Null))
            };
            core.registry
                .resolve_pending_rpc_reply(&core.run_id, request_id, result);
        }
        return Handled::Ignore;
    };
    let params = value.get("params").unwrap_or(&Value::Null);
    match value.get("id").filter(|id| !id.is_null()) {
        Some(id) => handle_server_request(core, state, view, method, id, params),
        None => handle_notification(core, state, view, method, params),
    }
}

/// A server→client request: the CLI is blocked until this is answered.
fn handle_server_request(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    method: &str,
    id: &Value,
    params: &Value,
) -> Handled {
    match method {
        // The reason this transport exists: the model's own multiple-choice
        // question becomes an app card and the turn stays parked until the user
        // picks. `answer_frame` writes the response later, on this same pipe.
        "item/tool/requestUserInput" => {
            let (cards, ids) = question_cards(params);
            if cards.is_empty() || is_foreign_thread(view, params) || is_foreign_turn(view, params)
            {
                // A stale or unrenderable card cannot be answered from this
                // turn. Reply explicitly so the peer can continue.
                return Handled::Answer(jsonrpc_result_response(id, json!({ "answers": {} })));
            }
            park_question(core, state, id, params, cards, ids);
            Handled::Parked
        }
        "item/commandExecution/requestApproval"
        | "item/fileChange/requestApproval"
        | "item/permissions/requestApproval" => {
            if owns_turn(view, params) {
                if let Some(handled) = view
                    .approvals
                    .as_mut()
                    .and_then(|a| a.request(core, state, method, id, params))
                {
                    return handled;
                }
            }
            Handled::Answer(jsonrpc_result_response(id, codex_approval::decline(method)))
        }
        "mcpServer/elicitation/request" => {
            Handled::Answer(jsonrpc_result_response(id, json!({ "action": "decline" })))
        }
        // Unknown ask: only the peer knows the shape. An empty result still
        // settles its request — silence is what would deadlock the turn.
        _ => Handled::Answer(jsonrpc_result_response(id, json!({}))),
    }
}

/// A notification scoped to a thread other than the one this run drives.
///
/// A `spawn_agent` sub-agent runs as its own thread on this app-server, and
/// its items, usage and `turn/completed` stream through this same pump.
/// Measured on 0.170.0: the sub-agent's `turn/completed` arrives while the
/// parent turn is still working. Read as this run's terminal frame, it tore
/// the tree down mid-tool-call: the parent turn died without a completion or
/// abort record, and every process it had started died with the job. The
/// parent learns the sub-agent's result through its own items, so foreign
/// frames are not projected at all.
///
/// Frames that name no thread (account, MCP startup) and frames that arrive
/// before the run's thread is known are not foreign.
pub(super) fn is_foreign_thread(view: &TurnView, params: &Value) -> bool {
    let Some(own) = view.thread_id.as_deref() else {
        return false;
    };
    [
        params.get("threadId"),
        params.pointer("/thread/id"),
        params.pointer("/turn/threadId"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .any(|thread_id| thread_id != own)
}

pub(super) fn conflicting_turn_ids(params: &Value) -> bool {
    non_blank(params.get("turnId"))
        .zip(non_blank(params.pointer("/turn/id")))
        .is_some_and(|(flat, nested)| flat != nested)
}

/// Unlike ordinary notifications, an approval must identify *both* the
/// thread and turn. Child threads share the same app-server connection.
fn owns_turn(view: &TurnView, params: &Value) -> bool {
    view.thread_id
        .as_deref()
        .is_some_and(|id| !id.is_empty() && params["threadId"] == id)
        && view
            .turn_id
            .as_deref()
            .is_some_and(|id| !id.is_empty() && params["turnId"] == id)
}

/// Multiple turns can share a thread. Once its active turn is known, a
/// delayed item or terminal frame from an earlier turn cannot belong to it.
/// Older notices with no turn id still follow the thread-level filter.
fn is_foreign_turn(view: &TurnView, params: &Value) -> bool {
    let active = view
        .turn_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let reported =
        non_blank(params.get("turnId")).or_else(|| non_blank(params.pointer("/turn/id")));
    matches!((active, reported), (Some(active), Some(reported)) if active != reported)
}

/// A notification: no reply is expected, so anything unknown is ignorable.
fn handle_notification(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    method: &str,
    params: &Value,
) -> Handled {
    if is_foreign_thread(view, params)
        || is_foreign_turn(view, params)
        || conflicting_turn_ids(params)
    {
        return Handled::Ignore;
    }

    if matches!(
        method,
        "item/agentMessage/delta" | "item/reasoning/textDelta" | "item/reasoning/summaryTextDelta"
    ) && params["delta"]
        .as_str()
        .is_some_and(|text| !text.is_empty())
    {
        // No response has been requested yet. A resumed stream must never
        // open this turn's generation timer on the previous answer.
        if view.usage.phase == UsagePhase::Opening && state.native_session_id.is_some() {
            return Handled::Ignore;
        }
        view.usage.stream_boundary(params, true);
    }

    observe_approvals(core, state, view, method, params);
    match method {
        "item/agentMessage/delta" => {
            project_delta(
                core,
                state,
                params,
                &mut view.streamed_message,
                EngineEvent::Delta,
            );
        }
        "item/reasoning/textDelta" | "item/reasoning/summaryTextDelta" => {
            project_delta(
                core,
                state,
                params,
                &mut view.streamed_reasoning,
                EngineEvent::Thinking,
            );
        }
        "item/started" | "item/completed" => {
            if let Some(item) = params.get("item") {
                // Tool work and the wait for a start reply are not generation.
                let kind = item["type"].as_str();
                if (method == "item/completed" && kind == Some("agentMessage"))
                    || (method == "item/started"
                        && !matches!(kind, Some("agentMessage" | "reasoning" | "plan") | None))
                {
                    view.usage.stream_boundary(params, false);
                }
                let thread_id = params.get("threadId").and_then(Value::as_str);
                handle_item(
                    core,
                    state,
                    view,
                    item,
                    method == "item/completed",
                    thread_id,
                );
            }
        }
        // Plan body streaming (EXPERIMENTAL): draft preview only. The schema
        // warns the concatenated deltas need not match the completed plan
        // item, so the review text below comes from the item, never from
        // accumulating these.
        "item/plan/delta" if view.plan_mode => project_plan_draft(core, state, params),
        // The server moved this turn to another model (safety reroute): the
        // response's own account of what is answering, so the check flags it
        // instead of leaving the launch selection looking confirmed.
        "model/rerouted" => {
            if let Some(to) = non_blank(params.get("toModel")) {
                core.dispatch_event(
                    state,
                    EngineEvent::Served {
                        model: Some(to.to_string()),
                        effort: None,
                    },
                );
            }
        }
        // Terminal. A failed turn arrives here as a completion whose status is
        // `failed` with an explanatory message, so both shapes are read the
        // same; `turn/failed` is handled defensively in case a newer CLI emits
        // a notification this schema does not know.
        "turn/completed" | "turn/failed" => {
            view.end_usage();
            return finish_turn(core, state, method, params);
        }
        // Non-terminal by contract (`willRetry`): the CLI is retrying an
        // upstream call, so the turn keeps running and the UI shows a notice.
        "error" => {
            let message = params
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("codex reported an error");
            core.dispatch_event(state, EngineEvent::Warn(message.to_string()));
        }
        // `turn/plan/updated` carries a task checklist, not plan content.
        // Unknown notices must never open a plan review.
        _ => project_thread_update(core, state, view, method, params),
    }
    Handled::Ignore
}

fn observe_approvals(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    method: &str,
    params: &Value,
) {
    if view.approvals.is_some() {
        if owns_turn(view, params)
            || (method == "serverRequest/resolved"
                && view
                    .thread_id
                    .as_deref()
                    .is_some_and(|id| params["threadId"] == id))
        {
            if let Some(approvals) = view.approvals.as_mut() {
                approvals.observe(core, state, method, params);
            }
        }
    }
}

fn project_delta(
    core: &TurnCore,
    state: &mut TurnState,
    params: &Value,
    streamed_item: &mut Option<String>,
    event: fn(String) -> EngineEvent,
) {
    let Some(delta) = params
        .get("delta")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
    else {
        return;
    };
    // A completed item repeats streamed text. Remember its id so we do
    // not append the settled snapshot on top of the live row.
    if let Some(item_id) = params.get("itemId").and_then(Value::as_str) {
        *streamed_item = Some(item_id.to_string());
    }
    core.dispatch_event(state, event(delta.to_string()));
}

fn project_plan_draft(core: &TurnCore, state: &mut TurnState, params: &Value) {
    if let (Some(thread_id), Some(delta)) = (
        params.get("threadId").and_then(Value::as_str),
        params.get("delta").and_then(Value::as_str),
    ) {
        if !delta.is_empty() {
            core.dispatch_event(
                state,
                EngineEvent::PlanDraft {
                    plan_id: plan_id_for(thread_id),
                    text: delta.to_string(),
                    replace: false,
                },
            );
        }
    }
}

fn finish_turn(core: &TurnCore, state: &mut TurnState, method: &str, params: &Value) -> Handled {
    let turn = params.get("turn");
    let failed = method == "turn/failed"
        || turn
            .and_then(|turn| turn.get("status"))
            .and_then(Value::as_str)
            == Some("failed");
    let message = turn
        .and_then(|turn| turn.pointer("/error/message"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if failed || !message.is_empty() {
        core.dispatch_event(
            state,
            EngineEvent::Error(if message.is_empty() {
                "codex reported a failed turn".to_string()
            } else {
                message.to_string()
            }),
        );
    }

    Handled::Ended
}

/// Project token usage onto the shape the app's usage panel parses. `last` is
/// the most recent response's occupancy — what the context meter shows — while
/// `total` is the billed-session cumulative. Returns None when the report
/// carries nothing usable, so a bare Done keeps its previous numbers.
pub(super) fn usage_payload(usage: &Value, context_window: Option<&Value>) -> Option<Value> {
    let last = usage.get("last")?;
    let mut out = Map::new();
    for (from, to) in [
        ("inputTokens", "input_tokens"),
        ("cachedInputTokens", "cached_input_tokens"),
        ("cacheWriteInputTokens", "cache_write_input_tokens"),
        ("outputTokens", "output_tokens"),
        ("reasoningOutputTokens", "reasoning_output_tokens"),
        ("totalTokens", "total_tokens"),
    ] {
        if let Some(field) = last.get(from).filter(|field| count(field).is_some()) {
            out.insert(to.to_string(), field.clone());
        }
    }
    if out.is_empty() {
        return None;
    }
    if let Some(window) = context_window.filter(|window| capacity(window).is_some()) {
        out.insert("model_context_window".to_string(), window.clone());
    }
    Some(Value::Object(out))
}

fn count(value: &Value) -> Option<u64> {
    value.as_u64().filter(|&n| n < 1 << 53)
}

fn capacity(value: &Value) -> Option<u64> {
    count(value).filter(|&n| n > 0)
}

#[derive(Default, PartialEq)]
enum UsagePhase {
    #[default]
    Opening,
    Starting,
    Live,
    Compact,
    Closed,
}

/// Store only protocol counters and identity, never an entire incoming frame.
struct Reading {
    thread: String,
    turn: Option<String>,
    step: Option<String>,
    cumulative: Option<u64>,
    last: Option<Value>,
    window: Option<u64>,
}

impl Reading {
    fn parse(params: &Value) -> Option<Self> {
        let thread = non_blank(params.get("threadId"))?;
        let turn = non_blank(params.get("turnId"));
        if non_blank(params.pointer("/thread/id")).is_some_and(|id| id != thread)
            || non_blank(params.pointer("/turn/threadId")).is_some_and(|id| id != thread)
            || non_blank(params.pointer("/turn/id")).is_some_and(|id| Some(id) != turn)
        {
            return None;
        }
        let usage = &params["tokenUsage"];
        let step = [&usage["last"], usage, params]
            .into_iter()
            .find_map(|source| {
                non_blank(source.get("usage_step_id"))
                    .or_else(|| non_blank(source.get("usageStepId")))
            });
        let total = &usage["total"];
        let cumulative = count(&total["totalTokens"]).or_else(|| {
            let sum = count(&total["inputTokens"])? + count(&total["outputTokens"])?;
            (sum < 1 << 53).then_some(sum)
        });
        let window = capacity(&usage["modelContextWindow"])
            .or_else(|| capacity(&params["modelContextWindow"]));
        let last = usage_payload(usage, None);
        if last.is_none() && window.is_none() && cumulative.is_none() {
            return None;
        }
        Some(Self {
            thread: thread.into(),
            turn: turn.map(str::to_owned),
            step: step.map(str::to_owned),
            cumulative,
            last,
            window,
        })
    }
}

// The reader owns one running timer. Before confirmation several candidates
// can share it, and multiple reports can arrive before any can be dispatched.
// Keep only the boundaries needed to reconstruct the selected spans.
const MAX_PENDING: usize = 64;

enum Pending {
    Stream {
        turn: String,
        active: bool,
        at: Instant,
    },
    Report(Reading, Instant),
}

#[derive(Default)]
struct Generation {
    since: Option<Instant>,
    elapsed: Duration,
}

impl Generation {
    fn boundary(&mut self, active: bool, at: Instant) {
        if active {
            self.since.get_or_insert(at);
        } else if let Some(start) = self.since.take() {
            self.elapsed += at.duration_since(start);
        }
    }
}

#[derive(Default)]
pub(super) struct TurnUsage {
    phase: UsagePhase,
    pending: Vec<Pending>,
    generation: Option<Generation>,
    discard_generation: bool,
    resume_total: Option<u64>,
    current_total: Option<u64>,
    // Only snapshots at the current cumulative count can be replayed.
    // Lower counts are stale even when their window metadata differs.
    snapshots: Vec<Value>,
}

impl TurnUsage {
    fn stream_boundary(&mut self, params: &Value, active: bool) {
        if self.phase == UsagePhase::Live {
            if let Some(clock) = &mut self.generation {
                clock.boundary(active, Instant::now());
            }
            return;
        }
        if self.phase != UsagePhase::Starting {
            return;
        }
        // Even unidentified deltas open the shared reader timer. Its span
        // must not be used as evidence for the first confirmed report.
        if active {
            self.generation.get_or_insert_default();
        }
        let Some(turn) = non_blank(params.get("turnId")) else {
            return;
        };
        if self.pending.len() >= MAX_PENDING || non_blank(params.get("threadId")).is_none() {
            return;
        }
        // A long sequence of text deltas needs only one start marker.
        let last = self.pending.iter().rev().find_map(|event| match event {
            Pending::Stream {
                turn: id, active, ..
            } if id == turn => Some(*active),
            Pending::Report(r, _)
                if active && r.turn.as_deref() == Some(turn) && r.last.is_some() =>
            {
                Some(false)
            }
            _ => None,
        });
        if active != last.unwrap_or(false) {
            self.pending.push(Pending::Stream {
                turn: turn.into(),
                active,
                at: Instant::now(),
            });
        }
    }
}

impl TurnView {
    pub(super) fn begin_usage(&mut self, compact: bool) {
        self.usage.phase = if compact {
            UsagePhase::Compact
        } else {
            UsagePhase::Starting
        };
        // Anything observed before submitting input predates this response,
        // including updates received before the thread/resume reply.
        for event in std::mem::take(&mut self.usage.pending) {
            if let Pending::Report(reading, _) = event {
                if Some(&reading.thread) != self.thread_id.as_ref() {
                    continue;
                }
                self.remember_baseline(reading);
            }
        }
    }

    pub(super) fn end_usage(&mut self) {
        if self.usage.phase == UsagePhase::Starting {
            let window = self
                .usage
                .pending
                .iter()
                .rev()
                .find_map(|event| match event {
                    Pending::Report(reading, _) if reading.turn.is_none() => reading.window,
                    _ => None,
                });
            self.update_window(window);
        }
        self.usage.pending.clear();
        self.usage.discard_generation |= self.usage.generation.take().is_some();
        self.usage.phase = UsagePhase::Closed;
    }

    pub(super) fn dispatch_done(&self, core: &TurnCore, state: &mut TurnState, event: EngineEvent) {
        // An unconfirmed stream must not time a baseline or a Done echo.
        if self.usage.discard_generation {
            dispatch_measured(core, state, event, 0);
        } else {
            core.dispatch_event(state, event);
        }
    }

    pub(super) fn confirm_usage(
        &mut self,
        core: &TurnCore,
        state: &mut TurnState,
        id: Option<&str>,
    ) {
        let Some(id) = id else { return };
        self.turn_id.get_or_insert_with(|| id.to_owned());
        if self.usage.phase != UsagePhase::Starting || self.turn_id.as_deref() != Some(id) {
            return;
        }
        // Only thread/resume establishes a baseline. An unconfirmed candidate
        // on this thread may have an arbitrarily high cumulative count.
        let mut emitted = false;
        for event in std::mem::take(&mut self.usage.pending) {
            match event {
                Pending::Stream { turn, active, at } if turn == id => {
                    if let Some(clock) = &mut self.usage.generation {
                        clock.boundary(active, at);
                    }
                }
                Pending::Report(reading, at) if reading.turn == self.turn_id => {
                    emitted |= self.apply_reading(core, state, reading, at);
                }
                Pending::Report(reading, _) if reading.turn.is_none() => {
                    self.update_window(reading.window);
                }
                _ => {}
            }
        }
        // The reader consumed its provisional timer on dispatch. Keep the
        // selected clock only if the next report still spans startup.
        if emitted
            && self
                .usage
                .generation
                .as_ref()
                .is_some_and(|g| g.since.is_none() && g.elapsed.is_zero())
        {
            self.usage.generation = None;
        }
        self.usage.phase = UsagePhase::Live;
    }

    fn remember_baseline(&mut self, reading: Reading) {
        if reading
            .cumulative
            .zip(self.usage.resume_total)
            .is_some_and(|(n, old)| n < old)
        {
            return;
        }
        self.update_window(reading.window);
        if let Some(total) = reading.cumulative {
            self.usage.resume_total = Some(total);
            if let Some(last) = reading.last {
                self.usage.snapshots = vec![last.clone()];
                self.last_usage = Some(self.with_window(json!({"context_usage": last})));
            }
        }
    }

    fn update_window(&mut self, window: Option<u64>) {
        if let Some(window) = window {
            let latest = self.last_usage.get_or_insert_with(|| json!({}));
            latest["model_context_window"] = window.into();
        }
    }

    fn with_window(&self, mut payload: Value) -> Value {
        if let Some(window) = self
            .last_usage
            .as_ref()
            .and_then(|u| u.get("model_context_window"))
        {
            payload["model_context_window"] = window.clone();
        }
        payload
    }

    fn observe_usage(&mut self, core: &TurnCore, state: &mut TurnState, params: &Value) {
        let Some(reading) = Reading::parse(params) else {
            return;
        };
        match self.usage.phase {
            UsagePhase::Opening | UsagePhase::Starting => {
                // A hung or noisy server cannot retain an unbounded backlog.
                if self.usage.pending.len() < MAX_PENDING {
                    self.usage
                        .pending
                        .push(Pending::Report(reading, Instant::now()));
                }
            }
            UsagePhase::Live if self.turn_id.is_none() || reading.turn != self.turn_id => {
                self.update_window(reading.window);
            }
            UsagePhase::Live | UsagePhase::Compact => {
                self.apply_reading(core, state, reading, Instant::now());
            }
            UsagePhase::Closed => {}
        }
    }

    /// True when dispatch consumed the reader's current generation timer.
    fn apply_reading(
        &mut self,
        core: &TurnCore,
        state: &mut TurnState,
        reading: Reading,
        at: Instant,
    ) -> bool {
        let previous = self.usage.current_total.or(self.usage.resume_total);
        if reading
            .cumulative
            .zip(previous)
            .is_some_and(|(n, old)| n < old)
        {
            return false;
        }
        self.update_window(reading.window);
        let Some(last) = reading.last else {
            return false;
        };
        let mut occupancy_only = self.usage.phase == UsagePhase::Compact;
        if let Some(total) = reading.cumulative {
            if Some(total) == previous {
                if self.usage.snapshots.contains(&last) {
                    return false;
                }
                // Compaction rewrites the estimate in last without a new
                // billed response. Keep both estimates to reject a late echo.
                occupancy_only = true;
            } else {
                self.usage.snapshots.clear();
            }
            self.usage.current_total = Some(total);
            // Retain the billed snapshot and a bounded tail of re-estimates.
            if self.usage.snapshots.len() >= 64 {
                self.usage.snapshots.remove(1);
            }
            self.usage.snapshots.push(last.clone());
        }
        let mut payload = self.with_window(if occupancy_only {
            json!({"context_usage":last})
        } else {
            last
        });
        if let Some(step) = reading.step.filter(|_| !occupancy_only) {
            payload["usage_step_id"] = step.into();
        }
        self.last_usage = Some(payload.clone());
        let event = EngineEvent::Usage(payload);
        if let Some(clock) = &mut self.usage.generation {
            let ms = if occupancy_only {
                0
            } else {
                clock.boundary(false, at);
                std::mem::take(&mut clock.elapsed).as_millis() as u64
            };
            dispatch_measured(core, state, event, ms);
            if !occupancy_only && self.usage.phase == UsagePhase::Live {
                self.usage.generation = None;
            }
        } else {
            core.dispatch_event(state, event);
        }
        true
    }
}

/// Let the reader assign the normal sequence, session and timestamp. Its
/// single timer cannot split deferred reports, so replace just that field
/// on the way to the original sink, before any later frame is dispatched.
fn dispatch_measured(core: &TurnCore, state: &mut TurnState, event: EngineEvent, ms: u64) {
    struct Measured {
        sink: Arc<EventSink>,
        ms: u64,
    }
    impl Emit for Measured {
        fn emit_json(&self, _: &str, batch: &str) {
            let events: Vec<Value> = serde_json::from_str(batch).expect("reader event batch");
            for mut event in events {
                if matches!(event["kind"].as_str(), Some("usage" | "done")) {
                    if self.ms > 0 {
                        event["genMs"] = self.ms.into();
                    } else if let Some(fields) = event.as_object_mut() {
                        fields.remove("genMs");
                    }
                }
                self.sink.push(event);
            }
        }
    }
    let measured = TurnCore {
        sink: EventSink::new(Arc::new(Measured {
            sink: core.sink.clone(),
            ms,
        })),
        registry: core.registry.clone(),
        engine_id: core.engine_id.clone(),
        run_id: core.run_id.clone(),
        db: core.db.clone(),
        followup: None,
    };
    measured.dispatch_event(state, event);
    measured.sink.flush();
}

fn project_thread_update(
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    method: &str,
    params: &Value,
) {
    match method {
        "thread/tokenUsage/updated" => view.observe_usage(core, state, params),
        "thread/name/updated" => {
            // Notifications are scoped to this connection and may be late.
            // Wake the same reader that watches external edits so the latest
            // persisted name wins, without blocking the streaming turn.
            if view.isolated_home.is_none()
                && view
                    .thread_id
                    .as_deref()
                    .is_some_and(|id| params["threadId"] == id)
            {
                crate::history::codex_titles::request_sync();
            }
        }
        "thread/started" => {
            if let Some(thread_id) = params.pointer("/thread/id").and_then(Value::as_str) {
                core.dispatch_event(state, EngineEvent::SessionId(thread_id.to_string()));
            }
        }
        _ => {}
    }
}
