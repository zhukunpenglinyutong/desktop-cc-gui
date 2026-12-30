//! Native sampling and CPU baselines. Selection is independent of OS reads.

use super::{Attribution, CpuStatus, ProcessSample, Role, Sample, PROCESS_LIMIT};
use std::collections::{HashMap, HashSet};
use std::time::Instant;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

#[cfg(test)]
mod tests;
struct ProcessIdentity {
    pid: u32,
    parent: Option<u32>,
    name: String,
}

struct Selection {
    processes: Vec<ProcessSample>,
    omitted_app_process_count: usize,
    omitted_candidate_process_count: usize,
}

fn candidate_role(name: &str) -> Role {
    match name {
        "com.apple.WebKit.GPU" | "WebKitGPUProcess" => Role::WebkitGpuCandidate,
        "com.apple.WebKit.WebContent" | "WebKitWebProcess" | "WebKitWebProces" => {
            Role::WebkitContentCandidate
        }
        _ => Role::Other,
    }
}

fn owned_processes(rows: &[ProcessIdentity], main_pid: u32) -> HashSet<u32> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for row in rows {
        if let Some(parent) = row.parent {
            children.entry(parent).or_default().push(row.pid);
        }
    }
    let mut owned = HashSet::from([main_pid]);
    let mut pending = vec![main_pid];
    while let Some(parent) = pending.pop() {
        if let Some(children) = children.get(&parent) {
            for &child in children {
                if owned.insert(child) {
                    pending.push(child);
                }
            }
        }
    }
    owned
}

fn select_processes(rows: &[ProcessIdentity], main_pid: u32) -> Selection {
    let owned = owned_processes(rows, main_pid);
    let mut matches: Vec<_> = rows
        .iter()
        .filter_map(|row| {
            let candidate = candidate_role(&row.name);
            let (priority, role, attribution) = if row.pid == main_pid {
                (0, Role::Main, Attribution::Main)
            } else if owned.contains(&row.pid) {
                (1, Role::Child, Attribution::AppDescendant)
            } else if candidate != Role::Other {
                (2, candidate, Attribution::UnattributedCandidate)
            } else {
                return None;
            };
            Some((
                priority,
                ProcessSample {
                    pid: row.pid,
                    role,
                    attribution,
                    memory_bytes: None,
                    cpu_percent: None,
                    cpu_status: CpuStatus::Unavailable,
                },
            ))
        })
        .collect();
    matches.sort_unstable_by_key(|(priority, process)| (*priority, process.pid));
    let mut selected = HashSet::with_capacity(PROCESS_LIMIT);
    for role in [Role::WebkitGpuCandidate, Role::WebkitContentCandidate] {
        for (_, process) in matches
            .iter()
            .filter(|(_, process)| process.role == role)
            .take(2)
        {
            selected.insert(process.pid);
        }
    }
    for (_, process) in &matches {
        if selected.len() >= PROCESS_LIMIT {
            break;
        }
        selected.insert(process.pid);
    }
    let omitted = matches
        .iter()
        .filter(|(_, process)| !selected.contains(&process.pid));
    let omitted_app_process_count = omitted
        .clone()
        .filter(|(priority, _)| *priority < 2)
        .count();
    let omitted_candidate_process_count = omitted.filter(|(priority, _)| *priority == 2).count();
    Selection {
        processes: matches
            .into_iter()
            .filter(|(_, process)| selected.contains(&process.pid))
            .map(|(_, process)| process)
            .collect(),
        omitted_app_process_count,
        omitted_candidate_process_count,
    }
}

#[derive(Default)]
struct CpuTracker {
    previous: HashMap<u32, (u64, u64, Instant)>,
}

impl CpuTracker {
    fn read(
        &mut self,
        pid: u32,
        start_time: u64,
        cpu_ms: u64,
        now: Instant,
    ) -> (Option<f32>, CpuStatus) {
        if start_time == 0 {
            self.previous.remove(&pid);
            return (None, CpuStatus::Unavailable);
        }
        match self.previous.insert(pid, (start_time, cpu_ms, now)) {
            Some((previous_start, previous_cpu_ms, _))
                if previous_start == start_time && cpu_ms < previous_cpu_ms =>
            {
                self.previous.remove(&pid);
                (None, CpuStatus::Unavailable)
            }
            Some((previous_start, previous_cpu_ms, previous_time))
                if previous_start == start_time
                    && now.saturating_duration_since(previous_time)
                        >= sysinfo::MINIMUM_CPU_UPDATE_INTERVAL =>
            {
                let elapsed_ms = now.duration_since(previous_time).as_secs_f64() * 1000.0;
                let percent = (cpu_ms - previous_cpu_ms) as f64 / elapsed_ms * 100.0;
                (Some(percent as f32), CpuStatus::Available)
            }
            _ => (None, CpuStatus::Baseline),
        }
    }
}

/// Pids refreshed for memory/CPU: this round's selection plus last round's,
/// sorted and deduplicated. A pid that left the selection (exited, or pushed
/// out by the limit) rides along once so sysinfo's `remove_dead_processes`
/// drops it — `ProcessesToUpdate::Some` only ever prunes listed pids.
fn refresh_targets(selected: &[u32], previous: &HashSet<u32>) -> Vec<u32> {
    let mut targets: Vec<u32> = selected.iter().chain(previous).copied().collect();
    targets.sort_unstable();
    targets.dedup();
    targets
}

/// Process table rows (pid, parent, name) used only to work out which
/// processes are ours.
///
/// Windows: a Toolhelp snapshot lists pid / parent / exe name without
/// opening any process. sysinfo's `ProcessesToUpdate::All` instead calls
/// `OpenProcess(QUERY_INFORMATION | VM_READ)` on every new process on the
/// machine — lsass included — every sample, which endpoint security reads
/// as credential-theft / injection staging. Handles are opened only for the
/// selected (own) pids in the second, `ProcessesToUpdate::Some` refresh.
#[cfg(windows)]
fn process_table(_system: &mut System) -> Option<Vec<ProcessIdentity>> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.ok()?;
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut rows = Vec::new();
    let mut more = unsafe { Process32FirstW(snapshot, &mut entry) }.is_ok();
    while more {
        let len = entry
            .szExeFile
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(entry.szExeFile.len());
        rows.push(ProcessIdentity {
            pid: entry.th32ProcessID,
            parent: (entry.th32ParentProcessID != 0).then_some(entry.th32ParentProcessID),
            name: String::from_utf16_lossy(&entry.szExeFile[..len]),
        });
        more = unsafe { Process32NextW(snapshot, &mut entry) }.is_ok();
    }
    let _ = unsafe { CloseHandle(snapshot) };
    (!rows.is_empty()).then_some(rows)
}

/// macOS / Linux: sysinfo with `ProcessRefreshKind::nothing()` reads only
/// list-level metadata (libproc process info / `/proc/<pid>/stat`) — no task
/// port, memory contents or environment of other processes. Memory and CPU
/// are read afterwards for the selected pids only.
#[cfg(not(windows))]
fn process_table(system: &mut System) -> Option<Vec<ProcessIdentity>> {
    let updated = system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().without_tasks(),
    );
    (updated > 0).then(|| {
        system
            .processes()
            .values()
            .map(|process| ProcessIdentity {
                pid: process.pid().as_u32(),
                parent: process.parent().map(|pid| pid.as_u32()),
                name: process.name().to_string_lossy().into_owned(),
            })
            .collect()
    })
}

pub(super) struct Collector {
    system: System,
    cpu: CpuTracker,
    previous_system_sample: Option<Instant>,
    main_pid: u32,
    /// Pids measured last round (see [`refresh_targets`]).
    sampled: HashSet<u32>,
}

impl Collector {
    pub(super) fn new() -> Self {
        Self {
            system: System::new(),
            cpu: CpuTracker::default(),
            previous_system_sample: None,
            main_pid: std::process::id(),
            sampled: HashSet::new(),
        }
    }

    fn record_system(&mut self, sample: &mut Sample) {
        let mut memory = System::new();
        memory.refresh_memory();
        sample.record_system_memory(
            memory.total_memory(),
            memory.available_memory(),
            memory.used_memory(),
            memory.total_swap(),
            memory.used_swap(),
        );
        let system_sample_time = Instant::now();
        self.system.refresh_cpu_usage();
        sample.logical_cpu_count = match self.system.cpus().len() {
            0 => None,
            count => Some(count),
        };
        let system_cpu = self.system.global_cpu_usage();
        if sample.logical_cpu_count.is_some()
            && system_cpu.is_finite()
            && (0.0..=100.0).contains(&system_cpu)
        {
            if self.previous_system_sample.is_some_and(|previous| {
                system_sample_time.saturating_duration_since(previous)
                    >= sysinfo::MINIMUM_CPU_UPDATE_INTERVAL
            }) {
                sample.system_cpu_percent = Some(system_cpu);
            }
            self.previous_system_sample = Some(system_sample_time);
        } else {
            self.previous_system_sample = None;
        }
    }

    fn record_processes(&mut self, sample: &mut Sample) {
        let measured_at = Instant::now();
        let mut measured = HashSet::new();
        for entry in &mut sample.processes {
            if let Some(process) = self.system.process(Pid::from_u32(entry.pid)) {
                if process.memory() > 0 {
                    entry.memory_bytes = Some(process.memory());
                    (entry.cpu_percent, entry.cpu_status) = self.cpu.read(
                        entry.pid,
                        process.start_time(),
                        process.accumulated_cpu_time(),
                        measured_at,
                    );
                    measured.insert(entry.pid);
                }
            }
            if entry.pid == self.main_pid {
                sample.main_memory_bytes = entry.memory_bytes;
                sample.main_cpu_percent = entry.cpu_percent;
            }
        }
        self.cpu.previous.retain(|pid, _| measured.contains(pid));
    }

    pub(super) fn sample(&mut self) -> Sample {
        let mut sample = Sample::unavailable("processRefreshFailed");
        if !sysinfo::IS_SUPPORTED_SYSTEM {
            sample.error = Some("unsupportedSystem");
            return sample;
        }
        self.record_system(&mut sample);
        let Some(rows) = process_table(&mut self.system)
            .filter(|rows| rows.iter().any(|row| row.pid == self.main_pid))
        else {
            self.cpu.previous.clear();
            return sample;
        };
        let selection = select_processes(&rows, self.main_pid);
        let selected: Vec<u32> = selection
            .processes
            .iter()
            .map(|process| process.pid)
            .collect();
        let pids: Vec<_> = refresh_targets(&selected, &self.sampled)
            .into_iter()
            .map(Pid::from_u32)
            .collect();
        self.sampled = selected.into_iter().collect();
        let updated = self.system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&pids),
            true,
            ProcessRefreshKind::nothing()
                .without_tasks()
                .with_memory()
                .with_cpu(),
        );
        sample.omitted_app_process_count = selection.omitted_app_process_count;
        sample.omitted_candidate_process_count = selection.omitted_candidate_process_count;
        if updated == 0 {
            self.cpu.previous.clear();
            return sample;
        }
        sample.processes = selection.processes;
        self.record_processes(&mut sample);
        if sample.main_memory_bytes.is_some() {
            sample.status = "available";
            sample.error = None;
        } else {
            sample.error = Some("mainProcessUnavailable");
        }
        sample
    }
}
