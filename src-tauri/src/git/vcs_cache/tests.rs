use super::*;
use crate::git::mutation::git_discard_blocking;
use crate::git::tests::{commit_file, Scratch};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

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
    let deadline = Instant::now() + Duration::from_secs(2);
    while !cache.inner.lock().in_flight.is_empty() {
        assert!(
            Instant::now() < deadline,
            "in-flight probe did not finish within 2s"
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
                fingerprint: VcsFingerprint::for_non_repo(path),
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
                fingerprint: VcsFingerprint::for_non_repo(path),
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
    let release = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let calls_ref = Arc::clone(&calls);
    let release_ref = Arc::clone(&release);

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

            let (lock, cvar) = &*release_ref;
            let mut ready = lock.lock().unwrap();
            while !*ready {
                ready = cvar.wait(ready).unwrap();
            }

            ProbeOutcome {
                value: Some(WorkspaceVcsMetadata {
                    git_branch: head.git_branch,
                    git_head: head.git_head,
                    dirty: false,
                }),
                fingerprint: VcsFingerprint::for_non_repo(path),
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

    // Once the single in-flight probe has already run past wait_budget (150ms),
    // follow-up polls return immediately without stalling another wait_budget
    // and without spawning a second scan.
    let second_started = Instant::now();
    let second_poll = cache.get(scratch.0.clone()).await.unwrap();
    assert!(
        second_started.elapsed() < Duration::from_millis(100),
        "follow-up poll should not wait another full budget once in_flight is already slow"
    );
    assert_eq!(second_poll, cold);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    {
        let (lock, cvar) = &*release;
        *lock.lock().unwrap() = true;
        cvar.notify_all();
    }
    wait_in_flight_empty(&cache).await;

    let warmed = cache.get(scratch.0.clone()).await.unwrap();
    assert!(!warmed.dirty);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn branch_switch_within_wait_budget_returns_live_branch_on_initial_timeout() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    commit_file(&repo, "file.txt", "v1\n");
    let head_commit = repo.head().unwrap().peel_to_commit().unwrap();
    repo.branch("feat", &head_commit, false).unwrap();

    let entered_dirty = Arc::new(tokio::sync::Notify::new());
    let release_dirty = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let entered_ref = Arc::clone(&entered_dirty);
    let release_ref = Arc::clone(&release_dirty);

    let cache = Arc::new(WorkspaceVcsCache::new(
        CacheConfig {
            base_ttl: Duration::from_secs(60),
            max_ttl: Duration::from_secs(60),
            wait_budget: Duration::from_millis(150),
            ..test_config()
        },
        Arc::new(real_head_probe),
        Arc::new(move |path, on_discovered| {
            let repo = Repository::discover(path).unwrap();
            let fingerprint = VcsFingerprint::for_repo(&repo);
            let git_dir = match &fingerprint {
                VcsFingerprint::Repo { git_dir, .. } => Some(git_dir.clone()),
                VcsFingerprint::NotRepo { .. } => None,
            };
            let head = read_vcs_head(&repo);
            on_discovered(head.clone(), git_dir);

            entered_ref.notify_one();
            let (lock, cvar) = &*release_ref;
            let mut ready = lock.lock().unwrap();
            while !*ready {
                ready = cvar.wait(ready).unwrap();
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
    ));

    // Launch initial get() and switch branches BEFORE wait_budget elapses,
    // exercising the ScanningDirty timeout path's `live_head != recorded_head` correction.
    let entered = entered_dirty.notified();
    let cache_bg = Arc::clone(&cache);
    let path_bg = scratch.0.clone();
    let get_task = tokio::spawn(async move { cache_bg.get(path_bg).await });
    entered.await;

    repo.set_head("refs/heads/feat").unwrap();
    commit_file(&repo, "feat.txt", "feat\n");
    let feat_oid = repo.head().unwrap().target().unwrap().to_string();

    let timed_out = get_task.await.unwrap().unwrap();
    assert_eq!(timed_out.git_branch.as_deref(), Some("feat"));
    assert_eq!(timed_out.git_head.as_deref(), Some(feat_oid.as_str()));
    assert!(timed_out.dirty);

    {
        let (lock, cvar) = &*release_dirty;
        *lock.lock().unwrap() = true;
        cvar.notify_all();
    }
    wait_in_flight_empty(&cache).await;
}

#[tokio::test]
async fn branch_switch_during_slow_in_flight_scan_returns_live_branch_immediately() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    commit_file(&repo, "file.txt", "v1\n");
    let head_commit = repo.head().unwrap().peel_to_commit().unwrap();
    repo.branch("feat", &head_commit, false).unwrap();

    let entered_dirty = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let release_dirty = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let entered_ref = Arc::clone(&entered_dirty);
    let release_ref = Arc::clone(&release_dirty);
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = Arc::clone(&calls);

    let cache = WorkspaceVcsCache::new(
        CacheConfig {
            base_ttl: Duration::from_secs(60),
            max_ttl: Duration::from_secs(60),
            wait_budget: Duration::from_millis(60),
            ..test_config()
        },
        Arc::new(real_head_probe),
        Arc::new(move |path, on_discovered| {
            let attempt = calls_ref.fetch_add(1, Ordering::SeqCst);
            let repo = Repository::discover(path).unwrap();
            let fingerprint = VcsFingerprint::for_repo(&repo);
            let git_dir = match &fingerprint {
                VcsFingerprint::Repo { git_dir, .. } => Some(git_dir.clone()),
                VcsFingerprint::NotRepo { .. } => None,
            };
            let head = read_vcs_head(&repo);
            on_discovered(head.clone(), git_dir);

            if attempt == 0 {
                {
                    let (lock, cvar) = &*entered_ref;
                    *lock.lock().unwrap() = true;
                    cvar.notify_all();
                }
                let (lock, cvar) = &*release_ref;
                let mut ready = lock.lock().unwrap();
                while !*ready {
                    ready = cvar.wait(ready).unwrap();
                }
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

    {
        let (lock, cvar) = &*entered_dirty;
        let mut entered = lock.lock().unwrap();
        while !*entered {
            entered = cvar.wait(entered).unwrap();
        }
    }

    repo.set_head("refs/heads/feat").unwrap();
    commit_file(&repo, "feat.txt", "feat\n");
    let feat_oid = repo.head().unwrap().target().unwrap().to_string();

    let during_scan = cache.get(scratch.0.clone()).await.unwrap();
    assert_eq!(during_scan.git_branch.as_deref(), Some("feat"));
    assert_eq!(during_scan.git_head.as_deref(), Some(feat_oid.as_str()));
    assert!(during_scan.dirty);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    {
        let (lock, cvar) = &*release_dirty;
        *lock.lock().unwrap() = true;
        cvar.notify_all();
    }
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

    let entered_dirty = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let release_dirty = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let entered_ref = Arc::clone(&entered_dirty);
    let release_ref = Arc::clone(&release_dirty);
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = Arc::clone(&calls);

    let cache = WorkspaceVcsCache::new(
        CacheConfig {
            base_ttl: Duration::from_secs(60),
            max_ttl: Duration::from_secs(60),
            wait_budget: Duration::from_millis(60),
            ..test_config()
        },
        Arc::new(real_head_probe),
        Arc::new(move |path, on_discovered| {
            let attempt = calls_ref.fetch_add(1, Ordering::SeqCst);
            let repo = Repository::discover(path).unwrap();
            let fingerprint = VcsFingerprint::for_repo(&repo);
            let git_dir = match &fingerprint {
                VcsFingerprint::Repo { git_dir, .. } => Some(git_dir.clone()),
                VcsFingerprint::NotRepo { .. } => None,
            };
            let head = read_vcs_head(&repo);
            on_discovered(head.clone(), git_dir);

            let dirty = if attempt == 0 {
                let dirty_before = repo_is_dirty(&repo);
                {
                    let (lock, cvar) = &*entered_ref;
                    *lock.lock().unwrap() = true;
                    cvar.notify_all();
                }
                let (lock, cvar) = &*release_ref;
                let mut ready = lock.lock().unwrap();
                while !*ready {
                    ready = cvar.wait(ready).unwrap();
                }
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

    {
        let (lock, cvar) = &*entered_dirty;
        let mut entered = lock.lock().unwrap();
        while !*entered {
            entered = cvar.wait(entered).unwrap();
        }
    }

    std::fs::write(scratch.0.join("a.txt"), "clean\n").unwrap();
    cache.invalidate(&scratch.0);

    {
        let (lock, cvar) = &*release_dirty;
        *lock.lock().unwrap() = true;
        cvar.notify_all();
    }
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
    let release = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let release_ref = Arc::clone(&release);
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
            // Stall BEFORE `on_discovered` (simulates slow volume / discover).
            let (lock, cvar) = &*release_ref;
            let mut ready = lock.lock().unwrap();
            while !*ready {
                ready = cvar.wait(ready).unwrap();
            }
            real_full_probe(path, on_discovered)
        }),
    );

    // First call times out while still in `Discovering`.
    assert_eq!(cache.get(scratch.0.clone()).await, None);

    // Follow-up polls after wait_budget must NOT call `head_probe` (which
    // would pile up additional `Repository::discover` calls on a stalled volume).
    assert_eq!(cache.get(scratch.0.clone()).await, None);
    assert_eq!(cache.get(scratch.0.clone()).await, None);
    assert_eq!(
        head_calls.load(Ordering::SeqCst),
        0,
        "Discovering phase must not trigger extra head_probe/discover calls"
    );
    assert_eq!(full_calls.load(Ordering::SeqCst), 1);

    {
        let (lock, cvar) = &*release;
        *lock.lock().unwrap() = true;
        cvar.notify_all();
    }
    wait_in_flight_empty(&cache).await;
}

#[tokio::test]
async fn discovering_timeout_and_abort_never_leak_stale_branch_after_ref_change() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    commit_file(&repo, "file.txt", "v1\n");
    let head_commit = repo.head().unwrap().peel_to_commit().unwrap();
    repo.branch("feat", &head_commit, false).unwrap();

    let mode = Arc::new(AtomicUsize::new(0)); // 0=normal, 1=block before discover, 2=panic
    let release = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let mode_ref = Arc::clone(&mode);
    let release_ref = Arc::clone(&release);

    let cache = WorkspaceVcsCache::new(
        CacheConfig {
            base_ttl: Duration::from_secs(60),
            max_ttl: Duration::from_secs(60),
            wait_budget: Duration::from_millis(50),
            ..test_config()
        },
        Arc::new(real_head_probe),
        Arc::new(move |path, on_discovered| match mode_ref.load(Ordering::SeqCst) {
            0 => real_full_probe(path, on_discovered),
            1 => {
                let (lock, cvar) = &*release_ref;
                let mut ready = lock.lock().unwrap();
                while !*ready {
                    ready = cvar.wait(ready).unwrap();
                }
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

    {
        let (lock, cvar) = &*release;
        *lock.lock().unwrap() = true;
        cvar.notify_all();
    }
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

    let mutated = Arc::new(AtomicBool::new(false));
    let mutated_ref = Arc::clone(&mutated);
    let p3_canon = canonical_key(&p3);
    let p3_match = p3_canon.clone();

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
            if path == p3_match && !mutated_ref.swap(true, Ordering::SeqCst) {
                let repo = Repository::discover(path).unwrap();
                commit_file(&repo, "a.txt", "3-mutated\n");
            }
            outcome
        }),
    );

    // Fill cache to capacity with r1 and r2.
    cache.get(p1.clone()).await;
    cache.get(p2.clone()).await;
    assert_eq!(cache.inner.lock().entries.len(), 2);

    // Probe r3 whose fingerprint changes mid-scan: its stale outcome must be
    // dropped rather than inserted as ttl=0 and wiping r1/r2.
    cache.get(p3).await;
    let state = cache.inner.lock();
    assert!(state.entries.contains_key(&canonical_key(&p1)));
    assert!(state.entries.contains_key(&canonical_key(&p2)));
    assert!(!state.entries.contains_key(&p3_canon));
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
            wait_budget: Duration::from_millis(40),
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
                std::thread::sleep(Duration::from_millis(120));
            }
            ProbeOutcome {
                value: Some(WorkspaceVcsMetadata {
                    git_branch: head.git_branch,
                    git_head: head.git_head,
                    dirty: false,
                }),
                fingerprint: VcsFingerprint::for_non_repo(path),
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
    let wt_after = cache.get(wt_dir).await.unwrap();
    assert_eq!(wt_after.git_head.as_deref(), Some(wt_new_oid.as_str()));
    assert_ne!(wt_before.git_head, wt_after.git_head);
    assert!(!wt_after.dirty);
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
                fingerprint: VcsFingerprint::for_non_repo(path),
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
    let release_discover = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let entered_ref = Arc::clone(&entered_discover);
    let release_ref = Arc::clone(&release_discover);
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
                // Hold the post-switch probe briefly in `Discovering` so caller B
                // arrives while the stale cache entry still holds the old branch.
                entered_ref.notify_one();
                let (lock, cvar) = &*release_ref;
                let mut ready = lock.lock().unwrap();
                while !*ready {
                    ready = cvar.wait(ready).unwrap();
                }
            }
            real_full_probe(path, on_discovered)
        }),
    ));

    // Seed cache on initial branch.
    let initial = cache.get(scratch.0.clone()).await.unwrap();
    assert_ne!(initial.git_branch.as_deref(), Some("feat"));

    // Switch branches so the cached entry's fingerprint is now stale.
    repo.set_head("refs/heads/feat").unwrap();
    commit_file(&repo, "feat.txt", "feat\n");
    let feat_oid = repo.head().unwrap().target().unwrap().to_string();

    let entered = entered_discover.notified();
    let c1 = Arc::clone(&cache);
    let p1 = scratch.0.clone();
    let caller_a = tokio::spawn(async move { c1.get(p1).await });
    entered.await;

    // Caller B arrives while caller A's fresh probe is still in `Discovering`.
    // It must coalesce and wait rather than misclassifying the new probe as
    // stale and returning `None`.
    let c2 = Arc::clone(&cache);
    let p2 = scratch.0.clone();
    let caller_b = tokio::spawn(async move { c2.get(p2).await });

    // Give caller B a moment to attach to the in-flight channel before releasing.
    tokio::time::sleep(Duration::from_millis(15)).await;
    {
        let (lock, cvar) = &*release_discover;
        *lock.lock().unwrap() = true;
        cvar.notify_all();
    }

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

    // Populate the global cache with dirty=true (15s TTL).
    let before = workspace_vcs_metadata_cached(scratch.0.clone())
        .await
        .unwrap();
    assert!(before.dirty);

    // Discard via the real git_discard_blocking entry point; it must invalidate
    // the global cache so the immediate next lookup sees dirty=false.
    git_discard_blocking(scratch.0.to_str().unwrap(), &["a.txt".to_string()]).unwrap();

    let after = workspace_vcs_metadata_cached(scratch.0.clone())
        .await
        .unwrap();
    assert!(!after.dirty);
}
