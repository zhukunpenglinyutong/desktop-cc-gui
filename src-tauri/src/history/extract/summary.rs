use super::{LineRow, ScanSummary, COMPACT_SUMMARY_ROLE};
use crate::history::parse_ts_ms_str;

/// Bounded scan accumulator: keeps only what the sessions table stores.
#[derive(Default)]
pub(super) struct ScanAcc {
    count: i64,
    first_ts: Option<String>,
    last_ts: Option<String>,
    title: Option<String>,
    last_assistant_text: Option<String>,
}

impl ScanAcc {
    pub(super) fn accept(&mut self, row: LineRow) {
        if row.role == "__usage__" {
            return;
        }
        if row.role != COMPACT_SUMMARY_ROLE && !row.has_content() {
            return;
        }
        if self.count == 0 {
            self.first_ts = row.ts.clone();
        }
        self.count += 1;
        self.last_ts = row.ts.clone();
        match row.role.as_str() {
            "user" if self.title.is_none() && !row.text.is_empty() => {
                // Never restore the raw text of an attachment or injected
                // context when there is no actual question in the rollout.
                let body = crate::history::strip_title_noise(&row.text);
                if !body.is_empty() {
                    self.title = Some(crate::history::truncate_chars(&body, 80));
                }
            }
            "assistant" if !row.text.trim().is_empty() => self.last_assistant_text = Some(row.text),
            _ => {}
        }
    }

    pub(super) fn finish(self) -> ScanSummary {
        ScanSummary {
            native_title: None,
            native_title_error: None,
            title: self.title.unwrap_or_default(),
            preview: self
                .last_assistant_text
                .map(|t| crate::history::truncate_chars(&t, 120))
                .unwrap_or_default(),
            first_ts: self.first_ts.as_deref().and_then(parse_ts_ms_str),
            last_ts: self.last_ts.as_deref().and_then(parse_ts_ms_str),
            message_count: self.count,
        }
    }
}
