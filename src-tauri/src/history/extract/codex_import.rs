//! Codex Desktop serializes imported tool activity as ordinary messages.
//! The same rollout can continue with native turns where those strings are
//! literal user/model text. Never infer an import from the message body.

use super::{
    extract_codex_line, type_str, valid_context_window, wrapped_tag_only, CodexUsageKey, ImageMode,
    LineExtractor, LineRow, LineRows, COMPACT_SUMMARY_ROLE,
};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};

mod compaction;
mod messages;
use compaction::Compaction;
use messages::imported_row;

const NOTIFICATION: &str = "task_notification";

pub(super) fn is_notification(row: &LineRow) -> bool {
    row.role == "tool" && row.text == NOTIFICATION && row.result.is_some()
}

#[derive(Clone, Copy, PartialEq)]
enum Turn {
    Native,
    Imported,
    PendingCall,
    Ambiguous,
}

pub(super) fn extractor(images: ImageMode) -> LineExtractor<'static> {
    let turn = Cell::new(Turn::Native);
    let compact = RefCell::new(Compaction::default());
    Box::new(move |value| {
        let payload = &value["payload"];
        match type_str(value) {
            "event_msg" => match type_str(payload) {
                "item_completed"
                    if images == ImageMode::Collect
                        && turn.get() == Turn::Native
                        && type_str(&payload["item"]) == "FileChange" =>
                {
                    let Some(request_scope) = compact.borrow().receipt_scope(payload) else {
                        return Vec::new();
                    };
                    return file_change(&payload["item"], request_scope)
                        .into_iter()
                        .collect();
                }
                "task_started" => {
                    let imported = payload["turn_id"]
                        .as_str()
                        .is_some_and(|id| id.starts_with("external-import-turn-"));
                    turn.set(if imported {
                        Turn::Imported
                    } else {
                        Turn::Native
                    });
                }
                "task_complete" | "turn_aborted" => turn.set(Turn::Native),
                _ => {} // agent_message / user_message mirror response items.
            },
            "session_meta" | "turn_context" => turn.set(Turn::Native),
            "response_item" if turn.get() != Turn::Native => {
                if let Some(row) = imported_row(payload, value["timestamp"].as_str(), &turn) {
                    return compact.borrow_mut().observe(value, vec![row], turn.get());
                }
            }
            _ => {}
        }
        compact
            .borrow_mut()
            .observe(value, extract_codex_line(value, images), turn.get())
    })
}

// Only supply a receipt to the scoped call matcher. Never emit a second
// history message or infer a successful edit from shell output.
fn file_change(item: &Value, request_scope: usize) -> Option<LineRow> {
    let id = crate::engine::tool_call_identity(item["id"].as_str())?;
    let status = item["status"].as_str()?;
    let mut files = Vec::new();
    if status == "completed" {
        for (path, change) in item["changes"].as_object()? {
            if path.trim().is_empty() || !matches!(type_str(change), "add" | "update" | "delete") {
                continue;
            }
            let mut file = json!({ "path": path, "status": "completed" });
            if let Some(diff) = change["unified_diff"].as_str() {
                file["diff"] = json!(diff);
            }
            files.push(file);
        }
    }
    Some(LineRow {
        request_scope,
        codex_tool: Some(super::CodexTool::Function),
        tool_call_id: Some(id),
        result: Some(json!({
            "status": status, "isError": status != "completed",
            "details": {"perFileResults": files}
        })),
        ..LineRow::new("__codex_file_change__", String::new(), None)
    })
}

#[cfg(test)]
mod tests;
