use super::*;

use super::super::cache::{read_last_good_local_catalog, write_cached_local_catalog};
#[test]
fn local_catalog_cache_reuses_within_ttl_and_invalidates_on_bin_change() {
    let engine = "__test_local_cache_engine__";
    let catalog = EngineCatalog::authoritative(vec![EngineModel {
        id: "m1".to_string(),
        name: None,
        description: None,
        provider: "p".to_string(),
        context_window: None,
    }]);
    write_cached_local_catalog(engine, "/bin/v1".to_string(), &catalog);
    let hit = read_cached_local_catalog(engine, "/bin/v1").expect("cache hit");
    assert_eq!(hit.models.len(), 1);
    assert_eq!(hit.models[0].id, "m1");
    assert!(read_cached_local_catalog(engine, "/bin/v2").is_none());
}

#[tokio::test]
async fn local_catalog_single_flight_coalesces_concurrent_misses() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    let engine = "__test_single_flight_omp__";
    let calls = Arc::new(AtomicUsize::new(0));
    let barrier = Arc::new(tokio::sync::Barrier::new(4));

    let mut handles = Vec::new();
    for _ in 0..4 {
        let calls = Arc::clone(&calls);
        let barrier = Arc::clone(&barrier);
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            resolve_local_catalog_with(engine, "/bin/omp", false, |_last_good| async move {
                calls.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                Ok(ProbedCatalog {
                    catalog: EngineCatalog::authoritative(vec![EngineModel {
                        id: "p/m1".to_string(),
                        name: None,
                        description: None,
                        provider: "p".to_string(),
                        context_window: None,
                    }]),
                    ttl: Some(LOCAL_CATALOG_TTL),
                    from_probe: true,
                })
            })
            .await
            .unwrap()
        }));
    }
    for handle in handles {
        let catalog = handle.await.unwrap();
        assert_eq!(catalog.models.len(), 1);
        assert_eq!(catalog.models[0].id, "p/m1");
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "concurrent misses must coalesce into a single CLI probe"
    );
}

fn fallback_probe(
    calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    outcome: Result<(), String>,
) -> impl FnOnce(
    Option<EngineCatalog>,
) -> std::pin::Pin<Box<dyn Future<Output = Result<ProbedCatalog, String>> + Send>> {
    move |_last_good| {
        Box::pin(async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            outcome.map(|()| ProbedCatalog {
                catalog: EngineCatalog::authoritative(Vec::new()),
                ttl: None,
                from_probe: false,
            })
        })
    }
}

/// Uncached fallbacks and probe errors are still one CLI spawn per wave:
/// callers queued behind the lock take that result instead of re-probing
/// one after another (N × the probe budget for the last caller).
#[tokio::test]
async fn queued_callers_share_an_uncached_fallback_or_error() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    for (engine, outcome) in [
        ("__test_single_flight_fallback__", Ok(())),
        (
            "__test_single_flight_error__",
            Err("cli offline".to_string()),
        ),
    ] {
        let calls = Arc::new(AtomicUsize::new(0));
        let (first, second) = tokio::join!(
            resolve_local_catalog_with(
                engine,
                "/bin/x",
                false,
                fallback_probe(Arc::clone(&calls), outcome.clone())
            ),
            resolve_local_catalog_with(
                engine,
                "/bin/x",
                false,
                fallback_probe(Arc::clone(&calls), outcome.clone())
            ),
        );
        assert_eq!(first.is_ok(), outcome.is_ok());
        assert_eq!(second.is_ok(), outcome.is_ok());
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "{engine}: queued caller re-probed"
        );
        // A later, non-overlapping call still retries the CLI.
        let _ = resolve_local_catalog_with(
            engine,
            "/bin/x",
            false,
            fallback_probe(Arc::clone(&calls), outcome),
        )
        .await;
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "{engine}: fallback was pinned"
        );
    }
}

#[test]
fn invalidating_a_catalog_keeps_it_as_last_good_only() {
    let engine = "__test_invalidate_catalog__";
    let catalog = EngineCatalog::authoritative(vec![EngineModel {
        id: "p/m1".to_string(),
        name: None,
        description: None,
        provider: "p".to_string(),
        context_window: None,
    }]);
    write_cached_local_catalog(engine, "/bin/x".to_string(), &catalog);
    invalidate_local_catalog(engine);
    assert!(read_cached_local_catalog(engine, "/bin/x").is_none());
    assert_eq!(
        read_last_good_local_catalog(engine, "/bin/x").map(|c| c.models.len()),
        Some(1)
    );
}

#[tokio::test]
async fn changing_credentials_during_a_probe_prevents_stale_publication() {
    let engine = "__test_inflight_credential_invalidation__";
    let key = "fixture";
    let probe = |id: &'static str| async move {
        Ok(ProbedCatalog {
            catalog: EngineCatalog::authoritative(vec![EngineModel {
                id: id.to_string(),
                name: None,
                description: None,
                provider: "fixture".to_string(),
                context_window: None,
            }]),
            ttl: Some(PI_FAMILY_LOCAL_CATALOG_TTL),
            from_probe: true,
        })
    };
    let (_late, fresh) = tokio::join!(
        biased;
        resolve_local_catalog_with(engine, key, false, |_| async {
            tokio::task::yield_now().await;
            probe("previous").await
        }),
        async {
            invalidate_local_catalog(engine);
            resolve_local_catalog_with(engine, key, false, |_| probe("current")).await
        }
    );
    assert_eq!(fresh.unwrap().models[0].id, "current");
    assert_eq!(
        read_cached_local_catalog(engine, key).unwrap().models[0].id,
        "current"
    );
}

#[tokio::test]
async fn cancelling_probe_releases_waiters_without_publishing_a_fallback() {
    let engine = "__test_probe_cancel__";
    let (started, waiting) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(resolve_local_catalog_with(
        engine,
        "fixture",
        false,
        |_| async move {
            started.send(()).unwrap();
            std::future::pending().await
        },
    ));
    waiting.await.unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert!(read_cached_local_catalog(engine, "fixture").is_none());
    let retry = resolve_local_catalog_with(engine, "fixture", false, |_| async {
        Ok(ProbedCatalog {
            catalog: EngineCatalog::authoritative(Vec::new()),
            ttl: Some(LOCAL_CATALOG_TTL),
            from_probe: true,
        })
    });
    let fresh = tokio::time::timeout(std::time::Duration::from_secs(2), retry)
        .await
        .unwrap()
        .unwrap();
    assert!(fresh.authoritative);
}
