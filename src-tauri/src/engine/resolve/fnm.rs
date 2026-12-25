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

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use super::{strip_verbatim, UniquePaths};

/// Reading a link is a blocking syscall; a few threads shorten a large first
/// scan without saturating the machine.
const MAX_LINK_READERS: usize = 4;
/// Below this many links per reader, starting a thread costs more than it saves.
/// Tests use a low value because creating a junction can take 50 ms.
const MIN_LINKS_PER_READER: usize = if cfg!(test) { 16 } else { 256 };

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
pub(super) fn installation_dirs(active_shell: Option<&Path>, roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut dirs = UniquePaths::default();
    let default_aliases = roots
        .iter()
        .map(|root| root.join("aliases").join("default"));
    for link in active_shell
        .map(Path::to_path_buf)
        .into_iter()
        .chain(default_aliases)
    {
        if let Some(dir) = real_dir(&link) {
            dirs.push(dir);
        }
    }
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

struct Scan {
    links: Links,
    dirs: Vec<PathBuf>,
}

/// Read link targets without following them. `None` marks a failed read.
fn read_targets(root: &Path, names: &[(Box<OsStr>, Option<SystemTime>)]) -> Vec<Option<Arc<Path>>> {
    // Nearly all links share a few targets; share the allocation too.
    let mut seen: HashSet<Arc<Path>> = HashSet::new();
    names
        .iter()
        .map(|(name, _)| {
            // `join` keeps an absolute target and anchors a relative one.
            let target = root.join(std::fs::read_link(root.join(Path::new(name))).ok()?);
            if let Some(shared) = seen.get(target.as_path()) {
                return Some(Arc::clone(shared));
            }
            let target: Arc<Path> = target.into();
            seen.insert(Arc::clone(&target));
            Some(target)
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
                dirs: Vec::new(),
            });
        }
        Err(error) => {
            eprintln!("[engine] fnm multishell scan could not open the directory: {error}");
            return Err(known);
        }
    };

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
                break;
            }
        };
        let Ok(file_type) = entry.file_type() else {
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
    let targets: Vec<Option<Arc<Path>>> = if readers == 1 {
        read_targets(root, &unread)
    } else {
        std::thread::scope(|scope| {
            let handles: Vec<_> = unread
                .chunks(unread.len().div_ceil(readers))
                .map(|chunk| (chunk.len(), scope.spawn(move || read_targets(root, chunk))))
                .collect();
            handles
                .into_iter()
                .flat_map(|(len, handle)| handle.join().unwrap_or_else(|_| vec![None; len]))
                .collect()
        })
    };
    let mut failed = 0usize;
    for ((name, modified), target) in unread.into_iter().zip(targets) {
        match target {
            Some(target) => {
                links.insert(name, Link { modified, target });
            }
            // Not remembered, so the next scan reads it again.
            None => failed += 1,
        }
    }
    if failed > 0 {
        eprintln!("[engine] fnm multishell scan could not read {failed} link(s); will retry");
    }

    let distinct: HashSet<&Path> = links.values().map(|link| &*link.target).collect();
    let mut candidates: Vec<&Path> = distinct
        .into_iter()
        .chain(plain_dirs.iter().map(PathBuf::as_path))
        .collect();
    // Hash order is random per process; the search order must not be.
    candidates.sort_unstable();
    let mut dirs = UniquePaths::default();
    for dir in candidates.into_iter().filter_map(real_dir) {
        dirs.push(dir);
    }
    let dirs = dirs.into_vec();
    Ok(Scan { links, dirs })
}

#[derive(Default)]
struct ScanState {
    running: bool,
    finished_at: Option<Instant>,
    links: Links,
    dirs: Vec<PathBuf>,
    #[cfg(test)]
    runs: usize,
}

/// Complete, single-flight, incremental scan of one `fnm_multishells` dir.
pub(super) struct MultishellScanner {
    root: PathBuf,
    state: Mutex<ScanState>,
    finished: Condvar,
    /// Called on the scan thread, without locks held, with dirs the previous
    /// scan did not have.
    on_new_dirs: Box<dyn Fn(&[PathBuf]) + Send + Sync>,
}

impl MultishellScanner {
    pub(super) fn new(
        root: PathBuf,
        on_new_dirs: impl Fn(&[PathBuf]) + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            root,
            state: Mutex::default(),
            finished: Condvar::new(),
            on_new_dirs: Box::new(on_new_dirs),
        })
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    /// Dirs from the last finished scan, without waiting. Starts a scan in the
    /// background when that one is missing or older than `max_age`.
    pub(super) fn known_dirs(self: &Arc<Self>, max_age: Duration) -> Vec<PathBuf> {
        let mut state = self.lock();
        self.start_if_stale(&mut state, max_age);
        state.dirs.clone()
    }

    /// Dirs from a complete scan no older than `max_age`, waiting for the
    /// running scan (or a new one) to finish if necessary.
    pub(super) fn complete_dirs(self: &Arc<Self>, max_age: Duration) -> Vec<PathBuf> {
        let mut state = self.lock();
        self.start_if_stale(&mut state, max_age);
        while state.running {
            state = self.finished.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        state.dirs.clone()
    }

    fn lock(&self) -> MutexGuard<'_, ScanState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn start_if_stale(self: &Arc<Self>, state: &mut ScanState, max_age: Duration) {
        if state.running || state.finished_at.is_some_and(|at| at.elapsed() <= max_age) {
            return;
        }
        let known = std::mem::take(&mut state.links);
        let scanner = Arc::clone(self);
        match std::thread::Builder::new()
            .name("fnm-multishells".into())
            .spawn(move || scanner.run(known))
        {
            Ok(_) => state.running = true,
            Err(error) => eprintln!("[engine] fnm multishell scan could not start: {error}"),
        }
    }

    fn run(&self, known: Links) {
        // A panic must not leave waiters blocked on `running`.
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| scan(&self.root, known)));
        let new_dirs: Vec<PathBuf> = {
            let mut state = self.lock();
            state.running = false;
            state.finished_at = Some(Instant::now());
            #[cfg(test)]
            {
                state.runs += 1;
            }
            match result {
                Ok(Ok(scan)) => {
                    let previous = std::mem::replace(&mut state.dirs, scan.dirs);
                    state.links = scan.links;
                    state
                        .dirs
                        .iter()
                        .filter(|dir| !previous.contains(dir))
                        .cloned()
                        .collect()
                }
                Ok(Err(known)) => {
                    state.links = known;
                    Vec::new()
                }
                Err(_) => {
                    eprintln!("[engine] fnm multishell scan panicked; keeping previous results");
                    Vec::new()
                }
            }
        };
        self.finished.notify_all();
        if !new_dirs.is_empty() {
            (self.on_new_dirs)(&new_dirs);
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

        let dirs = MultishellScanner::new(root, |_| {}).complete_dirs(FRESH);
        assert_eq!(dirs, vec![common, unique]);
    }

    #[test]
    fn concurrent_callers_share_one_complete_scan() {
        let temp = TempDir::new();
        let (root, common) = (temp.dir("multishells"), temp.dir("common"));
        link_many(&root, "a", 20, &common);
        let scanner = MultishellScanner::new(root, |_| {});
        let barrier = std::sync::Barrier::new(16);
        std::thread::scope(|scope| {
            for _ in 0..16 {
                scope.spawn(|| {
                    barrier.wait();
                    assert_eq!(scanner.complete_dirs(FRESH), vec![common.clone()]);
                });
            }
        });
        assert_eq!(scanner.lock().runs, 1);
    }

    #[test]
    fn known_dirs_never_waits_but_complete_dirs_does() {
        let temp = TempDir::new();
        let (root, common) = (temp.dir("multishells"), temp.dir("common"));
        link_many(&root, "a", 1, &common);
        let scanner = MultishellScanner::new(root, |_| {});
        // Hold the scan in its running state: only the waiter may block on it.
        scanner.lock().running = true;
        assert!(scanner.known_dirs(STALE).is_empty());

        let waiter = {
            let scanner = Arc::clone(&scanner);
            std::thread::spawn(move || scanner.complete_dirs(FRESH))
        };
        std::thread::sleep(Duration::from_millis(50));
        assert!(
            !waiter.is_finished(),
            "must not answer before the scan ends"
        );
        scanner.run(Links::new());
        assert_eq!(waiter.join().unwrap(), vec![common]);
    }

    #[test]
    fn rescan_follows_added_repointed_and_removed_links() {
        let temp = TempDir::new();
        let root = temp.dir("multishells");
        let (first, second, third) = (temp.dir("v1"), temp.dir("v2"), temp.dir("v3"));
        link_many(&root, "a", 1, &first);
        link_many(&root, "b", 1, &second);
        let scanner = MultishellScanner::new(root.clone(), |_| {});
        assert_eq!(
            scanner.complete_dirs(STALE),
            vec![first.clone(), second.clone()]
        );

        // `fnm use` replaces the link under the same name.
        std::thread::sleep(Duration::from_millis(20));
        unlink(&root.join("a1"));
        link_many(&root, "a", 1, &third);
        assert_eq!(
            scanner.complete_dirs(STALE),
            vec![second.clone(), third.clone()]
        );

        unlink(&root.join("b1"));
        assert_eq!(scanner.complete_dirs(STALE), vec![third]);
    }

    #[test]
    fn dangling_target_is_skipped_and_returns_when_it_exists_again() {
        let temp = TempDir::new();
        let (root, gone, live) = (temp.dir("multishells"), temp.dir("gone"), temp.dir("live"));
        link_many(&root, "a", 1, &gone);
        link_many(&root, "b", 1, &live);
        std::fs::remove_dir(&gone).unwrap();
        let scanner = MultishellScanner::new(root, |_| {});
        assert_eq!(scanner.complete_dirs(STALE), vec![live.clone()]);

        // The link itself did not change, only what it points to.
        std::fs::create_dir(&gone).unwrap();
        assert_eq!(scanner.complete_dirs(STALE), vec![gone, live]);
    }

    #[test]
    fn plain_dirs_count_and_plain_files_do_not() {
        let temp = TempDir::new();
        let root = temp.dir("multishells");
        let plain = temp.dir("multishells/copied-install");
        std::fs::write(root.join("notes.txt"), "x").unwrap();
        assert_eq!(
            MultishellScanner::new(root, |_| {}).complete_dirs(FRESH),
            vec![plain]
        );
    }

    #[test]
    fn missing_directory_completes_empty() {
        let temp = TempDir::new();
        let scanner = MultishellScanner::new(temp.0.join("absent"), |_| {});
        assert!(scanner.complete_dirs(FRESH).is_empty());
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
    fn only_new_dirs_are_announced() {
        let temp = TempDir::new();
        let (root, first, second) = (temp.dir("multishells"), temp.dir("v1"), temp.dir("v2"));
        link_many(&root, "a", 1, &first);
        let (sender, receiver) = std::sync::mpsc::channel();
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let sender = Mutex::new(sender);
        let scanner = MultishellScanner::new(root.clone(), move |dirs| {
            counted.fetch_add(1, Ordering::SeqCst);
            sender.lock().unwrap().send(dirs.to_vec()).unwrap();
        });
        scanner.complete_dirs(STALE);
        assert_eq!(
            receiver.recv_timeout(Duration::from_secs(5)).unwrap(),
            vec![first]
        );

        // Another shell for the same install is not news.
        link_many(&root, "b", 1, &temp.0.join("v1"));
        scanner.complete_dirs(STALE);
        link_many(&root, "c", 1, &second);
        scanner.complete_dirs(STALE);
        assert_eq!(
            receiver.recv_timeout(Duration::from_secs(5)).unwrap(),
            vec![second]
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn installation_dirs_put_the_default_first_and_list_each_install_once() {
        let temp = TempDir::new();
        let old = temp.dir("fnm/node-versions/v20/installation");
        let current = temp.dir("fnm/node-versions/v24/installation");
        // Still downloading: no `installation` yet.
        temp.dir("fnm/node-versions/.downloads");
        let aliases = temp.dir("fnm/aliases");
        link_many(&aliases, "default", 1, &current);
        std::fs::rename(aliases.join("default1"), aliases.join("default")).unwrap();
        let shell = aliases.join("default");

        let roots = [temp.0.join("absent"), temp.0.join("fnm")];
        assert_eq!(
            installation_dirs(None, &roots),
            vec![current.clone(), old.clone()]
        );
        assert_eq!(
            installation_dirs(Some(&shell), &roots),
            vec![current, old.clone()]
        );
        assert_eq!(installation_dirs(Some(&old), &roots)[0], old);
        assert!(installation_dirs(Some(&temp.0.join("stale")), &[]).is_empty());
    }
}
