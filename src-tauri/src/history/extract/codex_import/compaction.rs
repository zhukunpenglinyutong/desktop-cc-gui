use super::{valid_context_window, CodexUsageKey, type_str, LineRow, LineRows, Turn, Value, COMPACT_SUMMARY_ROLE};

/// A record and its adjacent token_count snapshots describe one response.
/// Keep the record even without counters: some rollouts supply those only in
/// last_token_usage. A foreign record also identifies its untagged snapshots.
enum UsageRecord {
    Foreign,
    Current {
        key: CodexUsageKey,
        usage: Option<Value>,
    },
}

/// A local summarizer writes an ordinary assistant response immediately
/// before its usage record and the structural `compacted` entry. Hold at most
/// one possible summary. A different record, abort or EOF releases it intact.
#[derive(Default)]
pub(super) struct Compaction {
    turn_id: Option<String>,
    // A task can start without a prompt (native compaction), and a prompt
    // can start a request in a legacy rollout without task events.
    request_scope: usize,
    public_message: bool,
    pending: Option<LineRow>,
    summary_response_id: Option<String>,
    record: Option<UsageRecord>,
}

impl Compaction {
    pub(super) fn receipt_scope(&self, payload: &Value) -> Option<usize> {
        let turn_id = self.turn_id.as_deref()?;
        (payload["turn_id"].as_str() == Some(turn_id)).then_some(self.request_scope)
    }

    pub(super) fn observe(&mut self, value: &Value, mut rows: LineRows, turn: Turn) -> LineRows {
        let payload = &value["payload"];
        let kind = type_str(value);
        let event = if kind == "event_msg" {
            type_str(payload)
        } else {
            ""
        };
        if event == "token_count" {
            self.observe_count(payload, rows.pop().and_then(|row| row.usage));
            return Vec::new();
        }

        // Finish the preceding response before advancing the task, emitting a
        // marker or flushing a deferred assistant (including the EOF sentinel).
        let previous_usage = self.finish_record();
        if kind == "compacted" && payload.is_object() {
            return self.marker(value, previous_usage);
        }
        if kind == "token_usage_record" {
            let id = record_id(&payload["response_id"]);
            self.record = Some(if self.foreign_turn(payload) {
                UsageRecord::Foreign
            } else {
                UsageRecord::Current {
                    key: id.as_ref().map_or(CodexUsageKey::Ambiguous, |id| {
                        CodexUsageKey::Response(id.clone())
                    }),
                    usage: payload.get("usage")
                        .filter(|u| crate::engine::codex_usage::has_response_counters(u))
                        .cloned(),
                }
            });
            // Only an adjacent, same-turn record can confirm a local summary.
            // A second record must first release the earlier response intact.
            if self.pending.as_ref().is_some_and(|row| row.usage.is_none())
                && self.summary_response_id.is_none()
                && payload["turn_id"].as_str() == self.turn_id.as_deref()
            {
                self.summary_response_id = id;
                return rows;
            }
        }

        // A deferred answer retains its original scope even if the current
        // record opens the next request.
        let previous = self.pending.take();
        self.summary_response_id = None;
        self.advance_request(kind, event, payload);
        for row in &mut rows {
            row.request_scope = self.request_scope;
        }
        if kind == "response_item" && turn == Turn::Native {
            self.observe_message(payload, &mut rows);
        }
        if let Some(row) = previous.or(previous_usage) {
            rows.insert(0, row);
        }
        rows
    }

    fn foreign_turn(&self, payload: &Value) -> bool {
        self.turn_id
            .as_deref()
            .zip(payload["turn_id"].as_str())
            .is_some_and(|(a, b)| a != b)
    }

    fn observe_count(&mut self, payload: &Value, last: Option<Value>) {
        if self.foreign_turn(payload) {
            return;
        }
        if matches!(self.record, Some(UsageRecord::Foreign)) && payload["turn_id"].is_string() {
            // An explicitly current count cannot be the foreign record's echo.
            self.record = None;
        }
        let record = self.record.get_or_insert(UsageRecord::Current {
            key: CodexUsageKey::Snapshot,
            usage: None,
        });
        let UsageRecord::Current { usage, .. } = record else {
            return;
        };
        // The extracted row contains only last_token_usage. A cumulative-only
        // report can still tell us the window for the preceding response.
        let window = valid_context_window(&payload["info"])
            .or_else(|| usage.as_ref().and_then(valid_context_window));
        if last.is_some() {
            *usage = last;
        }
        if let (Some(window), Some(reading)) = (window, usage) {
            reading["model_context_window"] = window;
        }
    }

    fn finish_record(&mut self) -> Option<LineRow> {
        let UsageRecord::Current { key, usage } = self.record.take()?
        else {
            return None;
        };
        // An identified but unmeasured response still has a place in the
        // turn. An unkeyed, window-only token_count is not a new response.
        if usage.is_none() && key == CodexUsageKey::Snapshot {
            return None;
        }
        if let Some(pending) = &mut self.pending {
            pending.usage = usage;
            pending.codex_usage_key = Some(key);
            return None;
        }
        Some(LineRow {
            request_scope: self.request_scope,
            codex_usage_key: Some(key),
            usage,
            ..LineRow::new("__usage__", String::new(), None)
        })
    }

    fn advance_request(&mut self, kind: &str, event: &str, payload: &Value) {
        let changed_context = kind == "turn_context"
            && payload["turn_id"]
                .as_str()
                .is_some_and(|id| Some(id) != self.turn_id.as_deref());
        if event == "task_started" || changed_context {
            self.request_scope += 1;
            self.turn_id = record_id(&payload["turn_id"]);
            self.public_message = false;
        } else if kind == "session_meta" || matches!(event, "task_complete" | "turn_aborted") {
            self.request_scope += 1;
            self.turn_id = None;
            self.public_message = false;
        } else if kind == "response_item" && payload["role"] == "user" {
            self.request_scope += 1;
        } else if event == "item_completed" && type_str(&payload["item"]) == "AgentMessage" {
            // An explicit public reply must survive even when quoted verbatim.
            self.public_message = true;
        }
    }

    fn observe_message(&mut self, payload: &Value, rows: &mut LineRows) {
        let public = std::mem::take(&mut self.public_message);
        let [row] = rows.as_mut_slice() else { return };
        let metadata = &payload["internal_chat_message_metadata_passthrough"];
        if self.turn_id.is_none() || metadata["turn_id"].as_str() != self.turn_id.as_deref() {
            return;
        }
        if row.role == "user"
            && row.text.trim() == "/compact"
            && row.images.is_empty()
            && !row.images_omitted
        {
            row.confirmed_compact = true;
        } else if !public && row.role == "assistant" && row.images.is_empty() && !row.images_omitted
        {
            self.pending = rows.pop();
        }
    }

    /// Only collapse a response positively paired by the CLI. The CLI's
    /// wrapper text can change, but the summary itself must match exactly.
    /// Missing or contradictory evidence leaves the original answer intact.
    fn marker(&mut self, value: &Value, report: Option<LineRow>) -> LineRows {
        let payload = &value["payload"];
        let message = payload["message"].as_str().unwrap_or_default();
        let ts = value["timestamp"].as_str().map(str::to_owned);
        let response_id = self.summary_response_id.take();
        let compact_id = payload["compaction_response_id"].as_str();
        let latest = &payload["latest_token_usage_record"];
        let turns = [payload["turn_id"].as_str(), latest["turn_id"].as_str()];
        let consistent = turns
            .iter()
            .flatten()
            .all(|id| Some(*id) == self.turn_id.as_deref())
            && latest["response_id"]
                .as_str()
                .zip(compact_id)
                .is_none_or(|(a, b)| a == b);
        let mut rows = Vec::new();
        if let Some(mut row) = self.pending.take() {
            if consistent
                && response_id.is_some()
                && response_id.as_deref() == compact_id
                && message
                    .strip_suffix(&row.text)
                    .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('\n'))
            {
                row.role = COMPACT_SUMMARY_ROLE.into();
                row.confirmed_compact = true;
                row.codex_usage_key = row.usage.as_ref().map(|_| CodexUsageKey::Snapshot);
                row.ts = ts.or(row.ts);
                return vec![row];
            }
            rows.push(row);
        }
        let mut marker = LineRow::new(COMPACT_SUMMARY_ROLE, message.to_owned(), ts);
        marker.request_scope = self.request_scope;
        // Remote or textless compaction has no response row to pair. Require
        // explicit turn evidence before linking it to a command.
        marker.confirmed_compact = consistent && turns.iter().any(Option::is_some);
        if let Some(reading) = report {
            // A remote compaction can follow a real answer in the same task.
            // Its own identified reading belongs on the marker, not the answer.
            if marker.confirmed_compact
                && matches!(
                    &reading.codex_usage_key,
                    Some(CodexUsageKey::Response(id)) if Some(id.as_str()) == compact_id
                )
            {
                marker.usage = reading.usage;
                marker.codex_usage_key = Some(CodexUsageKey::Snapshot);
            } else {
                rows.push(reading);
            }
        }
        rows.push(marker);
        rows
    }
}

fn record_id(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|id| !id.trim().is_empty())
        .map(str::to_owned)
}
