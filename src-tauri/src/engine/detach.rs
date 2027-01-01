//! Spawn policy shared by every background child on unix.

use tokio::process::Command;

/// Start the child in its own session, without a controlling terminal.
///
/// The child leads a new process group as well (pgid == pid), so
/// `kill_process_group` can still sweep the whole tree: grandchildren inherit
/// the stdout pipe and would otherwise block EOF forever.
///
/// A new process group alone is not enough. When the app is started from a
/// terminal (`pnpm dev`), the children stay attached to it as background jobs.
/// As soon as any descendant reads `/dev/tty` (an MCP server running `ssh` that
/// wants a password), the kernel stops the entire group with SIGTTIN/SIGTTOU
/// and the run hangs silently. Without a terminal the prompt fails at once and
/// the CLI can report it.
///
/// Use this instead of `process_group(0)`, never together with it: `setsid`
/// fails with EPERM for a process that already leads a group. Applying the
/// policy twice is fine; a wrapped Codex command passes two spawn layers.
pub(crate) fn detach_from_terminal(command: &mut Command) {
    // SAFETY: the closure runs between fork and exec and only makes direct
    // system calls; building the error does not allocate.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() != -1 {
                return Ok(());
            }
            let error = std::io::Error::last_os_error();
            // An earlier call on the same command already did the work.
            if libc::getsid(0) == libc::getpid() {
                return Ok(());
            }
            Err(error)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::detach_from_terminal;
    use crate::engine::{kill_process_group, qoder_session::spawn_piped_acp};
    use std::process::Stdio;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
    use tokio::process::Command;

    fn session_and_group(pid: u32) -> (i32, i32) {
        // SAFETY: plain id lookups; no memory is touched.
        unsafe { (libc::getsid(pid as i32), libc::getpgid(pid as i32)) }
    }

    #[tokio::test]
    async fn detached_child_leads_its_session_and_stays_killable_as_a_group() {
        let mut command = Command::new("sh");
        // The grandchild holds the stdout pipe open after the shell is gone.
        command
            .args(["-c", "sleep 30 & echo ready; wait"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true);
        detach_from_terminal(&mut command);
        let mut child = command.spawn().unwrap();
        let pid = child.id().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        stdout.read_line(&mut line).await.unwrap();
        let ids = session_and_group(pid);

        kill_process_group(pid);
        let mut rest = Vec::new();
        let eof = tokio::time::timeout(Duration::from_secs(5), stdout.read_to_end(&mut rest)).await;
        let _ = child.wait().await;

        assert_eq!(line, "ready\n");
        assert_eq!(
            ids,
            (pid as i32, pid as i32),
            "(session, group) of the child"
        );
        assert!(eof.is_ok(), "the group kill must reach grandchildren");
    }

    #[tokio::test]
    async fn detaching_twice_still_spawns() {
        let mut command = Command::new("true");
        detach_from_terminal(&mut command);
        detach_from_terminal(&mut command);
        assert!(command.status().await.unwrap().success());
    }

    /// Covers a production spawn path, not only the helper.
    #[tokio::test]
    async fn engine_child_does_not_share_the_app_session() {
        let mut command = Command::new("sleep");
        command.arg("30");
        let mut spawned = spawn_piped_acp(&mut command, "sleep", &std::env::temp_dir()).unwrap();
        let pid = spawned.child.id().unwrap();
        let ids = session_and_group(pid);

        kill_process_group(pid);
        let _ = spawned.child.wait().await;

        assert_eq!(
            ids,
            (pid as i32, pid as i32),
            "(session, group) of the child"
        );
    }
}
