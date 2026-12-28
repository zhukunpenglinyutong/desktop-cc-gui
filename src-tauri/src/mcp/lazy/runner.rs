use super::{Action, CacheStore, Proxy};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::mpsc;
use tokio::time::Instant;

const START_TIMEOUT: Duration = Duration::from_secs(60);
const EOF_GRACE: Duration = Duration::from_secs(2);
const MAX_LINE_BYTES: usize = 64 * 1024 * 1024;

enum Event {
    Client(String),
    ClientEof,
    Child(u64, String),
    ChildExit(u64),
}

struct Live {
    gen: u64,
    child: Child,
    stdin: Option<ChildStdin>,
    #[cfg(windows)]
    _job: Option<std::sync::Arc<crate::engine::job::KillOnCloseJob>>,
}

#[derive(Default)]
struct Deadlines {
    start: Option<(u64, Instant)>,
    shutdown: Option<Instant>,
}

impl Deadlines {
    fn next(&self) -> Option<Instant> {
        match (self.start, self.shutdown) {
            (Some((_, a)), Some(b)) => Some(a.min(b)),
            (Some((_, a)), None) => Some(a),
            (None, b) => b,
        }
    }

    fn timeout<S: CacheStore>(
        &mut self,
        now: Instant,
        proxy: &mut Proxy<S>,
    ) -> Option<Vec<Action>> {
        if self.shutdown.is_some_and(|at| at <= now) {
            return None;
        }
        if let Some((gen, at)) = self.start {
            if at <= now {
                self.start = None;
                return Some(proxy.on_start_timeout(gen));
            }
        }
        Some(Vec::new())
    }
}

pub(super) async fn run<S: CacheStore>(
    mut proxy: Proxy<S>,
    command: Vec<String>,
) -> Result<(), String> {
    let (tx, mut rx) = mpsc::unbounded_channel::<Event>();
    let client_tx = tx.clone();
    tokio::spawn(async move {
        let mut reader = BufReader::new(tokio::io::stdin());
        while let Some(line) = read_line(&mut reader).await {
            if client_tx.send(Event::Client(line)).is_err() {
                return;
            }
        }
        let _ = client_tx.send(Event::ClientEof);
    });
    let mut stdout = tokio::io::stdout();
    let mut live: Option<Live> = None;
    let mut deadlines = Deadlines::default();
    loop {
        let event = tokio::select! {
            event = rx.recv() => event,
            _ = sleep_until(deadlines.next()) => None,
        };
        let actions = match event {
            Some(Event::Client(line)) => proxy.on_client(&line),
            Some(Event::ClientEof) => {
                if let Some(live) = live.as_mut() {
                    live.stdin = None;
                }
                if live.is_none() || !proxy.has_pending() {
                    break;
                }
                deadlines.shutdown = Some(tokio::time::Instant::now() + EOF_GRACE);
                Vec::new()
            }
            Some(Event::Child(gen, line)) => proxy.on_child(gen, &line),
            Some(Event::ChildExit(gen)) => {
                if live.as_ref().is_some_and(|live| live.gen == gen) {
                    live = None;
                }
                let actions = proxy.on_child_exit(gen);
                if deadlines.shutdown.is_some() {
                    break;
                }
                actions
            }
            None => match deadlines.timeout(Instant::now(), &mut proxy) {
                Some(actions) => actions,
                None => break,
            },
        };
        if !apply(
            actions,
            &mut stdout,
            &mut live,
            &command,
            &tx,
            &mut deadlines,
        )
        .await
        {
            return Ok(());
        }
        if let Some((gen, _)) = deadlines.start {
            if !proxy.is_starting(gen) {
                deadlines.start = None;
            }
        }
    }
    close_gracefully(&mut live).await;
    Ok(())
}

// Apply actions in order. Returning false means shutdown has already run.
async fn apply(
    actions: Vec<Action>,
    stdout: &mut tokio::io::Stdout,
    live: &mut Option<Live>,
    command: &[String],
    tx: &mpsc::UnboundedSender<Event>,
    deadlines: &mut Deadlines,
) -> bool {
    for action in actions {
        match action {
            Action::ToClient(line) => {
                if write_line(stdout, &line).await.is_err() {
                    close_gracefully(live).await;
                    return false;
                }
            }
            Action::ToChild(line) => {
                if let Some(stdin) = live.as_mut().and_then(|live| live.stdin.as_mut()) {
                    let _ = write_line(stdin, &line).await;
                }
            }
            Action::Spawn(gen) => {
                kill(live).await;
                match spawn(command, gen, tx.clone()) {
                    Ok(next) => {
                        *live = Some(next);
                        deadlines.start = Some((gen, tokio::time::Instant::now() + START_TIMEOUT));
                    }
                    Err(error) => {
                        eprintln!("[mcp-lazy] {error}");
                        let _ = tx.send(Event::ChildExit(gen));
                    }
                }
            }
            Action::Kill => kill(live).await,
            Action::Exit => {
                kill(live).await;
                return false;
            }
        }
    }
    true
}

async fn sleep_until(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

async fn read_line<R: tokio::io::AsyncRead + Unpin>(reader: &mut BufReader<R>) -> Option<String> {
    loop {
        let mut bytes = Vec::new();
        let read = reader.read_until(b'\n', &mut bytes).await.ok()?;
        if read == 0 {
            return None;
        }
        while matches!(bytes.last(), Some(b'\n' | b'\r')) {
            bytes.pop();
        }
        if bytes.is_empty() || bytes.len() > MAX_LINE_BYTES {
            continue;
        }
        match String::from_utf8(bytes) {
            Ok(line) => return Some(line),
            Err(_) => eprintln!("[mcp-lazy] dropped a non-UTF-8 line"),
        }
    }
}

async fn write_line<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    line: &str,
) -> std::io::Result<()> {
    writer.write_all(line.as_bytes()).await?;
    writer.write_all(b"\n").await?;
    writer.flush().await
}

fn spawn(command: &[String], gen: u64, tx: mpsc::UnboundedSender<Event>) -> Result<Live, String> {
    let (program, args) = command.split_first().ok_or("empty command")?;
    let mut cmd = launch_command(program);
    cmd.args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .kill_on_drop(true);
    #[cfg(windows)]
    crate::engine::hide_console(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| format!("start {program}: {e}"))?;
    #[cfg(windows)]
    let job = crate::engine::job::assign_kill_on_close(&child);
    let stdin = child.stdin.take();
    let stdout = child.stdout.take().ok_or("child stdout missing")?;
    tokio::spawn(async move {
        let mut reader = BufReader::new(stdout);
        while let Some(line) = read_line(&mut reader).await {
            if tx.send(Event::Child(gen, line)).is_err() {
                return;
            }
        }
        let _ = tx.send(Event::ChildExit(gen));
    });
    Ok(Live {
        gen,
        child,
        stdin,
        #[cfg(windows)]
        _job: job,
    })
}

/// `npx` and friends ship as `.cmd` shims that CreateProcess cannot run
/// by bare name; resolve through PATH/PATHEXT and wrap like the engines do.
fn launch_command(program: &str) -> tokio::process::Command {
    #[cfg(windows)]
    {
        if let Ok(path) = which::which(program) {
            return crate::engine::command_for_binary(&path.to_string_lossy());
        }
    }
    tokio::process::Command::new(program)
}

/// 会话结束：按 MCP stdio 的关闭顺序先关 stdin、等 server 自己收尾退出，
/// Unix 上再给一次 SIGTERM，仍不退才强制结束（[`kill`]）。启动失败 /
/// 超时那种 server 不需要收尾，直接 [`kill`]。
async fn close_gracefully(live: &mut Option<Live>) {
    if let Some(current) = live.as_mut() {
        current.stdin = None;
        let exited = tokio::time::timeout(EOF_GRACE, current.child.wait())
            .await
            .is_ok();
        #[cfg(unix)]
        if !exited {
            // wait() 未返回 = 进程还没被回收，pid 仍属于它。
            if let Some(pid) = current.child.id() {
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGTERM);
                }
                let _ = tokio::time::timeout(Duration::from_secs(1), current.child.wait()).await;
            }
        }
        #[cfg(not(unix))]
        let _ = exited;
    }
    kill(live).await;
}

async fn kill(live: &mut Option<Live>) {
    if let Some(mut live) = live.take() {
        live.stdin = None;
        let _ = live.child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(3), live.child.wait()).await;
    }
}

#[cfg(test)]
mod tests;
