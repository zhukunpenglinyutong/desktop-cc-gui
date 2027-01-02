use std::collections::HashMap;

/// Catalog probe budget; with extension boot skipped the call lands in ~1s,
/// this is pure slow-machine headroom.
const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::engine) enum ProbeError {
    /// Subprocess exceeded `PROBE_TIMEOUT` and was terminated: callers must NOT
    /// chain fallback probes back-to-back, which multiplies startup contention.
    Timeout(String),
    /// Spawn error, non-zero exit, or unparseable output (e.g. an older binary
    /// that lacks a newer subcommand/flag): safe to try a compatibility fallback.
    Failed(String),
}

impl ProbeError {
    pub(in crate::engine) fn into_message(self) -> String {
        match self {
            Self::Timeout(msg) | Self::Failed(msg) => msg,
        }
    }
}

/// Run one catalog probe (`bin args…`) under the shared budget; stdout as
/// lossy UTF-8 on success. `probe` names the subcommand in error messages
/// ("models --json").
pub(in crate::engine) async fn run_probe_detailed(
    bin: &str,
    args: &[&str],
    probe: &str,
) -> Result<String, ProbeError> {
    run_probe_with_budget(bin, args, probe, PROBE_TIMEOUT).await
}

pub(super) async fn run_probe_with_budget(
    bin: &str,
    args: &[&str],
    probe: &str,
    budget: std::time::Duration,
) -> Result<String, ProbeError> {
    run_probe_with_env_budget(bin, args, probe, &[], None, budget).await
}

pub(in crate::engine) async fn run_probe_with_env(
    bin: &str,
    args: &[&str],
    probe: &str,
    remove_env: &[&str],
    set_env: Option<&HashMap<String, String>>,
) -> Result<String, String> {
    run_probe_with_env_budget(bin, args, probe, remove_env, set_env, PROBE_TIMEOUT)
        .await
        .map_err(ProbeError::into_message)
}

pub(in crate::engine) async fn run_probe_with_env_budget(
    bin: &str,
    args: &[&str],
    probe: &str,
    remove_env: &[&str],
    set_env: Option<&HashMap<String, String>>,
    budget: std::time::Duration,
) -> Result<String, ProbeError> {
    use tokio::io::AsyncReadExt;
    let mut cmd = crate::engine::command_for_binary(bin);
    for arg in args {
        cmd.arg(arg);
    }
    for key in remove_env {
        cmd.env_remove(key);
    }
    if let Some(env) = set_env {
        for (key, value) in env {
            cmd.env(key, value);
        }
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        // A timed-out probe must not outlive its budget: kill_on_drop kills the
        // direct child handle, and the job/process-group guard below sweeps any
        // grandchildren (Windows `.cmd` shims / Bun native workers).
        .kill_on_drop(true);
    #[cfg(unix)]
    crate::engine::detach_from_terminal(&mut cmd);
    #[cfg(windows)]
    crate::engine::hide_console(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| ProbeError::Failed(format!("failed to run {bin}: {e}")))?;
    let pid = child.id();
    #[cfg(windows)]
    let tree_guard = crate::engine::job::assign_kill_on_close(&child);
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let mut stdout_bytes = Vec::new();
    // Exit AND pipe EOF share one budget: a background grandchild that
    // inherited stdout keeps the pipe open after the CLI exits, and an
    // unbounded read would park the picker for as long as it lives.
    let outcome = tokio::time::timeout(budget, async {
        let read_stdout = async {
            if let Some(s) = stdout_pipe.as_mut() {
                let _ = s.read_to_end(&mut stdout_bytes).await;
            }
        };
        // Drain stderr too so a chatty CLI never blocks on a full pipe.
        let read_stderr = async {
            if let Some(s) = stderr_pipe.as_mut() {
                let mut sink = Vec::new();
                let _ = s.read_to_end(&mut sink).await;
            }
        };
        let (status, (), ()) = tokio::join!(child.wait(), read_stdout, read_stderr);
        status
    })
    .await;
    let status = match outcome {
        Ok(Ok(status)) => status,
        Ok(Err(e)) => return Err(ProbeError::Failed(format!("failed to run {bin}: {e}"))),
        Err(_) => {
            // Tear down the whole process tree BEFORE dropping `child`
            // (whose `kill_on_drop` terminates only the direct child): on
            // Windows without a Job Object, `taskkill /T` must walk the tree
            // while the root pid is still alive (see registry::kill_process_group).
            #[cfg(unix)]
            if let Some(pid) = pid {
                crate::engine::kill_process_group(pid);
            }
            #[cfg(windows)]
            {
                let had_job = tree_guard.is_some();
                drop(tree_guard);
                if !had_job {
                    if let Some(pid) = pid {
                        let _ = tokio::task::spawn_blocking(move || {
                            crate::engine::kill_process_group(pid)
                        })
                        .await;
                    }
                }
            }
            let _ = child.start_kill();
            return Err(ProbeError::Timeout(format!("{bin} {probe} timed out")));
        }
    };
    if !status.success() {
        return Err(ProbeError::Failed(format!(
            "{bin} {probe} exited with {status}"
        )));
    }
    Ok(String::from_utf8_lossy(&stdout_bytes).to_string())
}

pub(in crate::engine) async fn run_probe(
    bin: &str,
    args: &[&str],
    probe: &str,
) -> Result<String, String> {
    run_probe_detailed(bin, args, probe)
        .await
        .map_err(ProbeError::into_message)
}
