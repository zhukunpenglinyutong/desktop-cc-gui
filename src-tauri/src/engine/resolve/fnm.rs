//! fnm (Fast Node Manager) install locations.
//!
//! fnm creates one directory link per shell under `fnm_multishells` and never
//! removes it, so that directory can hold hundreds of thousands of links that
//! resolve to a handful of Node installs. Two rules follow:
//!
//! - The installs themselves are read straight from fnm's own layout
//!   ([`installation_dirs`]), which is cheap and covers the usual case.
//! - `fnm_multishells` is still scanned completely ([`MultishellScanner`]),
//!   because a link may be the only trace of an install in a custom location.
//!   The scan runs on its own thread, reads each link without following it,
//!   and checks each distinct target once. Callers wait for it only when the
//!   dirs known so far do not contain what they are looking for.
//!
//! A scan only counts as finished when every link could be read. Its results
//! are cached, so each one is checked against a link it came from before use.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use super::{path_key, strip_verbatim, Cancelled, UniquePaths};

/// Reading a link is a blocking syscall; a few threads shorten a large first
/// scan without saturating the machine.
const MAX_LINK_READERS: usize = 4;
/// Below this many links per reader, starting a thread costs more than it saves.
/// Tests use a low value because creating a junction can take 50 ms.
const MIN_LINKS_PER_READER: usize = if cfg!(test) { 16 } else { 256 };
/// Links remembered per install to check a cached result. fnm links are
/// normally never removed, so one is enough; the rest avoid a rescan when the
/// user cleans some of them up.
const SOURCES_PER_DIR: usize = 4;
/// Delay before a failed scan may run again; doubles up to the maximum.
const RETRY_BASE: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(30);
/// The longest delay a waiting caller sits out for one more attempt.
const RETRY_PATIENCE: Duration = Duration::from_secs(2);
/// How often a waiting caller checks whether it was cancelled.
const CANCEL_POLL: Duration = Duration::from_millis(50);

/// The existing directory `path` leads to. Links are resolved so the many
/// aliases of one install collapse into a single PATH entry.
fn real_dir(path: &Path) -> Option<PathBuf> {
    if !path.is_dir() {
        return None;
    }
    let resolved = std::fs::canonicalize(path).ok().map(strip_verbatim);
    Some(match resolved {
        // cmd.exe cannot parse a verbatim (UNC) path; keep the original.
        Some(real) if !real.as_os_str().to_string_lossy().starts_with(r"\\?\") => real,
        _ => path.to_path_buf(),
    })
}

/// Node installs reachable through fnm's own layout: the current shell's link,
/// each root's default alias, then every installed version.
///
/// The shell link and the default alias stay links: callers cache this list,
/// and a link follows `fnm use` / `fnm default` where its old target would not.
pub(super) fn installation_dirs(active_shell: Option<&Path>, roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut dirs = UniquePaths::default();
    let default_aliases = roots
        .iter()
        .map(|root| root.join("aliases").join("default"));
    dirs.extend(
        active_shell
            .map(Path::to_path_buf)
            .into_iter()
            .chain(default_aliases)
            .filter(|link| link.is_dir()),
    );
    for root in roots {
        let Ok(entries) = std::fs::read_dir(root.join("node-versions")) else {
            continue;
        };
        for entry in entries.map_while(Result::ok) {
            if let Some(dir) = real_dir(&entry.path().join("installation")) {
                dirs.push(dir);
            }
        }
    }
    dirs.into_vec()
}

struct Link {
    /// Re-pointing a link recreates it, which changes this.
    modified: Option<SystemTime>,
    target: Arc<Path>,
}

type Links = HashMap<Box<OsStr>, Link>;

/// One directory the links lead to.
#[derive(Clone)]
struct Found {
    dir: PathBuf,
    /// Some of the links that lead here and what they said. Empty for a plain
    /// directory, which vouches for itself.
    sources: Arc<[(Box<OsStr>, Arc<Path>)]>,
}

impl Found {
    /// Whether a link still leads to this directory.
    fn is_current(&self, root: &Path) -> bool {
        self.dir.is_dir()
            && (self.sources.is_empty()
                || self.sources.iter().any(|(name, target)| {
                    std::fs::read_link(root.join(Path::new(name)))
                        .is_ok_and(|now| root.join(now) == **target)
                }))
    }
}

/// npm's global dir, found by asking an npm that only a link leads to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LinkedNpm {
    /// The install that npm belongs to. The answer is only good while it is.
    pub(super) install: PathBuf,
    pub(super) global_dir: PathBuf,
}

struct Scan {
    links: Links,
    found: Vec<Found>,
    /// False when part of the directory could not be read.
    complete: bool,
}

enum LinkRead {
    Target(Arc<Path>),
    /// Deleted since the directory was listed.
    Gone,
    Failed,
}

/// Read link targets without following them.
fn read_targets(root: &Path, names: &[(Box<OsStr>, Option<SystemTime>)]) -> Vec<LinkRead> {
    // Nearly all links share a few targets; share the allocation too.
    let mut seen: HashSet<Arc<Path>> = HashSet::new();
    names
        .iter()
        .map(|(name, _)| {
            let target = match std::fs::read_link(root.join(Path::new(name))) {
                // `join` keeps an absolute target and anchors a relative one.
                Ok(target) => root.join(target),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return LinkRead::Gone
                }
                Err(_) => return LinkRead::Failed,
            };
            if let Some(shared) = seen.get(target.as_path()) {
                return LinkRead::Target(Arc::clone(shared));
            }
            let target: Arc<Path> = target.into();
            seen.insert(Arc::clone(&target));
            LinkRead::Target(target)
        })
        .collect()
}

/// The directories `links` lead to, each with its most recent links.
fn resolve_links(links: &Links, plain_dirs: Vec<PathBuf>) -> Vec<Found> {
    let mut by_target: HashMap<&Arc<Path>, Vec<(&OsStr, Option<SystemTime>)>> = HashMap::new();
    for (name, link) in links {
        let sources = by_target.entry(&link.target).or_default();
        let at = sources.partition_point(|(_, modified)| *modified >= link.modified);
        if at < SOURCES_PER_DIR {
            sources.insert(at, (&**name, link.modified));
            sources.truncate(SOURCES_PER_DIR);
        }
    }
    let mut candidates: Vec<(PathBuf, Vec<(Box<OsStr>, Arc<Path>)>)> = by_target
        .into_iter()
        .map(|(target, sources)| {
            let sources = sources
                .into_iter()
                .map(|(name, _)| (name.into(), Arc::clone(target)))
                .collect();
            (target.to_path_buf(), sources)
        })
        .chain(plain_dirs.into_iter().map(|dir| (dir, Vec::new())))
        .collect();
    // Hash order is random per process; the search order must not be.
    candidates.sort_unstable_by(|a, b| a.0.cmp(&b.0));

    let mut found: Vec<(PathBuf, Vec<(Box<OsStr>, Arc<Path>)>)> = Vec::new();
    let mut index: HashMap<OsString, usize> = HashMap::new();
    for (path, sources) in candidates {
        let Some(dir) = real_dir(&path) else { continue };
        match index.get(&path_key(&dir)) {
            // Two spellings of one install: either link vouches for it.
            Some(&at) if !found[at].1.is_empty() && !sources.is_empty() => {
                found[at].1.extend(sources);
            }
            Some(&at) => found[at].1.clear(),
            None => {
                index.insert(path_key(&dir), found.len());
                found.push((dir, sources));
            }
        }
    }
    found
        .into_iter()
        .map(|(dir, sources)| Found {
            dir,
            sources: sources.into(),
        })
        .collect()
}

/// Visit every entry of `root`. `known` holds the links read by the previous
/// scan; unchanged ones are not read again. If the directory cannot be opened,
/// `known` is handed back so the next scan can still use it.
fn scan(root: &Path, mut known: Links) -> Result<Scan, Links> {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Scan {
                links: Links::new(),
                found: Vec::new(),
                complete: true,
            });
        }
        Err(error) => {
            eprintln!("[engine] fnm multishell scan could not open the directory: {error}");
            return Err(known);
        }
    };

    let mut complete = true;
    let mut failed = 0usize;
    let mut links = Links::with_capacity(known.len());
    let mut unread: Vec<(Box<OsStr>, Option<SystemTime>)> = Vec::new();
    let mut plain_dirs: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                // The iterator may repeat this error forever. Stop, and keep
                // what earlier scans learned about the part not reached.
                eprintln!("[engine] fnm multishell scan stopped early: {error}");
                links.extend(known.drain());
                complete = false;
                break;
            }
        };
        let Ok(file_type) = entry.file_type() else {
            failed += 1;
            continue;
        };
        // A Windows junction reports as a symlink, not as a directory.
        if file_type.is_dir() {
            plain_dirs.push(entry.path());
        } else if file_type.is_symlink() {
            let name = entry.file_name().into_boxed_os_str();
            // On Windows this comes from the directory listing, without an open.
            let modified = entry.metadata().and_then(|meta| meta.modified()).ok();
            match known.remove(&name) {
                Some(link) if modified.is_some() && link.modified == modified => {
                    links.insert(name, link);
                }
                _ => unread.push((name, modified)),
            }
        }
    }

    let readers = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(MAX_LINK_READERS)
        .min(unread.len().div_ceil(MIN_LINKS_PER_READER))
        .max(1);
    let targets: Vec<LinkRead> = if readers == 1 {
        read_targets(root, &unread)
    } else {
        std::thread::scope(|scope| {
            let handles: Vec<_> = unread
                .chunks(unread.len().div_ceil(readers))
                .map(|chunk| (chunk.len(), scope.spawn(move || read_targets(root, chunk))))
                .collect();
            handles
                .into_iter()
                .flat_map(|(len, handle)| {
                    handle
                        .join()
                        .unwrap_or_else(|_| (0..len).map(|_| LinkRead::Failed).collect())
                })
                .collect()
        })
    };
    for ((name, modified), target) in unread.into_iter().zip(targets) {
        match target {
            LinkRead::Target(target) => {
                links.insert(name, Link { modified, target });
            }
            LinkRead::Gone => {}
            // Not remembered, so the next scan reads it again.
            LinkRead::Failed => failed += 1,
        }
    }
    if failed > 0 {
        eprintln!("[engine] fnm multishell scan could not read {failed} link(s); will retry");
        complete = false;
    }

    let found = resolve_links(&links, plain_dirs);
    Ok(Scan {
        links,
        found,
        complete,
    })
}

/// What is known about the links as a whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LinkScan {
    /// No conclusion yet: a scan is running.
    Running,
    /// Every link was read.
    Complete,
    /// The last scan failed or could not read everything.
    Failed,
}

/// Dirs behind the links, all of them checked just now.
#[derive(Clone, Debug)]
pub(super) struct LinkDirs {
    pub(super) dirs: Vec<PathBuf>,
    pub(super) scan: LinkScan,
}

impl LinkDirs {
    /// The answer where there are no such links to begin with.
    pub(super) const NONE: Self = Self {
        dirs: Vec::new(),
        scan: LinkScan::Complete,
    };
}

/// What a finished scan changed for callers that asked before it.
pub(super) struct ScanChange {
    /// Dirs that appeared or disappeared.
    pub(super) dirs: Vec<PathBuf>,
    /// A caller was told "still running", or the scan now ends differently.
    pub(super) conclusion: bool,
}

#[derive(Default)]
struct ScanState {
    running: bool,
    /// Scans that ended, however they ended.
    attempts: u64,
    /// `None` before the first scan ends and after a result proved outdated.
    conclusion: Option<LinkScan>,
    /// Set only by a complete scan.
    completed_at: Option<Instant>,
    failed_at: Option<Instant>,
    failures: u32,
    links: Links,
    found: Vec<Found>,
    npm: Option<LinkedNpm>,
    /// What the last [`ScanChange`] was measured against.
    announced: Vec<PathBuf>,
    announced_conclusion: Option<LinkScan>,
    reported_running: bool,
}

impl ScanState {
    fn retry_wait(&self) -> Option<Duration> {
        let delay = RETRY_BASE
            .saturating_mul(1 << self.failures.saturating_sub(1).min(5))
            .min(RETRY_MAX);
        delay
            .checked_sub(self.failed_at?.elapsed())
            .filter(|left| !left.is_zero())
    }

    fn record_failure(&mut self) {
        self.attempts += 1;
        self.failures = self.failures.saturating_add(1);
        self.failed_at = Some(Instant::now());
        self.completed_at = None;
        self.conclusion = Some(LinkScan::Failed);
    }

    fn dirs(&self) -> Vec<PathBuf> {
        let mut dirs = UniquePaths::default();
        dirs.extend(self.found.iter().map(|found| found.dir.clone()));
        dirs.extend(self.npm.iter().map(|npm| npm.global_dir.clone()));
        dirs.into_vec()
    }
}

type FindNpm = Box<dyn Fn(&[PathBuf]) -> Option<LinkedNpm> + Send + Sync>;
type OnChange = Box<dyn Fn(&ScanChange) + Send + Sync>;

/// Complete, single-flight, incremental scan of one `fnm_multishells` dir.
pub(super) struct MultishellScanner {
    root: PathBuf,
    state: Mutex<ScanState>,
    finished: Condvar,
    /// Asks an npm that only a link leads to for its global dir. Runs on the
    /// scan thread, so concurrent callers share the answer.
    find_npm: FindNpm,
    /// Called on the scan thread, without locks held.
    on_change: OnChange,
}

impl MultishellScanner {
    pub(super) fn new(
        root: PathBuf,
        find_npm: impl Fn(&[PathBuf]) -> Option<LinkedNpm> + Send + Sync + 'static,
        on_change: impl Fn(&ScanChange) + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            root,
            state: Mutex::default(),
            finished: Condvar::new(),
            find_npm: Box::new(find_npm),
            on_change: Box::new(on_change),
        })
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    /// Dirs known right now, without waiting for a scan. Starts one in the
    /// background when the last complete one is missing or older than `max_age`.
    pub(super) fn known_dirs(self: &Arc<Self>, max_age: Duration) -> LinkDirs {
        self.start_if_due(&mut self.lock(), max_age);
        self.checked_dirs()
    }

    /// Dirs from a complete scan no older than `max_age`, waiting for one to
    /// finish if necessary. A failed scan is repeated once; if that fails too,
    /// the dirs found so far come back marked [`LinkScan::Failed`].
    ///
    /// Raising `cancel` releases this caller only; the scan goes on.
    pub(super) fn complete_dirs(
        self: &Arc<Self>,
        max_age: Duration,
        cancel: Option<&AtomicBool>,
    ) -> Result<LinkDirs, Cancelled> {
        self.wait_dirs(max_age, cancel, None)
    }

    /// Give a short scan the chance to finish; a long one is not waited out.
    pub(super) fn settle(self: &Arc<Self>, max_age: Duration, limit: Duration) {
        let _ = self.wait_dirs(max_age, None, Some(Instant::now() + limit));
    }

    fn wait_dirs(
        self: &Arc<Self>,
        max_age: Duration,
        cancel: Option<&AtomicBool>,
        deadline: Option<Instant>,
    ) -> Result<LinkDirs, Cancelled> {
        let mut state = self.lock();
        let seen = state.attempts;
        loop {
            if cancel.is_some_and(|cancel| cancel.load(Ordering::SeqCst)) {
                return Err(Cancelled);
            }
            let timed_out = deadline.is_some_and(|deadline| Instant::now() >= deadline);
            let mut pause = CANCEL_POLL;
            if !state.running {
                let complete = state
                    .completed_at
                    .is_some_and(|at| state.attempts > seen || at.elapsed() <= max_age);
                let retry_wait = state.retry_wait();
                if complete
                    || state.attempts >= seen + 2
                    || retry_wait.is_some_and(|left| left > RETRY_PATIENCE)
                {
                    drop(state);
                    let dirs = self.checked_dirs();
                    if dirs.scan != LinkScan::Running {
                        return Ok(dirs);
                    }
                    // A link changed since the scan; the new one decides.
                    state = self.lock();
                    if state.attempts >= seen + 4 {
                        return Ok(dirs);
                    }
                    continue;
                }
                match retry_wait {
                    Some(left) => pause = pause.min(left),
                    None => {
                        self.start(&mut state);
                        continue;
                    }
                }
            }
            if timed_out {
                drop(state);
                return Ok(self.checked_dirs());
            }
            state = self
                .finished
                .wait_timeout(state, pause)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Note that a caller goes on with "still running", so the end of the scan
    /// is announced even if it finds nothing. False when it already ended.
    pub(super) fn report_running(&self) -> bool {
        let mut state = self.lock();
        let running = state.running && state.conclusion.is_none();
        state.reported_running |= running;
        running
    }

    /// The cached dirs a link still leads to. If one lost its links, the
    /// result is outdated as a whole: a rescan starts and nothing is concluded
    /// until it ends.
    fn checked_dirs(self: &Arc<Self>) -> LinkDirs {
        loop {
            let (attempts, found, npm, conclusion) = {
                let state = self.lock();
                (
                    state.attempts,
                    state.found.clone(),
                    state.npm.clone(),
                    state.conclusion,
                )
            };
            // Reads a few links; done without the lock.
            let current: Vec<bool> = found
                .iter()
                .map(|found| found.is_current(&self.root))
                .collect();
            let mut state = self.lock();
            if state.attempts != attempts {
                continue;
            }
            if current.iter().all(|current| *current) {
                return LinkDirs {
                    dirs: state.dirs(),
                    scan: conclusion.unwrap_or(LinkScan::Running),
                };
            }
            let kept: Vec<Found> = found
                .into_iter()
                .zip(current)
                .filter_map(|(found, current)| current.then_some(found))
                .collect();
            state.npm = npm.filter(|npm| kept.iter().any(|found| found.dir == npm.install));
            state.found = kept;
            state.completed_at = None;
            state.failed_at = None;
            state.conclusion = None;
            self.start(&mut state);
            return LinkDirs {
                dirs: state.dirs(),
                scan: state.conclusion.unwrap_or(LinkScan::Running),
            };
        }
    }

    fn lock(&self) -> MutexGuard<'_, ScanState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn start_if_due(self: &Arc<Self>, state: &mut ScanState, max_age: Duration) {
        let fresh = state.completed_at.is_some_and(|at| at.elapsed() <= max_age);
        if !fresh && state.retry_wait().is_none() {
            self.start(state);
        }
    }

    fn start(self: &Arc<Self>, state: &mut ScanState) {
        if state.running {
            return;
        }
        let known = std::mem::take(&mut state.links);
        let scanner = Arc::clone(self);
        match std::thread::Builder::new()
            .name("fnm-multishells".into())
            .spawn(move || scanner.run(known))
        {
            Ok(_) => state.running = true,
            Err(error) => {
                eprintln!("[engine] fnm multishell scan could not start: {error}");
                state.record_failure();
            }
        }
    }

    fn run(&self, known: Links) {
        // A panic must not leave waiters blocked on `running`.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            #[cfg(test)]
            testing::wait_while_paused(&self.root);
            let scan = scan(&self.root, known)?;
            let dirs: Vec<PathBuf> = scan.found.iter().map(|found| found.dir.clone()).collect();
            let npm = (self.find_npm)(&dirs);
            Ok::<_, Links>((scan, npm))
        }));
        let change = {
            let mut state = self.lock();
            state.running = false;
            match result {
                Ok(Ok((scan, npm))) => {
                    let previous = std::mem::replace(&mut state.found, scan.found);
                    state.links = scan.links;
                    if scan.complete {
                        state.npm = npm;
                        state.attempts += 1;
                        state.failures = 0;
                        state.failed_at = None;
                        state.completed_at = Some(Instant::now());
                        state.conclusion = Some(LinkScan::Complete);
                    } else {
                        // The part not read may be where these came from.
                        let read: HashSet<OsString> = state
                            .found
                            .iter()
                            .map(|found| path_key(&found.dir))
                            .collect();
                        let unread = previous
                            .into_iter()
                            .filter(|found| !read.contains(&path_key(&found.dir)));
                        state.found.extend(unread);
                        state.npm = npm.or(state.npm.take());
                        state.record_failure();
                    }
                }
                Ok(Err(known)) => {
                    state.links = known;
                    state.record_failure();
                }
                Err(_) => {
                    eprintln!("[engine] fnm multishell scan panicked; keeping previous results");
                    state.record_failure();
                }
            }
            let dirs = state.dirs();
            let conclusion = state.conclusion;
            let change = ScanChange {
                dirs: difference(&state.announced, &dirs),
                conclusion: std::mem::take(&mut state.reported_running)
                    || (state.announced_conclusion.is_some()
                        && state.announced_conclusion != conclusion),
            };
            state.announced = dirs;
            state.announced_conclusion = conclusion;
            change
        };
        self.finished.notify_all();
        if change.conclusion || !change.dirs.is_empty() {
            (self.on_change)(&change);
        }
    }
}

/// Dirs that are in only one of the two lists.
fn difference(before: &[PathBuf], after: &[PathBuf]) -> Vec<PathBuf> {
    let keys = |dirs: &[PathBuf]| dirs.iter().map(|dir| path_key(dir)).collect::<HashSet<_>>();
    let (old, new) = (keys(before), keys(after));
    let removed = before.iter().filter(|dir| !new.contains(&path_key(dir)));
    let added = after.iter().filter(|dir| !old.contains(&path_key(dir)));
    removed.chain(added).cloned().collect()
}

/// Lets a test hold every scan of one directory at its start.
#[cfg(test)]
pub(in crate::engine) mod testing {
    use super::*;

    static PAUSED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
    static RESUMED: Condvar = Condvar::new();

    /// Scans of this root wait until the value is dropped.
    pub(in crate::engine) struct PausedScan(PathBuf);

    impl PausedScan {
        pub(in crate::engine) fn new(root: &Path) -> Self {
            PAUSED.lock().unwrap().push(root.to_path_buf());
            Self(root.to_path_buf())
        }
    }

    impl Drop for PausedScan {
        fn drop(&mut self) {
            PAUSED.lock().unwrap().retain(|root| *root != self.0);
            RESUMED.notify_all();
        }
    }

    pub(super) fn wait_while_paused(root: &Path) {
        let mut paused = PAUSED.lock().unwrap();
        while paused.iter().any(|other| other == root) {
            paused = RESUMED.wait(paused).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const FRESH: Duration = Duration::from_secs(600);
    const STALE: Duration = Duration::ZERO;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("ccgui-fnm-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(real_dir(&dir).unwrap())
        }

        fn dir(&self, relative: &str) -> PathBuf {
            let dir = relative
                .split('/')
                .fold(self.0.clone(), |path, part| path.join(part));
            std::fs::create_dir_all(&dir).unwrap();
            dir
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Create `<parent>/<prefix><n>` → `target` for each n, the way fnm does:
    /// junctions on Windows (no privilege needed), symlinks elsewhere.
    fn link_many(parent: &Path, prefix: &str, count: usize, target: &Path) {
        #[cfg(windows)]
        {
            // One cmd process for the whole batch.
            let script = parent.with_extension("links.cmd");
            std::fs::write(
                &script,
                format!(
                    "@for /L %%i in (1,1,{count}) do @mklink /J \"{}\\{prefix}%%i\" \"{}\" >nul || exit /b 1\r\n",
                    parent.display(),
                    target.display()
                ),
            )
            .unwrap();
            assert!(std::process::Command::new("cmd")
                .arg("/c")
                .arg(&script)
                .status()
                .unwrap()
                .success());
        }
        #[cfg(unix)]
        for i in 1..=count {
            std::os::unix::fs::symlink(target, parent.join(format!("{prefix}{i}"))).unwrap();
        }
    }

    fn unlink(link: &Path) {
        #[cfg(windows)]
        std::fs::remove_dir(link).unwrap();
        #[cfg(unix)]
        std::fs::remove_file(link).unwrap();
    }

    fn quiet_scanner(root: PathBuf) -> Arc<MultishellScanner> {
        MultishellScanner::new(root, |_| None, |_| {})
    }

    impl MultishellScanner {
        /// Complete dirs, no older than `max_age`, for a caller never cancelled.
        fn dirs(self: &Arc<Self>, max_age: Duration) -> Vec<PathBuf> {
            self.complete_dirs(max_age, None).unwrap().dirs
        }
    }

    #[test]
    fn one_unique_link_among_many_is_found() {
        let temp = TempDir::new();
        let (root, common, unique) = (
            temp.dir("multishells"),
            temp.dir("common"),
            temp.dir("unique"),
        );
        link_many(&root, "a", 100, &common);
        // Sorts last, so any cap on the number of entries would miss it.
        link_many(&root, "z", 1, &unique);

        let dirs = quiet_scanner(root).dirs(FRESH);
        assert_eq!(dirs, vec![common, unique]);
    }

    #[test]
    fn concurrent_callers_share_one_complete_scan() {
        let temp = TempDir::new();
        let (root, common) = (temp.dir("multishells"), temp.dir("common"));
        link_many(&root, "a", 20, &common);
        let scanner = quiet_scanner(root);
        let barrier = std::sync::Barrier::new(16);
        std::thread::scope(|scope| {
            for _ in 0..16 {
                scope.spawn(|| {
                    barrier.wait();
                    assert_eq!(scanner.dirs(FRESH), vec![common.clone()]);
                });
            }
        });
        assert_eq!(scanner.lock().attempts, 1);
    }

    #[test]
    fn known_dirs_never_waits_but_complete_dirs_does() {
        let temp = TempDir::new();
        let (root, common) = (temp.dir("multishells"), temp.dir("common"));
        link_many(&root, "a", 1, &common);
        let paused = testing::PausedScan::new(&root);
        let scanner = quiet_scanner(root);
        // Only the waiter may block on the held scan.
        let known = scanner.known_dirs(STALE);
        assert!(known.dirs.is_empty());
        assert_eq!(known.scan, LinkScan::Running);

        let waiter = {
            let scanner = Arc::clone(&scanner);
            std::thread::spawn(move || scanner.dirs(FRESH))
        };
        std::thread::sleep(Duration::from_millis(50));
        assert!(
            !waiter.is_finished(),
            "must not answer before the scan ends"
        );
        drop(paused);
        assert_eq!(waiter.join().unwrap(), vec![common]);
    }

    #[test]
    fn rescan_follows_added_repointed_and_removed_links() {
        let temp = TempDir::new();
        let root = temp.dir("multishells");
        let (first, second, third) = (temp.dir("v1"), temp.dir("v2"), temp.dir("v3"));
        link_many(&root, "a", 1, &first);
        link_many(&root, "b", 1, &second);
        let scanner = quiet_scanner(root.clone());
        assert_eq!(scanner.dirs(STALE), vec![first.clone(), second.clone()]);

        // `fnm use` replaces the link under the same name.
        std::thread::sleep(Duration::from_millis(20));
        unlink(&root.join("a1"));
        link_many(&root, "a", 1, &third);
        assert_eq!(scanner.dirs(STALE), vec![second.clone(), third.clone()]);

        unlink(&root.join("b1"));
        assert_eq!(scanner.dirs(STALE), vec![third]);
    }

    #[test]
    fn dangling_target_is_skipped_and_returns_when_it_exists_again() {
        let temp = TempDir::new();
        let (root, gone, live) = (temp.dir("multishells"), temp.dir("gone"), temp.dir("live"));
        link_many(&root, "a", 1, &gone);
        link_many(&root, "b", 1, &live);
        std::fs::remove_dir(&gone).unwrap();
        let scanner = quiet_scanner(root);
        assert_eq!(scanner.dirs(STALE), vec![live.clone()]);

        // The link itself did not change, only what it points to.
        std::fs::create_dir(&gone).unwrap();
        assert_eq!(scanner.dirs(STALE), vec![gone, live]);
    }

    #[test]
    fn plain_dirs_count_and_plain_files_do_not() {
        let temp = TempDir::new();
        let root = temp.dir("multishells");
        let plain = temp.dir("multishells/copied-install");
        std::fs::write(root.join("notes.txt"), "x").unwrap();
        assert_eq!(quiet_scanner(root).dirs(FRESH), vec![plain]);
    }

    #[test]
    fn missing_directory_completes_empty() {
        let temp = TempDir::new();
        let scanner = quiet_scanner(temp.0.join("absent"));
        assert!(scanner.dirs(FRESH).is_empty());
    }

    #[test]
    fn unreadable_root_keeps_earlier_results() {
        let temp = TempDir::new();
        let (root, common) = (temp.dir("multishells"), temp.dir("common"));
        link_many(&root, "a", 1, &common);
        let known = scan(&root, Links::new())
            .unwrap_or_else(|_| panic!("scan failed"))
            .links;
        // A file in its place opens with an error other than NotFound.
        let file = temp.0.join("file");
        std::fs::write(&file, "x").unwrap();
        let kept = scan(&file, known).err().expect("must hand the links back");
        assert_eq!(kept.len(), 1);
    }

    #[test]
    fn only_changed_dirs_are_announced() {
        let temp = TempDir::new();
        let (root, first, second) = (temp.dir("multishells"), temp.dir("v1"), temp.dir("v2"));
        link_many(&root, "a", 1, &first);
        let (sender, receiver) = std::sync::mpsc::channel();
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let sender = Mutex::new(sender);
        let scanner = MultishellScanner::new(
            root.clone(),
            |_| None,
            move |change| {
                counted.fetch_add(1, Ordering::SeqCst);
                sender.lock().unwrap().send(change.dirs.clone()).unwrap();
            },
        );
        scanner.dirs(STALE);
        assert_eq!(
            receiver.recv_timeout(Duration::from_secs(5)).unwrap(),
            vec![first]
        );

        // Another shell for the same install is not news.
        link_many(&root, "b", 1, &temp.0.join("v1"));
        scanner.dirs(STALE);
        link_many(&root, "c", 1, &second);
        scanner.dirs(STALE);
        assert_eq!(
            receiver.recv_timeout(Duration::from_secs(5)).unwrap(),
            vec![second.clone()]
        );
        // A removed one is, even though nobody asked for a rescan.
        unlink(&root.join("c1"));
        assert_eq!(scanner.known_dirs(FRESH).dirs, vec![temp.0.join("v1")]);
        assert_eq!(
            receiver.recv_timeout(Duration::from_secs(5)).unwrap(),
            vec![second]
        );
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn installation_dirs_put_the_current_shell_and_default_first() {
        let temp = TempDir::new();
        let old = temp.dir("fnm/node-versions/v20/installation");
        let current = temp.dir("fnm/node-versions/v24/installation");
        // Still downloading: no `installation` yet.
        temp.dir("fnm/node-versions/.downloads");
        let aliases = temp.dir("fnm/aliases");
        link_many(&aliases, "default", 1, &current);
        std::fs::rename(aliases.join("default1"), aliases.join("default")).unwrap();
        // Links stay links, so a cached list follows them when re-pointed.
        let default = aliases.join("default");
        let shell = temp.dir("shell");
        std::fs::remove_dir(&shell).unwrap();
        std::fs::rename(
            {
                link_many(&aliases, "shell", 1, &old);
                aliases.join("shell1")
            },
            &shell,
        )
        .unwrap();

        let roots = [temp.0.join("absent"), temp.0.join("fnm")];
        assert_eq!(
            installation_dirs(None, &roots),
            vec![default.clone(), old.clone(), current.clone()]
        );
        assert_eq!(
            installation_dirs(Some(&shell), &roots),
            vec![shell, default, old, current]
        );
        assert!(installation_dirs(Some(&temp.0.join("stale")), &[]).is_empty());
    }

    /// Replace `root` with a file: opening it fails with something other than
    /// NotFound. `repair` puts the directory back.
    fn break_root(root: &Path) -> PathBuf {
        let aside = root.with_extension("aside");
        std::fs::rename(root, &aside).unwrap();
        std::fs::write(root, "x").unwrap();
        aside
    }

    fn repair_root(root: &Path, aside: &Path) {
        std::fs::remove_file(root).unwrap();
        std::fs::rename(aside, root).unwrap();
    }

    #[test]
    fn a_cached_dir_is_dropped_once_its_link_moves_or_goes() {
        let temp = TempDir::new();
        let (root, first, second) = (temp.dir("multishells"), temp.dir("v1"), temp.dir("v2"));
        link_many(&root, "a", 1, &first);
        let scanner = quiet_scanner(root.clone());
        assert_eq!(scanner.dirs(FRESH), vec![first.clone()]);

        // All within the age that callers accept from the cache.
        std::thread::sleep(Duration::from_millis(20));
        unlink(&root.join("a1"));
        link_many(&root, "a", 1, &second);
        let known = scanner.known_dirs(FRESH);
        assert!(known.dirs.is_empty(), "still offers {:?}", known.dirs);
        assert_eq!(known.scan, LinkScan::Running, "must not conclude yet");
        assert_eq!(scanner.dirs(FRESH), vec![second]);

        unlink(&root.join("a1"));
        assert!(scanner.dirs(FRESH).is_empty());
        assert!(first.is_dir(), "the install itself was never touched");
    }

    #[test]
    fn a_dir_survives_as_long_as_one_remembered_link_leads_to_it() {
        let temp = TempDir::new();
        let (root, common) = (temp.dir("multishells"), temp.dir("common"));
        link_many(&root, "a", 3, &common);
        let scanner = quiet_scanner(root.clone());
        scanner.dirs(FRESH);
        unlink(&root.join("a1"));
        unlink(&root.join("a3"));
        assert_eq!(scanner.dirs(FRESH), vec![common]);
        assert_eq!(scanner.lock().attempts, 1, "no rescan was needed");
    }

    #[test]
    fn a_failed_scan_is_not_complete_and_retries_soon() {
        let temp = TempDir::new();
        let (root, common) = (temp.dir("multishells"), temp.dir("common"));
        link_many(&root, "a", 1, &common);
        let aside = break_root(&root);
        let scanner = quiet_scanner(root.clone());

        let failed = scanner.complete_dirs(FRESH, None).unwrap();
        assert_eq!(failed.scan, LinkScan::Failed);
        assert!(failed.dirs.is_empty());
        assert_eq!(scanner.lock().attempts, 2, "one retry within the call");
        // No hammering: the background does not start another right away.
        assert_eq!(scanner.known_dirs(FRESH).scan, LinkScan::Failed);
        assert!(!scanner.lock().running);

        repair_root(&root, &aside);
        let repaired = scanner.complete_dirs(FRESH, None).unwrap();
        assert_eq!(repaired.scan, LinkScan::Complete);
        assert_eq!(repaired.dirs, vec![common]);
    }

    #[test]
    fn a_failed_scan_keeps_what_earlier_ones_found() {
        let temp = TempDir::new();
        let (root, common) = (temp.dir("multishells"), temp.dir("common"));
        // A plain directory needs no link to vouch for it.
        let plain = temp.dir("multishells/copied");
        link_many(&root, "a", 1, &common);
        let scanner = quiet_scanner(root.clone());
        assert_eq!(scanner.dirs(FRESH), vec![common, plain]);
        scanner.lock().record_failure();
        scanner.lock().failures = 9;
        let known = scanner.complete_dirs(STALE, None).unwrap();
        assert_eq!(
            known.scan,
            LinkScan::Failed,
            "long backoff is not waited out"
        );
        assert_eq!(known.dirs.len(), 2);
    }

    #[test]
    fn cancelling_one_waiter_leaves_the_scan_and_the_others() {
        let temp = TempDir::new();
        let (root, common) = (temp.dir("multishells"), temp.dir("common"));
        link_many(&root, "a", 1, &common);
        let paused = testing::PausedScan::new(&root);
        let scanner = quiet_scanner(root);
        let cancel = Arc::new(AtomicBool::new(false));
        let wait = |cancel: Option<Arc<AtomicBool>>| {
            let scanner = Arc::clone(&scanner);
            std::thread::spawn(move || scanner.complete_dirs(FRESH, cancel.as_deref()))
        };
        let (stopped, other) = (wait(Some(Arc::clone(&cancel))), wait(None));
        std::thread::sleep(Duration::from_millis(50));
        cancel.store(true, Ordering::SeqCst);
        assert_eq!(stopped.join().unwrap().err(), Some(Cancelled));
        assert!(!other.is_finished());
        drop(paused);
        assert_eq!(other.join().unwrap().unwrap().dirs, vec![common]);
        assert_eq!(scanner.lock().attempts, 1);
    }

    #[test]
    fn a_caller_told_still_running_hears_the_end_even_if_nothing_was_found() {
        let temp = TempDir::new();
        let root = temp.dir("multishells");
        let (sender, receiver) = std::sync::mpsc::channel();
        let sender = Mutex::new(sender);
        let paused = testing::PausedScan::new(&root);
        let scanner = MultishellScanner::new(
            root,
            |_| None,
            move |change| {
                sender.lock().unwrap().send(change.conclusion).unwrap();
            },
        );
        assert_eq!(scanner.known_dirs(FRESH).scan, LinkScan::Running);
        assert!(scanner.report_running());
        drop(paused);
        assert!(receiver.recv_timeout(Duration::from_secs(5)).unwrap());
        assert_eq!(scanner.known_dirs(FRESH).scan, LinkScan::Complete);
        assert!(!scanner.report_running(), "nothing left to wait for");
    }

    #[test]
    fn a_short_scan_settles_and_a_long_one_does_not_hold_the_caller() {
        let temp = TempDir::new();
        let root = temp.dir("multishells");
        let scanner = quiet_scanner(root.clone());
        scanner.settle(FRESH, Duration::from_secs(5));
        assert_eq!(scanner.known_dirs(FRESH).scan, LinkScan::Complete);

        let _paused = testing::PausedScan::new(&root);
        let held = quiet_scanner(root);
        let started = Instant::now();
        held.settle(FRESH, Duration::from_millis(100));
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(held.known_dirs(FRESH).scan, LinkScan::Running);
    }

    #[test]
    fn an_npm_dir_is_shared_and_ends_with_its_install() {
        let temp = TempDir::new();
        let (root, install, global) = (
            temp.dir("multishells"),
            temp.dir("node"),
            temp.dir("npm-global"),
        );
        link_many(&root, "a", 1, &install);
        let asked = Arc::new(AtomicUsize::new(0));
        let (counted, answer) = (Arc::clone(&asked), global.clone());
        let scanner = MultishellScanner::new(
            root.clone(),
            move |dirs| {
                counted.fetch_add(1, Ordering::SeqCst);
                Some(LinkedNpm {
                    install: dirs.first()?.clone(),
                    global_dir: answer.clone(),
                })
            },
            |_| {},
        );
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    assert_eq!(scanner.dirs(FRESH), vec![install.clone(), global.clone()]);
                });
            }
        });
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        unlink(&root.join("a1"));
        assert!(scanner.known_dirs(FRESH).dirs.is_empty());
    }
}
