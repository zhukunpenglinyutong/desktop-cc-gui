use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::history::reader::SessionPage;

pub(super) fn response(
    page: SessionPage,
    before_seq: Option<i64>,
    known_revision: Option<&str>,
) -> Result<Value, String> {
    let Some(known_revision) = known_revision.filter(|_| before_seq.is_none()) else {
        return serde_json::to_value(page).map_err(|error| error.to_string());
    };
    let mut hash = Sha256::new();
    serde_json::to_writer(&mut hash, &page).map_err(|error| error.to_string())?;
    let revision = format!("{:x}", hash.finalize());
    if known_revision == revision {
        return Ok(json!({
            "messages": [],
            "nextBefore": page.next_before,
            "historyRevision": revision,
            "historyUnchanged": true,
        }));
    }
    let mut payload = serde_json::to_value(page).map_err(|error| error.to_string())?;
    payload["historyRevision"] = Value::String(revision);
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(next_before: i64) -> SessionPage {
        SessionPage {
            messages: Vec::new(),
            next_before: Some(next_before),
            subagent_history: Vec::new(),
            latest_usage: Some(json!({"input_tokens": 24})),
        }
    }

    #[test]
    fn latest_page_revision_returns_confirmation_or_updated_content() {
        let initial = response(page(10), None, Some("")).unwrap();
        let revision = initial["historyRevision"].as_str().unwrap();
        let unchanged = response(page(10), None, Some(revision)).unwrap();
        assert_eq!(
            unchanged,
            json!({
                "messages": [], "nextBefore": 10, "historyRevision": revision, "historyUnchanged": true
            })
        );

        let mut updated = page(10);
        updated.latest_usage = Some(json!({"input_tokens": 48}));
        let changed = response(updated, None, Some(revision)).unwrap();
        assert_eq!(changed["latestUsage"]["input_tokens"], 48);
        assert_ne!(changed["historyRevision"], initial["historyRevision"]);
        assert!(changed.get("historyUnchanged").is_none());
        assert_ne!(
            response(page(11), None, Some(revision)).unwrap()["historyRevision"],
            revision
        );
    }

    #[test]
    fn older_and_non_opted_in_pages_keep_the_original_response() {
        let current = serde_json::to_value(page(10)).unwrap();
        assert_eq!(response(page(10), None, None).unwrap(), current);
        assert_eq!(response(page(10), Some(11), Some("")).unwrap(), current);
    }
}
