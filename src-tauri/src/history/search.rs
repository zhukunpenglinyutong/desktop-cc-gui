//! Full-text search over session message bodies (⌘L palette content tab).
//!
//! Architecture follows agentsview's proven shape: message text lives once
//! in `session_messages`, an external-content FTS5 table (`messages_fts`)
//! holds only the index, and db triggers keep both in the same transaction.
//! Two deliberate deviations:
//!
//! - Tokenizer is `trigram`, not `porter unicode61`: unicode61 treats a run
//!   of Chinese as one token, so CJK substring search is impossible.
//!   trigram matches substrings (≥3 chars) across Chinese, English and
//!   punctuation alike. Queries containing any token shorter than 3 chars
//!   would silently drop that token in FTS5 (verified: `"提交"` matches
//!   nothing, `"已生成" "提交"` matches as if only 已生成 were asked), so
//!   they take the LIKE fallback with exact AND semantics instead.
//! - Indexing is a background pass chained off the history scan rather
//!   than a fs watcher: the scan already knows which session files changed,
//!   so the indexer only re-parses those (fts_state stat stamp per session).

mod index;
mod query;
mod snippet;

pub use index::{index_pending, spawn_index};
pub use query::search;

use serde::Serialize;
use std::sync::Arc;

/// v2 added Pi/OMP compaction rows. v3 also reclassifies Codex summaries
/// and filters accepted internal frames from summaries. v4 corrects Codex
/// summary/answer pairing across turn boundaries. v5 restores Codex
/// function/custom tool calls, whose rows the old extractor dropped.
/// v6 filters citations. v7 recognizes fenced examples and filters recorded
/// frames split across assistant rows, including on non-Codex engines.
/// Old stamps stay valid for unaffected sessions (see PENDING_FROM).
pub(super) const INDEX_VERSION: &str = "7";

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SnippetPart {
    pub text: String,
    pub marked: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageSearchHit {
    pub engine: String,
    pub session_id: String,
    pub workspace_path: String,
    pub workspace_name: Option<String>,
    pub title: String,
    pub custom_title: Option<String>,
    pub updated_at: Option<i64>,
    pub role: String,
    pub snippet: Vec<SnippetPart>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageSearchPage {
    pub hits: Vec<MessageSearchHit>,
    pub has_more: bool,
    /// Sessions still awaiting (re)indexing at query time. While >0 the hit
    /// list can grow without the query changing.
    pub pending: i64,
    /// Microseconds spent on the query itself (FTS/LIKE scan + snippet
    /// build). The bookkeeping counts (pending sessions, corpus size) run
    /// outside this clock: they measure the index, not the search, and the
    /// palette's stats line quotes this number as the search time.
    pub elapsed_us: u64,
    /// Messages in the content index — the corpus the query ran against.
    /// Paired with `elapsed_us` in the palette's "searched N messages" line.
    pub total_messages: i64,
}

#[tauri::command]
pub async fn search_messages(
    state: tauri::State<'_, crate::AppState>,
    query: String,
    limit: Option<u32>,
    offset: Option<u32>,
) -> Result<MessageSearchPage, String> {
    let db = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || search(&db, &query, limit, offset))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests;
