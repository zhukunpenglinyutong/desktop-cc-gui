use crate::event_sink::{BroadcastEmit, EventSink, CLI_UPDATE_PROGRESS_EVENT};
use std::future::Future;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::time::timeout;

/// Chars per streamed output line; minified progress-bar lines would
/// otherwise flood the IPC channel in one event.
const PROGRESS_LINE_CAP: usize = 1000;
/// Per-stream capture cap for run_capture/run_streaming. Callers need the
/// first line (version probes) or a failure tail — both fit in a few KB,
/// and normal npm output stays well under this. Without a cap a chatty or
/// stuck installer buffered unboundedly for up to INSTALL_TIMEOUT.
const CAPTURE_CAP_BYTES: usize = 1024 * 1024;

/// Per-run reporter: streams installer output lines to the frontend as
/// batched `cli://update-progress` events (32ms/64KB, same as terminal
/// output), so the dialog renders the install as it happens. The `run_id`
/// scopes events to one confirmed run; the frontend ignores anything else.
#[derive(Clone)]
pub(super) struct ProgressReporter {
    sink: Arc<EventSink>,
    run_id: Arc<str>,
    engine: Arc<str>,
}

impl ProgressReporter {
    pub(super) fn new(emitters: Arc<BroadcastEmit>, run_id: String, engine: String) -> Self {
        Self {
            sink: EventSink::with_name(emitters, CLI_UPDATE_PROGRESS_EVENT),
            run_id: run_id.into(),
            engine: engine.into(),
        }
    }

    /// phase: "started" | "stdout" | "stderr" | "finished"
    fn emit(&self, phase: &'static str, line: Option<String>, exit_ok: Option<bool>) {
        self.sink.push(serde_json::json!({
            "runId": self.run_id,
            "engine": self.engine,
            "phase": phase,
            "line": line,
            "exitOk": exit_ok,
        }));
    }

    fn flush(&self) {
        self.sink.flush();
    }
}

pub(super) struct ProcOutput {
    pub(super) status: Option<std::process::ExitStatus>,
    pub(super) stdout: String,
    pub(super) stderr: String,
    pub(super) timed_out: bool,
}

pub(super) async fn run_capture(
    command: &mut Command,
    limit: Duration,
) -> std::io::Result<ProcOutput> {
    run_command(command, limit, None).await
}

pub(super) async fn run_streaming(
    command: &mut Command,
    limit: Duration,
    reporter: &ProgressReporter,
) -> std::io::Result<ProcOutput> {
    run_command(command, limit, Some(reporter)).await
}

/// Version probes and installers use the same cancellation and process-tree policy.
/// Only the installer sends live progress to the dialog.
async fn run_command(
    command: &mut Command,
    limit: Duration,
    reporter: Option<&ProgressReporter>,
) -> std::io::Result<ProcOutput> {
    command
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    crate::engine::detach_from_terminal(command);
    #[cfg(windows)]
    crate::engine::hide_console(command);
    let mut child = command.spawn()?;
    let pid = child.id();
    // Kill-on-close job (Windows): the taskkill timeout path only walks a
    // live tree, so a grandchild orphaned before it ran would escape; the
    // job sweeps members whenever this guard drops — timeout or completion.
    #[cfg(windows)]
    let tree_guard = crate::engine::job::assign_kill_on_close(&child);
    if let Some(progress) = reporter {
        progress.emit("started", None, None);
    }
    let stdout = read_pipe(child.stdout.take(), reporter, "stdout");
    let stderr = read_pipe(child.stderr.take(), reporter, "stderr");
    let wait = async move {
        let (status, timed_out) = match timeout(limit, child.wait()).await {
            Ok(Ok(status)) => (Some(status), false),
            Ok(Err(e)) => return Err(e),
            Err(_) => {
                if let Some(pid) = pid {
                    crate::engine::kill_process_group(pid);
                }
                let _ = child.start_kill();
                let _ = child.wait().await;
                (None, true)
            }
        };
        // Settle sweep (unix): the group is empty on a clean exit (ESRCH); what
        // remains is a grandchild the probed CLI orphaned — kill it now.
        #[cfg(unix)]
        if let Some(pid) = pid.filter(|p| *p != 0) {
            crate::engine::kill_process_group(pid);
        }
        // Close the Windows job before waiting for EOF: an orphaned
        // grandchild can still own a write handle to either pipe.
        #[cfg(windows)]
        drop(tree_guard);
        Ok::<_, std::io::Error>((status, timed_out))
    };
    let (result, stdout, stderr) = if reporter.is_some() {
        collect_install_progress(wait, stdout, stderr).await
    } else {
        tokio::join!(wait, stdout, stderr)
    };
    if let Some(progress) = reporter {
        let success = result
            .as_ref()
            .ok()
            .and_then(|(status, _)| status.map(|s| s.success()));
        progress.emit("finished", None, success);
        progress.flush();
    }
    let (status, timed_out) = result?;
    Ok(ProcOutput {
        status,
        stdout,
        stderr,
        timed_out,
    })
}

/// Check the deadline first. Break ties between ready streams in stdout's
/// favor on every wake. Two pipes cannot recover the writer's total order.
async fn collect_install_progress<T>(
    wait: impl Future<Output = T>,
    stdout: impl Future<Output = String>,
    stderr: impl Future<Output = String>,
) -> (T, String, String) {
    tokio::join!(biased; wait, stdout, stderr)
}

async fn read_pipe<R: AsyncRead + Unpin>(
    pipe: Option<R>,
    reporter: Option<&ProgressReporter>,
    stream: &'static str,
) -> String {
    let Some(pipe) = pipe else {
        return String::new();
    };
    let Some(reporter) = reporter else {
        // Keep the first CAPTURE_CAP_BYTES + 1 bytes, then drain the rest
        // to a sink so the child never blocks on a full pipe (same
        // pattern as plugin_caps::read_stream_capped).
        let mut taken = pipe.take((CAPTURE_CAP_BYTES + 1) as u64);
        let mut bytes = Vec::new();
        let _ = taken.read_to_end(&mut bytes).await;
        let _ = tokio::io::copy(&mut taken.into_inner(), &mut tokio::io::sink()).await;
        return String::from_utf8_lossy(&bytes).into_owned();
    };
    read_progress(pipe, |line| reporter.emit(stream, Some(line), None)).await
}

/// Drain even an unterminated line without letting the line buffer grow
/// beyond the capture budget. The dialog gets the same clipped prefix.
async fn read_progress<R: AsyncRead + Unpin>(pipe: R, mut emit: impl FnMut(String)) -> String {
    let mut input = tokio::io::BufReader::new(pipe);
    let mut captured = String::new();
    let mut pending = Vec::new();
    loop {
        let Ok(data) = input.fill_buf().await else {
            break;
        };
        let eof = data.is_empty();
        if eof && pending.is_empty() {
            break;
        }
        let end = data.iter().position(|b| *b == b'\n').unwrap_or(data.len());
        let newline = end < data.len();
        let keep = end.min(CAPTURE_CAP_BYTES + 1 - pending.len());
        pending.extend_from_slice(&data[..keep]);
        input.consume(end + usize::from(newline));
        if newline || eof {
            if newline && pending.last() == Some(&b'\r') {
                pending.pop();
            }
            let line = String::from_utf8_lossy(&pending);
            if captured.len() + line.len() < CAPTURE_CAP_BYTES {
                captured.push_str(&line);
                captured.push('\n');
            }
            emit(line.chars().take(PROGRESS_LINE_CAP).collect());
            pending.clear();
        }
        // Give the other pipe a turn even during an endless line.
        if !eof && input.buffer().is_empty() {
            tokio::task::yield_now().await;
        }
    }
    captured
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ready_stdout_goes_first_but_a_long_line_yields_to_stderr() {
        let stdout = format!("start\n{}\n", "x".repeat(128 * 1024));
        let order = &std::cell::RefCell::new(Vec::new());
        // Both pipes become readable together after earlier empty polls.
        let ready = |bytes, phase| async move {
            tokio::task::yield_now().await;
            tokio::task::yield_now().await;
            read_progress(bytes, |_| order.borrow_mut().push(phase)).await
        };
        collect_install_progress(
            std::future::ready(()),
            ready(stdout.as_bytes(), "stdout"),
            ready(&b"warning\n"[..], "stderr"),
        )
        .await;
        assert_eq!(*order.borrow(), ["stdout", "stderr", "stdout"]);
    }

    #[tokio::test]
    async fn progress_drains_long_lines_and_preserves_unicode_and_final_fragments() {
        let source = format!("前🙂\r\n{}\n\n尾", "a".repeat(2 * CAPTURE_CAP_BYTES));
        let mut lines = Vec::new();
        let captured = read_progress(source.as_bytes(), |line| lines.push(line)).await;
        assert_eq!(lines, ["前🙂", &"a".repeat(PROGRESS_LINE_CAP), "", "尾"]);
        assert_eq!(captured, "前🙂\n\n尾\n");
    }

    #[tokio::test]
    async fn bad_bytes_do_not_truncate_subsequent_report_lines() {
        let mut lines = Vec::new();
        let captured = read_progress(&b"a\xff\nb\n"[..], |line| lines.push(line)).await;
        assert_eq!(lines, ["a�", "b"]);
        assert_eq!(captured, "a�\nb\n");
    }
}
