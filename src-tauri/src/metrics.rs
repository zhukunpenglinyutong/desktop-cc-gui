use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

mod collector;
use collector::Collector;

const SAMPLING_INTERVAL: Duration = Duration::from_secs(5);
const RETENTION: Duration = Duration::from_secs(300);
const SAMPLE_CAPACITY: usize = 60;
const PROCESS_LIMIT: usize = 32;

pub struct MetricsState {
    cache: Arc<Mutex<Cache>>,
    lifecycle: Mutex<Lifecycle>,
    transition: Mutex<()>,
    preference_path: Option<PathBuf>,
}

#[derive(Deserialize, Serialize)]
struct DiagnosticsPreference {
    enabled: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppMetrics {
    pub memory_bytes: u64,
    pub cpu_percent: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Role {
    Main,
    Child,
    WebkitGpuCandidate,
    WebkitContentCandidate,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Attribution {
    Main,
    AppDescendant,
    UnattributedCandidate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum CpuStatus {
    Baseline,
    Available,
    Unavailable,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProcessSample {
    pid: u32,
    role: Role,
    attribution: Attribution,
    memory_bytes: Option<u64>,
    cpu_percent: Option<f32>,
    cpu_status: CpuStatus,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Sample {
    timestamp_ms: u64,
    sample_duration_ms: u64,
    logical_cpu_count: Option<usize>,
    system_cpu_percent: Option<f32>,
    system_memory_total_bytes: Option<u64>,
    system_memory_available_bytes: Option<u64>,
    swap_used_bytes: Option<u64>,
    status: &'static str,
    error: Option<&'static str>,
    main_memory_bytes: Option<u64>,
    main_cpu_percent: Option<f32>,
    processes: Vec<ProcessSample>,
    omitted_app_process_count: usize,
    omitted_candidate_process_count: usize,
}

impl Sample {
    fn unavailable(error: &'static str) -> Self {
        Self {
            timestamp_ms: timestamp_ms(),
            sample_duration_ms: 0,
            logical_cpu_count: None,
            system_cpu_percent: None,
            system_memory_total_bytes: None,
            system_memory_available_bytes: None,
            swap_used_bytes: None,
            status: "unavailable",
            error: Some(error),
            main_memory_bytes: None,
            main_cpu_percent: None,
            processes: Vec::new(),
            omitted_app_process_count: 0,
            omitted_candidate_process_count: 0,
        }
    }

    fn record_system_memory(
        &mut self,
        total: u64,
        available: u64,
        used: u64,
        swap_total: u64,
        swap_used: u64,
    ) {
        self.system_memory_total_bytes = (total > 0).then_some(total);
        self.system_memory_available_bytes =
            (total > 0 && (available > 0 || used > 0) && available <= total).then_some(available);
        self.swap_used_bytes = (swap_total > 0 && swap_used <= swap_total).then_some(swap_used);
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PerformanceDiagnostics {
    schema_version: u32,
    enabled: bool,
    os: &'static str,
    arch: &'static str,
    logical_cpu_count: Option<usize>,
    session_started_at_ms: u64,
    generated_at_ms: u64,
    sampling_interval_ms: u64,
    retention_ms: u64,
    sample_capacity: usize,
    process_limit: usize,
    persistence: &'static str,
    status: &'static str,
    limitations: Vec<&'static str>,
    samples: Vec<Sample>,
}

struct Cache {
    enabled: bool,
    session_started_at_ms: u64,
    status: &'static str,
    samples: VecDeque<(Instant, Sample)>,
}

impl Cache {
    fn new() -> Self {
        Self {
            enabled: true,
            session_started_at_ms: timestamp_ms(),
            status: "starting",
            samples: VecDeque::with_capacity(SAMPLE_CAPACITY),
        }
    }

    fn push(&mut self, now: Instant, sample: Sample) {
        while self
            .samples
            .front()
            .is_some_and(|(time, _)| now.saturating_duration_since(*time) >= RETENTION)
            || self.samples.len() >= SAMPLE_CAPACITY
        {
            self.samples.pop_front();
        }
        self.status = if sample.status == "unavailable" {
            "unavailable"
        } else {
            "running"
        };
        self.samples.push_back((now, sample));
    }

    fn status(&self) -> &'static str {
        if self.status != "stopped"
            && self
                .samples
                .back()
                .is_some_and(|(time, _)| time.elapsed() > SAMPLING_INTERVAL * 3)
        {
            "stale"
        } else {
            self.status
        }
    }
}

#[derive(Default)]
struct Lifecycle {
    started: bool,
    stopped: bool,
    worker: Option<(mpsc::Sender<()>, JoinHandle<()>)>,
}

impl MetricsState {
    pub fn load() -> Result<Self, String> {
        Self::load_from(crate::paths::app_home().join("performance-diagnostics.json"))
    }

    fn load_from(path: PathBuf) -> Result<Self, String> {
        let preference = match std::fs::read_to_string(&path) {
            Ok(content) => serde_json::from_str::<DiagnosticsPreference>(&content)
                .map(|preference| preference.enabled)
                .map_err(|error| format!("parse diagnostics preference: {error}")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
            Err(error) => Err(format!("read diagnostics preference: {error}")),
        };
        let enabled = match preference {
            Ok(enabled) => enabled,
            Err(error) => {
                eprintln!("[metrics] {error}; diagnostics disabled");
                false
            }
        };
        let mut state = Self::empty();
        state.preference_path = Some(path);
        {
            let mut cache = state
                .cache
                .lock()
                .map_err(|_| "metrics cache unavailable")?;
            cache.enabled = enabled;
            cache.status = if enabled { "starting" } else { "disabled" };
        }
        if enabled {
            let _ = state.start_collector();
        }
        Ok(state)
    }

    pub fn new() -> Self {
        let state = Self::empty();
        let _ = state.start_collector();
        state
    }

    fn empty() -> Self {
        Self {
            cache: Arc::new(Mutex::new(Cache::new())),
            lifecycle: Mutex::new(Lifecycle::default()),
            transition: Mutex::new(()),
            preference_path: None,
        }
    }

    fn start_collector(&self) -> Result<bool, String> {
        let mut collector = Collector::new();
        self.start_sampler(SAMPLING_INTERVAL, move || collector.sample())
    }

    fn enabled(&self) -> Result<bool, String> {
        Ok(self
            .cache
            .lock()
            .map_err(|_| "metrics cache unavailable")?
            .enabled)
    }

    fn set_enabled(&self, enabled: bool, notify: impl FnOnce(bool)) -> Result<bool, String> {
        self.set_enabled_with_sampler(enabled, notify, Self::start_collector)
    }

    fn set_enabled_with_sampler(
        &self,
        enabled: bool,
        notify: impl FnOnce(bool),
        start: impl FnOnce(&Self) -> Result<bool, String>,
    ) -> Result<bool, String> {
        let _transition = self
            .transition
            .lock()
            .map_err(|_| "metrics transition unavailable")?;
        if self
            .lifecycle
            .lock()
            .map_err(|_| "metrics lifecycle unavailable")?
            .stopped
        {
            return Err("metrics sampler is stopped".into());
        }
        if let Some(path) = &self.preference_path {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|error| format!("create diagnostics preference directory: {error}"))?;
            }
            let content = serde_json::to_string(&DiagnosticsPreference { enabled })
                .map_err(|error| error.to_string())?;
            crate::settings::atomic_write(path, &content)?;
        }
        if self.enabled()? != enabled {
            self.stop_worker(false);
            {
                let mut cache = self.cache.lock().map_err(|_| "metrics cache unavailable")?;
                cache.samples.clear();
                cache.enabled = enabled;
                cache.status = if enabled { "starting" } else { "disabled" };
            }
            if enabled && start(self).is_err() {
                let mut cache = self.cache.lock().map_err(|_| "metrics cache unavailable")?;
                cache.samples.clear();
                cache.push(Instant::now(), Sample::unavailable("samplerStartFailed"));
            }
        }
        notify(enabled);
        Ok(enabled)
    }

    fn start_sampler<F>(&self, interval: Duration, mut sample: F) -> Result<bool, String>
    where
        F: FnMut() -> Sample + Send + 'static,
    {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .map_err(|_| "metrics lifecycle unavailable")?;
        if lifecycle.started || lifecycle.stopped || !self.enabled()? {
            return Ok(false);
        }
        lifecycle.started = true;
        let cache = Arc::clone(&self.cache);
        let (sender, receiver) = mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("performance-sampler".into())
            .spawn(move || loop {
                match receiver.try_recv() {
                    Ok(()) | Err(mpsc::TryRecvError::Disconnected) => break,
                    Err(mpsc::TryRecvError::Empty) => {}
                }
                let started = Instant::now();
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(&mut sample));
                let failed = result.is_err();
                let mut measurement =
                    result.unwrap_or_else(|_| Sample::unavailable("samplerPanicked"));
                measurement.sample_duration_ms = started.elapsed().as_millis() as u64;
                match cache.lock() {
                    Ok(mut cache) => cache.push(Instant::now(), measurement),
                    Err(_) => break,
                }
                if failed {
                    break;
                }
                match receiver.recv_timeout(interval) {
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    _ => break,
                }
            });
        match worker {
            Ok(worker) => {
                lifecycle.worker = Some((sender, worker));
                Ok(true)
            }
            Err(_) => {
                if let Ok(mut cache) = self.cache.lock() {
                    cache.push(Instant::now(), Sample::unavailable("samplerStartFailed"));
                }
                Err("metrics sampler could not start".into())
            }
        }
    }

    pub fn stop(&self) {
        let _transition = self
            .transition
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.stop_worker(true);
        if let Ok(mut cache) = self.cache.lock() {
            cache.status = "stopped";
        }
    }

    fn stop_worker(&self, terminal: bool) {
        let worker = {
            let mut lifecycle = self
                .lifecycle
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            lifecycle.started = terminal;
            lifecycle.stopped = terminal;
            lifecycle.worker.take()
        };
        if let Some((sender, worker)) = worker {
            let _ = sender.send(());
            let _ = worker.join();
        }
    }

    fn cached_app_metrics(&self) -> Result<AppMetrics, String> {
        let cache = self.cache.lock().map_err(|_| "metrics cache unavailable")?;
        if !cache.enabled {
            return Err("metrics diagnostics disabled".into());
        }
        if matches!(cache.status(), "stale" | "stopped") {
            return Err("metrics sampler is stale or stopped".into());
        }
        let (_, sample) = cache.samples.back().ok_or("metrics sample not ready")?;
        if sample.status == "unavailable" {
            return Err(sample.error.unwrap_or("metrics unavailable").into());
        }
        Ok(AppMetrics {
            memory_bytes: sample
                .main_memory_bytes
                .ok_or("metrics memory unavailable")?,
            cpu_percent: sample
                .main_cpu_percent
                .ok_or("metrics CPU baseline not ready")?,
        })
    }

    fn report(&self) -> Result<PerformanceDiagnostics, String> {
        let cache = self.cache.lock().map_err(|_| "metrics cache unavailable")?;
        Ok(PerformanceDiagnostics {
            schema_version: 1,
            enabled: cache.enabled,
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            logical_cpu_count: cache.samples.back().and_then(|(_, sample)| sample.logical_cpu_count),
            session_started_at_ms: cache.session_started_at_ms,
            generated_at_ms: timestamp_ms(),
            sampling_interval_ms: SAMPLING_INTERVAL.as_millis() as u64,
            retention_ms: RETENTION.as_millis() as u64,
            sample_capacity: SAMPLE_CAPACITY,
            process_limit: PROCESS_LIMIT,
            persistence: "currentSessionOnly",
            status: cache.status(),
            limitations: vec![
                "CPU percentages use accumulated CPU-millisecond deltas over monotonic elapsed time, per logical core, and may exceed 100; null is not zero.",
                "systemCpuPercent is whole-machine utilization on a 0-100 scale, unlike per-process single-core percentages; its first sample is null.",
                "System memory uses a fresh sysinfo snapshot each sample to avoid stale values. Unknown or inconsistent byte counts are null. Zero available RAM requires a nonzero used-memory reading from the same snapshot. Zero swap capacity is ambiguous without sysinfo error results and conservatively reported as null; zero usage with nonzero swap capacity is valid.",
                "swapUsedBytes is occupancy, not paging activity or a page-in/page-out rate; it cannot alone establish paging as the cause of high CPU.",
                "Only this run is retained in memory; no previous-session report is persisted.",
                "The 32-process budget reserves main plus up to two unattributed GPU and two unattributed content candidates. Remaining slots prefer descendants, then extra candidates. Unused reservations are backfilled; selection and output use stable PID ordering within each priority.",
                "WebKit name matches are discovery hints only; unattributed candidates may belong to other applications and are never app totals.",
                "Ancestry is a snapshot: reparented, short-lived and inaccessible processes may be absent; engines are generic child roles.",
                "Omission counts cover discovered matches excluded by the 32-process limit, not undiscoverable processes.",
                "sysinfo provides no per-field permission/error result; zero RSS is treated as unavailable, other silent partial refresh failures cannot be ruled out.",
                "Sampling waits 5 seconds after each collection; scheduling and collection time may extend the interval. RSS is not unique memory and must not be summed as an app footprint.",
            ],
            samples: cache.samples.iter().filter(|(time, _)| time.elapsed() < RETENTION)
                .map(|(_, sample)| sample.clone()).collect(),
        })
    }
}

impl Default for MetricsState {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for MetricsState {
    fn drop(&mut self) {
        self.stop();
    }
}

fn timestamp_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[tauri::command]
pub fn app_metrics(state: tauri::State<'_, MetricsState>) -> Result<AppMetrics, String> {
    state.cached_app_metrics()
}

#[tauri::command]
pub fn performance_diagnostics(
    state: tauri::State<'_, MetricsState>,
) -> Result<PerformanceDiagnostics, String> {
    state.report()
}

#[tauri::command]
pub fn performance_diagnostics_enabled(
    state: tauri::State<'_, MetricsState>,
) -> Result<bool, String> {
    state.enabled()
}

#[tauri::command]
pub fn performance_diagnostics_set_enabled(
    enabled: bool,
    state: tauri::State<'_, MetricsState>,
    app_state: tauri::State<'_, crate::AppState>,
) -> Result<bool, String> {
    use crate::event_sink::Emit;
    state.set_enabled(enabled, |enabled| {
        app_state.emitters.emit_json(
            "performance-diagnostics-enabled",
            if enabled {
                "{\"enabled\":true}"
            } else {
                "{\"enabled\":false}"
            },
        );
    })
}

#[cfg(test)]
mod tests;
