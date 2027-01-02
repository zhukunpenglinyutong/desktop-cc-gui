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

#[test]
fn agy_cache_key_tracks_active_channel_and_channel_mutation_invalidates_cache() {
    let _lock = crate::paths::HOME_ENV_LOCK.lock();
    let dir = std::env::temp_dir().join(format!(
        "ccgui-next-agy-cache-test-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let prev_home = std::env::var_os("HOME");
    let prev_profile = std::env::var_os("USERPROFILE");
    std::env::set_var("HOME", &dir);
    std::env::set_var("USERPROFILE", &dir);

    let settings = crate::settings::AppSettings::default();
    let store = crate::config::ConfigStore::default();
    crate::paths::ensure_dirs().unwrap();

    let key_official = local_catalog_cache_key(&settings, "agy", "agy", None);
    assert_eq!(key_official, "agy@official");

    let catalog = EngineCatalog::authoritative(vec![EngineModel {
        id: "gemini-2.5-pro".to_string(),
        name: None,
        description: None,
        provider: "google".to_string(),
        context_window: None,
    }]);
    write_cached_local_catalog("agy", key_official.clone(), &catalog);
    assert!(read_cached_local_catalog("agy", &key_official).is_some());

    crate::config::mutate_section_unlocked("agy", |section| {
        section.providers.insert(
            "gw-a".to_string(),
            serde_json::json!({
                "baseUrl": "https://a.example",
                "apiKey": "sk-a",
                "wireProtocol": "openai",
            }),
        );
        section.current = Some("gw-a".to_string());
        Ok(())
    })
    .unwrap();
    // Mutating the agy section invalidates the cached catalog.
    assert!(read_cached_local_catalog("agy", &key_official).is_none());

    let env_a = crate::config::resolve_provider_env("agy", None).unwrap();
    let key_a = local_catalog_cache_key(&settings, "agy", "agy", Some(&env_a));
    assert_ne!(key_a, key_official);
    assert!(!key_a.contains("sk-a"), "cache key must not leak raw apiKey");

    crate::config::mutate_section_unlocked("agy", |section| {
        section.providers.insert(
            "gw-a".to_string(),
            serde_json::json!({
                "baseUrl": "https://a.example",
                "apiKey": "sk-a",
                "wireProtocol": "genai",
            }),
        );
        Ok(())
    })
    .unwrap();
    let env_a_genai = crate::config::resolve_provider_env("agy", None).unwrap();
    let key_a_genai = local_catalog_cache_key(&settings, "agy", "agy", Some(&env_a_genai));
    assert_ne!(key_a_genai, key_a);

    drop(store);
    match prev_home {
        Some(v) => std::env::set_var("HOME", v),
        None => std::env::remove_var("HOME"),
    }
    match prev_profile {
        Some(v) => std::env::set_var("USERPROFILE", v),
        None => std::env::remove_var("USERPROFILE"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn agy_scoped_cache_isolates_channels_and_unrelated_edit_preserves_inflight_probe() {
    let _lock = crate::paths::HOME_ENV_LOCK.lock();
    let dir = std::env::temp_dir().join(format!(
        "ccgui-next-agy-scoped-cache-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let prev_home = std::env::var_os("HOME");
    let prev_profile = std::env::var_os("USERPROFILE");
    std::env::set_var("HOME", &dir);
    std::env::set_var("USERPROFILE", &dir);
    crate::paths::ensure_dirs().unwrap();

    crate::config::mutate_section_unlocked("agy", |section| {
        section.providers.insert(
            "gw-a".to_string(),
            serde_json::json!({
                "baseUrl": "https://a.example",
                "apiKey": "sk-a",
                "wireProtocol": "openai",
            }),
        );
        section.providers.insert(
            "gw-b".to_string(),
            serde_json::json!({
                "baseUrl": "https://b.example",
                "apiKey": "sk-b",
                "wireProtocol": "genai",
            }),
        );
        section.current = Some("gw-a".to_string());
        Ok(())
    })
    .unwrap();

    let settings = crate::settings::AppSettings::default();
    let env_a = crate::config::resolve_provider_env("agy", Some("gw-a")).unwrap();
    let env_b = crate::config::resolve_provider_env("agy", Some("gw-b")).unwrap();
    let key_a = local_catalog_cache_key(&settings, "agy", "agy", Some(&env_a));
    let key_b = local_catalog_cache_key(&settings, "agy", "agy", Some(&env_b));
    assert_ne!(key_a, key_b);

    // Channel A and channel B coexist in separate cache slots.
    let cat_b = EngineCatalog::authoritative(vec![EngineModel {
        id: "model-b".to_string(),
        name: None,
        description: None,
        provider: "google".to_string(),
        context_window: None,
    }]);
    write_cached_local_catalog("agy", key_b.clone(), &cat_b);

    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (resume_tx, resume_rx) = tokio::sync::oneshot::channel();
    let key_a_clone = key_a.clone();
    let probe_a = tokio::spawn(async move {
        resolve_local_catalog_with("agy", &key_a_clone, false, |_| async move {
            started_tx.send(()).unwrap();
            resume_rx.await.unwrap();
            Ok(ProbedCatalog {
                catalog: EngineCatalog::authoritative(vec![EngineModel {
                    id: "model-a".to_string(),
                    name: None,
                    description: None,
                    provider: "deepseek".to_string(),
                    context_window: None,
                }]),
                ttl: Some(LOCAL_CATALOG_TTL),
                from_probe: true,
            })
        })
        .await
    });

    started_rx.await.unwrap();
    // Editing unrelated standby channel B must invalidate B only, NOT A's in-flight probe.
    crate::config::mutate_section_unlocked("agy", |section| {
        section.providers.insert(
            "gw-b".to_string(),
            serde_json::json!({
                "baseUrl": "https://b2.example",
                "apiKey": "sk-b",
                "wireProtocol": "genai",
            }),
        );
        Ok(())
    })
    .unwrap();
    assert!(read_cached_local_catalog("agy", &key_b).is_none());

    resume_tx.send(()).unwrap();
    let result_a = probe_a.await.unwrap().expect("channel A probe must not be invalidated by editing B");
    assert_eq!(result_a.models[0].id, "model-a");
    assert_eq!(
        read_cached_local_catalog("agy", &key_a).unwrap().models[0].id,
        "model-a"
    );

    // Editing channel A itself does invalidate A's slot.
    crate::config::mutate_section_unlocked("agy", |section| {
        section.providers.insert(
            "gw-a".to_string(),
            serde_json::json!({
                "baseUrl": "https://a.example",
                "apiKey": "sk-a-rotated",
                "wireProtocol": "openai",
            }),
        );
        Ok(())
    })
    .unwrap();
    assert!(read_cached_local_catalog("agy", &key_a).is_none());

    match prev_home {
        Some(v) => std::env::set_var("HOME", v),
        None => std::env::remove_var("HOME"),
    }
    match prev_profile {
        Some(v) => std::env::set_var("USERPROFILE", v),
        None => std::env::remove_var("USERPROFILE"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}
