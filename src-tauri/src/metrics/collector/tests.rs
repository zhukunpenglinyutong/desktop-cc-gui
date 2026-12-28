use super::*;
use std::time::Duration;

fn row(pid: u32, parent: Option<u32>, name: &str) -> ProcessIdentity {
    ProcessIdentity {
        pid,
        parent,
        name: name.into(),
    }
}

#[test]
fn refresh_targets_carry_previous_samples_so_exited_pids_drop_out() {
    let targets = refresh_targets(&[1, 5, 3], &HashSet::from([3, 7]));
    assert_eq!(targets, vec![1, 3, 5, 7]);
    assert!(refresh_targets(&[], &HashSet::new()).is_empty());
}

/// Endpoint security reads "OpenProcess(VM_READ) on every new process,
/// lsass included, every 5 s" as credential-theft / injection staging,
/// and sysinfo does exactly that on Windows for `ProcessesToUpdate::All`.
/// The full-table refresh may only live in the non-Windows table reader.
#[test]
fn whole_system_refresh_never_reaches_the_windows_build() {
    let source = concat!(
        include_str!("../../metrics.rs"),
        "\n",
        include_str!("../collector.rs")
    );
    // Code only: doc comments may name the API they warn about.
    let production: String = source
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .map(|line| format!("{line}\n"))
        .collect();
    let needle = ["ProcessesToUpdate", "::All"].concat();
    let uses: Vec<_> = production.match_indices(&needle).collect();
    assert_eq!(uses.len(), 1, "full refresh must appear exactly once");
    let reader = production
        .find("#[cfg(not(windows))]\nfn process_table(")
        .expect("non-Windows process_table");
    let reader_end = reader + production[reader..].find("\n}\n").unwrap();
    assert!(
        (reader..reader_end).contains(&uses[0].0),
        "ProcessesToUpdate::All outside the non-Windows table reader"
    );
}

#[test]
fn ancestry_is_transitive_candidates_are_not_owned_and_output_is_private() {
    let rows = vec![
        row(1, None, "private-main"),
        row(2, Some(1), "secret-engine"),
        row(3, Some(2), "secret-worker"),
        row(4, Some(90), "com.apple.WebKit.GPU"),
        row(5, Some(1), "com.apple.WebKit.WebContent"),
        row(6, Some(90), "unrelated-gpu"),
        row(7, Some(90), "WebKitWebProcess"),
        row(8, Some(9), "cycle"),
        row(9, Some(8), "cycle"),
    ];
    let selection = select_processes(&rows, 1);
    assert_eq!(selection.processes.len(), 6);
    assert_eq!(selection.processes[0].role, Role::Main);
    assert!(
        selection
            .processes
            .iter()
            .find(|p| p.pid == 3)
            .unwrap()
            .attribution
            == Attribution::AppDescendant
    );
    assert!(
        selection
            .processes
            .iter()
            .find(|p| p.pid == 4)
            .unwrap()
            .attribution
            == Attribution::UnattributedCandidate
    );
    assert!(
        selection
            .processes
            .iter()
            .find(|p| p.pid == 5)
            .unwrap()
            .attribution
            == Attribution::AppDescendant
    );
    let json = serde_json::to_string(&selection.processes).unwrap();
    for secret in [
        "private-main",
        "secret-engine",
        "secret-worker",
        "WebKitWebProcess",
        "name",
        "argv",
        "env",
        "path",
    ] {
        assert!(!json.contains(secret), "{secret}");
    }
    assert!(json.contains("webkit-gpu-candidate"));
    assert!(json.contains("unattributedCandidate"));
}

#[test]
fn selection_reserves_candidates_and_counts_omissions() {
    let mut rows = vec![row(100, None, "main")];
    rows.extend((101..140).map(|pid| row(pid, Some(100), "engine")));
    rows.extend((1..11).map(|pid| row(pid, None, "com.apple.WebKit.GPU")));
    let selection = select_processes(&rows, 100);
    assert_eq!(selection.processes.len(), PROCESS_LIMIT);
    assert_eq!(selection.processes[0].pid, 100);
    assert_eq!(selection.omitted_app_process_count, 10);
    assert_eq!(selection.omitted_candidate_process_count, 8);
    assert_eq!(
        selection
            .processes
            .iter()
            .filter(|process| process.role == Role::WebkitGpuCandidate)
            .count(),
        2
    );
}

#[test]
fn selection_keeps_both_webkit_classes_when_descendants_fill_the_limit() {
    let mut rows = vec![row(100, None, "main")];
    rows.extend((101..132).map(|pid| row(pid, Some(100), "engine")));
    rows.push(row(200, None, "com.apple.WebKit.GPU"));
    rows.push(row(201, None, "com.apple.WebKit.WebContent"));
    let selection = select_processes(&rows, 100);
    assert_eq!(selection.processes.len(), PROCESS_LIMIT);
    assert_eq!(selection.processes[0].pid, 100);
    assert_eq!(selection.omitted_app_process_count, 2);
    assert_eq!(selection.omitted_candidate_process_count, 0);
    assert_eq!(
        selection
            .processes
            .iter()
            .filter(|process| process.attribution == Attribution::AppDescendant)
            .count(),
        29
    );
    for pid in [200, 201] {
        assert_eq!(
            selection
                .processes
                .iter()
                .find(|process| process.pid == pid)
                .unwrap()
                .attribution,
            Attribution::UnattributedCandidate
        );
    }
    let pids: Vec<_> = selection
        .processes
        .iter()
        .map(|process| process.pid)
        .collect();
    rows.reverse();
    assert_eq!(
        select_processes(&rows, 100)
            .processes
            .iter()
            .map(|process| process.pid)
            .collect::<Vec<_>>(),
        pids
    );
}

#[test]
fn selection_backfills_missing_candidate_classes_and_spare_descendant_slots() {
    for name in ["com.apple.WebKit.GPU", "com.apple.WebKit.WebContent"] {
        let mut rows = vec![row(100, None, "main")];
        rows.extend((101..132).map(|pid| row(pid, Some(100), "engine")));
        rows.push(row(200, None, name));
        let selection = select_processes(&rows, 100);
        assert_eq!(selection.processes.len(), PROCESS_LIMIT);
        assert_eq!(selection.omitted_app_process_count, 1);
        assert_eq!(selection.omitted_candidate_process_count, 0);
        assert_eq!(
            selection
                .processes
                .iter()
                .filter(|process| process.attribution == Attribution::AppDescendant)
                .count(),
            30
        );
        assert!(selection.processes.iter().any(|process| process.pid == 200));
    }
    let mut rows = vec![row(100, None, "main"), row(101, Some(100), "engine")];
    rows.extend((200..240).map(|pid| row(pid, None, "com.apple.WebKit.GPU")));
    let selection = select_processes(&rows, 100);
    assert_eq!(selection.processes.len(), PROCESS_LIMIT);
    assert_eq!(selection.omitted_app_process_count, 0);
    assert_eq!(selection.omitted_candidate_process_count, 10);
    assert_eq!(selection.processes.last().unwrap().pid, 229);
}

#[test]
fn selection_reserves_two_per_candidate_class_with_stable_lowest_pids() {
    let mut rows = vec![row(100, None, "main")];
    rows.extend((101..132).map(|pid| row(pid, Some(100), "engine")));
    rows.extend((200..204).map(|pid| row(pid, None, "com.apple.WebKit.GPU")));
    rows.extend((300..304).map(|pid| row(pid, None, "com.apple.WebKit.WebContent")));
    let selection = select_processes(&rows, 100);
    assert_eq!(selection.processes.len(), PROCESS_LIMIT);
    assert_eq!(selection.omitted_app_process_count, 4);
    assert_eq!(selection.omitted_candidate_process_count, 4);
    assert_eq!(
        selection
            .processes
            .iter()
            .filter(|process| process.attribution == Attribution::UnattributedCandidate)
            .map(|process| process.pid)
            .collect::<Vec<_>>(),
        vec![200, 201, 300, 301]
    );
}

#[test]
fn cpu_requires_baseline_interval_and_same_process_identity() {
    let mut tracker = CpuTracker::default();
    let now = Instant::now();
    assert_eq!(tracker.read(1, 10, 0, now), (None, CpuStatus::Baseline));
    assert_eq!(tracker.read(1, 10, 0, now), (None, CpuStatus::Baseline));
    assert_eq!(
        tracker.read(1, 10, 6250, now + Duration::from_secs(5)),
        (Some(125.0), CpuStatus::Available)
    );
    assert_eq!(
        tracker.read(1, 11, 10, now + Duration::from_secs(10)),
        (None, CpuStatus::Baseline)
    );
    assert_eq!(
        tracker.read(1, 11, 0, now + Duration::from_secs(15)),
        (None, CpuStatus::Unavailable)
    );
    assert_eq!(
        tracker.read(1, 11, 0, now + Duration::from_secs(20)),
        (None, CpuStatus::Baseline)
    );
    assert_eq!(
        tracker.read(1, 11, 0, now + Duration::from_secs(25)),
        (Some(0.0), CpuStatus::Available)
    );
    assert_eq!(
        tracker.read(1, 0, 0, now + Duration::from_secs(30)),
        (None, CpuStatus::Unavailable)
    );
}

#[test]
fn real_collector_primes_cpu_then_reports_finite_single_core_percentage() {
    if !sysinfo::IS_SUPPORTED_SYSTEM {
        return;
    }
    let mut collector = Collector::new();
    let first = collector.sample();
    assert_eq!(first.status, "available");
    assert!(first.main_memory_bytes.unwrap() > 0);
    assert_eq!(first.main_cpu_percent, None);
    assert_eq!(first.processes[0].cpu_status, CpuStatus::Baseline);
    std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL + Duration::from_millis(50));
    let second = collector.sample();
    assert_eq!(second.status, "available");
    let cpu = second.main_cpu_percent.unwrap();
    assert!(cpu.is_finite() && cpu >= 0.0);
    assert!(second.logical_cpu_count.unwrap() > 0);
    assert!(second.processes.len() <= PROCESS_LIMIT);
    for process in collector.system.processes().values() {
        assert!(process.cmd().is_empty());
        assert!(process.environ().is_empty());
        assert!(process.exe().is_none());
        assert!(process.cwd().is_none());
        assert!(process.root().is_none());
    }
}

#[test]
fn missing_main_is_unavailable_and_discards_cpu_baselines() {
    let mut collector = Collector::new();
    collector.main_pid = u32::MAX;
    let sample = collector.sample();
    assert_eq!(sample.status, "unavailable");
    assert!(sample.error.is_some());
    assert!(sample.main_cpu_percent.is_none());
    assert!(collector.cpu.previous.is_empty());
}
