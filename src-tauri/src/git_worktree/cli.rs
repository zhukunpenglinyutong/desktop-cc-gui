use super::CreationCancel;
use std::{path::Path, sync::Arc};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

pub(super) fn summarize_stderr(stderr: &str) -> String {
    let text = stderr.trim();
    const CAP: usize = 300;
    if text.len() > CAP {
        format!("{}…", &text[..text.floor_char_boundary(CAP)])
    } else {
        text.to_string()
    }
}

// ---------------------------------------------------------------------------
// git CLI runner
// ---------------------------------------------------------------------------

pub(super) struct GitOutput {
    pub(super) stdout: String,
    pub(super) stderr: String,
    pub(super) status: std::process::ExitStatus,
}

/// Runs `git -C <repo> <args>` to completion, draining both pipes (a full
/// stderr pipe would otherwise deadlock a chatty fetch). With `cancel`, the
/// subprocess is killed on cancellation and the returned flag is true.
pub(super) async fn run_git(
    repo: &Path,
    args: &[&str],
    cancel: Option<&Arc<CreationCancel>>,
) -> Result<(GitOutput, bool), String> {
    let mut command = Command::new("git");
    // Only this command needs stable diagnostic matching for the localized
    // unmerged-branch explanation. Other commands keep the user's locale.
    if args.starts_with(&["branch", "-d"]) {
        command.env("LC_ALL", "C");
    }
    command
        .arg("-C")
        .arg(repo)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    // Same spawn contract as cli_lifecycle: own process group on unix so a
    // cancel sweeps fetch's helper children (ssh) too; job object on
    // Windows so app exit never orphans the tree.
    #[cfg(unix)]
    crate::engine::detach_from_terminal(&mut command);
    #[cfg(windows)]
    crate::engine::hide_console(&mut command);
    let mut child = command.spawn().map_err(|e| format!("spawn git: {e}"))?;
    let pid = child.id();
    #[cfg(windows)]
    let _tree_guard = crate::engine::job::assign_kill_on_close(&child);

    async fn drain(pipe: Option<impl tokio::io::AsyncRead + Unpin>) -> Vec<u8> {
        let mut buf = Vec::new();
        if let Some(mut s) = pipe {
            let _ = s.read_to_end(&mut buf).await;
        }
        buf
    }
    let out_task = tokio::spawn(drain(child.stdout.take()));
    let err_task = tokio::spawn(drain(child.stderr.take()));

    let mut cancelled = false;
    let status = if let Some(cancel) = cancel {
        tokio::select! {
            s = child.wait() => s,
            _ = cancel.notify.notified() => {
                cancelled = true;
                if let Some(pid) = pid.filter(|p| *p != 0) {
                    crate::engine::kill_process_group(pid);
                }
                let _ = child.start_kill();
                child.wait().await
            }
        }
    } else {
        child.wait().await
    }
    .map_err(|e| format!("wait git: {e}"))?;

    let stdout = String::from_utf8_lossy(&out_task.await.map_err(|e| e.to_string())?).into_owned();
    let stderr = String::from_utf8_lossy(&err_task.await.map_err(|e| e.to_string())?).into_owned();
    Ok((
        GitOutput {
            stdout,
            stderr,
            status,
        },
        cancelled,
    ))
}
