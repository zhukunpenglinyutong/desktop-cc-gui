use super::*;

impl ProcessRegistry {
    /// Kill one entry (pid-reuse guarded). Returns false when the child was
    /// already reaped — nothing left to signal. Virtual runs (no child) only
    /// raise the killed flag: the transport task observes it on its next
    /// loop tick, cancels the host-side turn, and settles the turn itself.
    fn kill_entry(
        child: Option<&Arc<TokioMutex<tokio::process::Child>>>,
        pid: u32,
        killed: &Arc<std::sync::atomic::AtomicBool>,
    ) -> bool {
        killed.store(true, std::sync::atomic::Ordering::SeqCst);
        let Some(child) = child else {
            return true;
        };
        if let Ok(mut guard) = child.try_lock() {
            // Pid-reuse guard: a reaped child's pid may already belong to
            // someone else — never signal a group we no longer own.
            match guard.try_wait() {
                Ok(Some(_)) => false,
                _ => {
                    kill_process_group(pid);
                    let _ = guard.start_kill();
                    true
                }
            }
        } else {
            // The runner holds the lock only while reaping post-EOF; that
            // window is tiny and the kill flag already settles the turn.
            kill_process_group(pid);
            true
        }
    }

    /// Kill **every** entry matching `key`: the map key (native session id or
    /// run id) and the recorded run id both match. One session resumed into
    /// several parallel runs must all die on a single stop, or the survivors
    /// keep streaming and fight the next run over the session file.
    pub fn kill(self: &Arc<Self>, key: &str) -> bool {
        let entries = match self.0.lock() {
            Ok(map) => {
                let mut idle = self.4.lock().unwrap_or_else(|e| e.into_inner());
                let parked = idle.iter_mut().filter_map(|(session, process)| {
                    if session != key && process.entry.run_id != key {
                        return None;
                    }
                    process.resume.take();
                    Some(&process.entry)
                });
                let predictions = self.6.lock().unwrap_or_else(|e| e.into_inner());
                let predicted = predictions.values().filter_map(|parked| {
                    if parked.entry.run_id == key || parked.session_id.as_deref() == Some(key) {
                        Some(&parked.entry)
                    } else {
                        None
                    }
                });
                let mut seen_pids = std::collections::HashSet::new();
                map.iter()
                    .filter(|(k, e)| *k == key || e.run_id == key)
                    .map(|(_, entry)| entry)
                    .chain(parked)
                    .chain(predicted)
                    .filter(|entry| {
                        // A parked child may be handing off to a pid-0 reservation.
                        // Mark both before releasing the registry locks.
                        entry
                            .killed
                            .store(true, std::sync::atomic::Ordering::SeqCst);
                        seen_pids.insert(entry.pid)
                    })
                    .cloned()
                    .collect()
            }
            Err(_) => Vec::new(),
        };
        self.kill_entries(entries)
    }

    pub(super) fn kill_entries(self: &Arc<Self>, entries: Vec<ChildEntry>) -> bool {
        // No Iterator::any here: it short-circuits on the first true, which
        // would leave every later parallel run alive — the exact bug this
        // aggregate kill exists to fix.
        let mut killed_any = false;
        for entry in &entries {
            killed_any |= Self::kill_entry(entry.child.as_ref(), entry.pid, &entry.killed);
        }
        // Backstop for a child that ignores SIGKILL (uninterruptible
        // sleep): its reader parks on wait() after EOF, pinning the Arcs it
        // owns. Abort it after a grace long enough for a healthy settle
        // (kill → EOF → wait → terminal event, milliseconds in practice) —
        // on an already-finished task abort is a no-op, so normal stop
        // semantics are unchanged. kill() only runs inside a runtime
        // (spawn_blocking callers), so tokio::spawn is safe here.
        for entry in entries {
            if let Some(handle) = entry.reader_abort.get() {
                let handle = handle.clone();
                // The abort skips the reader's own remove_if_pid cleanup:
                // drain the run's entries here or its slots stay pinned
                // until app exit. On a healthy settle this is a no-op.
                let registry = Arc::clone(self);
                let run_id = entry.run_id;
                let pid = entry.pid;
                tokio::spawn(async move {
                    tokio::time::sleep(READER_SETTLE_GRACE).await;
                    handle.abort();
                    registry.remove_run_if_pid(&run_id, pid);
                });
            }
        }
        killed_any
    }

    /// EOF 宽限期结束后只处理原来的预测实例，正常退出或已经换代时直接返回。
    pub(crate) fn stop_prediction_if_current(self: &Arc<Self>, entry: ChildEntry) {
        if self
            .prediction(&entry.run_id)
            .is_some_and(|current| Arc::ptr_eq(&current.killed, &entry.killed))
        {
            self.kill_entries(vec![entry]);
        }
    }

    pub fn kill_all(&self) {
        // Blocking lock on the teardown path: skipping children because the
        // lock was briefly contended would leak engine processes.
        let mut entries: Vec<ChildEntry> = {
            let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
            let mut idle = self.4.lock().unwrap_or_else(|e| e.into_inner());
            for entry in map.values() {
                entry
                    .killed
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
            let mut predictions = self.6.lock().unwrap_or_else(|e| e.into_inner());
            map.drain()
                .map(|(_, entry)| entry)
                .chain(idle.drain().map(|(_, process)| process.entry))
                .chain(predictions.drain().map(|(_, parked)| parked.entry))
                .collect()
        };
        // rekey keys one child under BOTH its session id and run id:
        // de-duplicate by pid or the sweep signals the same process group
        // twice (a second, doomed taskkill on Windows).
        entries.sort_by_key(|e| e.pid);
        entries.dedup_by_key(|e| e.pid);
        for entry in entries {
            entry
                .killed
                .store(true, std::sync::atomic::Ordering::SeqCst);
            // Virtual runs own no process group; their task aborts below/via
            // the abort handle.
            if let Some(child) = entry.child.as_ref() {
                kill_process_group(entry.pid);
                if let Ok(mut guard) = child.try_lock() {
                    let _ = guard.start_kill();
                }
            }
            // Teardown: abort the reader outright so it drops its
            // registry/sink Arcs now instead of parking on wait() past
            // exit. Settle events would go nowhere anyway (the window is
            // being destroyed).
            if let Some(handle) = entry.reader_abort.get() {
                handle.abort();
            }
        }
    }
}

impl Drop for ProcessRegistry {
    fn drop(&mut self) {
        // &mut self makes locking unnecessary; poisoning must not skip the
        // kill sweep either (a panicked run leaves live children).
        let map = self.0.get_mut().unwrap_or_else(|e| e.into_inner());
        let idle = self.4.get_mut().unwrap_or_else(|e| e.into_inner());
        let predictions = self.6.get_mut().unwrap_or_else(|e| e.into_inner());
        let mut entries: Vec<ChildEntry> = map
            .drain()
            .map(|(_, entry)| entry)
            .chain(idle.drain().map(|(_, process)| process.entry))
            .chain(predictions.drain().map(|(_, parked)| parked.entry))
            .collect();
        // Same double-keying as kill_all: signal each process group once.
        entries.sort_by_key(|e| e.pid);
        entries.dedup_by_key(|e| e.pid);
        for entry in entries {
            entry
                .killed
                .store(true, std::sync::atomic::Ordering::SeqCst);
            // Virtual runs own no process group; their task aborts below/via
            // the abort handle.
            if let Some(child) = entry.child.as_ref() {
                kill_process_group(entry.pid);
                if let Ok(mut guard) = child.try_lock() {
                    let _ = guard.start_kill();
                }
            }
        }
    }
}

/// SIGKILL the child's whole process group (spawn used `process_group(0)`,
/// so pgid == pid). Grandchildren holding the stdout pipe die too, which is
/// what lets the reader task observe EOF and drain the registry.
#[cfg(unix)]
pub(crate) fn kill_process_group(pid: u32) {
    // SAFETY: kill with a negated pgid signals the group; no memory touched.
    unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
}

/// Windows has no process groups; npm CLIs spawn as `cmd /c x.cmd`, so the
/// real CLI (node/bun) is a grandchild. `taskkill /T /F` walks the tree from
/// the wrapper down.
///
/// This MUST complete before the caller terminates the direct child. It used
/// to be fire-and-forget, and `kill_entry`'s `start_kill()` killed the
/// wrapper first: by the time taskkill ran, its target pid was gone, the
/// tree walk found nothing, and the real CLI kept streaming as an orphan
/// (dangling ppid) long after the user pressed Stop. Waiting here is what
/// makes the stop button actually stop the engine.
#[cfg(not(unix))]
pub(crate) fn kill_process_group(pid: u32) {
    let mut command = std::process::Command::new("taskkill");
    command
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let Ok(mut killer) = command.spawn() else {
        return;
    };
    // Bounded: app teardown sweeps every child, and a wedged taskkill must
    // not hang the exit path. Normal completion is tens of milliseconds.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        match killer.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }
}
