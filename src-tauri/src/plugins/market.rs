//! Marketplace channel (plan §6 / Phase 3): the GitHub central index is
//! fetched over raw.githubusercontent.com with a 1h cache; install downloads
//! the release assets the index pins, verifies each SHA-256, and feeds the
//! verified tree to the same staging/backup transaction local installs use
//! (fs::install_from). reqwest picks the process proxy env up by default
//! (proxy.rs), so market traffic honors the configured system proxy like
//! every other outbound call.
//!
//! Trust chain (plan §4.4): the index repository pins every file's SHA-256;
//! a tampered release asset or a poisoned redirect fails the digest check
//! before anything touches the plugins directory. minisign signatures stay
//! an optional "verified" badge, not a gate.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use futures_util::StreamExt;
use parking_lot::Mutex;

use super::manifest::semver_triple;
use super::state::{PluginInfo, PluginRecord};

mod cache;
mod install;
mod versions;

use cache::{featured_rows, merge_featured, readme_cache_get, readme_cache_put};
use install::install_from_marketplace_at;
pub(crate) use versions::compute_updates;
use versions::installed_updatable_versions;

/// The central index repository (plan ADR-4, Obsidian-style). Plain raw
/// file reads: no API rate limits, no self-hosted server.
const INDEX_RAW_BASE: &str =
    "https://raw.githubusercontent.com/zhukunpenglinyutong/ccgui-plugins/main";
const INDEX_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(3600);
/// community-plugins.json caps: the index is a small registry, not a data
/// dump — a runaway response means something is wrong upstream.
const MAX_INDEX_BYTES: u64 = 1024 * 1024;
const MAX_DETAIL_BYTES: u64 = 256 * 1024;
/// READMEs are docs, not bundles: 512KB is a generous ceiling that still
/// bounds a hostile index row.
const MAX_README_BYTES: u64 = 512 * 1024;
/// featured.json is an editorial list, not a data feed: eight slots is already
/// more than a 30s carousel can carry. A longer file is truncated (and logged)
/// instead of pushing the market table off the first screen.
const MAX_FEATURED_ROWS: usize = 8;
const MAX_FEATURED_BYTES: u64 = 64 * 1024;

const INDEX_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// One shared client: a pool per request would waste connections (same
/// rationale as plugin_caps::HTTP_CLIENT).
static HTTP_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .build()
        .expect("HTTP client builds from static config")
});

/// featured.json: the editorial layer over the index (方案 A 轮播). Every row
/// names an index id — a spotlight slot that cannot install is worse than an
/// empty slot, so unknown ids are dropped here rather than rendered.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FeaturedRow {
    id: String,
    /// One-line pitch; falls back to the index description in the UI.
    #[serde(default)]
    tagline: Option<String>,
    /// Why it is featured (editor voice, optional).
    #[serde(default)]
    note: Option<String>,
    /// Editorial cover: absolute https URL or a repo-relative path in the
    /// plugin's own repo. Optional — the UI falls back to the plugin's own
    /// screenshot, then its icon, then its letter tile.
    #[serde(default)]
    image: Option<String>,
}

/// Featured entry as the UI consumes it: the editorial copy plus the image
/// URL already resolved to an absolute https value (the webview never guesses
/// repo paths, same rule as screenshots/icon).
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FeaturedPlugin {
    pub id: String,
    pub tagline: Option<String>,
    pub note: Option<String>,
    pub image: Option<String>,
}

/// Row of community-plugins.json.
#[derive(Debug, Clone, Deserialize)]
struct IndexEntry {
    id: String,
    repo: String,
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    author: String,
}

/// plugins/<id>.json: the pinned release, its hashes, the compat gates, and
/// the optional presentation fields the detail page renders.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IndexDetail {
    id: String,
    #[serde(default)]
    tier: String,
    version: String,
    /// Index-repo stamp of the pinned release's publish time (RFC 3339 UTC).
    /// Entries registered before the field existed omit it — the rail row
    /// then hides instead of inventing a date.
    #[serde(default)]
    updated_at: Option<String>,
    #[serde(default)]
    min_app_version: Option<String>,
    #[serde(default)]
    sdk_version: Option<String>,
    #[serde(default)]
    permissions: Vec<String>,
    #[serde(default)]
    sha256: HashMap<String, String>,
    /// Absolute https URLs or repo-relative paths (≤ 5, spec §5). Entries
    /// that fail `resolve_asset_url` are dropped instead of rendered.
    #[serde(default)]
    screenshots: Vec<String>,
    /// Square plugin icon: an absolute https URL or a repo-relative path.
    /// Optional — a row without one keeps its deterministic letter tile.
    #[serde(default)]
    icon: Option<String>,
}

/// Marketplace listing as the frontend sees it (index entry + detail merge).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketPlugin {
    pub id: String,
    pub repo: String,
    pub name: String,
    pub description: String,
    pub author: String,
    pub tier: String,
    pub version: String,
    /// Pinned release's publish time (RFC 3339 UTC), straight from the index.
    pub updated_at: Option<String>,
    pub min_app_version: Option<String>,
    pub sdk_version: Option<String>,
    pub permissions: Vec<String>,
    /// Lifetime install/update count from the index's download-counts.json;
    /// None when the stats file is absent or unparsable — counts are
    /// decorative, never a gate.
    pub downloads: Option<u64>,
    /// Detail-page carousel: absolute https URLs, repo-relative paths
    /// resolved against the plugin's default branch. Empty = no gallery.
    pub screenshots: Vec<String>,
    /// Market identity tile: absolute https URL or repo-relative path,
    /// resolved like the screenshots. None = the caller renders the
    /// deterministic letter tile.
    pub icon: Option<String>,
}

/// Cache row: the public listing plus the install-only fields (hashes).
struct CachedEntry {
    info: MarketPlugin,
    sha256: HashMap<String, String>,
}

struct IndexCache {
    fetched_at: std::time::Instant,
    entries: Arc<Vec<CachedEntry>>,
}

static INDEX_CACHE: LazyLock<Mutex<Option<IndexCache>>> = LazyLock::new(|| Mutex::new(None));

/// repo slugs become URL path segments — keep them strictly `owner/name`.
fn is_valid_repo_slug(repo: &str) -> bool {
    fn part(s: &str) -> bool {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    }
    let mut parts = repo.split('/');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(owner), Some(name), None) => part(owner) && part(name),
        _ => false,
    }
}

/// raw.githubusercontent.com base for a repo's default branch. Docs and
/// screenshots resolve against HEAD (not the release tag) so authors can
/// improve them without cutting a version — presentation only, nothing
/// executable is ever fetched from here.
fn repo_raw_base(repo: &str) -> String {
    format!("https://raw.githubusercontent.com/{repo}/HEAD/")
}

/// One screenshot entry: an absolute https URL or a repo-relative path.
/// Everything else — other schemes, protocol-relative URLs, absolute paths,
/// traversal, backslashes — is dropped. The value comes from the index, so
/// treat it as untrusted: the market page will render whatever survives.
fn resolve_asset_url(repo: &str, raw: &str) -> Option<String> {
    if !is_valid_repo_slug(repo) {
        return None;
    }
    let trimmed = raw.trim();
    // Control characters are dropped; a path that merely contains a space is
    // accepted and percent-encoded by Url, matching the client-side rule in
    // src/features/plugins/hub/catalog.ts.
    if trimmed.is_empty() || trimmed.len() > 1024 || trimmed.chars().any(char::is_control) {
        return None;
    }
    if trimmed.starts_with("https://") {
        return reqwest::Url::parse(trimmed).ok().map(|url| url.to_string());
    }
    if trimmed.contains("://")
        || trimmed.starts_with("//")
        || trimmed.starts_with('/')
        || trimmed.contains('\\')
    {
        return None;
    }
    let base = reqwest::Url::parse(&repo_raw_base(repo)).ok()?;
    let url = base.join(trimmed).ok()?;
    // join() resolves `..`; refuse a path that climbed out of the repo root.
    url.as_str()
        .starts_with(base.as_str())
        .then(|| url.to_string())
}

async fn get_capped(url: &str, cap: u64, timeout: std::time::Duration) -> Result<Vec<u8>, String> {
    let response = HTTP_CLIENT
        .get(url)
        .timeout(timeout)
        .send()
        .await
        .map_err(|e| format!("GET {url}: {e}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("GET {url}: HTTP {status}"));
    }
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("GET {url}: {e}"))?;
        if body.len() as u64 + chunk.len() as u64 > cap {
            return Err(format!("GET {url}: exceeds the {} byte cap", cap));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Fetch + merge the whole index. community-plugins.json failing is fatal;
/// a single plugin's detail failing only drops that row — the rest of the
/// market stays browsable and the install attempt will name the real error.
async fn fetch_index_entries() -> Result<Vec<CachedEntry>, String> {
    let raw = get_capped(
        &format!("{INDEX_RAW_BASE}/community-plugins.json"),
        MAX_INDEX_BYTES,
        INDEX_REQUEST_TIMEOUT,
    )
    .await?;
    let entries: Vec<IndexEntry> =
        serde_json::from_slice(&raw).map_err(|e| format!("parse community-plugins.json: {e}"))?;

    // download-counts.json is generated by the index repo's stats bot from
    // GitHub release download_count. Failure only blanks the badges — the
    // market stays browsable without stats.
    let downloads: HashMap<String, u64> = async {
        let raw = get_capped(
            &format!("{INDEX_RAW_BASE}/download-counts.json"),
            MAX_DETAIL_BYTES,
            INDEX_REQUEST_TIMEOUT,
        )
        .await?;
        serde_json::from_slice(&raw).map_err(|e| format!("parse download-counts.json: {e}"))
    }
    .await
    .unwrap_or_else(|error| {
        eprintln!("[market] download counts unavailable: {error}");
        HashMap::new()
    });

    let details = futures_util::future::join_all(entries.iter().map(|entry| async move {
        let url = format!("{INDEX_RAW_BASE}/plugins/{}.json", entry.id);
        let result: Result<IndexDetail, String> = async {
            let raw = get_capped(&url, MAX_DETAIL_BYTES, INDEX_REQUEST_TIMEOUT).await?;
            serde_json::from_slice(&raw).map_err(|e| format!("parse {url}: {e}"))
        }
        .await;
        (entry, result)
    }))
    .await;

    let mut merged = Vec::new();
    for (entry, detail) in details {
        if let Err(error) = super::manifest::require_valid_id(&entry.id) {
            eprintln!("[market] skipping index row: {error}");
            continue;
        }
        let detail = match detail {
            Ok(detail) => detail,
            Err(error) => {
                eprintln!("[market] skipping {}: {error}", entry.id);
                continue;
            }
        };
        if detail.id != entry.id {
            eprintln!(
                "[market] skipping {}: detail id {:?} disagrees",
                entry.id, detail.id
            );
            continue;
        }
        merged.push(CachedEntry {
            info: MarketPlugin {
                id: entry.id.clone(),
                repo: entry.repo.clone(),
                name: if entry.name.is_empty() {
                    entry.id.clone()
                } else {
                    entry.name.clone()
                },
                description: entry.description.clone(),
                author: entry.author.clone(),
                tier: detail.tier,
                version: detail.version,
                updated_at: detail.updated_at,
                min_app_version: detail.min_app_version,
                sdk_version: detail.sdk_version,
                permissions: detail.permissions,
                downloads: downloads.get(&entry.id).copied(),
                screenshots: detail
                    .screenshots
                    .iter()
                    .filter_map(|raw| resolve_asset_url(&entry.repo, raw))
                    .collect(),
                icon: detail
                    .icon
                    .as_deref()
                    .and_then(|raw| resolve_asset_url(&entry.repo, raw)),
            },
            sha256: detail.sha256,
        });
    }
    Ok(merged)
}

/// 1h in-memory cache (plan ADR-4). `force` bypasses it (手动刷新).
async fn index_entries(force: bool) -> Result<Arc<Vec<CachedEntry>>, String> {
    if !force {
        if let Some(cache) = &*INDEX_CACHE.lock() {
            if cache.fetched_at.elapsed() < INDEX_CACHE_TTL {
                return Ok(Arc::clone(&cache.entries));
            }
        }
    }
    let entries = Arc::new(fetch_index_entries().await?);
    *INDEX_CACHE.lock() = Some(IndexCache {
        fetched_at: std::time::Instant::now(),
        entries: Arc::clone(&entries),
    });
    Ok(entries)
}

#[tauri::command]
pub async fn plugin_fetch_index(force: bool) -> Result<Vec<MarketPlugin>, String> {
    Ok(index_entries(force)
        .await?
        .iter()
        .map(|entry| entry.info.clone())
        .collect())
}

/// 编辑精选（方案 A 轮播）。软依赖：file 缺失/坏掉都返回空列表，调用方
/// （marketplace store）把空列表当作「没有精选」，市场表格照常渲染。
///
/// `force` 只穿 featured 自己的 1h 缓存：id 校验读的是索引缓存，而索引缓存
/// 由 `plugin_fetch_index` 负责刷新（前端按先后顺序调两个命令，featured 落在
/// 刚写好的索引缓存上——另起一次 18 条详情的全量拉取才是真的浪费）。
#[tauri::command]
pub async fn plugin_fetch_featured(force: bool) -> Result<Vec<FeaturedPlugin>, String> {
    let rows = match featured_rows(force).await {
        Ok(rows) => rows,
        Err(error) => {
            eprintln!("[market] featured list unavailable: {error}");
            Vec::new().into()
        }
    };
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let entries = index_entries(false).await?;
    Ok(merge_featured(&rows, &entries))
}

/// Long-form intro for the detail page: the plugin repo's README.md from the
/// default branch. Fetched lazily (only when a detail page opens) and cached
/// for an hour; a repo without a README just yields Err and the page shows
/// its fallback copy. Markdown is returned verbatim — the client resolves
/// relative links/images against the repo.
#[tauri::command]
pub async fn plugin_fetch_market_readme(id: String) -> Result<String, String> {
    super::manifest::require_valid_id(&id)?;
    if let Some(hit) = readme_cache_get(&id) {
        return Ok(hit);
    }
    let entries = index_entries(false).await?;
    let entry = entries
        .iter()
        .find(|entry| entry.info.id == id)
        .ok_or_else(|| format!("{id}: not in the marketplace index"))?;
    if !is_valid_repo_slug(&entry.info.repo) {
        return Err(format!("{id}: invalid repo slug {:?}", entry.info.repo));
    }

    // README.md is the documented convention; the lowercase spelling is
    // common enough to warrant the second try before giving up.
    let mut last_error = format!("{id}: no README.md in the plugin repo");
    for name in ["README.md", "readme.md"] {
        let url = format!("{}{name}", repo_raw_base(&entry.info.repo));
        match get_capped(&url, MAX_README_BYTES, INDEX_REQUEST_TIMEOUT).await {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(text) => {
                    readme_cache_put(&id, text.clone());
                    return Ok(text);
                }
                Err(error) => last_error = format!("{url}: not UTF-8: {error}"),
            },
            Err(error) => last_error = error,
        }
    }
    Err(last_error)
}

/// Update row for one installed marketplace plugin (semver compare only —
/// the index never sees prereleases, manifests pin plain x.y.z).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginUpdate {
    pub id: String,
    pub current_version: String,
    pub latest_version: String,
}

#[tauri::command]
pub async fn plugin_check_updates() -> Result<Vec<PluginUpdate>, String> {
    let entries = index_entries(false).await?;
    let state = super::state::read_state(&super::state::state_path())?;
    Ok(compute_updates(
        entries
            .iter()
            .map(|entry| (entry.info.id.as_str(), entry.info.version.as_str())),
        installed_updatable_versions(&super::state::plugins_dir(), &state.plugins).into_iter(),
    ))
}

/// Core of plugin_install_from_marketplace, split from the Tauri command so
/// tests and the (desktop-only) bridge ruling stay simple: download every
/// pinned asset into a temp tree, cross-check the manifest against the
/// index, then hand the verified tree to the install transaction.
pub(crate) async fn install_from_marketplace(
    sink: &Arc<crate::event_sink::EventSink>,
    id: &str,
) -> Result<PluginInfo, String> {
    install_from_marketplace_at(
        &super::state::plugins_dir(),
        &super::state::state_path(),
        sink,
        id,
    )
    .await
}

#[tauri::command]
pub async fn plugin_install_from_marketplace(
    state: tauri::State<'_, crate::AppState>,
    id: String,
) -> Result<PluginInfo, String> {
    let sink = Arc::clone(&state.sink);
    install_from_marketplace(&sink, &id).await
}

#[cfg(test)]
mod tests;
