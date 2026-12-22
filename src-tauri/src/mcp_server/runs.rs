//! Follows chat turns on the engine event stream, so `wait_session` can tell
//! when a run started over MCP settles and what it answered last.
//!
//! The desktop learns a run's id only after its spawn returns, and the first
//! events can beat that reply, so the few newest runs are followed before
//! anyone adopts them; runs started over MCP are kept until many newer ones.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{json, Value};
use tokio::sync::watch;

use crate::event_sink::{Emit, ENGINE_EVENT_NAME};

/// Runs not (yet) started over MCP that are followed at once.
const MAX_UNADOPTED: usize = 16;
/// Runs started over MCP that are remembered at once.
const MAX_ADOPTED: usize = 64;
/// The text kept per run, in bytes; a longer one keeps its end.
const MAX_ANSWER_BYTES: usize = 200_000;
/// How often a wait re-checks the run's process: a reader that is
/// force-aborted never emits a terminal event, and a parked run settles by
/// leaving the registry.
const RECHECK_EVERY: Duration = Duration::from_secs(5);
/// Events are flushed in batches; a run whose process is gone gets this long
/// for its terminal event to arrive.
const FLUSH_GRACE: Duration = Duration::from_millis(800);

#[derive(Default, Clone)]
struct Run {
    session_id: Option<String>,
    /// Text since the last tool call.
    segment: String,
    /// The last non-empty segment closed by a tool call.
    answer: String,
    outcome: Option<Outcome>,
    asking: bool,
    adopted: bool,
    stopped: bool,
}

impl Run {
    fn stop_if_active(&mut self, is_parked: impl FnOnce() -> bool) {
        if self.outcome.is_none() || (matches!(self.outcome, Some(Outcome::Parked)) && is_parked())
        {
            self.stopped = true;
        }
    }
}

#[derive(Clone)]
enum Outcome {
    Parked,
    Done,
    Error(String),
}

#[derive(Default)]
struct Inner {
    runs: HashMap<String, Run>,
    order: VecDeque<String>,
}

impl Inner {
    fn run(&mut self, run_id: &str) -> &mut Run {
        if !self.runs.contains_key(run_id) {
            self.evict_oldest(false, MAX_UNADOPTED - 1);
            self.order.push_back(run_id.to_string());
        }
        self.runs.entry(run_id.to_string()).or_default()
    }

    /// Forgets the oldest runs of one kind until at most `keep` are left.
    fn evict_oldest(&mut self, adopted: bool, keep: usize) {
        let mut count = self
            .runs
            .values()
            .filter(|run| run.adopted == adopted)
            .count();
        while count > keep {
            let Some(position) = self
                .order
                .iter()
                .position(|id| self.runs.get(id).is_some_and(|run| run.adopted == adopted))
            else {
                return;
            };
            if let Some(id) = self.order.remove(position) {
                self.runs.remove(&id);
            }
            count -= 1;
        }
    }
}

/// One engine event, borrowed: big tool payloads are never copied.
#[derive(Deserialize)]
struct Wire<'a> {
    #[serde(rename = "runId", borrow)]
    run_id: Option<Cow<'a, str>>,
    #[serde(rename = "sessionId", borrow)]
    session_id: Option<Cow<'a, str>>,
    #[serde(borrow)]
    kind: Cow<'a, str>,
    #[serde(borrow)]
    data: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct MessageData<'a> {
    #[serde(borrow)]
    role: Option<Cow<'a, str>>,
    #[serde(borrow)]
    text: Option<Cow<'a, str>>,
}

pub(super) struct Runs {
    inner: Mutex<Inner>,
    settled: watch::Sender<u64>,
}

/// Registered on the app's broadcast emitter while the server is on.
pub(super) struct Tap(pub std::sync::Arc<Runs>);

impl Emit for Tap {
    fn emit_json(&self, name: &str, raw_json: &str) {
        if name == ENGINE_EVENT_NAME {
            self.0.record_json(raw_json);
        }
    }
}

impl Default for Runs {
    fn default() -> Self {
        Self::new()
    }
}

impl Runs {
    pub(super) fn new() -> Self {
        Self {
            inner: Mutex::default(),
            settled: watch::Sender::new(0),
        }
    }

    /// Records one flushed batch: a JSON array of engine events.
    pub(super) fn record_json(&self, raw_json: &str) {
        let Ok(events) = serde_json::from_str::<Vec<Wire>>(raw_json) else {
            return;
        };
        let mut any_settled = false;
        {
            let mut inner = self.inner.lock();
            for event in &events {
                let Some(run_id) = event.run_id.as_deref() else {
                    continue;
                };
                let run = inner.run(run_id);
                if let Some(session_id) = event.session_id.as_deref() {
                    if run.session_id.as_deref() != Some(session_id) {
                        run.session_id = Some(session_id.to_string());
                    }
                }
                any_settled |= apply(run, &event.kind, event.data);
            }
        }
        if any_settled {
            self.settled.send_modify(|count| *count += 1);
        }
    }

    /// Marks a run as started over MCP: only those can be waited on or stopped.
    pub(super) fn adopt(&self, run_id: &str) {
        let mut inner = self.inner.lock();
        inner.run(run_id).adopted = true;
        inner.evict_oldest(true, MAX_ADOPTED);
    }

    fn is_adopted(&self, run_id: &str) -> bool {
        self.inner
            .lock()
            .runs
            .get(run_id)
            .is_some_and(|run| run.adopted)
    }

    /// MCP asked to stop the run, so its `done` reads as stopped.
    pub(super) fn request_stop(
        &self,
        run_id: &str,
        is_parked: impl FnOnce() -> bool,
    ) -> Result<(), String> {
        let mut inner = self.inner.lock();
        match inner.runs.get_mut(run_id) {
            Some(run) if run.adopted => {
                run.stop_if_active(is_parked);
                Ok(())
            }
            _ => Err(unknown_run(run_id)),
        }
    }

    /// A session can have several past provisional answers. Only the one
    /// still registered for a follow-up belongs to this stop.
    pub(super) fn note_interrupted(&self, key: &str, is_parked: impl Fn(&str) -> bool) {
        let mut inner = self.inner.lock();
        for (run_id, run) in inner.runs.iter_mut() {
            if run_id != key && run.session_id.as_deref() != Some(key) {
                continue;
            }
            run.stop_if_active(|| is_parked(run_id));
        }
    }

    /// Waits up to `timeout` for the run to settle and reports where it is.
    /// `is_live`: the run's process is mid-turn. `is_parked`: it finished its
    /// turn but stays to report on a background task it started.
    pub(super) async fn wait(
        &self,
        run_id: &str,
        timeout: Duration,
        is_live: impl Fn() -> bool,
        is_parked: impl Fn() -> bool,
    ) -> Result<Value, String> {
        if !self.is_adopted(run_id) {
            return Err(unknown_run(run_id));
        }
        let deadline = tokio::time::Instant::now() + timeout;
        let mut settled = self.settled.subscribe();
        loop {
            let parked = is_parked();
            if !parked {
                if let Some(report) = self.report(run_id, false) {
                    return Ok(report);
                }
            }
            if !parked && !is_live() {
                tokio::time::sleep(FLUSH_GRACE).await;
                if is_parked() || is_live() {
                    continue;
                }
                return Ok(self
                    .report(run_id, true)
                    .unwrap_or_else(|| json!({ "status": "stopped" })));
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Ok(self.running_report(run_id, parked));
            }
            let next_check = (now + RECHECK_EVERY).min(deadline);
            let _ = tokio::time::timeout_at(next_check, settled.changed()).await;
        }
    }

    /// The run's final report once it settled; `gone` also reports a run
    /// whose process vanished without a terminal event.
    fn report(&self, run_id: &str, gone: bool) -> Option<Value> {
        let mut inner = self.inner.lock();
        let run = inner.runs.get_mut(run_id)?;
        // A provisional answer can still be followed by turn_resumed. Only
        // freeze it after the reader has left and its last batch has arrived.
        if matches!(run.outcome, Some(Outcome::Parked)) {
            if !gone {
                return None;
            }
            run.outcome = Some(Outcome::Done);
        }
        let status = match (&run.outcome, run.stopped) {
            (Some(Outcome::Error(error)), false) => {
                return Some(json!({
                    "status": "error",
                    "session_id": run.session_id,
                    "error": error,
                    "answer": last_answer(run),
                }));
            }
            (Some(_), true) => "stopped",
            (Some(Outcome::Done | Outcome::Parked), false) => "done",
            (None, _) if gone => "stopped",
            (None, _) => return None,
        };
        Some(json!({
            "status": status,
            "session_id": run.session_id,
            "answer": last_answer(run),
        }))
    }

    fn running_report(&self, run_id: &str, parked: bool) -> Value {
        let inner = self.inner.lock();
        let run = inner.runs.get(run_id).cloned().unwrap_or_default();
        let note = if run.asking {
            "It asked the user a question in CC GUI and waits for the answer there. Tell the user, then call wait_session again."
        } else if parked {
            "It finished a turn but waits for a background task it started and will continue by itself. Call wait_session again."
        } else {
            "Still working. Call wait_session again to keep waiting."
        };
        json!({
            "status": "running",
            "session_id": run.session_id,
            "note": note,
        })
    }
}

/// Applies one event to its run; true when the run just settled.
fn apply(run: &mut Run, kind: &str, data: Option<&RawValue>) -> bool {
    let data = data.map(RawValue::get).unwrap_or("null");
    match kind {
        "delta" => {
            run.asking = false;
            if let Ok(text) = serde_json::from_str::<Cow<str>>(data) {
                append_capped(&mut run.segment, &text);
            }
        }
        "message" => {
            let Ok(message) = serde_json::from_str::<MessageData>(data) else {
                return false;
            };
            match message.role.as_deref() {
                Some("tool") if !run.segment.trim().is_empty() => {
                    run.answer = std::mem::take(&mut run.segment);
                }
                Some("tool") => run.segment.clear(),
                // Engines that send whole messages instead of deltas.
                Some("assistant") if run.segment.is_empty() => {
                    if let Some(text) = message.text {
                        append_capped(&mut run.segment, &text);
                    }
                }
                _ => {}
            }
        }
        "question" => run.asking = true,
        "question_settled" => run.asking = false,
        // A background task's follow-up turn reopens a run that said done.
        "turn_resumed" => {
            run.outcome = None;
            run.segment.clear();
        }
        "done" if matches!(run.outcome, None | Some(Outcome::Parked)) => {
            run.outcome = Some(
                if serde_json::from_str::<Value>(data)
                    .is_ok_and(|data| data["awaitingFollowup"] == true)
                {
                    Outcome::Parked
                } else {
                    Outcome::Done
                },
            );
            return true;
        }
        "error" if matches!(run.outcome, None | Some(Outcome::Parked)) => {
            let message = serde_json::from_str::<String>(data).unwrap_or_else(|_| data.to_string());
            run.outcome = Some(Outcome::Error(message));
            return true;
        }
        _ => {}
    }
    false
}

fn last_answer(run: &Run) -> &str {
    if run.segment.trim().is_empty() {
        &run.answer
    } else {
        &run.segment
    }
}

fn append_capped(text: &mut String, more: &str) {
    text.push_str(more);
    if text.len() > MAX_ANSWER_BYTES {
        let mut cut = text.len() - MAX_ANSWER_BYTES;
        while !text.is_char_boundary(cut) {
            cut += 1;
        }
        text.drain(..cut);
    }
}

fn unknown_run(run_id: &str) -> String {
    format!("unknown run_id {run_id}: use a run_id returned by start_session or send_message since CC GUI last started")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(run: &str, kind: &str, data: Value) -> Value {
        json!({ "runId": run, "sessionId": "s1", "kind": kind, "data": data })
    }

    fn record(runs: &Runs, events: &[Value]) {
        runs.record_json(&Value::Array(events.to_vec()).to_string());
    }

    async fn wait_settled(runs: &Runs, run: &str) -> Value {
        runs.wait(run, Duration::from_secs(1), || true, || false)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn interjections_on_one_session_keep_answers_and_stop_ownership_separate() {
        for (first, second) in [("mcp", "desktop"), ("desktop", "mcp")] {
            let runs = Runs::new();
            record(
                &runs,
                &[
                    event(first, "delta", json!("first")),
                    event(first, "done", json!({})),
                ],
            );
            runs.adopt("mcp");
            if second == "mcp" {
                let status = runs
                    .wait(second, Duration::ZERO, || true, || false)
                    .await
                    .unwrap();
                assert_eq!(status["status"], "running");
                assert!(status.get("answer").is_none());
            }
            assert!(runs.request_stop("desktop", || false).is_err());
            record(
                &runs,
                &[
                    event(second, "delta", json!("second")),
                    event(second, "done", json!({})),
                ],
            );
            let result = wait_settled(&runs, "mcp").await;
            assert_eq!(
                result["answer"],
                if first == "mcp" { "first" } else { "second" }
            );
        }
    }

    #[tokio::test]
    async fn reports_the_text_after_the_last_tool_call_as_the_answer() {
        let runs = Runs::new();
        runs.adopt("r");
        record(
            &runs,
            &[
                event("r", "delta", json!("Let me look.")),
                event(
                    "r",
                    "message",
                    json!({ "role": "tool", "text": "Read", "result": { "big": "x" } }),
                ),
                event("r", "delta", json!("Final ")),
                event("r", "delta", json!("verdict \"quoted\"")),
                event("r", "done", json!({ "usage": null })),
            ],
        );
        let report = wait_settled(&runs, "r").await;
        assert_eq!(report["status"], "done");
        assert_eq!(report["answer"], "Final verdict \"quoted\"");
        assert_eq!(report["session_id"], "s1");
    }

    #[tokio::test]
    async fn keeps_the_answer_when_a_tool_call_ends_the_turn() {
        let runs = Runs::new();
        runs.adopt("r");
        record(
            &runs,
            &[
                event("r", "delta", json!("Merge it.")),
                event(
                    "r",
                    "message",
                    json!({ "role": "tool", "text": "TodoWrite" }),
                ),
                event("r", "done", json!({})),
            ],
        );
        assert_eq!(wait_settled(&runs, "r").await["answer"], "Merge it.");
    }

    #[tokio::test]
    async fn follows_events_that_arrive_before_the_run_is_adopted() {
        let runs = Runs::new();
        record(
            &runs,
            &[
                event("r", "delta", json!("early")),
                event("r", "done", json!({})),
            ],
        );
        runs.adopt("r");
        assert_eq!(wait_settled(&runs, "r").await["answer"], "early");
    }

    #[tokio::test]
    async fn refuses_runs_not_started_over_mcp() {
        let runs = Runs::new();
        record(&runs, &[event("theirs", "done", json!({}))]);
        assert!(runs
            .wait("theirs", Duration::from_secs(1), || true, || false)
            .await
            .is_err());
        assert!(runs.request_stop("theirs", || false).is_err());
    }

    #[tokio::test]
    async fn reports_an_error_with_its_message() {
        let runs = Runs::new();
        runs.adopt("r");
        record(&runs, &[event("r", "error", json!("rate limited"))]);
        let report = wait_settled(&runs, "r").await;
        assert_eq!(report["status"], "error");
        assert_eq!(report["error"], "rate limited");
    }

    #[tokio::test]
    async fn reports_a_run_stopped_over_mcp_as_stopped() {
        let runs = Runs::new();
        runs.adopt("r");
        runs.request_stop("r", || false).unwrap();
        record(&runs, &[event("r", "done", json!({}))]);
        assert_eq!(wait_settled(&runs, "r").await["status"], "stopped");
    }

    #[tokio::test]
    async fn reports_a_run_the_user_stopped_by_session_as_stopped() {
        let runs = Runs::new();
        runs.adopt("r");
        record(&runs, &[event("r", "delta", json!("half"))]);
        runs.note_interrupted("s1", |_| false);
        record(&runs, &[event("r", "done", json!({}))]);
        assert_eq!(wait_settled(&runs, "r").await["status"], "stopped");
    }

    #[tokio::test(start_paused = true)]
    async fn stopping_a_later_turn_cannot_rewrite_a_completed_handoff() {
        let runs = Runs::new();
        runs.adopt("old");
        runs.adopt("unread");
        runs.adopt("new");
        record(
            &runs,
            &[
                event("unread", "done", json!({"awaitingFollowup": true})),
                event("old", "delta", json!("prior answer")),
                event("old", "done", json!({"awaitingFollowup": true})),
                event("new", "launch", json!({})),
            ],
        );
        let before = runs
            .wait("old", Duration::ZERO, || false, || false)
            .await
            .unwrap();
        assert_eq!(before["status"], "done");
        runs.note_interrupted("s1", |_| false);
        runs.request_stop("old", || true).unwrap();
        runs.request_stop("unread", || false).unwrap();
        record(&runs, &[event("new", "done", json!({}))]);
        assert_eq!(wait_settled(&runs, "old").await, before);
        let unread = runs
            .wait("unread", Duration::ZERO, || false, || false)
            .await
            .unwrap();
        assert_eq!(unread["status"], "done");
        assert_eq!(wait_settled(&runs, "new").await["status"], "stopped");
    }

    #[tokio::test]
    async fn stopping_a_finished_run_keeps_it_done() {
        let runs = Runs::new();
        runs.adopt("r");
        record(&runs, &[event("r", "done", json!({}))]);
        runs.request_stop("r", || false).unwrap();
        assert_eq!(wait_settled(&runs, "r").await["status"], "done");
    }

    #[tokio::test(start_paused = true)]
    async fn keeps_waiting_while_a_background_task_will_resume_the_turn() {
        let runs = Runs::new();
        runs.adopt("r");
        record(
            &runs,
            &[
                event("r", "delta", json!("Tests run in the background.")),
                event("r", "done", json!({})),
            ],
        );
        let report = runs
            .wait("r", Duration::from_secs(30), || false, || true)
            .await
            .unwrap();
        assert_eq!(report["status"], "running");
        assert!(report["note"].as_str().unwrap().contains("background task"));

        record(
            &runs,
            &[
                event("r", "turn_resumed", json!(null)),
                event("r", "delta", json!("All green.")),
                event("r", "done", json!({})),
            ],
        );
        let report = runs
            .wait("r", Duration::from_secs(30), || false, || false)
            .await
            .unwrap();
        assert_eq!(report["status"], "done");
        assert_eq!(report["answer"], "All green.");
    }

    #[tokio::test(start_paused = true)]
    async fn followup_timeout_supersedes_only_provisional_done() {
        for (parked, expected) in [(true, "error"), (false, "done")] {
            let runs = Runs::new();
            runs.adopt("r");
            record(
                &runs,
                &[
                    event("r", "done", json!({"awaitingFollowup": parked})),
                    event("r", "error", json!("CCGUI_FOLLOWUP_TIMEOUT")),
                ],
            );
            let report = runs
                .wait("r", Duration::from_secs(1), || false, || false)
                .await
                .unwrap();
            assert_eq!(report["status"], expected);
            if parked {
                assert_eq!(report["error"], "CCGUI_FOLLOWUP_TIMEOUT");
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn returns_running_when_the_wait_times_out() {
        let runs = Runs::new();
        runs.adopt("r");
        record(&runs, &[event("r", "question", json!({}))]);
        let report = runs
            .wait("r", Duration::from_secs(30), || true, || false)
            .await
            .unwrap();
        assert_eq!(report["status"], "running");
        assert!(report["note"].as_str().unwrap().contains("question"));
    }

    #[tokio::test(start_paused = true)]
    async fn wakes_up_when_the_run_settles() {
        let runs = std::sync::Arc::new(Runs::new());
        runs.adopt("r");
        let waiter = {
            let runs = std::sync::Arc::clone(&runs);
            tokio::spawn(async move {
                runs.wait("r", Duration::from_secs(200), || true, || false)
                    .await
            })
        };
        tokio::time::sleep(Duration::from_secs(1)).await;
        record(&runs, &[event("r", "done", json!({}))]);
        assert_eq!(waiter.await.unwrap().unwrap()["status"], "done");
    }

    #[tokio::test(start_paused = true)]
    async fn reports_a_run_whose_process_vanished_as_stopped() {
        let runs = Runs::new();
        runs.adopt("r");
        let report = runs
            .wait("r", Duration::from_secs(30), || false, || false)
            .await
            .unwrap();
        assert_eq!(report["status"], "stopped");
    }

    #[test]
    fn forgets_old_runs_nobody_adopted_but_keeps_adopted_ones() {
        let runs = Runs::new();
        runs.adopt("mine");
        for index in 0..(MAX_UNADOPTED * 2) {
            record(
                &runs,
                &[event(&format!("user-{index}"), "delta", json!("x"))],
            );
        }
        let inner = runs.inner.lock();
        assert!(inner.runs.contains_key("mine"));
        assert_eq!(
            inner.runs.values().filter(|run| !run.adopted).count(),
            MAX_UNADOPTED
        );
        assert!(!inner.runs.contains_key("user-0"));
    }

    #[test]
    fn keeps_the_end_of_an_overlong_answer_on_a_char_boundary() {
        let mut text = String::new();
        append_capped(&mut text, &"字".repeat(MAX_ANSWER_BYTES));
        assert!(text.len() <= MAX_ANSWER_BYTES);
        assert!(text.ends_with('字'));
    }

    #[tokio::test]
    async fn reports_parked_run_stopped_by_mcp_or_ui_as_stopped() {
        for via_mcp in [true, false] {
            let runs = Runs::new();
            runs.adopt("r");
            record(
                &runs,
                &[
                    event("r", "delta", json!("first")),
                    event("r", "done", json!({ "awaitingFollowup": true })),
                ],
            );
            if via_mcp {
                runs.request_stop("r", || true).unwrap();
            } else {
                runs.note_interrupted("r", |id| id == "r");
            }
            let report = runs
                .wait("r", Duration::from_secs(1), || false, || false)
                .await
                .unwrap();
            assert_eq!(report["status"], "stopped");
        }
    }
}
