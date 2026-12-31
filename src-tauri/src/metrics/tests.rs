use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn system_memory_fields_are_nullable_camel_case_bytes() {
    let mut sample = Sample::unavailable("test");
    let json = serde_json::to_value(&sample).unwrap();
    for key in [
        "systemMemoryTotalBytes",
        "systemMemoryAvailableBytes",
        "swapUsedBytes",
    ] {
        assert_eq!(json.get(key), Some(&serde_json::Value::Null));
    }
    sample.record_system_memory(8192, 2048, 6144, 4096, 1024);
    let json = serde_json::to_value(&sample).unwrap();
    assert_eq!(json["systemMemoryTotalBytes"], 8192);
    assert_eq!(json["systemMemoryAvailableBytes"], 2048);
    assert_eq!(json["swapUsedBytes"], 1024);
}

#[test]
fn system_memory_preserves_known_zero_swap_but_rejects_unknown_or_invalid_values() {
    let mut sample = Sample::unavailable("test");
    sample.record_system_memory(8192, 2048, 6144, 4096, 0);
    assert_eq!(sample.swap_used_bytes, Some(0));
    sample.record_system_memory(0, 0, 0, 0, 0);
    assert_eq!(sample.system_memory_total_bytes, None);
    assert_eq!(sample.system_memory_available_bytes, None);
    assert_eq!(sample.swap_used_bytes, None);
    sample.record_system_memory(8192, 9000, 6144, 4096, 9000);
    assert_eq!(sample.system_memory_total_bytes, Some(8192));
    assert_eq!(sample.system_memory_available_bytes, None);
    assert_eq!(sample.swap_used_bytes, None);
    sample.record_system_memory(8192, 0, 0, 0, 0);
    assert_eq!(sample.system_memory_available_bytes, None);
    assert_eq!(sample.swap_used_bytes, None);
    sample.record_system_memory(8192, 0, 8192, 4096, 0);
    assert_eq!(sample.system_memory_available_bytes, Some(0));
    assert_eq!(sample.swap_used_bytes, Some(0));
}

#[test]
fn ring_is_bounded_by_capacity_and_monotonic_age() {
    assert_eq!(RETENTION, Duration::from_secs(300));
    assert_eq!(SAMPLE_CAPACITY, 60);
    let mut cache = Cache::new(true);
    let now = Instant::now();
    for index in 0..150 {
        cache.push(
            now + Duration::from_secs(index * 5),
            Sample::unavailable("test"),
        );
    }
    assert_eq!(cache.samples.len(), SAMPLE_CAPACITY);
    cache.push(now + Duration::from_secs(1400), Sample::unavailable("test"));
    assert_eq!(cache.samples.len(), 1);
}

#[test]
fn report_expires_samples_at_five_minutes_without_another_collection() {
    let state = MetricsState::empty(true);
    state.cache.lock().unwrap().push(
        Instant::now() - Duration::from_secs(301),
        Sample::unavailable("test"),
    );
    assert!(state.report().unwrap().samples.is_empty());
    let json = serde_json::to_value(state.report().unwrap()).unwrap();
    assert_eq!(json["enabled"], true);
    assert_eq!(json["retentionMs"], 300_000);
    assert_eq!(json["sampleCapacity"], 60);
}

#[test]
fn disabled_sampling_clears_cache_stays_idle_and_reenables_with_fresh_cpu_baseline() {
    let state = MetricsState::empty(true);
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    state
        .start_sampler(Duration::from_millis(5), move || {
            count.fetch_add(1, Ordering::SeqCst);
            Sample::unavailable("test")
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while state.report().unwrap().samples.is_empty() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!state.set_enabled(false, |_| {}).unwrap());
    let stopped_calls = calls.load(Ordering::SeqCst);
    for _ in 0..10 {
        assert!(state.cached_app_metrics().is_err());
        let report = state.report().unwrap();
        assert!(!report.enabled);
        assert_eq!(report.status, "disabled");
        assert!(report.samples.is_empty());
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(calls.load(Ordering::SeqCst), stopped_calls);
    assert!(!state
        .start_sampler(Duration::from_millis(5), || panic!("disabled"))
        .unwrap());
    assert!(state.set_enabled(true, |_| {}).unwrap());
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let report = state.report().unwrap();
        if let Some(sample) = report.samples.first() {
            assert_eq!(sample.main_cpu_percent, None);
            assert_eq!(sample.system_cpu_percent, None);
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    state.stop();
    assert!(state.set_enabled(true, |_| {}).is_err());
}

#[test]
fn native_preference_defaults_off_and_survives_restart() {
    let directory = std::env::temp_dir().join(format!("ccgui-metrics-{}", uuid::Uuid::new_v4()));
    let path = directory.join("performance-diagnostics.json");
    {
        let state = MetricsState::load_from(path.clone()).unwrap();
        assert!(!state.report().unwrap().enabled);
        assert_eq!(state.report().unwrap().status, "disabled");
        assert!(state.lifecycle.lock().unwrap().worker.is_none());
        assert!(!path.exists());
        assert!(state.set_enabled(true, |_| {}).unwrap());
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(&path).unwrap())
                .unwrap(),
            serde_json::json!({"enabled": true})
        );
    }
    {
        let state = MetricsState::load_from(path.clone()).unwrap();
        assert!(state.enabled().unwrap());
        assert!(state.lifecycle.lock().unwrap().worker.is_some());
        assert!(!state.set_enabled(false, |_| {}).unwrap());
    }
    {
        let state = MetricsState::load_from(path).unwrap();
        assert_eq!(state.report().unwrap().status, "disabled");
        assert!(!state.enabled().unwrap());
        assert!(state.lifecycle.lock().unwrap().worker.is_none());
        assert!(state.cached_app_metrics().is_err());
    }
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn failed_preference_write_does_not_change_state_or_emit() {
    let path = std::env::temp_dir().join(format!("ccgui-metrics-{}", uuid::Uuid::new_v4()));
    std::fs::write(&path, "not a directory").unwrap();
    let mut state = MetricsState::empty(true);
    state.preference_path = Some(path.join("preference.json"));
    assert!(state
        .set_enabled(false, |_| panic!("must not emit on failure"))
        .is_err());
    assert!(state.enabled().unwrap());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn invalid_native_preference_starts_disabled_and_can_be_repaired() {
    let directory = std::env::temp_dir().join(format!("ccgui-metrics-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("performance-diagnostics.json");
    std::fs::write(&path, "{broken").unwrap();
    let state = MetricsState::load_from(path.clone()).unwrap();
    assert!(!state.enabled().unwrap());
    assert_eq!(state.report().unwrap().status, "disabled");
    assert!(state.lifecycle.lock().unwrap().worker.is_none());
    assert!(state.set_enabled(true, |_| {}).unwrap());
    drop(state);
    let restarted = MetricsState::load_from(path).unwrap();
    assert!(restarted.enabled().unwrap());
    drop(restarted);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn sampler_start_failure_returns_persisted_enabled_with_unavailable_report() {
    let directory = std::env::temp_dir().join(format!("ccgui-metrics-{}", uuid::Uuid::new_v4()));
    let path = directory.join("performance-diagnostics.json");
    let state = MetricsState::load_from(path.clone()).unwrap();
    state.set_enabled(false, |_| {}).unwrap();
    let mut notified = false;
    let result = state.set_enabled_with_sampler(
        true,
        |enabled| {
            notified = enabled;
            assert!(state.enabled().unwrap());
            assert_eq!(state.report().unwrap().status, "unavailable");
        },
        |_| Err("injected thread spawn failure".into()),
    );
    assert_eq!(result, Ok(true));
    assert!(notified);
    assert_eq!(
        state.report().unwrap().samples[0].error,
        Some("samplerStartFailed")
    );
    assert!(state.cached_app_metrics().is_err());
    let stored: DiagnosticsPreference =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert!(stored.enabled);
    drop(state);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn unreadable_native_preference_fails_closed_without_blocking_startup() {
    let path = std::env::temp_dir().join(format!("ccgui-metrics-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&path).unwrap();
    let state = MetricsState::load_from(path.clone()).unwrap();
    assert!(!state.enabled().unwrap());
    assert_eq!(state.report().unwrap().status, "disabled");
    assert!(state.lifecycle.lock().unwrap().worker.is_none());
    drop(state);
    std::fs::remove_dir(path).unwrap();
}

#[test]
fn disable_joins_inflight_collection_and_drops_collector_before_notifying() {
    struct DropSignal(mpsc::Sender<()>);
    impl Drop for DropSignal {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }
    let state = Arc::new(MetricsState::empty(true));
    let (started_sender, started_receiver) = mpsc::channel();
    let (release_sender, release_receiver) = mpsc::channel();
    let (dropped_sender, dropped_receiver) = mpsc::channel();
    let signal = DropSignal(dropped_sender);
    state
        .start_sampler(Duration::from_secs(60), move || {
            let _keep_alive = &signal;
            started_sender.send(()).unwrap();
            release_receiver
                .recv_timeout(Duration::from_secs(3))
                .unwrap();
            Sample::unavailable("late sample")
        })
        .unwrap();
    started_receiver
        .recv_timeout(Duration::from_secs(3))
        .unwrap();
    let toggled_state = state.clone();
    let (notified_sender, notified_receiver) = mpsc::channel();
    let disabler = std::thread::spawn(move || {
        toggled_state
            .set_enabled(false, |enabled| {
                assert!(!enabled);
                assert!(toggled_state.report().unwrap().samples.is_empty());
                dropped_receiver.try_recv().unwrap();
                notified_sender.send(()).unwrap();
            })
            .unwrap()
    });
    assert!(notified_receiver
        .recv_timeout(Duration::from_millis(20))
        .is_err());
    release_sender.send(()).unwrap();
    assert!(!disabler.join().unwrap());
    notified_receiver
        .recv_timeout(Duration::from_secs(3))
        .unwrap();
    assert!(state.report().unwrap().samples.is_empty());
}

#[test]
fn concurrent_toggles_keep_persistence_cache_and_notifications_in_order() {
    let directory = std::env::temp_dir().join(format!("ccgui-metrics-{}", uuid::Uuid::new_v4()));
    let path = directory.join("performance-diagnostics.json");
    let state = Arc::new(MetricsState::load_from(path.clone()).unwrap());
    let notifications = Arc::new(Mutex::new(Vec::new()));
    let mut workers = Vec::new();
    for enabled in [false, true, false, true, false, true] {
        let state = state.clone();
        let notifications = notifications.clone();
        let path = path.clone();
        workers.push(std::thread::spawn(move || {
            state
                .set_enabled(enabled, |actual| {
                    assert_eq!(actual, enabled);
                    assert_eq!(state.enabled().unwrap(), enabled);
                    let stored: DiagnosticsPreference =
                        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
                    assert_eq!(stored.enabled, enabled);
                    notifications.lock().unwrap().push(enabled);
                })
                .unwrap();
        }));
    }
    for worker in workers {
        worker.join().unwrap();
    }
    assert_eq!(notifications.lock().unwrap().len(), 6);
    assert_eq!(
        notifications.lock().unwrap().last().copied(),
        Some(state.enabled().unwrap())
    );
    let expected = state.enabled().unwrap();
    drop(state);
    let restarted = MetricsState::load_from(path).unwrap();
    assert_eq!(restarted.enabled().unwrap(), expected);
    drop(restarted);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn startup_cache_single_sampler_and_prompt_cleanup() {
    let state = MetricsState::empty(true);
    assert!(state.cached_app_metrics().is_err());
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    assert!(state
        .start_sampler(Duration::from_secs(60), move || {
            count.fetch_add(1, Ordering::SeqCst);
            Sample::unavailable("test")
        })
        .unwrap());
    assert!(!state
        .start_sampler(Duration::from_secs(60), || panic!("second sampler"))
        .unwrap());
    let deadline = Instant::now() + Duration::from_secs(3);
    while state.report().unwrap().samples.is_empty() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    for _ in 0..20 {
        let _ = state.cached_app_metrics();
        let _ = state.report().unwrap();
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let start = Instant::now();
    state.stop();
    assert!(start.elapsed() < Duration::from_secs(1));
    assert_eq!(state.report().unwrap().status, "stopped");
    assert!(!state
        .start_sampler(Duration::from_secs(60), || panic!("restarted"))
        .unwrap());
}

#[test]
fn cache_does_not_turn_unavailable_or_baseline_cpu_into_zero() {
    let state = MetricsState::empty(true);
    let mut sample = Sample::unavailable("processRefreshFailed");
    sample.main_memory_bytes = Some(123);
    state.cache.lock().unwrap().push(Instant::now(), sample);
    assert!(state.cached_app_metrics().is_err());
    let mut sample = Sample::unavailable("test");
    sample.status = "available";
    sample.error = None;
    sample.main_memory_bytes = Some(123);
    sample.main_cpu_percent = Some(0.0);
    state.cache.lock().unwrap().push(Instant::now(), sample);
    let metrics = state.cached_app_metrics().unwrap();
    assert_eq!(metrics.memory_bytes, 123);
    assert_eq!(metrics.cpu_percent, 0.0);
    let json = serde_json::to_value(state.report().unwrap()).unwrap();
    assert_eq!(json["persistence"], "currentSessionOnly");
    assert_eq!(json["sampleCapacity"], 60);
    assert_eq!(json["processLimit"], 32);
    assert_eq!(json["os"], std::env::consts::OS);
    assert_eq!(json["arch"], std::env::consts::ARCH);
    assert!(json.get("logicalCpuCount").is_some());
    assert!(json["samples"][0].get("systemCpuPercent").is_some());
    assert!(json["samples"][0]["mainCpuPercent"].is_null());
}

#[test]
fn background_sampling_progresses_without_any_ipc_polls_and_drop_joins() {
    let state = MetricsState::empty(true);
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let (sender, receiver) = mpsc::channel();
    state
        .start_sampler(Duration::from_millis(10), move || {
            count.fetch_add(1, Ordering::SeqCst);
            sender.send(()).unwrap();
            Sample::unavailable("test")
        })
        .unwrap();
    for _ in 0..3 {
        receiver.recv_timeout(Duration::from_secs(3)).unwrap();
    }
    drop(state);
    let finished = calls.load(Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(40));
    assert_eq!(calls.load(Ordering::SeqCst), finished);
}

#[test]
fn collection_never_holds_the_cache_lock() {
    let state = MetricsState::empty(true);
    let (started_sender, started_receiver) = mpsc::channel();
    let (release_sender, release_receiver) = mpsc::channel();
    state
        .start_sampler(Duration::from_secs(60), move || {
            started_sender.send(()).unwrap();
            release_receiver
                .recv_timeout(Duration::from_secs(3))
                .unwrap();
            Sample::unavailable("test")
        })
        .unwrap();
    started_receiver
        .recv_timeout(Duration::from_secs(3))
        .unwrap();
    let cache_is_free = state.cache.try_lock().is_ok();
    release_sender.send(()).unwrap();
    state.stop();
    assert!(cache_is_free);
}

#[test]
fn stale_cache_is_not_returned_as_live_metrics() {
    let state = MetricsState::empty(true);
    state.cache.lock().unwrap().push(
        Instant::now() - Duration::from_secs(20),
        Sample::unavailable("test"),
    );
    assert_eq!(state.report().unwrap().status, "stale");
    assert!(state.cached_app_metrics().is_err());
}

#[test]
fn sampler_panic_is_exported_as_unavailable_not_success() {
    let state = MetricsState::empty(true);
    state
        .start_sampler(Duration::from_secs(60), || panic!("test sampler failure"))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let report = state.report().unwrap();
        if let Some(sample) = report.samples.last() {
            assert_eq!(report.status, "unavailable");
            assert_eq!(sample.error, Some("samplerPanicked"));
            assert!(sample.main_cpu_percent.is_none());
            assert!(state.cached_app_metrics().is_err());
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn real_sampler_starts_only_after_opt_in_and_commands_only_read_its_cache() {
    let state = MetricsState::new();
    assert!(!state.enabled().unwrap());
    assert!(state.lifecycle.lock().unwrap().worker.is_none());
    if !sysinfo::IS_SUPPORTED_SYSTEM {
        return;
    }
    assert!(state.set_enabled(true, |_| {}).unwrap());
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let report = state.report().unwrap();
        if report.samples.len() >= 2 {
            assert_eq!(report.status, "running");
            assert_eq!(report.samples[0].main_cpu_percent, None);
            let latest = report.samples.last().unwrap();
            let serialization_started = Instant::now();
            let json = serde_json::to_string(&report).unwrap();
            let serialization_us = serialization_started.elapsed().as_micros();
            let decoded: serde_json::Value = serde_json::from_str(&json).unwrap();
            assert_eq!(decoded["schemaVersion"], 1);
            assert_eq!(decoded["os"], std::env::consts::OS);
            assert_eq!(decoded["arch"], std::env::consts::ARCH);
            assert!(decoded["samples"][0]["systemCpuPercent"].is_null());
            assert!(decoded["samples"][1]["systemCpuPercent"].is_number());
            let metrics = state.cached_app_metrics().unwrap();
            assert_eq!(Some(metrics.cpu_percent), latest.main_cpu_percent);
            assert_eq!(Some(metrics.memory_bytes), latest.main_memory_bytes);
            assert!(report.samples[1].timestamp_ms >= report.samples[0].timestamp_ms + 5000);
            eprintln!(
                "native metrics smoke: samples={}, collection_ms={:?}, selected_processes={}",
                report.samples.len(),
                report
                    .samples
                    .iter()
                    .map(|sample| sample.sample_duration_ms)
                    .collect::<Vec<_>>(),
                latest.processes.len()
            );
            eprintln!("native metrics smoke: os={}, arch={}, logical_cores={}, json_bytes={}, serialization_us={}",
                std::env::consts::OS, std::env::consts::ARCH,
                latest.logical_cpu_count.unwrap(), json.len(), serialization_us);
            for sample in &report.samples {
                assert!(sample.system_memory_total_bytes.unwrap() > 0);
                assert!(
                    sample.system_memory_available_bytes.unwrap()
                        <= sample.system_memory_total_bytes.unwrap()
                );
                eprintln!("native memory smoke: total_bytes={:?}, available_bytes={:?}, swap_used_bytes={:?}",
                    sample.system_memory_total_bytes, sample.system_memory_available_bytes, sample.swap_used_bytes);
                eprintln!("native metrics smoke: main_cpu={:?}, system_cpu={}, gpu_candidates={}, content_candidates={}, omitted_app={}, omitted_candidates={}",
                    sample.main_cpu_percent, serde_json::to_value(sample).unwrap()["systemCpuPercent"],
                    sample.processes.iter().filter(|process| process.role == Role::WebkitGpuCandidate).count(),
                    sample.processes.iter().filter(|process| process.role == Role::WebkitContentCandidate).count(),
                    sample.omitted_app_process_count, sample.omitted_candidate_process_count);
                assert!(sample
                    .processes
                    .iter()
                    .filter(|process| matches!(
                        process.role,
                        Role::WebkitGpuCandidate | Role::WebkitContentCandidate
                    ))
                    .all(|process| process.attribution == Attribution::UnattributedCandidate));
            }
            state.stop();
            assert!(state.cached_app_metrics().is_err());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "native sampler did not produce two samples"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}
