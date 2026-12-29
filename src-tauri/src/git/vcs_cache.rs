//! Singleflight, fingerprint-aware cache for `workspace_metadata`'s VCS probe.
//!
//! Plugins may poll `ctx.workspace.getMetadata()` every second (e.g. status-bar
//! chips tracking the active workspace path) or call it inside `beforeTurn`
//! (which has a 2 s host timeout). Running an uncached libgit2 workdir scan on
//! every call can burn a full core on medium repos and starve the blocking pool
//! or time out `beforeTurn` on huge dirty Windows repos.
//!
//! This cache keeps four invariants:
//! 1. **Never blocks the UI thread**: all disk/libgit2 probes run inside
//!    `spawn_blocking`.
//! 2. **Singleflight per canonical workspace path**: concurrent callers share
//!    one in-flight background probe instead of stacking scans (including when
//!    `Repository::discover` itself is slow on a stalled volume).
//! 3. **Immediate invalidation on ref/index/discard writes**: lightweight
//!    checks on `HEAD`, `index`, the active branch ref, and `packed-refs`
//!    invalidate cached entries right after `checkout`/`commit`/`add`/`reset`;
//!    explicit invalidations (such as `git_discard`) also taint matching
//!    in-flight scans so stale results cannot overwrite the cache afterwards.
//! 4. **Bounded wait & live HEAD on slow repos**: callers wait up to
//!    `wait_budget` for a fresh scan. Once a slow probe has entered the dirty
//!    walk and run past `wait_budget` (or HEAD/index moved mid-scan), callers
//!    do not stall again and instead read live `git_branch`/`git_head` (~1 ms)
//!    paired with SWR or conservative `dirty = true` ("unknown is not clean")
//!    while the single background probe finishes.

use super::repository::{read_vcs_head, repo_is_dirty, WorkspaceVcsHead, WorkspaceVcsMetadata};
use git2::Repository;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::watch;

const VCS_CACHE_BASE_TTL: Duration = Duration::from_secs(15);
const VCS_CACHE_MAX_TTL: Duration = Duration::from_secs(60);
const VCS_NON_REPO_TTL: Duration = Duration::from_secs(10);
const VCS_WAIT_BUDGET: Duration = Duration::from_millis(400);
const MAX_CACHE_ENTRIES: usize = 64;
const MAX_SMALL_REF_BYTES: u64 = 256;

fn canonical_key(path: &Path) -> PathBuf {
    dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    ino: u64,
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    let ino = {
        use std::os::unix::fs::MetadataExt;
        meta.ino()
    };
    Some(FileStamp {
        len: meta.len(),
        modified: meta.modified().ok(),
        #[cfg(unix)]
        ino,
    })
}

/// Read tiny ref files (`HEAD`, `refs/heads/<branch>`) directly instead of
/// relying on mtime granularity, which can miss back-to-back commits or
/// equal-length branch switches within the same filesystem timestamp tick.
fn read_small_file(path: &Path) -> Option<Vec<u8>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_SMALL_REF_BYTES {
        return None;
    }
    std::fs::read(path).ok()
}

/// Cheap snapshot of the Git state files that change on `checkout`, `commit`,
/// `add`, `reset`, `merge`, `pack-refs`, or `git init`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum VcsFingerprint {
    Repo {
        git_dir: PathBuf,
        head: (PathBuf, Option<Vec<u8>>),
        index: (PathBuf, Option<FileStamp>),
        head_ref: Option<(PathBuf, Option<Vec<u8>>)>,
        packed_refs: (PathBuf, Option<FileStamp>),
    },
    NotRepo {
        dot_git: PathBuf,
        dot_git_existed: bool,
    },
}

impl VcsFingerprint {
    fn for_repo(repo: &Repository) -> Self {
        let git_dir = canonical_key(repo.path());
        let common_dir = repo.commondir();
        let head_path = repo.path().join("HEAD");
        let index_path = repo.path().join("index");
        let packed_refs_path = common_dir.join("packed-refs");
        let head_ref = repo
            .find_reference("HEAD")
            .ok()
            .and_then(|reference| reference.symbolic_target().map(str::to_owned))
            .map(|target| {
                let ref_path = common_dir.join(target);
                let contents = read_small_file(&ref_path);
                (ref_path, contents)
            });

        Self::Repo {
            git_dir,
            head: (head_path.clone(), read_small_file(&head_path)),
            index: (index_path.clone(), file_stamp(&index_path)),
            head_ref,
            packed_refs: (packed_refs_path.clone(), file_stamp(&packed_refs_path)),
        }
    }

    fn for_non_repo(path: &Path) -> Self {
        let dot_git = path.join(".git");
        let dot_git_existed = dot_git.exists();
        Self::NotRepo {
            dot_git,
            dot_git_existed,
        }
    }

    fn is_unchanged(&self) -> bool {
        match self {
            Self::Repo {
                head,
                index,
                head_ref,
                packed_refs,
                ..
            } => {
                read_small_file(&head.0) == head.1
                    && file_stamp(&index.0) == index.1
                    && head_ref
                        .as_ref()
                        .is_none_or(|(path, contents)| read_small_file(path) == *contents)
                    && file_stamp(&packed_refs.0) == packed_refs.1
            }
            Self::NotRepo {
                dot_git,
                dot_git_existed,
            } => dot_git.exists() == *dot_git_existed,
        }
    }

    fn matches_git_dir(&self, target_git_dir: &Path) -> bool {
        match self {
            Self::Repo { git_dir, .. } => git_dir == target_git_dir,
            Self::NotRepo { .. } => false,
        }
    }
}

#[derive(Debug)]
struct CachedEntry {
    value: Option<WorkspaceVcsMetadata>,
    fingerprint: VcsFingerprint,
    computed_at: Instant,
    ttl: Duration,
}

#[derive(Debug, Clone)]
enum InFlightPhase {
    Discovering,
    /// Fast HEAD read finished; the slow dirty scan is running.
    ScanningDirty(WorkspaceVcsHead),
    Finished(Option<WorkspaceVcsMetadata>),
    Aborted,
}

struct InFlightRefresh {
    id: u64,
    started_at: Instant,
    invalidated: bool,
    git_dir: Option<PathBuf>,
    tx: watch::Sender<InFlightPhase>,
}

#[derive(Default)]
struct CacheInner {
    next_id: u64,
    entries: HashMap<PathBuf, Arc<CachedEntry>>,
    in_flight: HashMap<PathBuf, InFlightRefresh>,
}

/// Output of one background probe run, returning both the metadata and the
/// pre-scan fingerprint so mid-scan mutations cannot be cached.
struct ProbeOutcome {
    value: Option<WorkspaceVcsMetadata>,
    fingerprint: VcsFingerprint,
}

/// Fast HEAD-only probe used once a slow scan is confirmed past `discover`
/// (in `ScanningDirty`) and has exceeded its wait budget or seen a ref change.
type HeadProbeFn = Arc<dyn Fn(&Path) -> Option<WorkspaceVcsHead> + Send + Sync>;

/// Full VCS probe (invoked on the blocking pool). Calls `on_discovered` with
/// the fast HEAD identity and canonical `git_dir` before starting the dirty
/// walk.
type FullProbeFn =
    Arc<dyn Fn(&Path, &dyn Fn(WorkspaceVcsHead, Option<PathBuf>)) -> ProbeOutcome + Send + Sync>;

#[derive(Clone, Copy)]
struct CacheConfig {
    base_ttl: Duration,
    max_ttl: Duration,
    non_repo_ttl: Duration,
    wait_budget: Duration,
    max_entries: usize,
}

impl Default for CacheConfig {
    fn default() -> Self {
        Self {
            base_ttl: VCS_CACHE_BASE_TTL,
            max_ttl: VCS_CACHE_MAX_TTL,
            non_repo_ttl: VCS_NON_REPO_TTL,
            wait_budget: VCS_WAIT_BUDGET,
            max_entries: MAX_CACHE_ENTRIES,
        }
    }
}

struct WorkspaceVcsCache {
    inner: Arc<Mutex<CacheInner>>,
    config: CacheConfig,
    head_probe: HeadProbeFn,
    full_probe: FullProbeFn,
}

struct StaleSnapshot {
    value: Option<WorkspaceVcsMetadata>,
    computed_at: Instant,
    fingerprint_unchanged: bool,
}

impl StaleSnapshot {
    /// Only allow reusing a cached `dirty` or value when its Git ref/index
    /// fingerprint still matches disk. A changed fingerprint proves the cached
    /// branch/HEAD is stale and must never leak back to plugins.
    fn reusable_value(&self) -> Option<WorkspaceVcsMetadata> {
        self.fingerprint_unchanged
            .then(|| self.value.clone())
            .flatten()
    }
}

/// RAII cleanup so an unexpected panic in a blocking probe can never strand
/// the path in `in_flight` forever.
struct InFlightGuard {
    inner: Arc<Mutex<CacheInner>>,
    key: PathBuf,
    id: u64,
    tx: watch::Sender<InFlightPhase>,
    finished: bool,
}

impl InFlightGuard {
    fn complete(mut self, outcome: ProbeOutcome, scan_duration: Duration, config: CacheConfig) {
        let now = Instant::now();
        let fingerprint_still_valid = outcome.fingerprint.is_unchanged();
        let result = outcome.value.clone();

        {
            let mut state = self.inner.lock();
            let was_invalidated = match state.in_flight.get(&self.key) {
                Some(flight) if flight.id == self.id => {
                    let tainted = flight.invalidated;
                    state.in_flight.remove(&self.key);
                    tainted
                }
                _ => true,
            };

            if was_invalidated || !fingerprint_still_valid {
                // Either an explicit invalidation (e.g. `git_discard`) or a
                // ref/index write landed while this scan ran: drop any stale
                // entry without inserting an already-expired row that could
                // needlessly evict other healthy workspaces.
                state.entries.remove(&self.key);
            } else {
                let ttl = if outcome.value.is_some() {
                    (scan_duration.saturating_mul(2)).clamp(config.base_ttl, config.max_ttl)
                } else {
                    config.non_repo_ttl
                };
                evict_if_full(&mut state, &self.key, config.max_entries);
                state.entries.insert(
                    self.key.clone(),
                    Arc::new(CachedEntry {
                        value: outcome.value,
                        fingerprint: outcome.fingerprint,
                        computed_at: now,
                        ttl,
                    }),
                );
            }
            // Publish terminal phase while still holding the cache lock so any
            // waiter that sees the `in_flight` slot gone is guaranteed to observe
            // `Finished` on `rx.borrow()`.
            let _ = self.tx.send(InFlightPhase::Finished(result));
        }

        self.finished = true;
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        {
            let mut state = self.inner.lock();
            if state
                .in_flight
                .get(&self.key)
                .is_some_and(|flight| flight.id == self.id)
            {
                state.in_flight.remove(&self.key);
            }
            let _ = self.tx.send(InFlightPhase::Aborted);
        }
    }
}

/// Same cheap hard bound used by `plugins::market::cache`: drop expired entries
/// first, and if still full wipe non-in-flight rows (repopulated lazily on
/// demand) instead of paying per-hit LRU bookkeeping.
fn evict_if_full(state: &mut CacheInner, incoming_key: &Path, max_entries: usize) {
    if state.entries.contains_key(incoming_key) || state.entries.len() < max_entries {
        return;
    }
    state.entries.retain(|key, entry| {
        state.in_flight.contains_key(key) || entry.computed_at.elapsed() < entry.ttl
    });
    if state.entries.len() >= max_entries {
        state
            .entries
            .retain(|key, _| state.in_flight.contains_key(key));
    }
}

fn real_head_probe(path: &Path) -> Option<WorkspaceVcsHead> {
    let repo = Repository::discover(path).ok()?;
    Some(read_vcs_head(&repo))
}

fn real_full_probe(
    path: &Path,
    on_discovered: &dyn Fn(WorkspaceVcsHead, Option<PathBuf>),
) -> ProbeOutcome {
    let Ok(repo) = Repository::discover(path) else {
        return ProbeOutcome {
            value: None,
            fingerprint: VcsFingerprint::for_non_repo(path),
        };
    };
    let fingerprint = VcsFingerprint::for_repo(&repo);
    let git_dir = match &fingerprint {
        VcsFingerprint::Repo { git_dir, .. } => Some(git_dir.clone()),
        VcsFingerprint::NotRepo { .. } => None,
    };
    let head = read_vcs_head(&repo);
    on_discovered(head.clone(), git_dir);
    let dirty = repo_is_dirty(&repo);
    ProbeOutcome {
        value: Some(WorkspaceVcsMetadata {
            git_branch: head.git_branch,
            git_head: head.git_head,
            dirty,
        }),
        fingerprint,
    }
}

enum StartOutcome {
    Ready(Option<WorkspaceVcsMetadata>),
    Wait {
        key: PathBuf,
        stale: Option<StaleSnapshot>,
        rx: watch::Receiver<InFlightPhase>,
        budget: Duration,
    },
}

impl WorkspaceVcsCache {
    fn new(config: CacheConfig, head_probe: HeadProbeFn, full_probe: FullProbeFn) -> Self {
        Self {
            inner: Arc::new(Mutex::new(CacheInner::default())),
            config,
            head_probe,
            full_probe,
        }
    }

    fn production() -> Self {
        Self::new(
            CacheConfig::default(),
            Arc::new(real_head_probe),
            Arc::new(real_full_probe),
        )
    }

    pub(super) async fn get(&self, path: PathBuf) -> Option<WorkspaceVcsMetadata> {
        let inner = Arc::clone(&self.inner);
        let head_probe = Arc::clone(&self.head_probe);
        let full_probe = Arc::clone(&self.full_probe);
        let config = self.config;
        let handle = tokio::runtime::Handle::current();

        // Single blocking entry step: canonicalize, verify cheap ref/index
        // fingerprint, and either serve immediately (cache hit or live-HEAD
        // fallback for an already-slow dirty scan) or attach/spawn the single
        // background probe.
        let started = tokio::task::spawn_blocking(move || {
            let key = canonical_key(&path);
            let existing = inner.lock().entries.get(&key).map(Arc::clone);

            let stale = if let Some(entry) = existing {
                let fingerprint_unchanged = entry.fingerprint.is_unchanged();
                if fingerprint_unchanged && entry.computed_at.elapsed() < entry.ttl {
                    return StartOutcome::Ready(entry.value.clone());
                }
                Some(StaleSnapshot {
                    value: entry.value.clone(),
                    computed_at: entry.computed_at,
                    fingerprint_unchanged,
                })
            } else {
                None
            };

            let stale_computed_at = stale.as_ref().map(|snapshot| snapshot.computed_at);

            enum LockDecision {
                AdoptFresh(Option<WorkspaceVcsMetadata>),
                LiveHeadFallback {
                    recorded_head: WorkspaceVcsHead,
                    tainted: bool,
                },
                FastReturnStale,
                Wait {
                    rx: watch::Receiver<InFlightPhase>,
                    budget: Duration,
                },
                Spawn {
                    id: u64,
                    tx: watch::Sender<InFlightPhase>,
                    rx: watch::Receiver<InFlightPhase>,
                },
            }

            let decision = {
                let mut state = inner.lock();

                // Adopt a fresher entry completed while we ran the unlocked stat check.
                if let Some(entry) = state.entries.get(&key).filter(|entry| {
                    stale_computed_at.is_none_or(|prev| entry.computed_at > prev)
                        && entry.computed_at.elapsed() < entry.ttl
                }) {
                    LockDecision::AdoptFresh(entry.value.clone())
                } else if let Some(flight) = state.in_flight.get(&key) {
                    let phase = flight.tx.borrow().clone();
                    let remaining = config.wait_budget.saturating_sub(flight.started_at.elapsed());
                    match phase {
                        InFlightPhase::Finished(result) => LockDecision::AdoptFresh(result),
                        InFlightPhase::ScanningDirty(recorded_head)
                            if remaining.is_zero() || flight.invalidated =>
                        {
                            LockDecision::LiveHeadFallback {
                                recorded_head,
                                tainted: flight.invalidated,
                            }
                        }
                        // Never bypass singleflight with extra `Repository::discover`
                        // calls when the in-flight probe is still stuck discovering.
                        InFlightPhase::Discovering | InFlightPhase::Aborted
                            if remaining.is_zero() || flight.invalidated =>
                        {
                            LockDecision::FastReturnStale
                        }
                        InFlightPhase::Discovering
                        | InFlightPhase::ScanningDirty(_)
                        | InFlightPhase::Aborted => LockDecision::Wait {
                            rx: flight.tx.subscribe(),
                            budget: remaining,
                        },
                    }
                } else {
                    state.next_id = state.next_id.wrapping_add(1);
                    let id = state.next_id;
                    let (tx, rx) = watch::channel(InFlightPhase::Discovering);
                    state.in_flight.insert(
                        key.clone(),
                        InFlightRefresh {
                            id,
                            started_at: Instant::now(),
                            invalidated: false,
                            git_dir: None,
                            tx: tx.clone(),
                        },
                    );
                    LockDecision::Spawn { id, tx, rx }
                }
            };

            match decision {
                LockDecision::AdoptFresh(value) => StartOutcome::Ready(value),
                LockDecision::LiveHeadFallback {
                    recorded_head,
                    tainted,
                } => StartOutcome::Ready(build_live_head_fallback(
                    &key,
                    &*head_probe,
                    stale.as_ref(),
                    tainted,
                    Some(&recorded_head),
                )),
                LockDecision::FastReturnStale => {
                    StartOutcome::Ready(stale.and_then(|snapshot| snapshot.reusable_value()))
                }
                LockDecision::Wait { rx, budget } => StartOutcome::Wait {
                    key,
                    stale,
                    rx,
                    budget,
                },
                LockDecision::Spawn { id, tx, rx } => {
                    let inner_bg = Arc::clone(&inner);
                    let full_probe_bg = Arc::clone(&full_probe);
                    let key_bg = key.clone();
                    handle.spawn_blocking(move || {
                        let guard = InFlightGuard {
                            inner: Arc::clone(&inner_bg),
                            key: key_bg.clone(),
                            id,
                            tx: tx.clone(),
                            finished: false,
                        };
                        let started_at = Instant::now();
                        let outcome = full_probe_bg(&key_bg, &|head, git_dir| {
                            if let Some(git_dir) = git_dir {
                                let mut state = inner_bg.lock();
                                if let Some(flight) = state.in_flight.get_mut(&key_bg) {
                                    if flight.id == id {
                                        flight.git_dir = Some(git_dir);
                                    }
                                }
                            }
                            let _ = tx.send(InFlightPhase::ScanningDirty(head));
                        });
                        guard.complete(outcome, started_at.elapsed(), config);
                    });
                    StartOutcome::Wait {
                        key,
                        stale,
                        rx,
                        budget: config.wait_budget,
                    }
                }
            }
        })
        .await;

        let (key, stale, mut rx, budget) = match started {
            Ok(StartOutcome::Ready(value)) => return value,
            Ok(StartOutcome::Wait {
                key,
                stale,
                rx,
                budget,
            }) => (key, stale, rx, budget),
            Err(_) => return None,
        };

        match tokio::time::timeout(budget, wait_for_terminal(&mut rx)).await {
            Ok(InFlightPhase::Finished(result)) => result,
            Ok(InFlightPhase::Aborted) => stale.and_then(|snapshot| snapshot.reusable_value()),
            Ok(InFlightPhase::Discovering | InFlightPhase::ScanningDirty(_)) => {
                unreachable!("wait_for_terminal only returns terminal phases")
            }
            Err(_elapsed) => {
                let phase = rx.borrow().clone();
                match phase {
                    InFlightPhase::Finished(result) => result,
                    InFlightPhase::ScanningDirty(recorded_head) => {
                        let head_probe = Arc::clone(&self.head_probe);
                        let inner = Arc::clone(&self.inner);
                        tokio::task::spawn_blocking(move || {
                            // Check slot under lock first; because `InFlightGuard::complete`
                            // publishes `Finished` before releasing the lock, any missing
                            // slot is guaranteed to have already updated `rx`.
                            let slot_invalidated = inner
                                .lock()
                                .in_flight
                                .get(&key)
                                .map(|flight| flight.invalidated);
                            if let InFlightPhase::Finished(result) = rx.borrow().clone() {
                                return result;
                            }
                            let tainted = slot_invalidated.unwrap_or(true);
                            build_live_head_fallback(
                                &key,
                                &*head_probe,
                                stale.as_ref(),
                                tainted,
                                Some(&recorded_head),
                            )
                        })
                        .await
                        .unwrap_or(None)
                    }
                    InFlightPhase::Discovering | InFlightPhase::Aborted => {
                        stale.and_then(|snapshot| snapshot.reusable_value())
                    }
                }
            }
        }
    }

    pub(super) fn invalidate(&self, path: &Path) {
        let canonical = canonical_key(path);
        let target_git_dir = Repository::discover(path)
            .ok()
            .map(|repo| canonical_key(repo.path()));

        let mut state = self.inner.lock();
        state.entries.retain(|key, entry| {
            if key == &canonical {
                return false;
            }
            if let Some(git_dir) = target_git_dir.as_deref() {
                if entry.fingerprint.matches_git_dir(git_dir) {
                    return false;
                }
            }
            true
        });

        for (key, flight) in state.in_flight.iter_mut() {
            let matches_key = key == &canonical;
            let matches_repo = target_git_dir.as_deref().is_some_and(|git_dir| {
                // If an in-flight probe is still discovering its git_dir,
                // conservatively taint it too so it cannot cache stale data.
                flight
                    .git_dir
                    .as_deref()
                    .is_none_or(|flight_dir| flight_dir == git_dir)
            });
            if matches_key || matches_repo {
                flight.invalidated = true;
            }
        }
    }
}

fn build_live_head_fallback(
    key: &Path,
    head_probe: &dyn Fn(&Path) -> Option<WorkspaceVcsHead>,
    stale: Option<&StaleSnapshot>,
    tainted: bool,
    recorded_head: Option<&WorkspaceVcsHead>,
) -> Option<WorkspaceVcsMetadata> {
    let live_head = head_probe(key)?;
    let head_changed = recorded_head.is_some_and(|recorded| recorded != &live_head);
    // Reuse last dirty state only when HEAD/index did not move and no explicit
    // invalidation occurred (SWR without flapping). Otherwise fall back
    // conservatively to `dirty = true` ("unknown is not clean").
    let dirty = if tainted || head_changed {
        true
    } else {
        stale
            .and_then(StaleSnapshot::reusable_value)
            .map(|prev| prev.dirty)
            .unwrap_or(true)
    };
    Some(WorkspaceVcsMetadata {
        git_branch: live_head.git_branch,
        git_head: live_head.git_head,
        dirty,
    })
}

async fn wait_for_terminal(rx: &mut watch::Receiver<InFlightPhase>) -> InFlightPhase {
    loop {
        {
            let current = rx.borrow();
            match &*current {
                InFlightPhase::Finished(_) | InFlightPhase::Aborted => return current.clone(),
                InFlightPhase::Discovering | InFlightPhase::ScanningDirty(_) => {}
            }
        }
        if rx.changed().await.is_err() {
            return rx.borrow().clone();
        }
    }
}

static GLOBAL_VCS_CACHE: LazyLock<WorkspaceVcsCache> =
    LazyLock::new(WorkspaceVcsCache::production);

pub(crate) async fn workspace_vcs_metadata_cached(path: PathBuf) -> Option<WorkspaceVcsMetadata> {
    GLOBAL_VCS_CACHE.get(path).await
}

pub(super) fn invalidate_workspace_vcs_metadata(path: &Path) {
    GLOBAL_VCS_CACHE.invalidate(path);
}

#[cfg(test)]
mod tests;
