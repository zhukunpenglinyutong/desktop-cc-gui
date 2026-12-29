use super::*;
use crate::git::mutation::git_discard_blocking;
use crate::git::tests::{commit_file, Scratch};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Panic-safe blocking gate with a hard timeout so an assertion failure in a
/// test can never leave background blocking workers parked forever.
#[derive(Clone, Default)]
struct TestGate {
    state: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
}

impl TestGate {
    fn new() -> Self {
        Self::default()
    }

    fn open(&self) {
        let (lock, cvar) = &*self.state;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cvar.notify_all();
    }

    fn wait_blocking(&self) {
        let (lock, cvar) = &*self.state;
        let mut ready = lock.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = Instant::now() + Duration::from_secs(5);
        while !*ready {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let (guard, timeout) = cvar
                .wait_timeout(ready, remaining)
                .unwrap_or_else(|e| e.into_inner());
            ready = guard;
            if timeout.timed_out() {
                break;
            }
        }
    }

    fn auto_open(&self) -> TestGateGuard {
        TestGateGuard { gate: self.clone() }
    }
}

struct TestGateGuard {
    gate: TestGate,
}

impl Drop for TestGateGuard {
    fn drop(&mut self) {
        self.gate.open();
    }
}

async fn wait_notified(notify: &tokio::sync::Notify, label: &str) {
    tokio::time::timeout(Duration::from_secs(3), notify.notified())
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {label}"));
}

fn test_config() -> CacheConfig {
    CacheConfig {
        base_ttl: Duration::from_secs(30),
        max_ttl: Duration::from_secs(60),
        non_repo_ttl: Duration::from_secs(10),
        wait_budget: Duration::from_millis(80),
        max_entries: 4,
    }
}

fn fixed_head_probe(branch: &str, oid: &str) -> HeadProbeFn {
    let head = WorkspaceVcsHead {
        git_branch: Some(branch.into()),
        git_head: Some(oid.into()),
    };
    Arc::new(move |_| Some(head.clone()))
}

async fn wait_in_flight_empty(cache: &WorkspaceVcsCache) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let empty = {
            let state = cache.inner.lock();
            state.in_flight.is_empty() && state.head_probes.is_empty()
        };
        if empty {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "in-flight probes did not finish within 3s"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn wait_for_receiver_count(
    cache: &WorkspaceVcsCache,
    key: &Path,
    predicate: impl Fn(usize) -> bool,
    label: &str,
) {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let count = {
            let state = cache.inner.lock();
            state
                .in_flight
                .get(key)
                .map(|flight| flight.tx.receiver_count())
        };
        if count.is_some_and(&predicate) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for receiver_count ({label}), last={count:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn hits_cache_within_ttl_and_avoids_repeated_probes() {
    let scratch = Scratch::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = Arc::clone(&calls);
    let cache = WorkspaceVcsCache::new(
        test_config(),
        fixed_head_probe("main", "abc123"),
        Arc::new(move |path, on_discovered| {
            calls_ref.fetch_add(1, Ordering::SeqCst);
            let head = WorkspaceVcsHead {
                git_branch: Some("main".into()),
                git_head: Some("abc123".into()),
            };
            on_discovered(head.clone(), None);
            ProbeOutcome {
                value: Some(WorkspaceVcsMetadata {
                    git_branch: head.git_branch,
                    git_head: head.git_head,
                    dirty: false,
                }),
                fingerprint: VcsFingerprint::for_non_repo_path(path),
            }
        }),
    );

    let first = cache.get(scratch.0.clone()).await.unwrap();
    let second = cache.get(scratch.0.clone()).await.unwrap();
    let third = cache.get(scratch.0.clone()).await.unwrap();

    assert_eq!(first, second);
    assert_eq!(second, third);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn coalesces_concurrent_calls_into_a_single_background_probe() {
    let scratch = Scratch::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = Arc::clone(&calls);
    let cache = Arc::new(WorkspaceVcsCache::new(
        CacheConfig {
            wait_budget: Duration::from_millis(500),
            ..test_config()
        },
        fixed_head_probe("feat", "deadbeef"),
        Arc::new(move |path, on_discovered| {
            calls_ref.fetch_add(1, Ordering::SeqCst);
            let head = WorkspaceVcsHead {
                git_branch: Some("feat".into()),
                git_head: Some("deadbeef".into()),
            };
            on_discovered(head.clone(), None);
            std::thread::sleep(Duration::from_millis(60));
            ProbeOutcome {
                value: Some(WorkspaceVcsMetadata {
                    git_branch: head.git_branch,
                    git_head: head.git_head,
                    dirty: true,
                }),
                fingerprint: VcsFingerprint::for_non_repo_path(path),
            }
        }),
    ));

    let mut handles = Vec::new();
    for _ in 0..8 {
        let cache = Arc::clone(&cache);
        let path = scratch.0.clone();
        handles.push(tokio::spawn(async move { cache.get(path).await }));
    }

    for handle in handles {
        let meta = handle.await.unwrap().unwrap();
        assert_eq!(meta.git_branch.as_deref(), Some("feat"));
        assert!(meta.dirty);
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "all concurrent callers must share one singleflight probe"
    );
}

#[tokio::test]
async fn slow_cold_probe_returns_within_wait_budget_and_subsequent_polls_do_not_stall() {
    let scratch = Scratch::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let release = TestGate::new();
    let _release_guard = release.auto_open();
    let calls_ref = Arc::clone(&calls);
    let release_ref = release.clone();

    let cache = WorkspaceVcsCache::new(
        CacheConfig {
            wait_budget: Duration::from_millis(150),
            ..test_config()
        },
        fixed_head_probe("main", "111111"),
        Arc::new(move |path, on_discovered| {
            calls_ref.fetch_add(1, Ordering::SeqCst);
            let head = WorkspaceVcsHead {
                git_branch: Some("main".into()),
                git_head: Some("111111".into()),
            };
            on_discovered(head.clone(), None);
            release_ref.wait_blocking();

            ProbeOutcome {
                value: Some(WorkspaceVcsMetadata {
                    git_branch: head.git_branch,
                    git_head: head.git_head,
                    dirty: false,
                }),
                fingerprint: VcsFingerprint::for_non_repo_path(path),
            }
        }),
    );

    let started = Instant::now();
    let cold = cache.get(scratch.0.clone()).await.unwrap();
    assert!(
        started.elapsed() < Duration::from_millis(600),
        "slow probe exceeded bounded wait budget"
    );
    assert_eq!(cold.git_branch.as_deref(), Some("main"));
    assert_eq!(cold.git_head.as_deref(), Some("111111"));
    assert!(cold.dirty, "unknown cold state must fall back conservatively");

    // Once the single in-flight probe has already run past its phase wait
    // budget, follow-up polls return immediately without stalling another full
    // budget and without spawning a second scan.
    let second_started = Instant::now();
    let second_poll = cache.get(scratch.0.clone()).await.unwrap();
    assert!(
        second_started.elapsed() < Duration::from_millis(100),
        "follow-up poll should not wait another full budget once in_flight is already slow"
    );
    assert_eq!(second_poll, cold);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    release.open();
    wait_in_flight_empty(&cache).await;

    let warmed = cache.get(scratch.0.clone()).await.unwrap();
    assert!(!warmed.dirty);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

/// Regression test for review item #1:
/// Caller A reads `initial` and pauses before returning `ProbeOutcome`.
/// The repo switches to `next` and commits, then caller B joins the same
/// in-flight scan. Releasing A within 400 ms must NOT deliver obsolete
/// `initial` metadata to B (or A); both must observe `next` and its new OID.
#[tokio::test]
async fn switch_and_commit_before_second_caller_joins_never_returns_obsolete_branch_or_head() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    commit_file(&repo, "file.txt", "v1\n");
    let initial_oid = repo.head().unwrap().target().unwrap().to_string();
    let head_commit = repo.head().unwrap().peel_to_commit().unwrap();
    repo.branch("next", &head_commit, false).unwrap();

    let paused_before_return = Arc::new(tokio::sync::Notify::new());
    let release_first = TestGate::new();
    let _release_guard = release_first.auto_open();
    let paused_ref = Arc::clone(&paused_before_return);
    let release_ref = release_first.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = Arc::clone(&calls);

    let cache = Arc::new(WorkspaceVcsCache::new(
        CacheConfig {
            base_ttl: Duration::from_secs(60),
            max_ttl: Duration::from_secs(60),
            wait_budget: Duration::from_millis(400),
            ..test_config()
        },
        Arc::new(real_head_probe),
        Arc::new(move |path, on_discovered| {
            let attempt = calls_ref.fetch_add(1, Ordering::SeqCst);
            let outcome = real_full_probe(path, on_discovered);
            if attempt == 0 {
                paused_ref.notify_one();
                release_ref.wait_blocking();
            }
            outcome
        }),
    ));

    let c1 = Arc::clone(&cache);
    let p1 = scratch.0.clone();
    let caller_a = tokio::spawn(async move { c1.get(p1).await });
    wait_notified(&paused_before_return, "caller A paused before return").await;

    // Switch to `next` and commit BEFORE caller B joins.
    repo.set_head("refs/heads/next").unwrap();
    commit_file(&repo, "next.txt", "next\n");
    let next_oid = repo.head().unwrap().target().unwrap().to_string();
    assert_ne!(next_oid, initial_oid);

    let c2 = Arc::clone(&cache);
    let p2 = scratch.0.clone();
    let caller_b = tokio::spawn(async move { c2.get(p2).await });

    // Confirm both A and B are subscribed to the first in-flight scan.
    let key = canonical_key(&scratch.0);
    wait_for_receiver_count(&cache, &key, |n| n >= 2, "both A and B subscribed").await;

    release_first.open();

    let meta_a = caller_a.await.unwrap().expect("caller A must get metadata");
    let meta_b = caller_b.await.unwrap().expect("caller B must get metadata");
    assert_eq!(
        meta_b.git_branch.as_deref(),
        Some("next"),
        "caller B joined after switching to `next` and must not receive obsolete branch"
    );
    assert_eq!(
        meta_b.git_head.as_deref(),
        Some(next_oid.as_str()),
        "caller B must receive the new commit OID on `next`"
    );
    assert_eq!(meta_a.git_branch.as_deref(), Some("next"));
    assert_eq!(meta_a.git_head.as_deref(), Some(next_oid.as_str()));
    assert!(!meta_b.dirty);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

/// Regression test for review item #2:
/// The 400 ms wait budget must bound the ENTIRE `get()` call including slow
/// `head_probe` fallbacks, prefer the full scan if it completes while the
/// fallback is running, and coalesce slow `head_probe`s across polls.
#[tokio::test]
async fn slow_head_probe_stays_within_wait_budget_adopts_completed_scan_and_coalesces_polls() {
    // Part A: Full scan pauses in ScanningDirty; as soon as `head_probe`
    // starts (with a 1.8 s stall), release the full scan. `get()` must adopt
    // the completed full scan quickly instead of waiting ~2.2 s.
    {
        let scratch = Scratch::new();
        let repo = Repository::init(&scratch.0).unwrap();
        commit_file(&repo, "a.txt", "v1\n");

        let release_full = TestGate::new();
        let _full_guard = release_full.auto_open();
        let release_head = TestGate::new();
        let _head_guard = release_head.auto_open();

        let release_full_from_head = release_full.clone();
        let release_head_ref = release_head.clone();
        let release_full_ref = release_full.clone();

        let cache = WorkspaceVcsCache::new(
            CacheConfig {
                wait_budget: Duration::from_millis(400),
                ..test_config()
            },
            Arc::new(move |path| {
                // Immediately release the full scan once fallback starts, then
                // simulate a 1.8 s stalled head_probe.
                release_full_from_head.open();
                release_head_ref.wait_blocking();
                real_head_probe(path)
            }),
            Arc::new(move |path, on_discovered| {
                let repo = Repository::discover(path).unwrap();
                let fingerprint = VcsFingerprint::for_repo(path, &repo);
                let git_dir = match &fingerprint {
                    VcsFingerprint::Repo { git_dir, .. } => Some(git_dir.clone()),
                    _ => None,
                };
                let head = read_vcs_head(&repo);
                on_discovered(head.clone(), git_dir);
                release_full_ref.wait_blocking();
                ProbeOutcome {
                    value: Some(WorkspaceVcsMetadata {
                        git_branch: head.git_branch,
                        git_head: head.git_head,
                        dirty: repo_is_dirty(&repo),
                    }),
                    fingerprint,
                }
            }),
        );

        let started = Instant::now();
        let meta = cache.get(scratch.0.clone()).await.unwrap();
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(800),
            "slow head_probe must not stall get() past wait_budget (took {elapsed:?})"
        );
        assert!(!meta.dirty);

        release_head.open();
        wait_in_flight_empty(&cache).await;
    }

    // Part B: Both full scan and head_probe stall (>1.8 s). Each poll must
    // still return within wait_budget (omitting optional VCS fields) and share
    // a single in-flight head_probe instead of stacking blocking tasks.
    {
        let scratch = Scratch::new();
        let release_full = TestGate::new();
        let _full_guard = release_full.auto_open();
        let release_head = TestGate::new();
        let _head_guard = release_head.auto_open();
        let head_calls = Arc::new(AtomicUsize::new(0));
        let head_calls_ref = Arc::clone(&head_calls);
        let release_full_ref = release_full.clone();
        let release_head_ref = release_head.clone();

        let cache = WorkspaceVcsCache::new(
            CacheConfig {
                wait_budget: Duration::from_millis(200),
                ..test_config()
            },
            Arc::new(move |_| {
                head_calls_ref.fetch_add(1, Ordering::SeqCst);
                release_head_ref.wait_blocking();
                Some(WorkspaceVcsHead {
                    git_branch: Some("main".into()),
                    git_head: Some("111111".into()),
                })
            }),
            Arc::new(move |path, on_discovered| {
                let head = WorkspaceVcsHead {
                    git_branch: Some("main".into()),
                    git_head: Some("111111".into()),
                };
                on_discovered(head.clone(), None);
                release_full_ref.wait_blocking();
                ProbeOutcome {
                    value: Some(WorkspaceVcsMetadata {
                        git_branch: head.git_branch,
                        git_head: head.git_head,
                        dirty: false,
                    }),
                    fingerprint: VcsFingerprint::for_non_repo_path(path),
                }
            }),
        );

        let t1 = Instant::now();
        assert_eq!(cache.get(scratch.0.clone()).await, None);
        assert!(
            t1.elapsed() < Duration::from_millis(500),
            "first stalled fallback exceeded budget: {:?}",
            t1.elapsed()
        );

        let t2 = Instant::now();
        assert_eq!(cache.get(scratch.0.clone()).await, None);
        assert!(
            t2.elapsed() < Duration::from_millis(500),
            "second stalled poll exceeded budget: {:?}",
            t2.elapsed()
        );
        assert_eq!(
            head_calls.load(Ordering::SeqCst),
            1,
            "stalled head_probe must be singleflight across polls"
        );

        release_head.open();
        release_full.open();
        wait_in_flight_empty(&cache).await;
    }
}

/// Regression test for review item #3:
/// First caller times out while still in `Discovering` and drops its receiver
/// (`receiver_count == 0`). Background probe then discovers the repo, publishes
/// `ScanningDirty(head)` via `send_replace`, and pauses in the dirty scan.
/// A subsequent poll must see `ScanningDirty` and return the live branch/HEAD.
#[tokio::test]
async fn progress_update_survives_zero_receivers_after_discovering_timeout() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    commit_file(&repo, "a.txt", "v1\n");
    let expected_branch = repo.head().unwrap().shorthand().unwrap().to_string();
    let expected_oid = repo.head().unwrap().target().unwrap().to_string();

    let release_discover = TestGate::new();
    let _discover_guard = release_discover.auto_open();
    let entered_dirty = Arc::new(tokio::sync::Notify::new());
    let release_dirty = TestGate::new();
    let _dirty_guard = release_dirty.auto_open();

    let release_discover_ref = release_discover.clone();
    let entered_dirty_ref = Arc::clone(&entered_dirty);
    let release_dirty_ref = release_dirty.clone();

    let cache = WorkspaceVcsCache::new(
        CacheConfig {
            wait_budget: Duration::from_millis(90),
            ..test_config()
        },
        Arc::new(real_head_probe),
        Arc::new(move |path, on_discovered| {
            release_discover_ref.wait_blocking();
            let repo = Repository::discover(path).unwrap();
            let fingerprint = VcsFingerprint::for_repo(path, &repo);
            let git_dir = match &fingerprint {
                VcsFingerprint::Repo { git_dir, .. } => Some(git_dir.clone()),
                _ => None,
            };
            let head = read_vcs_head(&repo);
            on_discovered(head.clone(), git_dir);
            entered_dirty_ref.notify_one();
            release_dirty_ref.wait_blocking();
            ProbeOutcome {
                value: Some(WorkspaceVcsMetadata {
                    git_branch: head.git_branch,
                    git_head: head.git_head,
                    dirty: repo_is_dirty(&repo),
                }),
                fingerprint,
            }
        }),
    );

    // First caller times out in Discovering and drops its watch::Receiver.
    assert_eq!(cache.get(scratch.0.clone()).await, None);
    let key = canonical_key(&scratch.0);
    wait_for_receiver_count(&cache, &key, |n| n == 0, "receiver_count drops to zero").await;

    // Now let discovery finish while there are zero active receivers.
    let dirty_notified = entered_dirty.notified();
    release_discover.open();
    tokio::time::timeout(Duration::from_secs(3), dirty_notified)
        .await
        .expect("timed out waiting for on_discovered");

    // Next poll must observe ScanningDirty(head) and return branch + HEAD.
    let meta = cache
        .get(scratch.0.clone())
        .await
        .expect("subsequent poll must receive branch/HEAD once discovery finished");
    assert_eq!(meta.git_branch.as_deref(), Some(expected_branch.as_str()));
    assert_eq!(meta.git_head.as_deref(), Some(expected_oid.as_str()));
    assert!(meta.dirty);

    release_dirty.open();
    wait_in_flight_empty(&cache).await;
}

/// Regression test for review item #4:
/// Cache a clean state (`dirty = false`), let TTL expire, start a refresh and
/// pause after `on_discovered`. Stage a new file (mutating `index` while
/// keeping `HEAD` unchanged), then let the caller time out into fallback.
/// The fallback MUST re-verify `index` and return `dirty = true`, not `false`.
#[tokio::test]
async fn staging_file_during_slow_refresh_never_falls_back_to_clean() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    commit_file(&repo, "tracked.txt", "clean\n");

    let entered_dirty = Arc::new(tokio::sync::Notify::new());
    let release_dirty = TestGate::new();
    let _release_guard = release_dirty.auto_open();
    let entered_ref = Arc::clone(&entered_dirty);
    let release_ref = release_dirty.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = Arc::clone(&calls);

    let cache = Arc::new(WorkspaceVcsCache::new(
        CacheConfig {
            base_ttl: Duration::from_millis(20),
            max_ttl: Duration::from_millis(20),
            wait_budget: Duration::from_millis(180),
            ..test_config()
        },
        Arc::new(real_head_probe),
        Arc::new(move |path, on_discovered| {
            let attempt = calls_ref.fetch_add(1, Ordering::SeqCst);
            let repo = Repository::discover(path).unwrap();
            let fingerprint = VcsFingerprint::for_repo(path, &repo);
            let git_dir = match &fingerprint {
                VcsFingerprint::Repo { git_dir, .. } => Some(git_dir.clone()),
                _ => None,
            };
            let head = read_vcs_head(&repo);
            on_discovered(head.clone(), git_dir);
            if attempt == 1 {
                entered_ref.notify_one();
                release_ref.wait_blocking();
            }
            ProbeOutcome {
                value: Some(WorkspaceVcsMetadata {
                    git_branch: head.git_branch,
                    git_head: head.git_head,
                    dirty: repo_is_dirty(&repo),
                }),
                fingerprint,
            }
        }),
    ));

    // Seed clean entry and wait for TTL to expire.
    let initial = cache.get(scratch.0.clone()).await.unwrap();
    assert!(!initial.dirty);
    tokio::time::sleep(Duration::from_millis(30)).await;

    let entered = entered_dirty.notified();
    let c1 = Arc::clone(&cache);
    let p1 = scratch.0.clone();
    let refresh_task = tokio::spawn(async move { c1.get(p1).await });
    tokio::time::timeout(Duration::from_secs(3), entered)
        .await
        .expect("timed out waiting for refresh on_discovered");

    // Stage a new file (writes `.git/index`, leaves `HEAD` unchanged).
    std::fs::write(scratch.0.join("staged.txt"), "new staged file\n").unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(Path::new("staged.txt")).unwrap();
    index.write().unwrap();

    // Caller times out into live-HEAD fallback: must NOT return dirty=false.
    let fallback = refresh_task
        .await
        .unwrap()
        .expect("fallback should return live metadata");
    assert!(
        fallback.dirty,
        "staging a file during slow refresh must invalidate clean SWR fallback"
    );

    release_dirty.open();
    wait_in_flight_empty(&cache).await;
}

#[tokio::test]
async fn branch_switch_within_wait_budget_returns_live_branch_on_initial_timeout() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    commit_file(&repo, "file.txt", "v1\n");
    let head_commit = repo.head().unwrap().peel_to_commit().unwrap();
    repo.branch("feat", &head_commit, false).unwrap();

    let entered_dirty = Arc::new(tokio::sync::Notify::new());
    let release_dirty = TestGate::new();
    let _release_guard = release_dirty.auto_open();
    let entered_ref = Arc::clone(&entered_dirty);
    let release_ref = release_dirty.clone();

    let cache = Arc::new(WorkspaceVcsCache::new(
        CacheConfig {
            base_ttl: Duration::from_secs(60),
            max_ttl: Duration::from_secs(60),
            wait_budget: Duration::from_millis(180),
            ..test_config()
        },
        Arc::new(real_head_probe),
        Arc::new(move |path, on_discovered| {
            let repo = Repository::discover(path).unwrap();
            let fingerprint = VcsFingerprint::for_repo(path, &repo);
            let git_dir = match &fingerprint {
                VcsFingerprint::Repo { git_dir, .. } => Some(git_dir.clone()),
                _ => None,
            };
            let head = read_vcs_head(&repo);
            on_discovered(head.clone(), git_dir);

            entered_ref.notify_one();
            release_ref.wait_blocking();

            let dirty = repo_is_dirty(&repo);
            ProbeOutcome {
                value: Some(WorkspaceVcsMetadata {
                    git_branch: head.git_branch,
                    git_head: head.git_head,
                    dirty,
                }),
                fingerprint,
            }
        }),
    ));

    let entered = entered_dirty.notified();
    let cache_bg = Arc::clone(&cache);
    let path_bg = scratch.0.clone();
    let get_task = tokio::spawn(async move { cache_bg.get(path_bg).await });
    tokio::time::timeout(Duration::from_secs(3), entered)
        .await
        .expect("timed out waiting for ScanningDirty");

    repo.set_head("refs/heads/feat").unwrap();
    commit_file(&repo, "feat.txt", "feat\n");
    let feat_oid = repo.head().unwrap().target().unwrap().to_string();

    let timed_out = get_task.await.unwrap().unwrap();
    assert_eq!(timed_out.git_branch.as_deref(), Some("feat"));
    assert_eq!(timed_out.git_head.as_deref(), Some(feat_oid.as_str()));
    assert!(timed_out.dirty);

    release_dirty.open();
    wait_in_flight_empty(&cache).await;
}

#[tokio::test]
async fn branch_switch_during_slow_in_flight_scan_returns_live_branch_immediately() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    commit_file(&repo, "file.txt", "v1\n");
    let head_commit = repo.head().unwrap().peel_to_commit().unwrap();
    repo.branch("feat", &head_commit, false).unwrap();

    let entered_dirty = Arc::new(tokio::sync::Notify::new());
    let release_dirty = TestGate::new();
    let _release_guard = release_dirty.auto_open();
    let entered_ref = Arc::clone(&entered_dirty);
    let release_ref = release_dirty.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = Arc::clone(&calls);

    let cache = WorkspaceVcsCache::new(
        CacheConfig {
            base_ttl: Duration::from_secs(60),
            max_ttl: Duration::from_secs(60),
            wait_budget: Duration::from_millis(90),
            ..test_config()
        },
        Arc::new(real_head_probe),
        Arc::new(move |path, on_discovered| {
            let attempt = calls_ref.fetch_add(1, Ordering::SeqCst);
            let repo = Repository::discover(path).unwrap();
            let fingerprint = VcsFingerprint::for_repo(path, &repo);
            let git_dir = match &fingerprint {
                VcsFingerprint::Repo { git_dir, .. } => Some(git_dir.clone()),
                _ => None,
            };
            let head = read_vcs_head(&repo);
            on_discovered(head.clone(), git_dir);

            if attempt == 0 {
                entered_ref.notify_one();
                release_ref.wait_blocking();
            }

            let dirty = repo_is_dirty(&repo);
            ProbeOutcome {
                value: Some(WorkspaceVcsMetadata {
                    git_branch: head.git_branch,
                    git_head: head.git_head,
                    dirty,
                }),
                fingerprint,
            }
        }),
    );

    let initial = cache.get(scratch.0.clone()).await.unwrap();
    assert_ne!(initial.git_branch.as_deref(), Some("feat"));

    repo.set_head("refs/heads/feat").unwrap();
    commit_file(&repo, "feat.txt", "feat\n");
    let feat_oid = repo.head().unwrap().target().unwrap().to_string();

    let during_scan = cache.get(scratch.0.clone()).await.unwrap();
    assert_eq!(during_scan.git_branch.as_deref(), Some("feat"));
    assert_eq!(during_scan.git_head.as_deref(), Some(feat_oid.as_str()));
    assert!(during_scan.dirty);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    release_dirty.open();
    wait_in_flight_empty(&cache).await;

    let after_scan = cache.get(scratch.0.clone()).await.unwrap();
    assert_eq!(after_scan.git_branch.as_deref(), Some("feat"));
    assert_eq!(after_scan.git_head.as_deref(), Some(feat_oid.as_str()));
    assert!(!after_scan.dirty);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn invalidate_during_in_flight_scan_prevents_stale_dirty_writeback() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    commit_file(&repo, "a.txt", "clean\n");
    let subdir = scratch.0.join("sub");
    std::fs::create_dir_all(&subdir).unwrap();
    std::fs::write(scratch.0.join("a.txt"), "dirty\n").unwrap();

    let entered_dirty = TestGate::new();
    let release_dirty = TestGate::new();
    let _release_guard = release_dirty.auto_open();
    let entered_ref = entered_dirty.clone();
    let release_ref = release_dirty.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = Arc::clone(&calls);

    let cache = WorkspaceVcsCache::new(
        CacheConfig {
            base_ttl: Duration::from_secs(60),
            max_ttl: Duration::from_secs(60),
            wait_budget: Duration::from_millis(90),
            ..test_config()
        },
        Arc::new(real_head_probe),
        Arc::new(move |path, on_discovered| {
            let attempt = calls_ref.fetch_add(1, Ordering::SeqCst);
            let repo = Repository::discover(path).unwrap();
            let fingerprint = VcsFingerprint::for_repo(path, &repo);
            let git_dir = match &fingerprint {
                VcsFingerprint::Repo { git_dir, .. } => Some(git_dir.clone()),
                _ => None,
            };
            let head = read_vcs_head(&repo);
            on_discovered(head.clone(), git_dir);

            let dirty = if attempt == 0 {
                let dirty_before = repo_is_dirty(&repo);
                entered_ref.open();
                release_ref.wait_blocking();
                dirty_before
            } else {
                repo_is_dirty(&repo)
            };

            ProbeOutcome {
                value: Some(WorkspaceVcsMetadata {
                    git_branch: head.git_branch,
                    git_head: head.git_head,
                    dirty,
                }),
                fingerprint,
            }
        }),
    );

    assert!(cache.get(subdir.clone()).await.unwrap().dirty);
    entered_dirty.wait_blocking();

    std::fs::write(scratch.0.join("a.txt"), "clean\n").unwrap();
    cache.invalidate(&scratch.0);

    release_dirty.open();
    wait_in_flight_empty(&cache).await;

    let refreshed = cache.get(subdir).await.unwrap();
    assert!(
        !refreshed.dirty,
        "an in-flight scan tainted by invalidate must not pin stale dirty=true into cache"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn discovering_timeout_subsequent_polls_do_not_bypass_singleflight_with_head_probe() {
    let scratch = Scratch::new();
    let release = TestGate::new();
    let _release_guard = release.auto_open();
    let release_ref = release.clone();
    let head_calls = Arc::new(AtomicUsize::new(0));
    let head_calls_ref = Arc::clone(&head_calls);
    let full_calls = Arc::new(AtomicUsize::new(0));
    let full_calls_ref = Arc::clone(&full_calls);

    let cache = WorkspaceVcsCache::new(
        CacheConfig {
            wait_budget: Duration::from_millis(60),
            ..test_config()
        },
        Arc::new(move |path| {
            head_calls_ref.fetch_add(1, Ordering::SeqCst);
            real_head_probe(path)
        }),
        Arc::new(move |path, on_discovered| {
            full_calls_ref.fetch_add(1, Ordering::SeqCst);
            release_ref.wait_blocking();
            real_full_probe(path, on_discovered)
        }),
    );

    assert_eq!(cache.get(scratch.0.clone()).await, None);
    assert_eq!(cache.get(scratch.0.clone()).await, None);
    assert_eq!(cache.get(scratch.0.clone()).await, None);
    assert_eq!(
        head_calls.load(Ordering::SeqCst),
        0,
        "Discovering phase must not trigger extra head_probe/discover calls"
    );
    assert_eq!(full_calls.load(Ordering::SeqCst), 1);

    release.open();
    wait_in_flight_empty(&cache).await;
}

#[tokio::test]
async fn discovering_timeout_and_abort_never_leak_stale_branch_after_ref_change() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    commit_file(&repo, "file.txt", "v1\n");
    let head_commit = repo.head().unwrap().peel_to_commit().unwrap();
    repo.branch("feat", &head_commit, false).unwrap();

    let mode = Arc::new(AtomicUsize::new(0));
    let release = TestGate::new();
    let _release_guard = release.auto_open();
    let mode_ref = Arc::clone(&mode);
    let release_ref = release.clone();

    let cache = WorkspaceVcsCache::new(
        CacheConfig {
            base_ttl: Duration::from_secs(60),
            max_ttl: Duration::from_secs(60),
            wait_budget: Duration::from_millis(60),
            ..test_config()
        },
        Arc::new(real_head_probe),
        Arc::new(move |path, on_discovered| match mode_ref.load(Ordering::SeqCst) {
            0 => real_full_probe(path, on_discovered),
            1 => {
                release_ref.wait_blocking();
                real_full_probe(path, on_discovered)
            }
            _ => panic!("simulated panic after branch switch"),
        }),
    );

    let initial = cache.get(scratch.0.clone()).await.unwrap();
    assert_ne!(initial.git_branch.as_deref(), Some("feat"));

    repo.set_head("refs/heads/feat").unwrap();

    mode.store(1, Ordering::SeqCst);
    assert_eq!(
        cache.get(scratch.0.clone()).await,
        None,
        "Discovering timeout with changed fingerprint must not return stale branch"
    );

    release.open();
    wait_in_flight_empty(&cache).await;

    let on_feat = cache.get(scratch.0.clone()).await.unwrap();
    assert_eq!(on_feat.git_branch.as_deref(), Some("feat"));
    commit_file(&repo, "file.txt", "v2\n");

    mode.store(2, Ordering::SeqCst);
    assert_eq!(
        cache.get(scratch.0.clone()).await,
        None,
        "Aborted probe with changed fingerprint must not return stale commit"
    );
}

#[tokio::test]
async fn mid_scan_mutation_does_not_evict_healthy_entries_when_cache_is_full() {
    let scratch = Scratch::new();
    let p1 = scratch.0.join("r1");
    let p2 = scratch.0.join("r2");
    let p3 = scratch.0.join("r3");
    let r1 = Repository::init(&p1).unwrap();
    let r2 = Repository::init(&p2).unwrap();
    let r3 = Repository::init(&p3).unwrap();
    commit_file(&r1, "a.txt", "1\n");
    commit_file(&r2, "a.txt", "2\n");
    commit_file(&r3, "a.txt", "3\n");

    let p3_canon = canonical_key(&p3);
    let p3_match = p3_canon.clone();
    let mutation_seq = Arc::new(AtomicUsize::new(0));
    let mutation_seq_ref = Arc::clone(&mutation_seq);

    let cache = WorkspaceVcsCache::new(
        CacheConfig {
            base_ttl: Duration::from_secs(60),
            max_ttl: Duration::from_secs(60),
            wait_budget: Duration::from_secs(2),
            max_entries: 2,
            ..test_config()
        },
        Arc::new(real_head_probe),
        Arc::new(move |path, on_discovered| {
            let outcome = real_full_probe(path, on_discovered);
            if path == p3_match {
                let n = mutation_seq_ref.fetch_add(1, Ordering::SeqCst);
                let repo = Repository::discover(path).unwrap();
                commit_file(&repo, "a.txt", &format!("3-mutated-{n}\n"));
            }
            outcome
        }),
    );

    cache.get(p1.clone()).await;
    cache.get(p2.clone()).await;
    assert_eq!(cache.inner.lock().entries.len(), 2);

    // Every scan of r3 mutates mid-scan and invalidates: it must never insert
    // a stale row or evict healthy r1/r2 entries.
    assert_eq!(cache.get(p3).await, None);
    let state = cache.inner.lock();
    assert!(state.entries.contains_key(&canonical_key(&p1)));
    assert!(state.entries.contains_key(&canonical_key(&p2)));
    assert!(!state.entries.contains_key(&p3_canon));
}

#[tokio::test]
async fn capacity_never_exceeds_max_entries_when_all_existing_entries_are_refreshing() {
    let scratch = Scratch::new();
    let p1 = scratch.0.join("w1");
    let p2 = scratch.0.join("w2");
    let p3 = scratch.0.join("w3");
    std::fs::create_dir_all(&p1).unwrap();
    std::fs::create_dir_all(&p2).unwrap();
    std::fs::create_dir_all(&p3).unwrap();

    let p1_canon = canonical_key(&p1);
    let p2_canon = canonical_key(&p2);
    let p1_match = p1_canon.clone();
    let p2_match = p2_canon.clone();

    let pause_refresh = Arc::new(AtomicBool::new(false));
    let pause_refresh_ref = Arc::clone(&pause_refresh);
    let release_refresh = TestGate::new();
    let _release_guard = release_refresh.auto_open();
    let release_refresh_ref = release_refresh.clone();
    let paused_count = Arc::new(AtomicUsize::new(0));
    let paused_count_ref = Arc::clone(&paused_count);

    let cache = Arc::new(WorkspaceVcsCache::new(
        CacheConfig {
            base_ttl: Duration::from_millis(20),
            max_ttl: Duration::from_millis(20),
            non_repo_ttl: Duration::from_millis(20),
            wait_budget: Duration::from_millis(80),
            max_entries: 2,
        },
        fixed_head_probe("main", "abc"),
        Arc::new(move |path, on_discovered| {
            let head = WorkspaceVcsHead {
                git_branch: Some("main".into()),
                git_head: Some("abc".into()),
            };
            on_discovered(head.clone(), None);
            if pause_refresh_ref.load(Ordering::SeqCst)
                && (path == p1_match || path == p2_match)
            {
                paused_count_ref.fetch_add(1, Ordering::SeqCst);
                release_refresh_ref.wait_blocking();
            }
            ProbeOutcome {
                value: Some(WorkspaceVcsMetadata {
                    git_branch: head.git_branch,
                    git_head: head.git_head,
                    dirty: false,
                }),
                fingerprint: VcsFingerprint::for_non_repo_path(path),
            }
        }),
    ));

    // Seed 2 entries (at capacity), let TTL expire.
    assert!(cache.get(p1.clone()).await.is_some());
    assert!(cache.get(p2.clone()).await.is_some());
    assert_eq!(cache.inner.lock().entries.len(), 2);
    tokio::time::sleep(Duration::from_millis(30)).await;

    // Put both existing entries into concurrent in-flight refresh.
    pause_refresh.store(true, Ordering::SeqCst);
    let c1 = Arc::clone(&cache);
    let c2 = Arc::clone(&cache);
    let p1_bg = p1.clone();
    let p2_bg = p2.clone();
    let t1 = tokio::spawn(async move { c1.get(p1_bg).await });
    let t2 = tokio::spawn(async move { c2.get(p2_bg).await });

    let deadline = Instant::now() + Duration::from_secs(2);
    while paused_count.load(Ordering::SeqCst) < 2 {
        assert!(Instant::now() < deadline, "existing entries did not enter refresh");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // Now let the 3rd path complete while all 2 slots are refreshing.
    assert!(cache.get(p3).await.is_some());
    assert!(
        cache.inner.lock().entries.len() <= 2,
        "cache must not exceed max_entries=2 when all existing entries are in-flight"
    );

    release_refresh.open();
    let _ = t1.await;
    let _ = t2.await;
    wait_in_flight_empty(&cache).await;

    let final_len = cache.inner.lock().entries.len();
    assert!(
        final_len <= 2,
        "final cache size must stay <= max_entries=2 after all refreshes finish, got {final_len}"
    );
}

#[tokio::test]
async fn stale_while_revalidate_keeps_clean_state_without_flapping() {
    let scratch = Scratch::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let slow_second = Arc::new(AtomicBool::new(false));
    let calls_ref = Arc::clone(&calls);
    let slow_ref = Arc::clone(&slow_second);

    let cache = WorkspaceVcsCache::new(
        CacheConfig {
            base_ttl: Duration::from_millis(20),
            max_ttl: Duration::from_millis(20),
            wait_budget: Duration::from_millis(90),
            ..test_config()
        },
        fixed_head_probe("main", "222222"),
        Arc::new(move |path, on_discovered| {
            let n = calls_ref.fetch_add(1, Ordering::SeqCst);
            let head = WorkspaceVcsHead {
                git_branch: Some("main".into()),
                git_head: Some("222222".into()),
            };
            on_discovered(head.clone(), None);
            if n > 0 && slow_ref.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(160));
            }
            ProbeOutcome {
                value: Some(WorkspaceVcsMetadata {
                    git_branch: head.git_branch,
                    git_head: head.git_head,
                    dirty: false,
                }),
                fingerprint: VcsFingerprint::for_non_repo_path(path),
            }
        }),
    );

    let initial = cache.get(scratch.0.clone()).await.unwrap();
    assert!(!initial.dirty);

    tokio::time::sleep(Duration::from_millis(30)).await;
    slow_second.store(true, Ordering::SeqCst);

    let swr = cache.get(scratch.0.clone()).await.unwrap();
    assert!(
        !swr.dirty,
        "SWR on unchanged HEAD/index must keep the last clean value instead of flapping"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    wait_in_flight_empty(&cache).await;
}

#[tokio::test]
async fn fingerprint_invalidates_immediately_on_commit_branch_switch_stage_and_linked_worktree() {
    let scratch = Scratch::new();
    let main_dir = scratch.0.join("main");
    let repo = Repository::init(&main_dir).unwrap();
    commit_file(&repo, "tracked.txt", "v1\n");
    let first_oid = repo.head().unwrap().target().unwrap().to_string();

    let cache = WorkspaceVcsCache::new(
        CacheConfig {
            base_ttl: Duration::from_secs(60),
            max_ttl: Duration::from_secs(60),
            wait_budget: Duration::from_secs(2),
            ..test_config()
        },
        Arc::new(real_head_probe),
        Arc::new(real_full_probe),
    );

    let v1 = cache.get(main_dir.clone()).await.unwrap();
    assert_eq!(v1.git_head.as_deref(), Some(first_oid.as_str()));
    assert!(!v1.dirty);

    commit_file(&repo, "tracked.txt", "v2\n");
    let second_oid = repo.head().unwrap().target().unwrap().to_string();
    assert_ne!(first_oid, second_oid);

    let v2 = cache.get(main_dir.clone()).await.unwrap();
    assert_eq!(v2.git_head.as_deref(), Some(second_oid.as_str()));
    assert!(!v2.dirty);

    std::fs::write(main_dir.join("staged.txt"), "staged\n").unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(Path::new("staged.txt")).unwrap();
    index.write().unwrap();

    let staged = cache.get(main_dir.clone()).await.unwrap();
    assert!(staged.dirty);

    let head_commit = repo.head().unwrap().peel_to_commit().unwrap();
    let branch_name = "topic-x";
    repo.branch(branch_name, &head_commit, false).unwrap();
    repo.set_head(&format!("refs/heads/{branch_name}")).unwrap();

    let switched = cache.get(main_dir.clone()).await.unwrap();
    assert_eq!(switched.git_branch.as_deref(), Some(branch_name));

    let wt_dir = scratch.0.join("wt-linked");
    repo.worktree("wt-branch", &wt_dir, None).unwrap();
    let wt_repo = Repository::open(&wt_dir).unwrap();
    let wt_before = cache.get(wt_dir.clone()).await.unwrap();
    assert_eq!(wt_before.git_branch.as_deref(), Some("wt-branch"));
    assert!(!wt_before.dirty);

    commit_file(&wt_repo, "wt.txt", "worktree commit\n");
    let wt_new_oid = wt_repo.head().unwrap().target().unwrap().to_string();
    let wt_after = cache.get(wt_dir.clone()).await.unwrap();
    assert_eq!(wt_after.git_head.as_deref(), Some(wt_new_oid.as_str()));
    assert_ne!(wt_before.git_head, wt_after.git_head);
    assert!(!wt_after.dirty);
}

#[tokio::test]
async fn repo_boundary_changes_and_temporary_missing_head_do_not_serve_stale_cache() {
    let cache = WorkspaceVcsCache::new(
        CacheConfig {
            base_ttl: Duration::from_secs(60),
            max_ttl: Duration::from_secs(60),
            non_repo_ttl: Duration::from_secs(60),
            wait_budget: Duration::from_secs(2),
            ..test_config()
        },
        Arc::new(real_head_probe),
        Arc::new(real_full_probe),
    );

    // Case 1: Subdirectory originally belonged to parent repo, then initializes
    // its own nested repository. Cache must not keep returning parent repo.
    {
        let scratch = Scratch::new();
        let parent_repo = Repository::init(&scratch.0).unwrap();
        commit_file(&parent_repo, "parent.txt", "p1\n");
        let parent_oid = parent_repo.head().unwrap().target().unwrap().to_string();

        let child_dir = scratch.0.join("nested-child");
        std::fs::create_dir_all(&child_dir).unwrap();

        let from_parent = cache.get(child_dir.clone()).await.unwrap();
        assert_eq!(from_parent.git_head.as_deref(), Some(parent_oid.as_str()));

        let child_repo = Repository::init(&child_dir).unwrap();
        commit_file(&child_repo, "child.txt", "c1\n");
        let child_oid = child_repo.head().unwrap().target().unwrap().to_string();
        assert_ne!(child_oid, parent_oid);

        let from_child = cache.get(child_dir).await.unwrap();
        assert_eq!(
            from_child.git_head.as_deref(),
            Some(child_oid.as_str()),
            "nested git init in cached subdirectory must invalidate parent repo entry"
        );
    }

    // Case 2: Plain subdirectory queried first (cached as NotRepo), then parent
    // directory initializes a git repository. Cache must detect parent `.git`.
    {
        let scratch = Scratch::new();
        let parent_dir = scratch.0.join("plain-parent");
        let child_dir = parent_dir.join("sub/deep");
        std::fs::create_dir_all(&child_dir).unwrap();

        assert_eq!(cache.get(child_dir.clone()).await, None);

        let parent_repo = Repository::init(&parent_dir).unwrap();
        commit_file(&parent_repo, "root.txt", "r1\n");
        let root_oid = parent_repo.head().unwrap().target().unwrap().to_string();

        let discovered = cache
            .get(child_dir)
            .await
            .expect("git init in ancestor directory must invalidate NotRepo cache");
        assert_eq!(discovered.git_head.as_deref(), Some(root_oid.as_str()));
    }

    // Case 3: Existing `.git` directory whose `HEAD` is temporarily missing
    // must NOT be cached as NotRepo; restoring `HEAD` must recover immediately.
    {
        let scratch = Scratch::new();
        let repo = Repository::init(&scratch.0).unwrap();
        commit_file(&repo, "file.txt", "v1\n");
        let expected_oid = repo.head().unwrap().target().unwrap().to_string();

        let head_path = repo.path().join("HEAD");
        let saved_head = std::fs::read(&head_path).unwrap();
        std::fs::remove_file(&head_path).unwrap();

        assert_eq!(cache.get(scratch.0.clone()).await, None);

        std::fs::write(&head_path, saved_head).unwrap();
        let recovered = cache
            .get(scratch.0.clone())
            .await
            .expect("restoring temporarily missing HEAD must not be stuck in NotRepo cache");
        assert_eq!(recovered.git_head.as_deref(), Some(expected_oid.as_str()));
    }
}

#[tokio::test]
async fn nested_symref_chain_and_long_or_oversized_refs_are_handled_safely() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    commit_file(&repo, "base.txt", "v1\n");
    let v1_commit = repo.head().unwrap().peel_to_commit().unwrap();
    repo.branch("trunk", &v1_commit, false).unwrap();

    // Build a 2-hop symbolic ref chain: HEAD -> refs/heads/alias -> refs/heads/trunk.
    repo.reference_symbolic("refs/heads/alias", "refs/heads/trunk", true, "alias")
        .unwrap();
    repo.set_head("refs/heads/alias").unwrap();

    let cache = WorkspaceVcsCache::new(
        CacheConfig {
            base_ttl: Duration::from_secs(60),
            max_ttl: Duration::from_secs(60),
            wait_budget: Duration::from_secs(2),
            ..test_config()
        },
        Arc::new(real_head_probe),
        Arc::new(real_full_probe),
    );

    let before = cache.get(scratch.0.clone()).await.unwrap();
    assert_eq!(before.git_head.as_deref(), Some(v1_commit.id().to_string().as_str()));

    // Commit directly to `trunk` (HEAD and `alias` files do not change).
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    std::fs::write(scratch.0.join("base.txt"), "v2\n").unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(Path::new("base.txt")).unwrap();
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    let v2_oid = repo
        .commit(
            Some("refs/heads/trunk"),
            &sig,
            &sig,
            "commit on trunk",
            &tree,
            &[&v1_commit],
        )
        .unwrap();

    let after = cache.get(scratch.0.clone()).await.unwrap();
    assert_eq!(
        after.git_head.as_deref(),
        Some(v2_oid.to_string().as_str()),
        "multi-hop symbolic ref HEAD -> alias -> trunk must invalidate on trunk commit"
    );

    // Two valid long branch names exceeding 256 bytes must not collide or
    // falsely hit cache on switch.
    let seg_a = "a".repeat(130);
    let seg_b = "b".repeat(130);
    let long_branch_1 = format!("{seg_a}/{seg_b}/one");
    let long_branch_2 = format!("{seg_a}/{seg_b}/two");
    assert!(long_branch_1.len() > 256);
    assert!(long_branch_2.len() > 256);
    let tip = repo.find_commit(v2_oid).unwrap();
    repo.branch(&long_branch_1, &tip, false).unwrap();
    repo.branch(&long_branch_2, &tip, false).unwrap();

    repo.set_head(&format!("refs/heads/{long_branch_1}")).unwrap();
    let long_1 = cache.get(scratch.0.clone()).await.unwrap();
    assert_eq!(long_1.git_branch.as_deref(), Some(long_branch_1.as_str()));

    repo.set_head(&format!("refs/heads/{long_branch_2}")).unwrap();
    let long_2 = cache.get(scratch.0.clone()).await.unwrap();
    assert_eq!(
        long_2.git_branch.as_deref(),
        Some(long_branch_2.as_str()),
        "switching between >256-byte branch names must not falsely hit cache"
    );

    // An oversized ref file (> MAX_SMALL_REF_BYTES) must produce `Unreadable`
    // and never compare equal to another oversized read.
    let huge_ref_path = scratch.0.join("oversized-ref");
    std::fs::write(&huge_ref_path, vec![b'x'; (MAX_SMALL_REF_BYTES as usize) + 64]).unwrap();
    let oversized_state = read_small_file(&huge_ref_path);
    assert_eq!(oversized_state, SmallFileState::Unreadable);
    assert!(
        !small_file_matches(&huge_ref_path, &oversized_state),
        "Unreadable ref files must never falsely match each other"
    );
}

#[tokio::test]
async fn panic_in_probe_cleans_in_flight_slot_and_allows_recovery() {
    let scratch = Scratch::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = Arc::clone(&calls);

    let cache = WorkspaceVcsCache::new(
        CacheConfig {
            wait_budget: Duration::from_millis(500),
            ..test_config()
        },
        fixed_head_probe("recovered", "999999"),
        Arc::new(move |path, on_discovered| {
            let attempt = calls_ref.fetch_add(1, Ordering::SeqCst);
            if attempt == 0 {
                panic!("simulated probe panic");
            }
            let head = WorkspaceVcsHead {
                git_branch: Some("recovered".into()),
                git_head: Some("999999".into()),
            };
            on_discovered(head.clone(), None);
            ProbeOutcome {
                value: Some(WorkspaceVcsMetadata {
                    git_branch: head.git_branch,
                    git_head: head.git_head,
                    dirty: false,
                }),
                fingerprint: VcsFingerprint::for_non_repo_path(path),
            }
        }),
    );

    assert_eq!(cache.get(scratch.0.clone()).await, None);
    let recovered = cache.get(scratch.0.clone()).await.unwrap();
    assert_eq!(recovered.git_branch.as_deref(), Some("recovered"));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn evicts_when_cache_exceeds_capacity() {
    let scratch = Scratch::new();
    let cache = WorkspaceVcsCache::new(
        CacheConfig {
            max_entries: 2,
            wait_budget: Duration::from_millis(500),
            ..test_config()
        },
        Arc::new(real_head_probe),
        Arc::new(real_full_probe),
    );

    let p1 = scratch.0.join("w1");
    let p2 = scratch.0.join("w2");
    let p3 = scratch.0.join("w3");
    std::fs::create_dir_all(&p1).unwrap();
    std::fs::create_dir_all(&p2).unwrap();
    std::fs::create_dir_all(&p3).unwrap();

    cache.get(p1).await;
    cache.get(p2).await;
    cache.get(p3).await;

    let count = cache.inner.lock().entries.len();
    assert!(
        count <= 2,
        "cache size must stay bounded at max_entries=2, got {count}"
    );
}

#[tokio::test]
async fn invalidate_evicts_matching_repository_and_subdirectory_entries() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    commit_file(&repo, "a.txt", "v1\n");
    let subdir = scratch.0.join("nested");
    std::fs::create_dir_all(&subdir).unwrap();

    let cache = WorkspaceVcsCache::new(
        CacheConfig {
            base_ttl: Duration::from_secs(60),
            max_ttl: Duration::from_secs(60),
            wait_budget: Duration::from_secs(2),
            ..test_config()
        },
        Arc::new(real_head_probe),
        Arc::new(real_full_probe),
    );

    std::fs::write(scratch.0.join("a.txt"), "v2\n").unwrap();
    assert!(cache.get(subdir.clone()).await.unwrap().dirty);

    std::fs::write(scratch.0.join("a.txt"), "v1\n").unwrap();
    cache.invalidate(&subdir.join(".."));

    assert!(
        !cache.get(subdir).await.unwrap().dirty,
        "invalidating via an aliased repo root must clear cached subdirectory entries"
    );
}

#[tokio::test]
async fn concurrent_callers_after_branch_switch_coalesce_without_returning_none() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    commit_file(&repo, "file.txt", "v1\n");
    let head_commit = repo.head().unwrap().peel_to_commit().unwrap();
    repo.branch("feat", &head_commit, false).unwrap();

    let entered_discover = Arc::new(tokio::sync::Notify::new());
    let release_discover = TestGate::new();
    let _release_guard = release_discover.auto_open();
    let entered_ref = Arc::clone(&entered_discover);
    let release_ref = release_discover.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = Arc::clone(&calls);

    let cache = Arc::new(WorkspaceVcsCache::new(
        CacheConfig {
            base_ttl: Duration::from_secs(60),
            max_ttl: Duration::from_secs(60),
            wait_budget: Duration::from_millis(500),
            ..test_config()
        },
        Arc::new(real_head_probe),
        Arc::new(move |path, on_discovered| {
            let attempt = calls_ref.fetch_add(1, Ordering::SeqCst);
            if attempt == 1 {
                entered_ref.notify_one();
                release_ref.wait_blocking();
            }
            real_full_probe(path, on_discovered)
        }),
    ));

    let initial = cache.get(scratch.0.clone()).await.unwrap();
    assert_ne!(initial.git_branch.as_deref(), Some("feat"));

    repo.set_head("refs/heads/feat").unwrap();
    commit_file(&repo, "feat.txt", "feat\n");
    let feat_oid = repo.head().unwrap().target().unwrap().to_string();

    let entered = entered_discover.notified();
    let c1 = Arc::clone(&cache);
    let p1 = scratch.0.clone();
    let caller_a = tokio::spawn(async move { c1.get(p1).await });
    tokio::time::timeout(Duration::from_secs(3), entered)
        .await
        .expect("timed out waiting for post-switch probe");

    let c2 = Arc::clone(&cache);
    let p2 = scratch.0.clone();
    let caller_b = tokio::spawn(async move { c2.get(p2).await });

    let key = canonical_key(&scratch.0);
    wait_for_receiver_count(&cache, &key, |n| n >= 2, "caller B coalesced").await;
    release_discover.open();

    let meta_a = caller_a.await.unwrap().expect("caller A must get repo metadata");
    let meta_b = caller_b.await.unwrap().expect("caller B must not get None");
    assert_eq!(meta_a.git_branch.as_deref(), Some("feat"));
    assert_eq!(meta_a.git_head.as_deref(), Some(feat_oid.as_str()));
    assert!(!meta_a.dirty);
    assert_eq!(meta_b, meta_a);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn discard_invalidates_global_workspace_vcs_cache_end_to_end() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    commit_file(&repo, "a.txt", "clean\n");
    std::fs::write(scratch.0.join("a.txt"), "dirty\n").unwrap();

    let before = workspace_vcs_metadata_cached(scratch.0.clone())
        .await
        .unwrap();
    assert!(before.dirty);

    git_discard_blocking(scratch.0.to_str().unwrap(), &["a.txt".to_string()]).unwrap();

    let after = workspace_vcs_metadata_cached(scratch.0.clone())
        .await
        .unwrap();
    assert!(!after.dirty);
}

#[tokio::test]
async fn partial_discard_failure_still_invalidates_global_workspace_vcs_cache() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    commit_file(&repo, "a.txt", "clean-a\n");
    commit_file(&repo, "b.txt", "clean-b\n");
    std::fs::write(scratch.0.join("a.txt"), "dirty-a\n").unwrap();
    // Modify `b.txt` too so libgit2's `checkout_index` must actually read its
    // blob object (instead of skipping an already-matching worktree file).
    std::fs::write(scratch.0.join("b.txt"), "dirty-b\n").unwrap();

    // Populate global cache with dirty=true (15s TTL).
    assert!(workspace_vcs_metadata_cached(scratch.0.clone())
        .await
        .unwrap()
        .dirty);

    // Temporarily remove the loose blob object for `b.txt` so checking out
    // `b.txt` fails deterministically on every OS AFTER `a.txt` has already
    // been restored to clean.
    let b_oid = repo
        .index()
        .unwrap()
        .get_path(Path::new("b.txt"), 0)
        .unwrap()
        .id
        .to_string();
    let b_obj_path = repo
        .path()
        .join("objects")
        .join(&b_oid[..2])
        .join(&b_oid[2..]);
    let saved_obj = std::fs::read(&b_obj_path).unwrap();
    std::fs::remove_file(&b_obj_path).unwrap();

    let err = git_discard_blocking(
        scratch.0.to_str().unwrap(),
        &["a.txt".to_string(), "b.txt".to_string()],
    );
    // Restore the loose object and `b.txt` right away so the worktree is clean;
    // only an invalidated cache will re-scan and observe `dirty = false`.
    std::fs::write(&b_obj_path, saved_obj).unwrap();
    std::fs::write(scratch.0.join("b.txt"), "clean-b\n").unwrap();

    assert!(
        err.is_err(),
        "second file checkout should fail when its blob object is missing"
    );
    assert_eq!(
        std::fs::read_to_string(scratch.0.join("a.txt")).unwrap(),
        "clean-a\n",
        "first file should have been restored before the second failed"
    );

    // Because partial discard still invalidated the cache, the immediate next
    // lookup must re-scan and observe `dirty = false` instead of stale `true`.
    let after = workspace_vcs_metadata_cached(scratch.0.clone())
        .await
        .unwrap();
    assert!(
        !after.dirty,
        "partial discard failure must still invalidate cached dirty state"
    );
}

#[tokio::test]
async fn invalidate_within_wait_budget_retries_for_fresh_state_instead_of_short_circuiting() {
    // Part A: Invalidate while an in-flight probe is still in `Discovering`
    // within `wait_budget`. A second caller must wait for invalidation and
    // retry to get fresh metadata rather than returning `None`.
    {
        let scratch = Scratch::new();
        let repo = Repository::init(&scratch.0).unwrap();
        commit_file(&repo, "a.txt", "clean\n");
        let expected_oid = repo.head().unwrap().target().unwrap().to_string();

        let entered = Arc::new(tokio::sync::Notify::new());
        let release = TestGate::new();
        let _release_guard = release.auto_open();
        let entered_ref = Arc::clone(&entered);
        let release_ref = release.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = Arc::clone(&calls);

        let cache = Arc::new(WorkspaceVcsCache::new(
            CacheConfig {
                wait_budget: Duration::from_millis(500),
                ..test_config()
            },
            Arc::new(real_head_probe),
            Arc::new(move |path, on_discovered| {
                let attempt = calls_ref.fetch_add(1, Ordering::SeqCst);
                if attempt == 0 {
                    entered_ref.notify_one();
                    release_ref.wait_blocking();
                }
                real_full_probe(path, on_discovered)
            }),
        ));

        let c1 = Arc::clone(&cache);
        let p1 = scratch.0.clone();
        let caller_a = tokio::spawn(async move { c1.get(p1).await });
        wait_notified(&entered, "first probe in Discovering").await;

        // Simulate in-app file write invalidating while still in Discovering.
        std::fs::write(scratch.0.join("a.txt"), "edited\n").unwrap();
        cache.invalidate(&scratch.0);

        let c2 = Arc::clone(&cache);
        let p2 = scratch.0.clone();
        let caller_b = tokio::spawn(async move { c2.get(p2).await });

        let key = canonical_key(&scratch.0);
        wait_for_receiver_count(&cache, &key, |n| n >= 2, "caller B waits on Discovering").await;
        release.open();

        let meta_b = caller_b
            .await
            .unwrap()
            .expect("caller B must retry for fresh metadata instead of returning None");
        let meta_a = caller_a.await.unwrap().expect("caller A must also succeed");
        assert_eq!(meta_b.git_head.as_deref(), Some(expected_oid.as_str()));
        assert!(meta_b.dirty);
        assert_eq!(meta_a, meta_b);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    // Part B: Invalidate (e.g. `git_discard` making the worktree clean) while a
    // fast scan is in `ScanningDirty` within `wait_budget`. A second caller
    // must wait for `Invalidated` and retry to observe `dirty = false` instead
    // of short-circuiting to conservative `dirty = true`.
    {
        let scratch = Scratch::new();
        let repo = Repository::init(&scratch.0).unwrap();
        commit_file(&repo, "a.txt", "clean\n");
        std::fs::write(scratch.0.join("a.txt"), "dirty\n").unwrap();

        let entered_dirty = Arc::new(tokio::sync::Notify::new());
        let release_dirty = TestGate::new();
        let _release_guard = release_dirty.auto_open();
        let entered_ref = Arc::clone(&entered_dirty);
        let release_ref = release_dirty.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = Arc::clone(&calls);

        let cache = Arc::new(WorkspaceVcsCache::new(
            CacheConfig {
                wait_budget: Duration::from_millis(500),
                ..test_config()
            },
            Arc::new(real_head_probe),
            Arc::new(move |path, on_discovered| {
                let attempt = calls_ref.fetch_add(1, Ordering::SeqCst);
                let repo = Repository::discover(path).unwrap();
                let fingerprint = VcsFingerprint::for_repo(path, &repo);
                let git_dir = match &fingerprint {
                    VcsFingerprint::Repo { git_dir, .. } => Some(git_dir.clone()),
                    _ => None,
                };
                let head = read_vcs_head(&repo);
                on_discovered(head.clone(), git_dir);
                let dirty = if attempt == 0 {
                    let before = repo_is_dirty(&repo);
                    entered_ref.notify_one();
                    release_ref.wait_blocking();
                    before
                } else {
                    repo_is_dirty(&repo)
                };
                ProbeOutcome {
                    value: Some(WorkspaceVcsMetadata {
                        git_branch: head.git_branch,
                        git_head: head.git_head,
                        dirty,
                    }),
                    fingerprint,
                }
            }),
        ));

        let c1 = Arc::clone(&cache);
        let p1 = scratch.0.clone();
        let caller_a = tokio::spawn(async move { c1.get(p1).await });
        wait_notified(&entered_dirty, "first probe in ScanningDirty").await;

        // Clean worktree + invalidate (mirrors `git_discard`).
        std::fs::write(scratch.0.join("a.txt"), "clean\n").unwrap();
        cache.invalidate(&scratch.0);

        let c2 = Arc::clone(&cache);
        let p2 = scratch.0.clone();
        let caller_b = tokio::spawn(async move { c2.get(p2).await });

        let key = canonical_key(&scratch.0);
        wait_for_receiver_count(&cache, &key, |n| n >= 2, "caller B waits on ScanningDirty")
            .await;
        release_dirty.open();

        let meta_b = caller_b.await.unwrap().expect("caller B must get metadata");
        let _ = caller_a.await.unwrap();
        assert!(
            !meta_b.dirty,
            "caller arriving within budget after discard invalidation must retry and observe clean state"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}

#[tokio::test]
async fn invalidation_retry_late_in_budget_uses_remaining_deadline_instead_of_immediate_timeout() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    commit_file(&repo, "file.txt", "v1\n");
    let head_commit = repo.head().unwrap().peel_to_commit().unwrap();
    repo.branch("next", &head_commit, false).unwrap();

    let head_probe_started = Arc::new(tokio::sync::Notify::new());
    let release_first_scan = TestGate::new();
    let _first_guard = release_first_scan.auto_open();
    let release_head_probe = TestGate::new();
    let _head_guard = release_head_probe.auto_open();
    let head_started_ref = Arc::clone(&head_probe_started);
    let release_first_ref = release_first_scan.clone();
    let release_head_ref = release_head_probe.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = Arc::clone(&calls);

    // Budget = 300 ms -> phase_budget = 220 ms, reserve = 80 ms.
    let cache = Arc::new(WorkspaceVcsCache::new(
        CacheConfig {
            wait_budget: Duration::from_millis(300),
            ..test_config()
        },
        Arc::new(move |path| {
            head_started_ref.notify_one();
            release_head_ref.wait_blocking();
            real_head_probe(path)
        }),
        Arc::new(move |path, on_discovered| {
            let attempt = calls_ref.fetch_add(1, Ordering::SeqCst);
            let outcome = real_full_probe(path, on_discovered);
            if attempt == 0 {
                release_first_ref.wait_blocking();
            }
            outcome
        }),
    ));

    let c1 = Arc::clone(&cache);
    let p1 = scratch.0.clone();
    let get_task = tokio::spawn(async move { c1.get(p1).await });

    // Wait until phase_budget (220 ms) elapses and fallback starts, leaving
    // <= reserve (~80 ms) before `deadline`.
    wait_notified(&head_probe_started, "fallback head_probe started").await;

    // Switch branches and release the first scan so it publishes `Invalidated`
    // while remaining_total <= reserve. The retry must spend the remaining
    // deadline waiting for the quick second scan rather than timing out at 0ms.
    repo.set_head("refs/heads/next").unwrap();
    commit_file(&repo, "next.txt", "next\n");
    let next_oid = repo.head().unwrap().target().unwrap().to_string();
    release_first_scan.open();

    let meta = get_task
        .await
        .unwrap()
        .expect("late invalidation retry must use remaining deadline and succeed");
    assert_eq!(meta.git_branch.as_deref(), Some("next"));
    assert_eq!(meta.git_head.as_deref(), Some(next_oid.as_str()));
    assert!(!meta.dirty);
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    release_head_probe.open();
    wait_in_flight_empty(&cache).await;
}

#[tokio::test]
async fn invalidate_isolates_unrelated_discovering_repo_and_nested_subrepo() {
    // Part A: Invalidating `repo_b` must NOT taint an unrelated `repo_a` that
    // is currently in `Discovering` (`git_dir == None`).
    {
        let scratch = Scratch::new();
        let repo_a_dir = scratch.0.join("repo-a");
        let repo_b_dir = scratch.0.join("repo-b");
        let repo_a = Repository::init(&repo_a_dir).unwrap();
        let repo_b = Repository::init(&repo_b_dir).unwrap();
        commit_file(&repo_a, "a.txt", "a\n");
        commit_file(&repo_b, "b.txt", "b\n");

        let entered_a = Arc::new(tokio::sync::Notify::new());
        let release_a = TestGate::new();
        let _release_guard = release_a.auto_open();
        let entered_ref = Arc::clone(&entered_a);
        let release_ref = release_a.clone();
        let calls_a = Arc::new(AtomicUsize::new(0));
        let calls_a_ref = Arc::clone(&calls_a);
        let repo_a_canon = canonical_key(&repo_a_dir);
        let repo_a_match = repo_a_canon.clone();

        let cache = Arc::new(WorkspaceVcsCache::new(
            CacheConfig {
                wait_budget: Duration::from_millis(500),
                ..test_config()
            },
            Arc::new(real_head_probe),
            Arc::new(move |path, on_discovered| {
                if path == repo_a_match {
                    calls_a_ref.fetch_add(1, Ordering::SeqCst);
                    entered_ref.notify_one();
                    release_ref.wait_blocking();
                }
                real_full_probe(path, on_discovered)
            }),
        ));

        let c1 = Arc::clone(&cache);
        let p1 = repo_a_dir.clone();
        let task_a = tokio::spawn(async move { c1.get(p1).await });
        wait_notified(&entered_a, "repo_a in Discovering").await;

        // Invalidate completely unrelated repo_b.
        cache.invalidate(&repo_b_dir);

        let tainted = cache
            .inner
            .lock()
            .in_flight
            .get(&repo_a_canon)
            .map(|f| f.invalidated);
        assert_eq!(
            tainted,
            Some(false),
            "invalidating repo_b must not taint unrelated repo_a in Discovering"
        );

        release_a.open();
        let meta_a = task_a.await.unwrap().expect("repo_a should complete cleanly");
        assert!(!meta_a.dirty);
        assert_eq!(calls_a.load(Ordering::SeqCst), 1);
    }

    // Part B: Invalidating a parent directory must NOT evict or taint a nested
    // independent sub-repository with its own `.git`.
    {
        let scratch = Scratch::new();
        let parent_dir = scratch.0.join("projects");
        let child_dir = parent_dir.join("independent-subrepo");
        let parent_repo = Repository::init(&parent_dir).unwrap();
        let child_repo = Repository::init(&child_dir).unwrap();
        commit_file(&parent_repo, "parent.txt", "p\n");
        commit_file(&child_repo, "child.txt", "c\n");

        let entered_child = Arc::new(tokio::sync::Notify::new());
        let release_child = TestGate::new();
        let _release_guard = release_child.auto_open();
        let entered_ref = Arc::clone(&entered_child);
        let release_ref = release_child.clone();
        let child_canon = canonical_key(&child_dir);
        let child_match = child_canon.clone();
        let child_calls = Arc::new(AtomicUsize::new(0));
        let child_calls_ref = Arc::clone(&child_calls);

        let cache = Arc::new(WorkspaceVcsCache::new(
            CacheConfig {
                base_ttl: Duration::from_millis(20),
                max_ttl: Duration::from_millis(20),
                wait_budget: Duration::from_millis(500),
                ..test_config()
            },
            Arc::new(real_head_probe),
            Arc::new(move |path, on_discovered| {
                let repo = Repository::discover(path).unwrap();
                let fingerprint = VcsFingerprint::for_repo(path, &repo);
                let git_dir = match &fingerprint {
                    VcsFingerprint::Repo { git_dir, .. } => Some(git_dir.clone()),
                    _ => None,
                };
                let head = read_vcs_head(&repo);
                on_discovered(head.clone(), git_dir);
                if path == child_match {
                    let n = child_calls_ref.fetch_add(1, Ordering::SeqCst);
                    if n == 1 {
                        entered_ref.notify_one();
                        release_ref.wait_blocking();
                    }
                }
                ProbeOutcome {
                    value: Some(WorkspaceVcsMetadata {
                        git_branch: head.git_branch,
                        git_head: head.git_head,
                        dirty: repo_is_dirty(&repo),
                    }),
                    fingerprint,
                }
            }),
        ));

        // Cache both parent and child, verify parent invalidation keeps child cached.
        assert!(cache.get(parent_dir.clone()).await.is_some());
        assert!(cache.get(child_dir.clone()).await.is_some());
        cache.invalidate(&parent_dir);
        {
            let state = cache.inner.lock();
            assert!(!state.entries.contains_key(&canonical_key(&parent_dir)));
            assert!(
                state.entries.contains_key(&child_canon),
                "invalidating parent repo must not evict independent nested subrepo"
            );
        }

        // Now start a refresh on child_dir and pause in ScanningDirty; parent
        // invalidation must NOT taint child_dir's in-flight scan.
        tokio::time::sleep(Duration::from_millis(30)).await;
        let c1 = Arc::clone(&cache);
        let p1 = child_dir.clone();
        let child_refresh = tokio::spawn(async move { c1.get(p1).await });
        wait_notified(&entered_child, "child_dir refresh in ScanningDirty").await;

        cache.invalidate(&parent_dir);
        let child_tainted = cache
            .inner
            .lock()
            .in_flight
            .get(&child_canon)
            .map(|f| f.invalidated);
        assert_eq!(
            child_tainted,
            Some(false),
            "invalidating parent repo must not taint independent nested subrepo's in-flight scan"
        );

        release_child.open();
        let refreshed = child_refresh.await.unwrap().unwrap();
        assert!(!refreshed.dirty);
        assert_eq!(child_calls.load(Ordering::SeqCst), 2);
    }
}
