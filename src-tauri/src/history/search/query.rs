use super::{
    index::pending_count,
    snippet::{like_snippet, lower_chars, split_marks},
    MessageSearchHit, MessageSearchPage, INDEX_VERSION,
};

/// Default/ceiling for one search page. The palette pages with LIMIT+1.
const DEFAULT_LIMIT: u32 = 20;
const MAX_LIMIT: u32 = 100;

/// Messages currently in the content index: the corpus a query runs
/// against, reported next to the search duration.
fn message_count(db: &crate::db::Db) -> Result<i64, String> {
    let conn = db.read();
    conn.query_row("SELECT COUNT(*) FROM session_messages", [], |r| r.get(0))
        .map_err(|e| e.to_string())
}

/// A token is FTS-safe when trigram can see it whole: 3+ chars. Shorter
/// tokens silently match nothing in FTS5, so they route to LIKE instead.
fn fts_safe(tokens: &[&str]) -> bool {
    !tokens.is_empty() && tokens.iter().all(|t| t.chars().count() >= 3)
}

/// AND of quoted terms: quoting literalizes FTS5 operators and punctuation
/// (agentsview's PrepareFTSQuery), so user input can never 500 the query.
fn fts_query(tokens: &[&str]) -> String {
    tokens
        .iter()
        .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ")
}

fn like_pattern(token: &str) -> String {
    let mut out = String::with_capacity(token.len() + 2);
    out.push('%');
    for ch in token.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('%');
    out
}

struct RawHit {
    engine: String,
    session_id: String,
    role: String,
    text: Option<String>,
    snippet_sql: Option<String>,
    workspace_path: String,
    workspace_name: Option<String>,
    title: String,
    custom_title: Option<String>,
    updated_at: Option<i64>,
}

/// Registration invalidates the stamp before the background indexer can
/// replace the text. A failed read also leaves the old text in place. In
/// either window, withhold marker-bearing rows from recorded sessions before
/// ranking or creating snippets. Only the parser can verify the exact hashes.
/// Successful v1/v2 stamps already filtered assistant text, but not summaries.
const VISIBLE_INDEXED_ROW: &str = "(
    m.role NOT IN ('__compact_summary__', 'assistant')
    OR NOT EXISTS (
        SELECT 1 FROM accepted_internal_frames a
        WHERE a.engine=m.engine AND a.session_id=m.session_id
    )
    OR EXISTS (
        SELECT 1 FROM fts_state f
        WHERE f.engine=m.engine AND f.session_id=m.session_id
          AND (f.version=?1 OR (f.version IN ('3', '4') AND m.engine!='codex') OR (m.role='assistant' AND f.version IN ('1', '2')))
    )
    OR instr(m.text, '<CCGUI_INTERNAL_')=0
)";

fn fts_search(
    db: &crate::db::Db,
    tokens: &[&str],
    limit: u32,
    offset: u32,
) -> Result<Vec<RawHit>, String> {
    let sql = format!(
        "WITH matched AS (
             SELECT rowid, bm25(messages_fts) AS rank
             FROM messages_fts WHERE messages_fts MATCH ?2
         ),
         best AS (
             SELECT m.id, m.engine, m.session_id, m.role, k.rank,
                    ROW_NUMBER() OVER (
                        PARTITION BY m.engine, m.session_id
                        ORDER BY k.rank, m.seq
                    ) AS rn
             FROM matched k JOIN session_messages m ON m.id = k.rowid
             WHERE {VISIBLE_INDEXED_ROW}
         )
         SELECT b.engine, b.session_id, b.role,
                snippet(messages_fts, 0, char(1), char(2), '…', 24),
                s.workspace_path, w.name, s.title, s.custom_title, s.updated_at
         FROM best b
         JOIN messages_fts ON messages_fts.rowid = b.id AND messages_fts MATCH ?2
         JOIN sessions s ON s.engine = b.engine AND s.session_id = b.session_id
         LEFT JOIN workspaces w ON w.path = s.workspace_path
         WHERE b.rn = 1
         ORDER BY b.rank ASC, s.updated_at DESC, b.engine, b.session_id
         LIMIT ?3 OFFSET ?4"
    );
    let conn = db.read();
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(
            rusqlite::params![
                INDEX_VERSION,
                fts_query(tokens),
                limit as i64 + 1,
                offset as i64
            ],
            |r| {
                Ok(RawHit {
                    engine: r.get(0)?,
                    session_id: r.get(1)?,
                    role: r.get(2)?,
                    text: None,
                    snippet_sql: Some(r.get(3)?),
                    workspace_path: r.get(4)?,
                    workspace_name: r.get(5)?,
                    title: r.get(6)?,
                    custom_title: r.get(7)?,
                    updated_at: r.get(8)?,
                })
            },
        )
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

fn like_search(
    db: &crate::db::Db,
    tokens: &[&str],
    limit: u32,
    offset: u32,
) -> Result<Vec<RawHit>, String> {
    let likes = (0..tokens.len())
        .map(|i| format!("m.text LIKE ?{} ESCAPE '\\'", i + 2))
        .collect::<Vec<_>>()
        .join(" AND ");
    let sql = format!(
        "SELECT m.engine, m.session_id, m.role, m.text,
                s.workspace_path, w.name, s.title, s.custom_title, s.updated_at
         FROM (
             SELECT m.*, ROW_NUMBER() OVER (
                 PARTITION BY m.engine, m.session_id ORDER BY m.seq
             ) AS rn
             FROM session_messages m
             WHERE {likes} AND {VISIBLE_INDEXED_ROW}
         ) m
         JOIN sessions s ON s.engine = m.engine AND s.session_id = m.session_id
         LEFT JOIN workspaces w ON w.path = s.workspace_path
         WHERE m.rn = 1
         ORDER BY s.updated_at DESC, m.engine, m.session_id
         LIMIT ?{} OFFSET ?{}",
        tokens.len() + 2,
        tokens.len() + 3,
    );
    let mut params: Vec<rusqlite::types::Value> = std::iter::once(INDEX_VERSION.to_owned())
        .chain(tokens.iter().map(|t| like_pattern(t)))
        .map(Into::into)
        .collect();
    params.push((limit as i64 + 1).into());
    params.push((offset as i64).into());
    let conn = db.read();
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(params), |r| {
            Ok(RawHit {
                engine: r.get(0)?,
                session_id: r.get(1)?,
                role: r.get(2)?,
                text: Some(r.get(3)?),
                snippet_sql: None,
                workspace_path: r.get(4)?,
                workspace_name: r.get(5)?,
                title: r.get(6)?,
                custom_title: r.get(7)?,
                updated_at: r.get(8)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

/// Blocking search body (spawn_blocking in the command): FTS with bm25 +
/// snippet() for 3+-char tokens, LIKE with a Rust-side snippet otherwise.
/// Order is fixed: bm25 relevance (recency as the tie-break) on the FTS
/// path, recency on the LIKE path (short tokens carry no ranking signal).
pub fn search(
    db: &crate::db::Db,
    query: &str,
    limit: Option<u32>,
    offset: Option<u32>,
) -> Result<MessageSearchPage, String> {
    let trimmed = query.trim();
    let limit = limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let offset = offset.unwrap_or(0);
    // Reporting, not searching: the corpus count happens before the elapsed
    // clock starts (same for the pending count after it stops).
    let total_messages = message_count(db)?;
    if trimmed.is_empty() {
        return Ok(MessageSearchPage {
            hits: vec![],
            has_more: false,
            pending: pending_count(db)?,
            elapsed_us: 0,
            total_messages,
        });
    }
    let started = std::time::Instant::now();
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    let needles: Vec<Vec<char>> = tokens.iter().map(|t| lower_chars(t)).collect();
    let raw = if fts_safe(&tokens) {
        fts_search(db, &tokens, limit, offset)?
    } else {
        // Short tokens have no ranking signal; recency is the honest order.
        like_search(db, &tokens, limit, offset)?
    };
    let has_more = raw.len() as u32 > limit;
    let hits = raw
        .into_iter()
        .take(limit as usize)
        .map(|hit| {
            let snippet = match (hit.snippet_sql, hit.text) {
                (Some(sql), _) => split_marks(&sql),
                (None, Some(text)) => like_snippet(&text, &needles),
                (None, None) => vec![],
            };
            MessageSearchHit {
                engine: hit.engine,
                session_id: hit.session_id,
                workspace_path: hit.workspace_path,
                workspace_name: hit.workspace_name,
                title: hit.title,
                custom_title: hit.custom_title,
                updated_at: hit.updated_at,
                role: hit.role,
                snippet,
            }
        })
        .collect();
    let elapsed_us = started.elapsed().as_micros().min(u64::MAX as u128) as u64;
    Ok(MessageSearchPage {
        hits,
        has_more,
        pending: pending_count(db)?,
        elapsed_us,
        total_messages,
    })
}
