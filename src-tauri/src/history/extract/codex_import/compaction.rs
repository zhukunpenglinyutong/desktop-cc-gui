use super::{type_str, LineRow, LineRows, Turn, Value, COMPACT_SUMMARY_ROLE};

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
    response_id: Option<String>,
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
            // Some clients include an explicit turn on late reports.
            if let (Some(expected), Some(actual)) =
                (self.turn_id.as_deref(), payload["turn_id"].as_str())
            {
                if actual != expected {
                    return Vec::new();
                }
            }
            if let Some(usage) = rows.first_mut() {
                if let Some(pending) = &mut self.pending {
                    super::super::replace_usage(&mut pending.usage, usage.usage.take());
                    return Vec::new();
                }
                usage.request_scope = self.request_scope;
            }
            return rows;
        }
        if self.pending.is_some()
            && kind == "token_usage_record"
            && self.response_id.is_none()
            && payload["turn_id"].as_str() == self.turn_id.as_deref()
        {
            self.response_id = record_id(&payload["response_id"]);
            return rows;
        }
        if kind == "compacted" && payload.is_object() {
            return self.marker(value);
        }

        // A deferred answer retains its original scope even if the current
        // record opens the next request.
        let previous = self.pending.take();
        self.response_id = None;
        self.advance_request(kind, event, payload);
        for row in &mut rows {
            row.request_scope = self.request_scope;
        }
        if kind == "response_item" && turn == Turn::Native {
            self.observe_message(payload, &mut rows);
        }
        if let Some(row) = previous {
            rows.insert(0, row);
        }
        rows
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
        if metadata["turn_id"].as_str() != self.turn_id.as_deref() {
            return;
        }
        if self.turn_id.is_some()
            && row.role == "user"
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
    fn marker(&mut self, value: &Value) -> LineRows {
        let payload = &value["payload"];
        let message = payload["message"].as_str().unwrap_or_default();
        let ts = value["timestamp"].as_str().map(str::to_owned);
        let response_id = self.response_id.take();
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
                && matches_compaction_text(message, &row.text)
            {
                row.assistant_phase = None;
                if self.turn_id.is_none() {
                    row.role = "context_summary".into();
                    return vec![row];
                }
                row.role = COMPACT_SUMMARY_ROLE.into();
                row.confirmed_compact = true;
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
        rows.push(marker);
        rows
    }
}

fn matches_compaction_text(summary: &str, answer: &str) -> bool {
    // The recovery prompt may prepend an introduction and omit the source
    // block. Keep the original text and sources on the history row.
    let matches = |body: &str| {
        !body.is_empty()
            && summary
                .trim_end()
                .strip_suffix(body)
                .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('\n'))
    };
    let answer = answer.trim_end();
    if matches(answer) {
        return true;
    }
    let Some((before_tag, _)) = answer
        .strip_suffix("</oai-mem-citation>")
        .and_then(|text| text.rsplit_once("<oai-mem-citation>"))
    else {
        return false;
    };
    before_tag.rsplit_once('\n').is_some_and(|(body, indent)| {
        indent.len() <= 3 && indent.bytes().all(|byte| byte == b' ') && matches(body.trim_end())
    })
}

fn record_id(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|id| !id.trim().is_empty())
        .map(str::to_owned)
}
