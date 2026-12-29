use super::*;
use crate::git::workspace_vcs_metadata;
use tokio::sync::Notify;
use tokio::time::advance;

fn lookup(
    cache: &Arc<WorkspaceVcsCache>,
    key: &Path,
) -> tokio::task::JoinHandle<Option<WorkspaceVcsMetadata>> {
    let cache = Arc::clone(cache);
    let key = key.to_owned();
    tokio::spawn(async move { cache.get(key).await })
}

#[tokio::test(start_paused = true)]
async fn late_subscriber_does_not_inherit_a_timed_out_head_probe() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    repo.set_head("refs/heads/initial").unwrap();
    commit_file(&repo, "tracked.txt", "first\n");
    let first_commit = repo.head().unwrap().peel_to_commit().unwrap();
    repo.branch("next", &first_commit, false).unwrap();
    let key = canonical_key(&scratch.0);

    let scan_ready = Arc::new(Notify::new());
    let head_ready = Arc::new(Notify::new());
    let scan = TestGate::new();
    let head = TestGate::new();
    let (_scan_guard, _head_guard) = (scan.auto_open(), head.auto_open());
    let cache = Arc::new(WorkspaceVcsCache::new(
        CacheConfig::default(),
        Arc::new({
            let ready = Arc::clone(&head_ready);
            let gate = head.clone();
            move |path| {
                let result = real_head_probe(path);
                ready.notify_one();
                gate.wait_blocking();
                result
            }
        }),
        Arc::new({
            let ready = Arc::clone(&scan_ready);
            let gate = scan.clone();
            move |path, discovered| {
                let result = real_full_probe(path, discovered);
                ready.notify_one();
                gate.wait_blocking();
                result
            }
        }),
    ));
    let first = lookup(&cache, &key);
    wait_notified(&scan_ready, "full scan awaiting release").await;
    advance(Duration::from_millis(330)).await;
    wait_notified(&head_ready, "fallback has read the old HEAD").await;
    advance(Duration::from_millis(100)).await;
    assert_eq!(first.await.unwrap(), None);

    repo.set_head("refs/heads/next").unwrap();
    commit_file(&repo, "next.txt", "second\n");
    let next = repo.head().unwrap().target().unwrap();
    assert_ne!(next, first_commit.id());
    let second = lookup(&cache, &key);
    // The paused clock must stay fixed until the new caller has subscribed.
    let stop = Instant::now() + Duration::from_secs(2);
    while !cache
        .inner
        .lock()
        .head_probes
        .get(&key)
        .is_some_and(|p| p.tx.receiver_count() > 0)
    {
        assert!(
            Instant::now() < stop,
            "second caller did not join the probe"
        );
        tokio::task::yield_now().await;
    }
    head.open();
    let result = second.await.unwrap().expect("fresh fallback within budget");
    assert_eq!(result.git_branch.as_deref(), Some("next"));
    assert_eq!(result.git_head, Some(next.to_string()));
    assert!(result.dirty, "the full scan is still pending");
    scan.open();
    wait_in_flight_empty(&cache).await;
}

#[tokio::test]
async fn uncacheable_parent_scan_is_not_shared_after_child_recovers() {
    let scratch = Scratch::new();
    let parent = Repository::init(&scratch.0).unwrap();
    parent.set_head("refs/heads/outer").unwrap();
    commit_file(&parent, "tracked.txt", "parent\n");
    let child = Repository::init(scratch.0.join("child")).unwrap();
    child.set_head("refs/heads/inner").unwrap();
    commit_file(&child, "child.txt", "child\n");
    let key = canonical_key(child.workdir().unwrap());
    let head = child.path().join("HEAD");
    let saved = std::fs::read(&head).unwrap();
    std::fs::remove_file(&head).unwrap();

    let captured = Arc::new(Notify::new());
    let ready = Arc::clone(&captured);
    let release = TestGate::new();
    let _guard = release.auto_open();
    let gate = release.clone();
    let cache = Arc::new(WorkspaceVcsCache::new(
        CacheConfig {
            wait_budget: Duration::from_secs(2),
            ..test_config()
        },
        Arc::new(real_head_probe),
        Arc::new(move |path, discovered| {
            let result = real_full_probe(path, discovered);
            if !result.fingerprint.is_cacheable() {
                ready.notify_one();
                gate.wait_blocking();
            }
            result
        }),
    ));
    let first = lookup(&cache, &key);
    wait_notified(&captured, "uncacheable parent scan").await;
    std::fs::write(&head, saved).unwrap();
    let current = workspace_vcs_metadata(&key).unwrap();
    assert_eq!(current.git_branch.as_deref(), Some("inner"));
    let second = lookup(&cache, &key);
    wait_for_receiver_count(&cache, &key, |n| n >= 2, "child restored before new lookup").await;
    release.open();
    assert_eq!(second.await.unwrap(), Some(current));
    let _ = first.await.unwrap();
}

#[tokio::test]
async fn replacing_a_linked_checkout_changes_the_repository_at_the_same_path() {
    let scratch = Scratch::new();
    let repo = Repository::init(scratch.0.join("main")).unwrap();
    commit_file(&repo, "tracked.txt", "original\n");
    let target = scratch.0.join("linked");
    repo.worktree("first", &target, None).unwrap();
    let cache = WorkspaceVcsCache::production();
    let initial = cache.get(target.clone()).await.unwrap();
    assert_eq!(initial.git_branch.as_deref(), Some("first"));

    // All of the old checkout's administrative files remain in the main repo.
    std::fs::rename(&target, scratch.0.join("moved")).unwrap();
    repo.worktree("second", &target, None).unwrap();
    commit_file(&Repository::open(&target).unwrap(), "b.txt", "second\n");
    let current = workspace_vcs_metadata(&target).unwrap();
    assert_eq!(current.git_branch.as_deref(), Some("second"));
    assert_ne!(current.git_head, initial.git_head);
    assert_eq!(cache.get(target).await, Some(current));
}

#[tokio::test]
async fn removed_subdirectory_loses_the_cached_parent_identity() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    commit_file(&repo, "tracked.txt", "original\n");
    let dir = scratch.0.join("sub");
    std::fs::create_dir(&dir).unwrap();
    let key = canonical_key(&dir);
    let cache = WorkspaceVcsCache::production();
    assert!(cache.get(key.clone()).await.is_some());
    std::fs::remove_dir(dir).unwrap();
    assert_eq!(workspace_vcs_metadata(&key), None);
    assert_eq!(cache.get(key).await, None);
}

#[tokio::test(start_paused = true)]
async fn discovery_can_finish_during_the_fallback_reserve() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    commit_file(&repo, "tracked.txt", "original\n");
    let expected = workspace_vcs_metadata(&scratch.0).unwrap();
    let entered = Arc::new(Notify::new());
    let ready = Arc::clone(&entered);
    let release = TestGate::new();
    let _guard = release.auto_open();
    let gate = release.clone();
    let cache = Arc::new(WorkspaceVcsCache::new(
        CacheConfig::default(),
        Arc::new(real_head_probe),
        Arc::new(move |path, discovered| {
            ready.notify_one();
            gate.wait_blocking();
            real_full_probe(path, discovered)
        }),
    ));
    let request = lookup(&cache, &scratch.0);
    wait_notified(&entered, "discovery started").await;
    // No fallback can run during discovery. The caller still has 50 ms left.
    advance(Duration::from_millis(350)).await;
    tokio::task::yield_now().await;
    release.open();
    assert_eq!(request.await.unwrap(), Some(expected));
}

#[tokio::test]
async fn preflight_timeout_does_not_queue_blocking_work_or_stall_another_path() {
    let scratch = Scratch::new();
    let slow = scratch.0.join("slow");
    let other = scratch.0.join("other");
    Repository::init(&slow).unwrap();
    Repository::init(&other).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let cache = WorkspaceVcsCache::new(
        CacheConfig::default(),
        Arc::new(real_head_probe),
        Arc::new(move |path, cb| {
            count.fetch_add(1, Ordering::SeqCst);
            real_full_probe(path, cb)
        }),
    );
    // Keep the permit a timed-out filesystem worker would still own.
    let permit = cache.preflight_gate(&slow).lock_owned().await;
    let (first, second, independent) = tokio::join!(
        cache.get(slow.clone()),
        cache.get(slow.clone()),
        cache.get(other)
    );
    assert_eq!((first, second), (None, None));
    assert!(independent.is_some());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    drop(permit);
    assert!(cache.get(slow).await.is_some());
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn requests_joining_during_final_validation_recheck_the_published_identity() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    commit_file(&repo, "tracked.txt", "first\n");
    let old = workspace_vcs_metadata(&scratch.0).unwrap();
    let key = canonical_key(&scratch.0);
    let cache = Arc::new(WorkspaceVcsCache::production());
    let (tx, _) = watch::channel(InFlightPhase::ScanningDirty(read_vcs_head(&repo)));
    // Model the gap between the final disk check and publishing its result.
    cache.inner.lock().in_flight.insert(
        key.clone(),
        InFlightRefresh {
            id: 0,
            started_at: tokio::time::Instant::now(),
            invalidated: false,
            joined: false,
            validating: true,
            location: VcsFingerprint::for_repo(&key, &repo).location().cloned(),
            tx: tx.clone(),
        },
    );
    commit_file(&repo, "tracked.txt", "second\n");
    let current = workspace_vcs_metadata(&key).unwrap();
    assert_ne!(old.git_head, current.git_head);
    let later = lookup(&cache, &key);
    wait_for_receiver_count(&cache, &key, |n| n > 0, "late validation waiter").await;
    {
        let mut state = cache.inner.lock();
        state.in_flight.remove(&key);
        tx.send_replace(InFlightPhase::Finished(Some(old)));
    }
    assert_eq!(later.await.unwrap(), Some(current));
}

#[tokio::test(start_paused = true)]
async fn a_stalled_refresh_cannot_keep_a_clean_entry_forever() {
    let scratch = Scratch::new();
    let repo = Repository::init(&scratch.0).unwrap();
    commit_file(&repo, "tracked.txt", "original\n");
    let path = canonical_key(&scratch.0);
    let gate = TestGate::new();
    let _guard = gate.auto_open();
    let ready = Arc::new(Notify::new());
    let cache = Arc::new(WorkspaceVcsCache::new(
        CacheConfig::default(),
        Arc::new(real_head_probe),
        Arc::new({
            let blocked = gate.clone();
            let entered = ready.clone();
            let first = AtomicBool::new(true);
            move |path, cb| {
                if first.swap(false, Ordering::SeqCst) {
                    return real_full_probe(path, cb);
                }
                real_full_probe(path, &|head, location| {
                    cb(head, location);
                    entered.notify_one();
                    blocked.wait_blocking();
                })
            }
        }),
    ));
    assert!(!cache.get(path.clone()).await.unwrap().dirty);
    std::fs::write(path.join("tracked.txt"), "external edit\n").unwrap();
    {
        let mut state = cache.inner.lock();
        let entry = Arc::get_mut(state.entries.get_mut(&path).unwrap()).unwrap();
        entry.computed_at -= VCS_CACHE_MAX_TTL;
    }
    let refresh = lookup(&cache, &path);
    wait_notified(&ready, "slow refresh").await;
    advance(Duration::from_millis(330)).await;
    assert!(refresh.await.unwrap().unwrap().dirty);
    gate.open();
    wait_in_flight_empty(&cache).await;
    assert!(cache.get(path).await.unwrap().dirty);
}
