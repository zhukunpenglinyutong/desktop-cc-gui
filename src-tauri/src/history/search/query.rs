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
    /// FTS returns a marked snippet. LIKE returns the original message.
    content: String,
    workspace_path: String,
    workspace_name: Option<String>,
    title: String,
    custom_title: Option<String>,
    updated_at: Option<i64>,
}

// Filter before ranking and snippet generation. The main query and the
// stale-row check share a snapshot, so a registration cannot fall between them.
const VISIBLE_INDEXED_ROW: &str = "m.id NOT IN (SELECT value FROM json_each(?1))";

fn stale_frame_ids(conn: &rusqlite::Connection) -> Result<Vec<usize>, String> {
    let mut sessions = conn
        .prepare(
            "SELECT DISTINCT a.engine, a.session_id FROM accepted_internal_frames a
             LEFT JOIN fts_state f ON f.engine=a.engine AND f.session_id=a.session_id
             WHERE f.version IS NOT ?1",
        )
        .map_err(|e| e.to_string())?;
    let mut rows = sessions.query([INDEX_VERSION]).map_err(|e| e.to_string())?;
    let mut hidden = Vec::new();
    while let Some(session) = rows.next().map_err(|e| e.to_string())? {
        let engine: String = session.get(0).map_err(|e| e.to_string())?;
        let id: String = session.get(1).map_err(|e| e.to_string())?;
        let (hashes, _) = crate::db::accepted_internal_frames_from(conn, &engine, &id)?;
        let mut stmt = conn
            .prepare_cached(
                "SELECT id, role, CASE WHEN role IN ('assistant','context_summary','__compact_summary__')
                     THEN text ELSE '' END FROM session_messages
                 WHERE engine=?1 AND session_id=?2 ORDER BY seq",
            )
            .map_err(|e| e.to_string())?;
        let messages = stmt
            .query_map([&engine, &id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .map_err(|e| e.to_string())?;
        hidden.extend(crate::history::extract::stale_frame_rows(
            messages.map(|r| r.map_err(|e| e.to_string())),
            &hashes,
        )?);
    }
    Ok(hidden)
}

fn query_hits(
    db: &crate::db::Db,
    sql: &str,
    params: Vec<rusqlite::types::Value>,
) -> Result<Vec<RawHit>, String> {
    let mut conn = db.read();
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    let hidden = serde_json::to_string(&stale_frame_ids(&tx)?).map_err(|e| e.to_string())?;
    let params = rusqlite::params_from_iter(std::iter::once(hidden.into()).chain(params));
    let mut stmt = tx.prepare(sql).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(params, |r| {
            Ok(RawHit {
                engine: r.get(0)?,
                session_id: r.get(1)?,
                role: r.get(2)?,
                content: r.get(3)?,
                workspace_path: r.get(4)?,
                workspace_name: r.get(5)?,
                title: r.get(6)?,
                custom_title: r.get(7)?,
                updated_at: r.get(8)?,
            })
        })
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<_, _>>().map_err(|e| e.to_string())
}

fn fts_search(
    db: &crate::db::Db,
    tokens: &[&str],
    limit: u32,
    offset: u32,
) -> Result<Vec<RawHit>, String> {
    // Only the final page needs a second MATCH to build highlighted snippets.
    // CROSS JOIN keeps SQLite from starting that lookup with the whole FTS table.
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
         ),
         page AS (
             SELECT b.*, s.workspace_path, s.title, s.custom_title, s.updated_at
             FROM best b
             JOIN sessions s ON s.engine = b.engine AND s.session_id = b.session_id
             WHERE b.rn = 1
             ORDER BY b.rank, s.updated_at DESC, b.engine, b.session_id
             LIMIT ?3 OFFSET ?4
         )
         SELECT p.engine, p.session_id, p.role,
                snippet(messages_fts, 0, char(1), char(2), '…', 24),
                p.workspace_path, w.name, p.title, p.custom_title, p.updated_at
         FROM page p
         CROSS JOIN messages_fts ON messages_fts.rowid = p.id AND messages_fts MATCH ?2
         LEFT JOIN workspaces w ON w.path = p.workspace_path
         ORDER BY p.rank, p.updated_at DESC, p.engine, p.session_id"
    );
    query_hits(
        db,
        &sql,
        vec![
            fts_query(tokens).into(),
            (limit as i64 + 1).into(),
            (offset as i64).into(),
        ],
    )
}

fn like_search(
    db: &crate::db::Db,
    tokens: &[&str],
    limit: u32,
    offset: u32,
    total_messages: i64,
) -> Result<Vec<RawHit>, String> {
    let likes = (0..tokens.len())
        .map(|i| format!("m.text LIKE ?{} ESCAPE '\\'", i + 2))
        .collect::<Vec<_>>()
        .join(" AND ");
    // Probe a bounded prefix in page order. Each seek stops at the first
    // visible match, using UNIQUE(engine, session_id, seq). Sparse matches
    // beyond the prefix are cheaper to find in one sequential table scan.
    // SQLite's single MIN returns the row holding that unique minimum seq.
    let take = tokens.len() + 2;
    let skip = take + 1;
    // Use the covering index to cap the probe at 10% of the reported row
    // count, even if a recent chat is very long. A stale count only affects
    // the plan. The fallback includes recent rows, so UNION removes repeats.
    let probe = 2 * (limit + 1);
    let row_budget = total_messages / (10 * i64::from(probe));
    let sql = format!(
        "WITH candidates AS MATERIALIZED (
             SELECT engine, session_id FROM sessions
             ORDER BY updated_at DESC, engine, session_id LIMIT {probe}
         ),
         recent AS MATERIALIZED (
             SELECT (
                 SELECT m.id FROM session_messages m
                 WHERE m.engine = s.engine AND m.session_id = s.session_id
                   AND {likes} AND {VISIBLE_INDEXED_ROW}
                 ORDER BY m.seq LIMIT 1
             ) AS id
             FROM candidates s
             LIMIT CASE WHEN ?{take} + ?{skip} <= {probe} AND NOT EXISTS (
                 SELECT 1 FROM candidates c WHERE EXISTS (
                     SELECT 1 FROM session_messages m
                     WHERE m.engine = c.engine AND m.session_id = c.session_id
                     LIMIT 1 OFFSET {row_budget}
                 )
             ) THEN -1 ELSE 0 END
         ),
         fallback AS (
             SELECT m.id, MIN(m.seq)
             FROM session_messages m NOT INDEXED
             WHERE {likes} AND {VISIBLE_INDEXED_ROW}
             GROUP BY m.engine, m.session_id
             LIMIT CASE WHEN (SELECT COUNT(id) FROM recent) < ?{take} + ?{skip}
                        THEN -1 ELSE 0 END
         ),
         matches AS (
             SELECT id FROM recent WHERE id IS NOT NULL
             UNION SELECT id FROM fallback
         )
         SELECT m.engine, m.session_id, m.role, m.text,
                s.workspace_path, w.name, s.title, s.custom_title, s.updated_at
         FROM matches h
         JOIN session_messages m ON m.id = h.id
         JOIN sessions s ON s.engine = m.engine AND s.session_id = m.session_id
         LEFT JOIN workspaces w ON w.path = s.workspace_path
         ORDER BY s.updated_at DESC, m.engine, m.session_id
         LIMIT ?{take} OFFSET ?{skip}"
    );
    let mut params: Vec<rusqlite::types::Value> = tokens
        .iter()
        .map(|t| like_pattern(t))
        .map(Into::into)
        .collect();
    params.push((limit as i64 + 1).into());
    params.push((offset as i64).into());
    query_hits(db, &sql, params)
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
    let use_fts = fts_safe(&tokens);
    let raw = if use_fts {
        fts_search(db, &tokens, limit, offset)?
    } else {
        // Short tokens have no ranking signal; recency is the honest order.
        like_search(db, &tokens, limit, offset, total_messages)?
    };
    let needles = (!use_fts).then(|| tokens.iter().map(|t| lower_chars(t)).collect::<Vec<_>>());
    let has_more = raw.len() as u32 > limit;
    let hits = raw
        .into_iter()
        .take(limit as usize)
        .map(|hit| {
            let snippet = match &needles {
                Some(needles) => like_snippet(&hit.content, needles),
                None => split_marks(&hit.content),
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
