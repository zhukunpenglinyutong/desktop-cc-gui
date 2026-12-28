use super::{
    lock,
    trust::{extract_launch_token, TokenCapture},
};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
/// Bytes of spawned-host stdout+stderr kept for error reporting.
const RING_CAP: usize = 8192;
/// Per-process stdout+stderr log files of spawned hosts, under the app home:
/// `~/.ccgui-next/dsh-host-logs/dsh-host-<epoch>.log`. The in-memory ring above
/// dies with the process, and a host that is killed mid-turn (app exit tears
/// down its kill-on-close job, `dsh_host_stop`, or an outside kill) leaves no
/// other trace of why a turn was cut — which is exactly the case this file
/// exists for. The newest `LOG_KEEP_RUNS` files survive; older runs are dropped
/// on the next spawn.
const LOG_DIR: &str = "dsh-host-logs";
/// Rotate one log file at this size so a wedged or chatty host cannot grow it
/// without bound. The rotated copy keeps the last window before rotation.
const LOG_MAX_BYTES: u64 = 4 * 1024 * 1024;
const LOG_KEEP_SUFFIX: &str = ".1";
/// Per-run logs kept on disk, newest first by the epoch in the file name; older
/// runs are dropped on the next spawn. One log per spawn means a crash-restart
/// loop would otherwise only ever grow the directory. A run holds at most
/// `2 * LOG_MAX_BYTES` (the file plus its `.1`), so the directory stays under
/// `(LOG_KEEP_RUNS + 1) * 8 MB` — 72 MB here — while still keeping the last few
/// spawns a diagnosis wants to compare.
const LOG_KEEP_RUNS: usize = 8;
/// Persistent stdout+stderr sink for one spawned host process, one file per
/// run so the last window before a host disappears survives the process. Writes
/// are best-effort: a logging failure must never break host management, so an
/// unopenable file only disables the sink.
pub(super) struct HostLog {
    pub(super) path: PathBuf,
    file: Mutex<Option<File>>,
    /// Bytes written to `path`. Every access happens while `file`'s lock is
    /// held — that is what makes the over-budget check and the rotation atomic
    /// with respect to a second drain. Keep both inside the lock; `Relaxed` is
    /// sufficient only because the lock serializes all of them.
    written: AtomicU64,
}

impl HostLog {
    /// Log path for a run spawned at `now`, or `None` when the clock predates
    /// the epoch (in which case the spawn path skips the sink entirely).
    fn path_for(home: &Path, now: SystemTime) -> Option<PathBuf> {
        let epoch = now.duration_since(UNIX_EPOCH).ok()?.as_secs();
        Some(home.join(LOG_DIR).join(run_log_name(epoch)))
    }

    /// Open the sink at `path`, creating the directory on the way. Existing
    /// files of the same name (same-second respawn) are appended to.
    fn open(path: PathBuf) -> Arc<Self> {
        let file = path
            .parent()
            .map(std::fs::create_dir_all)
            .transpose()
            .ok()
            .flatten()
            .and_then(|()| {
                OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)
                    .ok()
            });
        if file.is_none() {
            eprintln!("[dsh] host log disabled (cannot open {})", path.display());
        }
        let written = file
            .as_ref()
            .and_then(|file| file.metadata().ok())
            .map(|meta| meta.len())
            .unwrap_or(0);
        Arc::new(Self {
            path,
            file: Mutex::new(file),
            written: AtomicU64::new(written),
        })
    }

    /// Open the sink for a run spawned now, or `None` when it cannot be named.
    pub(super) fn for_new_run() -> Option<Arc<Self>> {
        Self::for_new_run_at(&crate::paths::app_home(), SystemTime::now())
    }

    /// `for_new_run` with an injectable home and clock (tests drive a temp one).
    ///
    /// Pruning runs before the file is created, so it can never look at the run
    /// it is about to start — nor at a file a backwards clock would judge oldest
    /// and delete while we are writing into it.
    ///
    /// Boundary this does not cover: two respawns inside the same second share
    /// one file name, so two sinks with two separate locks can still rotate over
    /// each other. `ensure` is serialized and the 401 retry path waits 600 ms, so
    /// it stays a boundary rather than something worth a process-wide registry.
    fn for_new_run_at(home: &Path, now: SystemTime) -> Option<Arc<Self>> {
        let path = Self::path_for(home, now)?;
        if let Some(dir) = path.parent() {
            Self::prune_old_runs(dir, LOG_KEEP_RUNS);
        }
        Some(Self::open(path))
    }

    /// Remove all but the newest `keep` run logs in `dir`, `.1` rotations with
    /// them. Ordered by the epoch in the file name, not mtime: appends move
    /// mtime and any copy or restore rewrites it, while the name records the
    /// spawn this file exists for. Failures are ignored — a log we cannot delete
    /// (a viewer holding it open on Windows) must never fail a spawn.
    ///
    /// A run started before a clock jump backwards can be judged oldest and
    /// deleted while it is still writing. On Windows the open handle usually
    /// makes that delete fail silently, and the cost is bounded either way: the
    /// sink stays usable and the file is retried on the next spawn.
    fn prune_old_runs(dir: &Path, keep: usize) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return; // no directory yet (first run) or unreadable: nothing to prune
        };
        let mut runs: Vec<(u64, PathBuf)> = entries
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                Some((run_log_epoch(entry.file_name().to_str()?)?, path))
            })
            .collect();
        runs.sort_unstable_by(|a, b| b.0.cmp(&a.0)); // newest first
        for (_, path) in runs.into_iter().skip(keep) {
            // A dropped run's rotated sibling belongs to it; a kept run's stays.
            let _ = std::fs::remove_file(rotated_path(&path));
            let _ = std::fs::remove_file(&path);
        }
    }

    /// Append one drained line, rotating first when the file is over budget.
    pub(super) fn line(&self, line: &str) {
        self.line_capped(line, LOG_MAX_BYTES);
    }

    /// `line` with an explicit rotation budget (tests drive a small one).
    ///
    /// The over-budget check sits **inside** the write lock: stdout and stderr
    /// drain through two independent tasks into this one sink, so a check taken
    /// outside the lock let both rotate — the second archived the fresh empty
    /// file over `.1`, and the retained window (the only trace a killed host
    /// leaves) was gone. Deciding and rotating under one lock makes every
    /// rotation cost exactly one written window.
    fn line_capped(&self, line: &str, max_bytes: u64) {
        let mut guard = lock(&self.file);
        if self.written.load(Ordering::Relaxed) > max_bytes {
            self.rotate_locked(&mut guard);
        }
        let Some(file) = guard.as_mut() else {
            return;
        };
        if file.write_all(line.as_bytes()).is_err() || file.flush().is_err() {
            // A full or removed volume disables the sink rather than retrying
            // every line for the lifetime of the host.
            eprintln!("[dsh] host log write failed; sink disabled");
            *guard = None;
            return;
        }
        self.written.fetch_add(line.len() as u64, Ordering::Relaxed);
    }

    /// Move the current file aside as `<path>.1` (replacing the previous
    /// rotation) and continue in a fresh one. The caller already holds the write
    /// lock — that is what stops a second drain from rotating the file this one
    /// just created.
    fn rotate_locked(&self, guard: &mut Option<File>) {
        *guard = None;
        let _ = std::fs::rename(&self.path, rotated_path(&self.path));
        *guard = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .ok();
        self.written.store(0, Ordering::Relaxed);
    }
}

/// `<file>.1`: where a rotation parks the previous window. Rotation and pruning
/// share it, so changing the name shape cannot leave rotated copies behind.
fn rotated_path(path: &Path) -> PathBuf {
    path.with_extension(format!(
        "{}{LOG_KEEP_SUFFIX}",
        path.extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or("log")
    ))
}

/// Run-log file name (`dsh-host-<epoch>.log`) and the parse back to its spawn
/// epoch: naming and pruning share one judgement so they cannot drift apart.
fn run_log_name(epoch: u64) -> String {
    format!("dsh-host-{epoch}.log")
}

fn run_log_epoch(name: &str) -> Option<u64> {
    name.strip_prefix("dsh-host-")?
        .strip_suffix(".log")?
        .parse()
        .ok()
}

/// 一行 host 输出在落盘前是否要脱敏：启动令牌行换成固定标记。识别器复用
/// `extract_launch_token`（同一份判据），不新增解析规则——令牌能换取 host 的
/// auth cookie，而内存 ring 随进程消失，落盘会让凭据留在磁盘上。
fn loggable_line(line: &str) -> &str {
    if extract_launch_token(line).is_some() {
        "=== [redacted] launch token line ===\n"
    } else {
        line
    }
}

/// Drain a long-lived child's stream into the last-RING_CAP-bytes ring,
/// feeding each line to the launch-token capture when one is attached and to
/// the per-run log file when one could be opened.
pub(super) fn spawn_ring_drain<R: AsyncRead + Unpin + Send + 'static>(
    pipe: R,
    buf: Arc<Mutex<String>>,
    capture: Option<Arc<TokenCapture>>,
    log: Option<Arc<HostLog>>,
) {
    tokio::spawn(async move {
        let mut reader = BufReader::new(pipe);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if let Some(log) = &log {
                        log.line(loggable_line(&line));
                    }
                    append_to_ring(&buf, &line);
                    if let Some(capture) = &capture {
                        capture.capture(&line).await;
                    }
                }
            }
        }
    });
}

fn append_to_ring(buf: &Mutex<String>, line: &str) {
    let mut guard = lock(buf);
    guard.push_str(line);
    if guard.len() > RING_CAP {
        // Drop whole old lines: truncating in the middle of a URL could
        // strip the query key and leak the token suffix into diagnostics.
        let mut start = guard.len() - RING_CAP;
        while !guard.is_char_boundary(start) {
            start += 1;
        }
        if !guard[..start].ends_with('\n') {
            start += guard[start..]
                .find('\n')
                .map_or(guard.len() - start, |end| end + 1);
        }
        guard.drain(..start);
    }
}

pub(super) fn startup_output(buf: &Mutex<String>) -> String {
    ring_snapshot(buf)
        .split_inclusive('\n')
        .map(loggable_line)
        .collect::<String>()
        .trim()
        .to_string()
}

fn ring_snapshot(buf: &Mutex<String>) -> String {
    lock(buf).trim().to_string()
}

#[cfg(test)]
mod tests;
