use super::{
    get_capped, resolve_asset_url, CachedEntry, FeaturedPlugin, FeaturedRow, INDEX_CACHE_TTL,
    INDEX_RAW_BASE, INDEX_REQUEST_TIMEOUT, MAX_FEATURED_BYTES, MAX_FEATURED_ROWS,
};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

/// Raw featured.json rows, same 1h TTL as the index. Only the *parse* is
/// cached: id validation and image resolution run per call against the
/// (cached) index, so a plugin that leaves the index also leaves the carousel
/// instead of pointing at a row that can no longer be installed.
struct FeaturedCache {
    fetched_at: std::time::Instant,
    rows: Arc<Vec<FeaturedRow>>,
}

static FEATURED_CACHE: LazyLock<Mutex<Option<FeaturedCache>>> = LazyLock::new(|| Mutex::new(None));

/// READMEs fetched on demand (detail page open), keyed by plugin id. Same
/// 1h TTL as the index; the map is wiped wholesale past `README_CACHE_MAX`
/// rows — readmes are lazily refetched, so a cheap hard bound beats LRU
/// bookkeeping for a two-digit plugin registry.
const README_CACHE_MAX: usize = 64;
static README_CACHE: LazyLock<Mutex<HashMap<String, (std::time::Instant, String)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Editorial copy is display text: trim it, drop empties, and never let a
/// hostile row inject control characters into the carousel.
pub(super) fn clean_featured_text(raw: Option<String>) -> Option<String> {
    let text = raw?.trim().to_string();
    if text.is_empty() || text.chars().any(char::is_control) {
        return None;
    }
    Some(text)
}

/// Pull the raw spotlight rows out of featured.json (network + 1h cache).
/// A missing or unparsable file is an error the caller swallows: the carousel
/// is decoration, the market table must render without it.
pub(super) async fn featured_rows(force: bool) -> Result<Arc<Vec<FeaturedRow>>, String> {
    if !force {
        if let Some(cache) = &*FEATURED_CACHE.lock() {
            if cache.fetched_at.elapsed() < INDEX_CACHE_TTL {
                return Ok(Arc::clone(&cache.rows));
            }
        }
    }
    let raw = get_capped(
        &format!("{INDEX_RAW_BASE}/featured.json"),
        MAX_FEATURED_BYTES,
        INDEX_REQUEST_TIMEOUT,
    )
    .await?;
    let parsed: Vec<FeaturedRow> =
        serde_json::from_slice(&raw).map_err(|e| format!("parse featured.json: {e}"))?;
    let rows = Arc::new(parsed);
    *FEATURED_CACHE.lock() = Some(FeaturedCache {
        fetched_at: std::time::Instant::now(),
        rows: Arc::clone(&rows),
    });
    Ok(rows)
}

/// Spotlight rows for the market carousel: raw rows filtered against the live
/// index (unknown / duplicate ids dropped), capped, with the editorial cover
/// resolved to an absolute URL. Drop order is stable — the file order is the
/// editor's priority, so the first row is the one the carousel opens on.
pub(super) fn merge_featured(rows: &[FeaturedRow], entries: &[CachedEntry]) -> Vec<FeaturedPlugin> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for row in rows {
        if out.len() >= MAX_FEATURED_ROWS {
            eprintln!(
                "[market] featured.json has more than {MAX_FEATURED_ROWS} rows — ignoring the rest"
            );
            break;
        }
        if !seen.insert(row.id.clone()) {
            continue;
        }
        let Some(entry) = entries.iter().find(|entry| entry.info.id == row.id) else {
            eprintln!(
                "[market] featured row {:?} is not in the index — skipped",
                row.id
            );
            continue;
        };
        out.push(FeaturedPlugin {
            id: row.id.clone(),
            tagline: clean_featured_text(row.tagline.clone()),
            note: clean_featured_text(row.note.clone()),
            image: row
                .image
                .as_deref()
                .and_then(|raw| resolve_asset_url(&entry.info.repo, raw)),
        });
    }
    out
}
pub(super) fn readme_cache_get(id: &str) -> Option<String> {
    let cache = README_CACHE.lock();
    let (fetched_at, text) = cache.get(id)?;
    (fetched_at.elapsed() < INDEX_CACHE_TTL).then(|| text.clone())
}

pub(super) fn readme_cache_put(id: &str, text: String) {
    let mut cache = README_CACHE.lock();
    cache.retain(|_, (fetched_at, _)| fetched_at.elapsed() < INDEX_CACHE_TTL);
    if cache.len() >= README_CACHE_MAX && !cache.contains_key(id) {
        cache.clear();
    }
    cache.insert(id.to_string(), (std::time::Instant::now(), text));
}
