//! Singleflight, fingerprint-aware cache for `workspace_metadata`'s VCS probe.
//!
//! Plugins may poll `ctx.workspace.getMetadata()` every second (e.g. status-bar
//! chips tracking the active workspace path) or call it inside `beforeTurn`
//! (which has a 2 s host timeout). Running an uncached libgit2 workdir scan on
//! every call can burn a full core on medium repos and starve the blocking pool
//! or time out `beforeTurn` on huge dirty Windows repos.
//!
//! Freshness & bounded-latency contract:
//! 1. **Never blocks the UI thread**: all disk/libgit2 probes run inside
//!    `spawn_blocking`.
//! 2. **Singleflight per canonical workspace path**: concurrent callers share
//!    one in-flight background full probe and, during slow-repo fallback, share
//!    one in-flight `head_probe` so polling never stacks blocking workers.
//! 3. **Immediate invalidation on ref/index/repo-boundary/in-app writes**:
//!    lightweight checks on `HEAD`, the full symbolic ref chain, `index`,
//!    `packed-refs`, and intermediate/ancestor `.git` markers invalidate cached
//!    entries right after `checkout`/`commit`/`add`/`reset`/`git init`; in-app
//!    file writes (`files.rs`), `git_init`, and `git_discard` (even on partial
//!    failure) actively invalidate cached entries and taint matching in-flight
//!    scans. Unverifiable fingerprints (e.g. oversized/unreadable ref files,
//!    symref cycles, or transient non-`NotFound` open errors) are never cached.
//! 4. **External worktree edits & SWR ceiling**: pure external edits to working
//!    tree files (without touching `index`, `HEAD`, or going through in-app
//!    file commands) can remain cached for up to one adaptive TTL
//!    (`clamp(scan_duration * 2, 15s, 60s)`). When a cached clean entry's TTL
//!    expires and the background refresh takes longer than the wait budget, SWR
//!    may keep `dirty = false` for at most the duration of that single refresh
//!    and ONLY after live re-verification confirms `HEAD`, symref chain,
//!    `index`, `packed-refs`, `.git` boundaries, and explicit invalidation
//!    state are all still unchanged; otherwise it falls back conservatively to
//!    `dirty = true`.
//! 5. **Single end-to-end deadline**: path canonicalization, fingerprint check,
//!    scan wait, invalidation retries, and live-HEAD fallback all share one
//!    `wait_budget` deadline (400 ms by default). If neither the full scan nor
//!    a verified fallback finishes before the deadline, optional VCS fields are
//!    omitted (`None`) rather than stalling past `beforeTurn`'s 2 s timeout.

use super::repository::{read_vcs_head, repo_is_dirty, WorkspaceVcsHead, WorkspaceVcsMetadata};
use git2::Repository;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::watch;

const VCS_CACHE_BASE_TTL: Duration = Duration::from_secs(15);
const VCS_CACHE_MAX_TTL: Duration = Duration::from_secs(60);
const VCS_NON_REPO_TTL: Duration = Duration::from_secs(10);
const VCS_WAIT_BUDGET: Duration = Duration::from_millis(400);
const MAX_CACHE_ENTRIES: usize = 64;
const MAX_SMALL_REF_BYTES: u64 = 4096;
const MAX_SYMREF_DEPTH: usize = 16;
const MAX_INVALIDATION_RETRIES: usize = 3;

fn canonical_key(path: &Path) -> PathBuf {
    dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn existing_ancestor(path: &Path) -> PathBuf {
    let mut cur = path;
    loop {
        if let Ok(meta) = std::fs::metadata(cur) {
            if meta.is_dir() {
                return cur.to_path_buf();
            }
            if let Some(parent) = cur.parent() {
                cur = parent;
                continue;
            }
            return cur.to_path_buf();
        }
        match cur.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => cur = parent,
            _ => return path.to_path_buf(),
        }
    }
}

/// Reserve a slice of `wait_budget` for the fast live-HEAD fallback so a slow
/// dirty walk still returns branch/HEAD within the single end-to-end deadline.
fn phase_wait_budget(wait_budget: Duration) -> Duration {
    let reserve = (wait_budget / 3).min(Duration::from_millis(80));
    wait_budget.saturating_sub(reserve)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    ino: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum StampState {
    Missing,
    Present(FileStamp),
    Unreadable,
}

fn file_stamp(path: &Path) -> StampState {
    let meta = match std::fs::metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return StampState::Missing,
        Err(_) => return StampState::Unreadable,
    };
    #[cfg(unix)]
    let ino = {
        use std::os::unix::fs::MetadataExt;
        meta.ino()
    };
    StampState::Present(FileStamp {
        len: meta.len(),
        modified: meta.modified().ok(),
        #[cfg(unix)]
        ino,
    })
}

fn stamp_matches(path: &Path, expected: &StampState) -> bool {
    if matches!(expected, StampState::Unreadable) {
        return false;
    }
    let current = file_stamp(path);
    !matches!(current, StampState::Unreadable) && current == *expected
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SmallFileState {
    Missing,
    Content(Vec<u8>),
    /// Larger than `MAX_SMALL_REF_BYTES`, non-regular file, or I/O error:
    /// never considered equal to another `Unreadable` read.
    Unreadable,
}

/// Read tiny ref files (`HEAD`, `refs/heads/<branch>`) directly instead of
/// relying on mtime granularity, which can miss back-to-back commits or
/// equal-length branch switches within the same filesystem timestamp tick.
fn read_small_file(path: &Path) -> SmallFileState {
    let meta = match std::fs::metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return SmallFileState::Missing,
        Err(_) => return SmallFileState::Unreadable,
    };
    if !meta.is_file() || meta.len() > MAX_SMALL_REF_BYTES {
        return SmallFileState::Unreadable;
    }
    match std::fs::read(path) {
        Ok(bytes) => SmallFileState::Content(bytes),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => SmallFileState::Missing,
        Err(_) => SmallFileState::Unreadable,
    }
}

fn small_file_matches(path: &Path, expected: &SmallFileState) -> bool {
    if matches!(expected, SmallFileState::Unreadable) {
        return false;
    }
    let current = read_small_file(path);
    !matches!(current, SmallFileState::Unreadable) && current == *expected
}

fn path_exists_or_unknown(path: &Path) -> Option<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Some(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Some(false),
        Err(_) => None,
    }
}

/// Collect `.git` marker paths from `from` upward. When `stop_at` is
/// `Some(root)`, collects markers strictly below `root` (detecting nested
/// `git init` shadowing a parent repo). When `None`, walks to filesystem root.
fn ancestor_dot_git_markers(from: &Path, stop_at: Option<&Path>) -> Vec<PathBuf> {
    let mut markers = Vec::new();
    for dir in from.ancestors() {
        if stop_at.is_some_and(|root| dir == root) {
            break;
        }
        markers.push(dir.join(".git"));
    }
    markers
}

fn is_per_worktree_ref(name: &str) -> bool {
    !name.starts_with("refs/")
        || name.starts_with("refs/bisect/")
        || name.starts_with("refs/worktree/")
        || name.starts_with("refs/rewritten/")
}

fn resolve_ref_path(git_dir: &Path, common_dir: &Path, target: &str) -> PathBuf {
    if is_per_worktree_ref(target) {
        git_dir.join(target)
    } else {
        common_dir.join(target)
    }
}

/// Walk symbolic refs starting at `HEAD` up to `MAX_SYMREF_DEPTH` hops and
/// snapshot every loose ref file along the chain (`HEAD -> alias -> trunk`).
/// Returns `None` if a cycle, depth overflow, or unreadable ref file prevents
/// reliable change detection.
fn snapshot_symref_chain(repo: &Repository) -> Option<Vec<(PathBuf, SmallFileState)>> {
    let git_dir = repo.path();
    let common_dir = repo.commondir();
    let mut chain = Vec::new();
    let mut visited = HashSet::new();
    let mut current_name = "HEAD".to_string();

    for _ in 0..MAX_SYMREF_DEPTH {
        let Ok(reference) = repo.find_reference(&current_name) else {
            break;
        };
        let Some(target) = reference.symbolic_target().map(str::to_owned) else {
            break;
        };
        if !visited.insert(target.clone()) {
            return None;
        }
        let ref_path = resolve_ref_path(git_dir, common_dir, &target);
        let state = read_small_file(&ref_path);
        if matches!(state, SmallFileState::Unreadable) {
            return None;
        }
        chain.push((ref_path, state));
        current_name = target;
    }

    if visited.len() >= MAX_SYMREF_DEPTH {
        if let Ok(reference) = repo.find_reference(&current_name) {
            if reference.symbolic_target().is_some() {
                return None;
            }
        }
    }

    Some(chain)
}

/// Cheap snapshot of the Git state files and `.git` markers that change on
/// `checkout`, `commit`, `add`, `reset`, `merge`, `pack-refs`, or `git init`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum VcsFingerprint {
    Repo {
        git_dir: PathBuf,
        head: (PathBuf, SmallFileState),
        index: (PathBuf, StampState),
        ref_chain: Vec<(PathBuf, SmallFileState)>,
        packed_refs: (PathBuf, StampState),
        nested_dot_gits: Vec<PathBuf>,
    },
    NotRepo {
        ancestor_dot_gits: Vec<PathBuf>,
    },
    /// Cannot verify reliably (e.g. oversized/unreadable ref, symref cycle,
    /// transient open error, or broken `.git` marker on disk): never cached.
    Uncacheable,
}

impl VcsFingerprint {
    fn for_repo(queried_key: &Path, repo: &Repository) -> Self {
        let queried_key = canonical_key(queried_key);
        let git_dir = canonical_key(repo.path());
        let common_dir = canonical_key(repo.commondir());
        let head_path = git_dir.join("HEAD");
        let head_state = read_small_file(&head_path);
        if !matches!(head_state, SmallFileState::Content(_)) {
            return Self::Uncacheable;
        }

        let index_path = git_dir.join("index");
        let index_state = file_stamp(&index_path);
        if matches!(index_state, StampState::Unreadable) {
            return Self::Uncacheable;
        }

        let packed_refs_path = common_dir.join("packed-refs");
        let packed_refs_state = file_stamp(&packed_refs_path);
        if matches!(packed_refs_state, StampState::Unreadable) {
            return Self::Uncacheable;
        }

        let Some(ref_chain) = snapshot_symref_chain(repo) else {
            return Self::Uncacheable;
        };

        let nested_dot_gits = if let Some(workdir) = repo.workdir() {
            let repo_root = canonical_key(workdir);
            if !queried_key.starts_with(&repo_root) {
                return Self::Uncacheable;
            }
            let markers = ancestor_dot_git_markers(&queried_key, Some(&repo_root));
            if markers
                .iter()
                .any(|marker| path_exists_or_unknown(marker) != Some(false))
            {
                return Self::Uncacheable;
            }
            markers
        } else {
            Vec::new()
        };

        Self::Repo {
            git_dir,
            head: (head_path, head_state),
            index: (index_path, index_state),
            ref_chain,
            packed_refs: (packed_refs_path, packed_refs_state),
            nested_dot_gits,
        }
    }

    fn for_non_repo_path(queried_key: &Path) -> Self {
        let queried_key = canonical_key(queried_key);
        let markers = ancestor_dot_git_markers(&queried_key, None);
        if markers
            .iter()
            .any(|marker| path_exists_or_unknown(marker) != Some(false))
        {
            // A `.git` marker already exists along the ancestor chain (for
            // example a repository whose `HEAD` is temporarily missing) or an
            // ancestor cannot be statted: do not cache "no repository".
            return Self::Uncacheable;
        }
        Self::NotRepo {
            ancestor_dot_gits: markers,
        }
    }

    fn for_discover_error(queried_key: &Path, err: &git2::Error) -> Self {
        if err.code() != git2::ErrorCode::NotFound {
            // Ownership, permission, or transient I/O errors are not proof that
            // no repository exists.
            return Self::Uncacheable;
        }
        Self::for_non_repo_path(queried_key)
    }

    fn is_cacheable(&self) -> bool {
        !matches!(self, Self::Uncacheable)
    }

    fn is_unchanged(&self) -> bool {
        match self {
            Self::Repo {
                head,
                index,
                ref_chain,
                packed_refs,
                nested_dot_gits,
                ..
            } => {
                small_file_matches(&head.0, &head.1)
                    && stamp_matches(&index.0, &index.1)
                    && ref_chain
                        .iter()
                        .all(|(path, state)| small_file_matches(path, state))
                    && stamp_matches(&packed_refs.0, &packed_refs.1)
                    && nested_dot_gits
                        .iter()
                        .all(|marker| path_exists_or_unknown(marker) == Some(false))
            }
            Self::NotRepo { ancestor_dot_gits } => ancestor_dot_gits
                .iter()
                .all(|marker| path_exists_or_unknown(marker) == Some(false)),
            Self::Uncacheable => false,
        }
    }

    fn matches_git_dir(&self, target_git_dir: &Path) -> bool {
        match self {
            Self::Repo { git_dir, .. } => git_dir == target_git_dir,
            Self::NotRepo { .. } | Self::Uncacheable => false,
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
    /// Completed scan was invalidated or mutated mid-scan; never cached and
    /// never handed to waiting callers.
    Invalidated,
    Aborted,
}

struct InFlightRefresh {
    id: u64,
    started_at: Instant,
    invalidated: bool,
    git_dir: Option<PathBuf>,
    tx: watch::Sender<InFlightPhase>,
}

#[derive(Debug, Clone)]
struct LiveHeadResult {
    head: WorkspaceVcsHead,
    /// True only when the live fallback verified `HEAD`, symref chain, `index`,
    /// `packed-refs`, `.git` boundaries, and explicit invalidation state are
    /// all still unchanged against the cached clean entry.
    verified_clean: bool,
}

#[derive(Debug, Clone)]
enum HeadProbePhase {
    Running,
    Done(Option<LiveHeadResult>),
}

struct InFlightHeadProbe {
    id: u64,
    invalidated: bool,
    tx: watch::Sender<HeadProbePhase>,
}

#[derive(Default)]
struct CacheInner {
    next_id: u64,
    entries: HashMap<PathBuf, Arc<CachedEntry>>,
    in_flight: HashMap<PathBuf, InFlightRefresh>,
    head_probes: HashMap<PathBuf, InFlightHeadProbe>,
}

/// Output of one background probe run, returning both the metadata and the
/// pre-scan fingerprint so mid-scan mutations cannot be cached or broadcast.
struct ProbeOutcome {
    value: Option<WorkspaceVcsMetadata>,
    fingerprint: VcsFingerprint,
}

/// Fast HEAD-only probe used once a slow scan is confirmed past `discover`
/// (in `ScanningDirty`) and has exceeded its wait budget or seen an
/// invalidation.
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
        let cacheable = outcome.fingerprint.is_cacheable();
        let fingerprint_still_valid = !cacheable || outcome.fingerprint.is_unchanged();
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
                // Either an explicit invalidation (e.g. `git_discard` / in-app
                // write) or a ref/index/boundary change landed while this scan
                // ran: drop any stale entry and tell waiters to retry rather
                // than returning obsolete branch/HEAD/dirty data.
                state.entries.remove(&self.key);
                self.tx.send_replace(InFlightPhase::Invalidated);
            } else {
                if cacheable {
                    let ttl = if outcome.value.is_some() {
                        (scan_duration.saturating_mul(2)).clamp(config.base_ttl, config.max_ttl)
                    } else {
                        config.non_repo_ttl
                    };
                    if ensure_capacity_for(&mut state, &self.key, config.max_entries) {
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
                } else {
                    state.entries.remove(&self.key);
                }
                // Publish terminal phase while still holding the cache lock so
                // any waiter that sees the `in_flight` slot gone is guaranteed
                // to observe `Finished` on `rx.borrow()`.
                self.tx.send_replace(InFlightPhase::Finished(result));
            }
        }

        self.finished = true;
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let mut state = self.inner.lock();
        if state
            .in_flight
            .get(&self.key)
            .is_some_and(|flight| flight.id == self.id)
        {
            state.in_flight.remove(&self.key);
        }
        self.tx.send_replace(InFlightPhase::Aborted);
    }
}

/// RAII cleanup for singleflight `head_probe` fallback workers.
struct HeadProbeGuard {
    inner: Arc<Mutex<CacheInner>>,
    key: PathBuf,
    id: u64,
    tx: watch::Sender<HeadProbePhase>,
    finished: bool,
}

impl HeadProbeGuard {
    fn complete(mut self, result: Option<LiveHeadResult>) {
        {
            let mut state = self.inner.lock();
            if state
                .head_probes
                .get(&self.key)
                .is_some_and(|probe| probe.id == self.id)
            {
                state.head_probes.remove(&self.key);
            }
            self.tx.send_replace(HeadProbePhase::Done(result));
        }
        self.finished = true;
    }
}

impl Drop for HeadProbeGuard {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let mut state = self.inner.lock();
        if state
            .head_probes
            .get(&self.key)
            .is_some_and(|probe| probe.id == self.id)
        {
            state.head_probes.remove(&self.key);
        }
        self.tx.send_replace(HeadProbePhase::Done(None));
    }
}

/// Same cheap hard bound used by `plugins::market::cache`: drop expired entries
/// first, then wipe non-in-flight rows. If every slot is still occupied by
/// concurrently refreshing entries, skip inserting the incoming key so
/// `state.entries.len() <= max_entries` holds unconditionally.
fn ensure_capacity_for(state: &mut CacheInner, incoming_key: &Path, max_entries: usize) -> bool {
    if max_entries == 0 {
        return false;
    }
    if state.entries.contains_key(incoming_key) || state.entries.len() < max_entries {
        return true;
    }
    state.entries.retain(|key, entry| {
        state.in_flight.contains_key(key) || entry.computed_at.elapsed() < entry.ttl
    });
    if state.entries.len() >= max_entries {
        state
            .entries
            .retain(|key, _| state.in_flight.contains_key(key));
    }
    state.entries.len() < max_entries
}

fn real_head_probe(path: &Path) -> Option<WorkspaceVcsHead> {
    let repo = Repository::discover(path).ok()?;
    Some(read_vcs_head(&repo))
}

fn real_full_probe(
    path: &Path,
    on_discovered: &dyn Fn(WorkspaceVcsHead, Option<PathBuf>),
) -> ProbeOutcome {
    let repo = match Repository::discover(path) {
        Ok(repo) => repo,
        Err(err) => {
            return ProbeOutcome {
                value: None,
                fingerprint: VcsFingerprint::for_discover_error(path, &err),
            };
        }
    };
    let fingerprint = VcsFingerprint::for_repo(path, &repo);
    let git_dir = match &fingerprint {
        VcsFingerprint::Repo { git_dir, .. } => Some(git_dir.clone()),
        VcsFingerprint::NotRepo { .. } | VcsFingerprint::Uncacheable => None,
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
    Retry,
    Wait {
        key: PathBuf,
        scan_rx: watch::Receiver<InFlightPhase>,
        wait_budget: Duration,
    },
    LiveHeadFallback {
        key: PathBuf,
        scan_rx: watch::Receiver<InFlightPhase>,
    },
}

enum TimeoutResolution {
    Return(Option<WorkspaceVcsMetadata>),
    Retry,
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

    fn begin_lookup(
        &self,
        path: PathBuf,
        phase_budget: Duration,
    ) -> tokio::task::JoinHandle<StartOutcome> {
        let inner = Arc::clone(&self.inner);
        let full_probe = Arc::clone(&self.full_probe);
        let config = self.config;
        let handle = tokio::runtime::Handle::current();

        tokio::task::spawn_blocking(move || {
            let key = canonical_key(&path);
            let existing = inner.lock().entries.get(&key).map(Arc::clone);
            let prev_computed_at = existing.as_ref().map(|entry| entry.computed_at);

            if let Some(entry) = existing {
                if entry.computed_at.elapsed() < entry.ttl && entry.fingerprint.is_unchanged() {
                    return StartOutcome::Ready(entry.value.clone());
                }
            }

            enum LockDecision {
                VerifyFresh(Arc<CachedEntry>),
                AdoptResult(Option<WorkspaceVcsMetadata>),
                Retry,
                LiveHeadFallback {
                    scan_rx: watch::Receiver<InFlightPhase>,
                },
                FastReturnNone,
                Wait {
                    scan_rx: watch::Receiver<InFlightPhase>,
                    wait_budget: Duration,
                },
                Spawn {
                    id: u64,
                    tx: watch::Sender<InFlightPhase>,
                    scan_rx: watch::Receiver<InFlightPhase>,
                },
            }

            let decision = {
                let mut state = inner.lock();

                // Adopt a fresher entry completed while we ran the unlocked stat check.
                if let Some(entry) = state.entries.get(&key).filter(|entry| {
                    prev_computed_at.is_none_or(|prev| entry.computed_at > prev)
                        && entry.computed_at.elapsed() < entry.ttl
                }) {
                    LockDecision::VerifyFresh(Arc::clone(entry))
                } else if let Some(flight) = state.in_flight.get(&key) {
                    let phase = flight.tx.borrow().clone();
                    let remaining = phase_budget.saturating_sub(flight.started_at.elapsed());
                    match phase {
                        InFlightPhase::Finished(result) => LockDecision::AdoptResult(result),
                        InFlightPhase::Invalidated => LockDecision::Retry,
                        InFlightPhase::Aborted => LockDecision::FastReturnNone,
                        InFlightPhase::ScanningDirty(_) if remaining.is_zero() => {
                            LockDecision::LiveHeadFallback {
                                scan_rx: flight.tx.subscribe(),
                            }
                        }
                        // Never bypass singleflight with extra `Repository::discover`
                        // calls when the in-flight probe is still stuck discovering.
                        InFlightPhase::Discovering if remaining.is_zero() => {
                            LockDecision::FastReturnNone
                        }
                        // Keep waiting within the remaining budget even if
                        // `flight.invalidated` is set: if the in-flight scan
                        // finishes quickly it publishes `Invalidated` and we
                        // retry for fresh metadata; if it is slow we fall back
                        // once `remaining` expires.
                        InFlightPhase::Discovering | InFlightPhase::ScanningDirty(_) => {
                            LockDecision::Wait {
                                scan_rx: flight.tx.subscribe(),
                                wait_budget: remaining,
                            }
                        }
                    }
                } else {
                    state.next_id = state.next_id.wrapping_add(1);
                    let id = state.next_id;
                    let (tx, scan_rx) = watch::channel(InFlightPhase::Discovering);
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
                    LockDecision::Spawn { id, tx, scan_rx }
                }
            };

            match decision {
                LockDecision::VerifyFresh(entry) => {
                    if entry.fingerprint.is_unchanged() {
                        StartOutcome::Ready(entry.value.clone())
                    } else {
                        StartOutcome::Retry
                    }
                }
                LockDecision::AdoptResult(value) => StartOutcome::Ready(value),
                LockDecision::Retry => StartOutcome::Retry,
                LockDecision::LiveHeadFallback { scan_rx } => {
                    StartOutcome::LiveHeadFallback { key, scan_rx }
                }
                LockDecision::FastReturnNone => StartOutcome::Ready(None),
                LockDecision::Wait {
                    scan_rx,
                    wait_budget,
                } => StartOutcome::Wait {
                    key,
                    scan_rx,
                    wait_budget,
                },
                LockDecision::Spawn { id, tx, scan_rx } => {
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
                            // Use `send_replace` so progress is still stored
                            // even if every initial waiter already timed out
                            // and dropped its receiver.
                            tx.send_replace(InFlightPhase::ScanningDirty(head));
                        });
                        guard.complete(outcome, started_at.elapsed(), config);
                    });
                    StartOutcome::Wait {
                        key,
                        scan_rx,
                        wait_budget: phase_budget,
                    }
                }
            }
        })
    }

    fn subscribe_or_spawn_head_probe(&self, key: PathBuf) -> watch::Receiver<HeadProbePhase> {
        let mut state = self.inner.lock();
        if let Some(probe) = state.head_probes.get(&key) {
            if matches!(&*probe.tx.borrow(), HeadProbePhase::Running) {
                return probe.tx.subscribe();
            }
        }
        state.next_id = state.next_id.wrapping_add(1);
        let id = state.next_id;
        let (tx, rx) = watch::channel(HeadProbePhase::Running);
        state.head_probes.insert(
            key.clone(),
            InFlightHeadProbe {
                id,
                invalidated: false,
                tx: tx.clone(),
            },
        );
        drop(state);

        let inner = Arc::clone(&self.inner);
        let head_probe = Arc::clone(&self.head_probe);
        tokio::task::spawn_blocking(move || {
            let guard = HeadProbeGuard {
                inner: Arc::clone(&inner),
                key: key.clone(),
                id,
                tx,
                finished: false,
            };

            let Some(live_head) = (head_probe)(&key) else {
                guard.complete(None);
                return;
            };

            // Only attempt to preserve a cached `dirty = false` when no
            // invalidation occurred and the in-flight scan still matches this
            // exact HEAD.
            let candidate = {
                let state = inner.lock();
                let probe_ok = state
                    .head_probes
                    .get(&key)
                    .is_some_and(|p| p.id == id && !p.invalidated);
                let flight_ok = state.in_flight.get(&key).is_some_and(|f| {
                    !f.invalidated
                        && matches!(
                            &*f.tx.borrow(),
                            InFlightPhase::ScanningDirty(recorded) if recorded == &live_head
                        )
                });
                if !probe_ok || !flight_ok {
                    None
                } else {
                    state
                        .entries
                        .get(&key)
                        .filter(|entry| {
                            entry.value.as_ref().is_some_and(|meta| {
                                !meta.dirty
                                    && meta.git_branch == live_head.git_branch
                                    && meta.git_head == live_head.git_head
                            })
                        })
                        .map(Arc::clone)
                }
            };

            let verified_clean = if let Some(entry) = candidate {
                // Re-verify HEAD, symref chain, index, packed-refs, and nested
                // `.git` markers on disk right now before reusing a clean state.
                if entry.fingerprint.is_unchanged() {
                    let state = inner.lock();
                    let probe_ok = state
                        .head_probes
                        .get(&key)
                        .is_some_and(|p| p.id == id && !p.invalidated);
                    let flight_ok = state
                        .in_flight
                        .get(&key)
                        .is_some_and(|f| !f.invalidated);
                    let entry_still_present = state
                        .entries
                        .get(&key)
                        .is_some_and(|cur| Arc::ptr_eq(cur, &entry));
                    probe_ok && flight_ok && entry_still_present
                } else {
                    false
                }
            } else {
                false
            };

            guard.complete(Some(LiveHeadResult {
                head: live_head,
                verified_clean,
            }));
        });

        rx
    }

    async fn resolve_live_head_fallback(
        &self,
        key: PathBuf,
        scan_rx: &mut watch::Receiver<InFlightPhase>,
        deadline: tokio::time::Instant,
    ) -> TimeoutResolution {
        let retry_if_time_left = || {
            if tokio::time::Instant::now() < deadline {
                TimeoutResolution::Retry
            } else {
                TimeoutResolution::Return(None)
            }
        };

        match scan_rx.borrow().clone() {
            InFlightPhase::Finished(val) => return TimeoutResolution::Return(val),
            InFlightPhase::Invalidated => return retry_if_time_left(),
            InFlightPhase::Discovering | InFlightPhase::Aborted => {
                return TimeoutResolution::Return(None);
            }
            InFlightPhase::ScanningDirty(_) => {}
        }

        if tokio::time::Instant::now() >= deadline {
            return TimeoutResolution::Return(None);
        }

        let mut head_rx = self.subscribe_or_spawn_head_probe(key);

        tokio::select! {
            biased;
            terminal = wait_for_terminal(scan_rx) => match terminal {
                InFlightPhase::Finished(val) => TimeoutResolution::Return(val),
                InFlightPhase::Invalidated => retry_if_time_left(),
                InFlightPhase::Aborted => {
                    match tokio::time::timeout_at(deadline, wait_for_head_probe(&mut head_rx)).await {
                        Ok(HeadProbePhase::Done(Some(res))) => {
                            TimeoutResolution::Return(Some(WorkspaceVcsMetadata {
                                git_branch: res.head.git_branch,
                                git_head: res.head.git_head,
                                dirty: true,
                            }))
                        }
                        _ => TimeoutResolution::Return(None),
                    }
                }
                InFlightPhase::Discovering | InFlightPhase::ScanningDirty(_) => {
                    unreachable!("wait_for_terminal only returns terminal phases")
                }
            },
            head_phase = wait_for_head_probe(&mut head_rx) => {
                // Prefer the exact full-scan result if it landed concurrently,
                // and never adopt a fallback from an invalidated scan.
                match scan_rx.borrow().clone() {
                    InFlightPhase::Finished(val) => return TimeoutResolution::Return(val),
                    InFlightPhase::Invalidated => return retry_if_time_left(),
                    InFlightPhase::Discovering
                    | InFlightPhase::ScanningDirty(_)
                    | InFlightPhase::Aborted => {}
                }
                let value = match head_phase {
                    HeadProbePhase::Done(Some(res)) => Some(WorkspaceVcsMetadata {
                        git_branch: res.head.git_branch,
                        git_head: res.head.git_head,
                        dirty: !res.verified_clean,
                    }),
                    HeadProbePhase::Running | HeadProbePhase::Done(None) => None,
                };
                TimeoutResolution::Return(value)
            },
            _ = tokio::time::sleep_until(deadline) => {
                if let InFlightPhase::Finished(val) = scan_rx.borrow().clone() {
                    TimeoutResolution::Return(val)
                } else {
                    TimeoutResolution::Return(None)
                }
            }
        }
    }

    pub(super) async fn get(&self, path: PathBuf) -> Option<WorkspaceVcsMetadata> {
        let total_budget = self.config.wait_budget;
        let deadline = tokio::time::Instant::now() + total_budget;
        let phase_budget = phase_wait_budget(total_budget);
        let reserve = total_budget.saturating_sub(phase_budget);

        for _attempt in 0..MAX_INVALIDATION_RETRIES {
            let started = match tokio::time::timeout_at(
                deadline,
                self.begin_lookup(path.clone(), phase_budget),
            )
            .await
            {
                Ok(Ok(outcome)) => outcome,
                Ok(Err(_)) | Err(_) => return None,
            };

            match started {
                StartOutcome::Ready(value) => return value,
                StartOutcome::Retry => {
                    if tokio::time::Instant::now() >= deadline {
                        return None;
                    }
                    continue;
                }
                StartOutcome::LiveHeadFallback { key, mut scan_rx } => {
                    match self
                        .resolve_live_head_fallback(key, &mut scan_rx, deadline)
                        .await
                    {
                        TimeoutResolution::Return(value) => return value,
                        TimeoutResolution::Retry => continue,
                    }
                }
                StartOutcome::Wait {
                    key,
                    mut scan_rx,
                    wait_budget,
                } => {
                    let now = tokio::time::Instant::now();
                    let remaining_total = deadline.saturating_duration_since(now);
                    // On an invalidation retry late in the budget (`<= reserve`
                    // left), spend the remaining time waiting for the fresh
                    // scan rather than expiring immediately before discovery.
                    let wait_cap = if remaining_total > reserve {
                        deadline - reserve
                    } else {
                        deadline
                    };
                    let wait_deadline = (now + wait_budget).min(wait_cap);

                    match tokio::time::timeout_at(wait_deadline, wait_for_terminal(&mut scan_rx))
                        .await
                    {
                        Ok(InFlightPhase::Finished(result)) => return result,
                        Ok(InFlightPhase::Invalidated) => {
                            if tokio::time::Instant::now() < deadline {
                                continue;
                            }
                            return None;
                        }
                        Ok(InFlightPhase::Aborted) => return None,
                        Ok(InFlightPhase::Discovering | InFlightPhase::ScanningDirty(_)) => {
                            unreachable!("wait_for_terminal only returns terminal phases")
                        }
                        Err(_elapsed) => {
                            match self
                                .resolve_live_head_fallback(key, &mut scan_rx, deadline)
                                .await
                            {
                                TimeoutResolution::Return(value) => return value,
                                TimeoutResolution::Retry => continue,
                            }
                        }
                    }
                }
            }
        }

        None
    }

    pub(super) fn invalidate(&self, path: &Path) {
        {
            let state = self.inner.lock();
            if state.entries.is_empty()
                && state.in_flight.is_empty()
                && state.head_probes.is_empty()
            {
                return;
            }
        }

        let probe_path = existing_ancestor(path);
        let canonical = canonical_key(&probe_path);
        let target_repo = Repository::discover(&probe_path).ok().map(|repo| {
            let git_dir = canonical_key(repo.path());
            let workdir = repo.workdir().map(canonical_key);
            (git_dir, workdir)
        });
        let target_git_dir = target_repo.as_ref().map(|(git_dir, _)| git_dir.as_path());
        let target_workdir = target_repo
            .as_ref()
            .and_then(|(_, workdir)| workdir.as_deref());

        let overlaps_discovering_key = |key: &Path| {
            key == canonical
                || canonical.starts_with(key)
                || target_workdir.is_some_and(|workdir| key.starts_with(workdir))
        };

        let mut guard = self.inner.lock();
        let state = &mut *guard;
        state.entries.retain(|key, entry| match &entry.fingerprint {
            VcsFingerprint::Repo { .. } => {
                if let Some(git_dir) = target_git_dir {
                    !entry.fingerprint.matches_git_dir(git_dir)
                } else {
                    key != &canonical
                }
            }
            VcsFingerprint::NotRepo { .. } => !(key == &canonical || key.starts_with(&canonical)),
            VcsFingerprint::Uncacheable => false,
        });

        for (key, flight) in state.in_flight.iter_mut() {
            let matches = match flight.git_dir.as_deref() {
                Some(flight_dir) => target_git_dir.is_some_and(|git_dir| flight_dir == git_dir),
                None => overlaps_discovering_key(key),
            };
            if matches {
                flight.invalidated = true;
            }
        }

        let in_flight = &state.in_flight;
        for (key, probe) in state.head_probes.iter_mut() {
            let matches = match in_flight.get(key) {
                Some(flight) => match flight.git_dir.as_deref() {
                    Some(flight_dir) => {
                        flight.invalidated
                            || target_git_dir.is_some_and(|git_dir| flight_dir == git_dir)
                    }
                    None => flight.invalidated || overlaps_discovering_key(key),
                },
                None => overlaps_discovering_key(key),
            };
            if matches {
                probe.invalidated = true;
            }
        }
    }
}

async fn wait_for_terminal(rx: &mut watch::Receiver<InFlightPhase>) -> InFlightPhase {
    loop {
        {
            let current = rx.borrow();
            match &*current {
                InFlightPhase::Finished(_)
                | InFlightPhase::Invalidated
                | InFlightPhase::Aborted => return current.clone(),
                InFlightPhase::Discovering | InFlightPhase::ScanningDirty(_) => {}
            }
        }
        if rx.changed().await.is_err() {
            return rx.borrow().clone();
        }
    }
}

async fn wait_for_head_probe(rx: &mut watch::Receiver<HeadProbePhase>) -> HeadProbePhase {
    loop {
        {
            let current = rx.borrow();
            if matches!(&*current, HeadProbePhase::Done(_)) {
                return current.clone();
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

pub(crate) fn invalidate_workspace_vcs_metadata(path: &Path) {
    GLOBAL_VCS_CACHE.invalidate(path);
}

#[cfg(test)]
mod tests;
