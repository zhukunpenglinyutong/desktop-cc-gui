//! Cache and single-flight coordination for local model discovery.
//! The async gate is held across the probe. Publication and invalidation
//! share only a short, synchronous per-engine lock.

use super::{EngineCatalog, ProbedCatalog};
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, LazyLock};
use std::time::Instant;

/// Process-wide cache for local engine model catalogs: switching to another
/// local workspace triggers a workspace-context probe, and without this cache
/// every unseen local workspace would respawn every enabled CLI binary at once.
/// Engines without a config-file fingerprint keep a 2-minute TTL so manual
/// config edits surface promptly; pi/omp carry a models-file fingerprint that
/// invalidates immediately on edit and therefore hold a 10-minute TTL.
pub(super) const LOCAL_CATALOG_TTL: std::time::Duration = std::time::Duration::from_secs(120);
pub(super) const PI_FAMILY_LOCAL_CATALOG_TTL: std::time::Duration =
    std::time::Duration::from_secs(600);
/// Cooldown after a probe timeout/failure: prevents back-to-back callers from
/// spawning another wave of probes while the CLI / SQLite cache is contended.
pub(super) const LOCAL_CATALOG_FAILURE_COOLDOWN: std::time::Duration =
    std::time::Duration::from_secs(60);
type ConfigStamp = Option<(u64, Option<std::time::SystemTime>)>;

struct CachedLocalCatalog {
    cache_key: String,
    config_stamp: ConfigStamp,
    catalog: EngineCatalog,
    cached_at: std::time::Instant,
    ttl: std::time::Duration,
    from_probe: bool,
}

/// The newest probe outcome per engine, success or not. Only callers that
/// queued on the single-flight lock while it ran may take it, so an uncached
/// fallback or error still retries on the next independent call.
struct FinishedProbe {
    finished_at: std::time::Instant,
    cache_key: String,
    config_stamp: ConfigStamp,
    outcome: Result<EngineCatalog, String>,
}

#[derive(Default)]
struct ProbeState {
    generation: u64,
    cached: Option<CachedLocalCatalog>,
    finished: Option<FinishedProbe>,
}

impl ProbeState {
    fn cached_catalog(&self, key: &str, stamp: ConfigStamp) -> Option<&CachedLocalCatalog> {
        self.cached
            .as_ref()
            .filter(|entry| entry.cache_key == key && entry.config_stamp == stamp)
    }

    fn shared_result(
        &self,
        key: &str,
        stamp: ConfigStamp,
        queued_at: Instant,
    ) -> Option<Result<EngineCatalog, String>> {
        let probe = self.finished.as_ref()?;
        (probe.finished_at > queued_at && probe.cache_key == key && probe.config_stamp == stamp)
            .then(|| probe.outcome.clone())
    }

    fn publish(
        &mut self,
        engine: &str,
        cache_key: &str,
        stamp: ConfigStamp,
        generation: u64,
        had_last_good: bool,
        probed: Result<ProbedCatalog, String>,
    ) -> Result<EngineCatalog, String> {
        // Credentials can change even when models.json/models.yml do not.
        // A late result must neither refill the expired cache nor reach a waiter.
        if generation != self.generation {
            return Err(if engine == "dsh" {
                "DSH 宿主已切换，已忽略旧目录".into()
            } else {
                format!("{engine} catalog invalidated during probe")
            });
        }
        if engine == "dsh" && !matches!(&probed, Ok(result) if result.ttl.is_some()) {
            self.cached = None;
        }
        self.finished = Some(FinishedProbe {
            finished_at: Instant::now(),
            cache_key: cache_key.into(),
            config_stamp: stamp,
            outcome: probed
                .as_ref()
                .map(|p| p.catalog.clone())
                .map_err(Clone::clone),
        });
        let probed = probed?;
        if let Some(ttl) = probed.ttl {
            self.cached = Some(CachedLocalCatalog {
                cache_key: cache_key.into(),
                config_stamp: stamp,
                catalog: probed.catalog.clone(),
                cached_at: Instant::now(),
                ttl,
                from_probe: probed.from_probe || had_last_good,
            });
        }
        Ok(probed.catalog)
    }
}

/// Per-engine single-flight lock: concurrent `list_engine_models` / plugin
/// catalog calls on a cold or expired cache coalesce onto one CLI spawn instead
/// of launching N parallel `omp.exe` processes that fight over SQLite locks.
#[derive(Default)]
struct LocalProbe {
    gate: tokio::sync::Mutex<()>,
    state: parking_lot::Mutex<ProbeState>,
}

fn local_probe(engine: &str) -> Arc<LocalProbe> {
    static ENGINES: LazyLock<parking_lot::Mutex<HashMap<String, Arc<LocalProbe>>>> =
        LazyLock::new(Default::default);
    let mut engines = ENGINES.lock();
    if let Some(slot) = engines.get(engine) {
        return Arc::clone(slot);
    }
    engines.entry(engine.to_string()).or_default().clone()
}

fn agy_channel_cache_fingerprint(channel_env: Option<&HashMap<String, String>>) -> String {
    use sha2::{Digest, Sha256};
    let Some(env) = channel_env else {
        return "official".to_string();
    };
    let mut pairs: Vec<(&str, &str)> = env
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    pairs.sort_unstable();
    let mut hasher = Sha256::new();
    for (k, v) in pairs {
        hasher.update(k.as_bytes());
        hasher.update([0]);
        hasher.update(v.as_bytes());
        hasher.update([0]);
    }
    format!("channel:{:x}", hasher.finalize())
}

pub(super) fn local_catalog_cache_key(
    settings: &crate::settings::AppSettings,
    engine: &str,
    bin: &str,
    agy_channel_env: Option<&HashMap<String, String>>,
) -> String {
    match engine {
        "dsh" => format!("{bin}@{}", crate::dsh_host::configured_origin(settings)),
        "agy" => format!("{bin}@{}", agy_channel_cache_fingerprint(agy_channel_env)),
        _ => bin.to_string(),
    }
}

fn engine_config_stamp(engine: &str) -> ConfigStamp {
    let file = match engine {
        "pi" => "models.json",
        "omp" => "models.yml",
        _ => return None,
    };
    let path = crate::engine::pi_family_auth::agent_dir(engine)
        .ok()?
        .join(file);
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()))
}

pub(super) fn read_cached_local_catalog(engine: &str, cache_key: &str) -> Option<EngineCatalog> {
    let stamp = engine_config_stamp(engine);
    local_probe(engine)
        .state
        .lock()
        .cached_catalog(cache_key, stamp)
        .filter(|entry| entry.cached_at.elapsed() < entry.ttl)
        .map(|entry| entry.catalog.clone())
}

/// The last catalog a real probe produced for this binary and config, kept
/// past its TTL: a timed-out re-probe serves it instead of blanking the picker.
pub(super) fn read_last_good_local_catalog(engine: &str, cache_key: &str) -> Option<EngineCatalog> {
    let stamp = engine_config_stamp(engine);
    local_probe(engine)
        .state
        .lock()
        .cached_catalog(cache_key, stamp)
        .filter(|entry| entry.from_probe)
        .map(|entry| entry.catalog.clone())
}

/// Expire an engine's cached catalog without dropping it as the last good
/// result (credential edits change which models pi/omp list, but leave the
/// models-file fingerprint alone).
pub(crate) fn invalidate_local_catalog(engine: &str) {
    let slot = local_probe(engine);
    let mut state = slot.state.lock();
    state.generation = state.generation.wrapping_add(1);
    state.finished = None;
    if let Some(entry) = &mut state.cached {
        entry.ttl = std::time::Duration::ZERO;
    }
}

#[cfg(test)]
pub(super) fn write_cached_local_catalog(engine: &str, cache_key: String, catalog: &EngineCatalog) {
    let stamp = engine_config_stamp(engine);
    local_probe(engine).state.lock().cached = Some(CachedLocalCatalog {
        cache_key,
        config_stamp: stamp,
        catalog: catalog.clone(),
        cached_at: Instant::now(),
        ttl: LOCAL_CATALOG_TTL,
        from_probe: true,
    });
}

pub(super) async fn resolve_local_catalog_with<F, Fut>(
    engine: &str,
    cache_key: &str,
    force: bool,
    probe: F,
) -> Result<EngineCatalog, String>
where
    F: FnOnce(Option<EngineCatalog>) -> Fut,
    Fut: Future<Output = Result<ProbedCatalog, String>>,
{
    if !force {
        if let Some(cached) = read_cached_local_catalog(engine, cache_key) {
            return Ok(cached);
        }
    }
    let queued_at = std::time::Instant::now();
    let slot = local_probe(engine);
    let _probe_guard = slot.gate.lock().await;
    if !force {
        if let Some(cached) = read_cached_local_catalog(engine, cache_key) {
            return Ok(cached);
        }
        // The probe we queued behind may not cache (fallback, error): take its
        // outcome rather than running the same CLI again after it.
        let stamp = engine_config_stamp(engine);
        if let Some(shared) = slot.state.lock().shared_result(cache_key, stamp, queued_at) {
            return shared;
        }
    }
    let generation = slot.state.lock().generation;
    // Capture the config fingerprint BEFORE running the probe: if the user
    // saves models.yml/models.json while the probe is in flight, tagging the
    // stale result with the pre-probe stamp ensures the next read sees the
    // mismatch and immediately re-probes instead of caching stale data.
    let pre_probe_stamp = engine_config_stamp(engine);
    let last_good = read_last_good_local_catalog(engine, cache_key);
    let had_last_good = last_good.is_some();
    let probed = probe(last_good).await;
    let mut state = slot.state.lock();
    state.publish(
        engine,
        cache_key,
        pre_probe_stamp,
        generation,
        had_last_good,
        probed,
    )
}
