use crate::event_sink::{BroadcastEmit, EventSink, CLI_UPDATE_PROGRESS_EVENT};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::task::JoinHandle;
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

pub(super) async fn run_capture(command: &mut Command, limit: Duration) -> std::io::Result<ProcOutput> {
    run_process(command, limit, None).await
}

#[cfg(unix)]
struct ProbeGroup(u32);

#[cfg(unix)]
impl Drop for ProbeGroup {
    fn drop(&mut self) {
        crate::engine::kill_process_group(self.0);
    }
}

/// Probes and streamed installs must settle their entire tree before waiting
/// for EOF, even if the parent exits first or the caller drops the future.
async fn run_process(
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
    command.process_group(0);
    #[cfg(windows)]
    crate::engine::hide_console(command);
    let mut child = command.spawn()?;
    #[cfg(windows)]
    let tree_guard = crate::engine::job::assign_kill_on_close(&child);
    #[cfg(unix)]
    let tree_guard = child.id().filter(|pid| *pid > 1).map(ProbeGroup);
    if let Some(reporter) = reporter {
        reporter.emit("started", None, None);
    }
    let stdout = child.stdout.take().map(|pipe| match reporter {
        Some(r) => spawn_read_lines(pipe, r.clone(), "stdout"),
        None => spawn_read_all(pipe),
    });
    let stderr = child.stderr.take().map(|pipe| match reporter {
        Some(r) => spawn_read_lines(pipe, r.clone(), "stderr"),
        None => spawn_read_all(pipe),
    });
    let waited = timeout(limit, child.wait()).await;
    let timed_out = waited.is_err();
    let completed = matches!(waited, Ok(Ok(_)));
    #[cfg(windows)]
    if !completed && tree_guard.is_none() {
        if let Some(pid) = child.id() {
            crate::engine::kill_process_group(pid);
        }
    }
    drop(tree_guard);
    if !completed {
        // A failure to terminate must not turn the deadline into another
        // unlimited wait. kill_on_drop remains armed until the child exits.
        if let Err(error) = child.start_kill() {
            eprintln!("[cli] direct child termination failed: {error}");
        }
        if !matches!(
            timeout(Duration::from_secs(3), child.wait()).await,
            Ok(Ok(_))
        ) {
            eprintln!("[cli] child reap failed or exceeded its deadline");
        }
    }
    let (stdout, stderr) = tokio::join!(finish_pipe(stdout), finish_pipe(stderr));
    if let Some(reporter) = reporter {
        let success = matches!(&waited, Ok(Ok(status)) if status.success())
            && stdout.is_ok()
            && stderr.is_ok();
        reporter.emit("finished", None, Some(success));
        reporter.flush();
    }
    let status = waited.ok().transpose()?;
    // A pipe held open by a detached descendant is a failure even after a
    // zero exit. Preserve a preceding process timeout as the primary cause.
    let capture = |result: std::io::Result<String>| {
        result.map_err(|error| {
            if timed_out {
                std::io::Error::new(std::io::ErrorKind::TimedOut, error)
            } else {
                error
            }
        })
    };
    Ok(ProcOutput {
        status,
        stdout: capture(stdout)?,
        stderr: capture(stderr)?,
        timed_out,
    })
}

type PipeReader = JoinHandle<std::io::Result<String>>;

// Never wait indefinitely for an inherited handle, even if tree assignment
// failed or a descendant left the original process group.
async fn finish_pipe(reader: Option<PipeReader>) -> std::io::Result<String> {
    let mut reader = reader.ok_or_else(|| std::io::Error::other("missing child pipe"))?;
    match timeout(Duration::from_secs(3), &mut reader).await {
        Ok(joined) => joined.map_err(std::io::Error::other)?,
        Err(_) => {
            reader.abort();
            Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "child output did not close",
            ))
        }
    }
}

fn spawn_read_all<R: AsyncRead + Unpin + Send + 'static>(pipe: R) -> PipeReader {
    tokio::spawn(async move {
        // Keep the first CAPTURE_CAP_BYTES + 1 bytes, then drain the rest
        // to a sink so the child never blocks on a full pipe (same
        // pattern as plugin_caps::read_stream_capped).
        let mut taken = pipe.take((CAPTURE_CAP_BYTES + 1) as u64);
        let mut bytes = Vec::new();
        taken.read_to_end(&mut bytes).await?;
        tokio::io::copy(&mut taken.into_inner(), &mut tokio::io::sink()).await?;
        if bytes.len() > CAPTURE_CAP_BYTES {
            return Err(std::io::Error::other("CLI probe output exceeded its limit"));
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    })
}
pub(super) async fn run_streaming(
    command: &mut Command,
    limit: Duration,
    reporter: &ProgressReporter,
) -> std::io::Result<ProcOutput> {
    run_process(command, limit, Some(reporter)).await
}

/// Bound even a newline-free line and keep draining past invalid UTF-8.
/// npm can mix Windows code-page diagnostics with UTF-8 progress output.
fn spawn_read_lines<R: AsyncRead + Unpin + Send + 'static>(
    pipe: R,
    reporter: ProgressReporter,
    stream: &'static str,
) -> PipeReader {
    tokio::spawn(async move {
        let mut tail = Vec::new();
        read_progress(pipe, |line| reporter.emit(stream, Some(line), None), &mut tail).await?;
        Ok(String::from_utf8_lossy(&tail).into_owned())
    })
}

/// Drain even an unterminated line without letting the line buffer grow
/// beyond the capture budget. The dialog gets the same clipped prefix.
async fn read_progress<R: AsyncRead + Unpin>(pipe: R, mut emit: impl FnMut(String), tail: &mut Vec<u8>) -> std::io::Result<String> {
    let mut input = tokio::io::BufReader::new(pipe);
    let mut captured = String::new();
    let mut pending = Vec::new();
    loop {
        let data = input.fill_buf().await?;
        let eof = data.is_empty();
        if eof && pending.is_empty() {
            break;
        }
        let end = data.iter().position(|b| *b == b'\n').unwrap_or(data.len());
        let newline = end < data.len();
        let keep = end.min(CAPTURE_CAP_BYTES + 1 - pending.len());
        pending.extend_from_slice(&data[..keep]);
        let consumed = end + usize::from(newline);
        if tail.len() + consumed > CAPTURE_CAP_BYTES {
            tail.drain(..CAPTURE_CAP_BYTES / 2);
        }
        tail.extend_from_slice(&data[..consumed]);
        input.consume(consumed);
        if !newline && !eof {
            continue;
        }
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
    Ok(captured)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn npm_progress_survives_invalid_bytes_and_a_long_line() {
        struct Ignore;
        impl crate::event_sink::Emit for Ignore {
            fn emit_json(&self, _: &str, _: &str) {}
        }
        let reporter = ProgressReporter::new(
            BroadcastEmit::new(Arc::new(Ignore)),
            "test".into(),
            "pi".into(),
        );
        let mut bytes = vec![0xff; CAPTURE_CAP_BYTES + 1];
        bytes.extend_from_slice(b"\nfinal failure");
        let pipe = spawn_read_lines(std::io::Cursor::new(bytes), reporter, "stderr");
        let text = finish_pipe(Some(pipe)).await.unwrap();
        assert!(text.ends_with("final failure"));
    }

    #[tokio::test(start_paused = true)]
    async fn inherited_pipe_cannot_hold_a_completed_probe_open() {
        let (pipe, _writer) = tokio::io::duplex(64);
        let error = finish_pipe(Some(spawn_read_all(pipe))).await.unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    }

    #[tokio::test]
    async fn progress_drains_long_lines_and_preserves_unicode_and_final_fragments() {
        let source = format!("前🙂\r\n{}\n\n尾", "a".repeat(2 * CAPTURE_CAP_BYTES));
        let mut lines = Vec::new();
        let captured = read_progress(source.as_bytes(), |line| lines.push(line), &mut Vec::new()).await.unwrap();
        assert_eq!(lines, ["前🙂", &"a".repeat(PROGRESS_LINE_CAP), "", "尾"]);
        assert_eq!(captured, "前🙂\n\n尾\n");
    }

    #[tokio::test]
    async fn bad_bytes_do_not_truncate_subsequent_report_lines() {
        let mut lines = Vec::new();
        let captured = read_progress(&b"a\xff\nb\n"[..], |line| lines.push(line), &mut Vec::new()).await.unwrap();
        assert_eq!(lines, ["a�", "b"]);
        assert_eq!(captured, "a�\nb\n");
    }
}
