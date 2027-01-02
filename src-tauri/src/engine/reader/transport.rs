use super::*;

/// Stdin payload writer: engines consuming stream-json stdin get the payload,
/// then EOF (drop closes the pipe) — unless `keep_open`, where the handle is
/// returned instead so control responses can follow on the same pipe. Nothing
/// is written once the run was stopped.
pub(crate) fn spawn_stdin_writer(
    child: &mut Child,
    payload: Option<String>,
    keep_open: bool,
    killed: Arc<std::sync::atomic::AtomicBool>,
) -> Option<Arc<TokioMutex<Option<tokio::process::ChildStdin>>>> {
    if !keep_open {
        let Some(payload) = payload else {
            return None;
        };
        if let Some(mut stdin) = child.stdin.take() {
            tokio::spawn(async move {
                if super::super::ensure_not_stopped(&killed).is_err() {
                    return;
                }
                let _ = stdin.write_all(payload.as_bytes()).await;
                let _ = stdin.write_all(b"\n").await;
                // drop closes stdin -> EOF
            });
        }
        return None;
    }
    let keep = Arc::new(TokioMutex::new(child.stdin.take()));
    if let Some(payload) = payload {
        let handle = Arc::clone(&keep);
        tokio::spawn(async move {
            let mut guard = handle.lock().await;
            if super::super::ensure_not_stopped(&killed).is_err() {
                return;
            }
            if let Some(stdin) = guard.as_mut() {
                let _ = stdin.write_all(payload.as_bytes()).await;
                let _ = stdin.write_all(b"\n").await;
            }
        });
    }
    Some(keep)
}
/// Diagnostics ring: keeps the last 4KB for the error banner.
pub(crate) fn ring_push(buf: &Arc<Mutex<String>>, text: &str) {
    const CAP: usize = 4096;
    let mut guard = match buf.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    guard.push_str(text);
    if guard.len() > CAP {
        // drain panics on a non-char-boundary start — snap forward. The old
        // stderr ring could panic mid-CJK here, silently killing the
        // capture task and starving the error banner of the failure text.
        let mut keep = guard.len() - CAP;
        while !guard.is_char_boundary(keep) {
            keep += 1;
        }
        guard.drain(..keep);
    }
}
/// Stderr capture ring: keeps the last 4KB for the error banner.
pub(super) type StderrReset = tokio::sync::mpsc::Sender<tokio::sync::oneshot::Sender<()>>;

pub(crate) fn spawn_stderr_capture(stderr: ChildStderr) -> Arc<Mutex<String>> {
    capture_stderr(stderr, None)
}

pub(crate) fn spawn_reusable_stderr_capture(
    stderr: ChildStderr,
) -> (Arc<Mutex<String>>, StderrReset) {
    let (reset, requests) = tokio::sync::mpsc::channel(1);
    (capture_stderr(stderr, Some(requests)), reset)
}

fn capture_stderr(
    stderr: ChildStderr,
    mut resets: Option<tokio::sync::mpsc::Receiver<tokio::sync::oneshot::Sender<()>>>,
) -> Arc<Mutex<String>> {
    let buf = Arc::new(Mutex::new(String::new()));
    let target = Arc::clone(&buf);
    tokio::spawn(async move {
        let mut reader = BufReader::new(stderr);
        let mut line = Vec::new();
        loop {
            tokio::select! {
                // Drain already-readable stderr before acknowledging the reset.
                biased;
                read = reader.read_until(b'\n', &mut line) => match read {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        ring_push(&target, &String::from_utf8_lossy(&line));
                        line.clear();
                    }
                },
                Some(ack) = async {
                    match &mut resets {
                        Some(requests) => requests.recv().await,
                        None => None,
                    }
                }, if resets.is_some() => {
                    line.clear();
                    if let Ok(mut ring) = target.lock() {
                        ring.clear();
                    }
                    let _ = ack.send(());
                }
            }
        }
    });
    buf
}

pub(super) async fn reset_process_diagnostics(
    ctx: &RunContext,
    reset: Option<&StderrReset>,
) -> bool {
    if let Ok(mut ring) = ctx.stdout_plain_buf.lock() {
        ring.clear();
    }
    if let Some(reset) = reset {
        let (ack, done) = tokio::sync::oneshot::channel();
        if reset.send(ack).await.is_ok() {
            match tokio::time::timeout(READER_SETTLE_GRACE, done).await {
                Ok(Ok(())) => return true,
                Ok(Err(_)) => {} // The capture task has already exited.
                Err(_) => return false,
            }
        }
    }
    if let Ok(mut ring) = ctx.stderr_buf.lock() {
        ring.clear();
    }
    true
}

// ==================== stderr redaction ====================

/// Engine stderr can echo the channel credentials from the CLI's own config files; redact credential
/// shapes before the tail is shown to the user in an error banner.
pub(in crate::engine) fn redact_secrets(text: &str) -> String {
    use std::sync::LazyLock;
    static PATTERNS: LazyLock<Vec<regex::Regex>> = LazyLock::new(|| {
        [
            r"(?i)sk-[A-Za-z0-9_-]+",
            r"(?i)bearer\s+\S+",
            r"(?i)api[_-]?key\s*[=:]\s*\S+",
            r"(?i)token\s*[=:]\s*\S+",
        ]
        .iter()
        .filter_map(|p| regex::Regex::new(p).ok())
        .collect()
    });
    let mut out = text.to_string();
    for pattern in PATTERNS.iter() {
        out = pattern.replace_all(&out, "***").into_owned();
    }
    out
}
/// Remove leftover staging dirs (`claude-staging`/`grok-staging`/
/// `codex-plan-staging`/`codebuddy-staging` under app_home) from a crashed
/// run: they hold per-send credentials and must not linger on disk. Live runs
/// recreate them per send, so sweeping at startup is safe. Only these known
/// names are touched.
pub fn sweep_staging_dirs() {
    let home = crate::paths::app_home();
    for name in [
        "claude-staging",
        "grok-staging",
        "codex-plan-staging",
        "codebuddy-staging",
    ] {
        let dir = home.join(name);
        if dir.exists() {
            if let Err(error) = std::fs::remove_dir_all(&dir) {
                eprintln!(
                    "[engine] failed to sweep staging dir {}: {error}",
                    dir.display()
                );
            }
        }
    }
}
pub(crate) fn cleanup_staged_files(paths: &[PathBuf]) {
    for path in paths {
        let result = if path.is_dir() {
            std::fs::remove_dir_all(path)
        } else {
            std::fs::remove_file(path)
        };
        if let Err(error) = result {
            if error.kind() != std::io::ErrorKind::NotFound {
                eprintln!(
                    "[engine] failed to remove staging path {}: {error}",
                    path.display()
                );
            }
        }
    }
}
/// One line read from the engine's stdout, size-capped.
pub(crate) enum LineRead {
    /// A complete line, newline terminator stripped (may be empty).
    Line(Vec<u8>),
    /// Clean EOF.
    Eof,
    /// No newline within MAX_LINE_BYTES: the run must be torn down.
    TooLong,
}
/// Cancellation-safe replacement for `BufReader::lines().next_line()` with a
/// hard byte cap: partial bytes live in the caller-owned `line`, and the
/// only await is `fill_buf`, so a `tokio::select!` tick landing mid-line
/// consumes and drops nothing — the property the old code relied on
/// `next_line` for (a cancelled `read_line` would lose the partial bytes).
/// Resuming the buffer is the whole point: a `line.clear()` here wiped the
/// bytes a cancelled call had already consumed from the reader, so a tick
/// landing mid-line truncated that line (a long `item.completed` parsed as
/// broken JSON and was dropped). The caller hands back the same buffer every
/// call, and `mem::take` empties it on a complete line while Eof/TooLong end
/// the run, so this only ever appends.
pub(crate) async fn read_line_capped(
    reader: &mut BufReader<ChildStdout>,
    line: &mut Vec<u8>,
) -> std::io::Result<LineRead> {
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(if line.is_empty() {
                LineRead::Eof
            } else {
                // EOF mid-line: deliver the partial line, like next_line.
                LineRead::Line(std::mem::take(line))
            });
        }
        let end = available
            .iter()
            .position(|b| *b == b'\n')
            .unwrap_or(available.len());
        if line.len() + end > MAX_LINE_BYTES {
            return Ok(LineRead::TooLong);
        }
        line.extend_from_slice(&available[..end]);
        let has_newline = end < available.len();
        // Consume the newline too when present. No await between extend and
        // consume, so cancellation cannot split the pair.
        reader.consume(end + usize::from(has_newline));
        if has_newline {
            return Ok(LineRead::Line(std::mem::take(line)));
        }
    }
}
