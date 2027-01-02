//! Unix launch policy for non-interactive commands managed as a process group.

use tokio::process::Command;

/// Start the child in its own session, without a controlling terminal.
///
/// The child leads a new process group as well (pgid == pid), so
/// `kill_process_group` still reaches descendants in that group, including
/// those that would otherwise keep the stdout pipe open.
///
/// A new process group alone is not enough. When the app is started from a
/// terminal (`pnpm dev`), the children stay attached to it as background jobs.
/// A descendant reading `/dev/tty` (e.g. an SSH password prompt) can stop
/// the entire group with SIGTTIN. Detaching prevents access to that terminal.
/// The CLI can still choose another way to prompt or report an error.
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
            if error.raw_os_error() == Some(libc::EPERM) && libc::getsid(0) == libc::getpid() {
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
    use std::os::unix::process::ExitStatusExt;
    use std::process::Stdio;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
    use tokio::process::{Child, Command};
    use tokio::time::timeout;

    const LIMIT: Duration = Duration::from_secs(5);

    fn session_and_group(pid: u32) -> (i32, i32) {
        // SAFETY: plain id lookups; no memory is touched.
        unsafe { (libc::getsid(pid as i32), libc::getpgid(pid as i32)) }
    }

    async fn kill_group_and_reap(child: &mut Child) {
        kill_process_group(child.id().unwrap());
        let status = timeout(LIMIT, child.wait())
            .await
            .expect("group leader did not exit")
            .expect("failed to reap group leader");
        assert_eq!(status.signal(), Some(libc::SIGKILL));
    }

    #[tokio::test]
    async fn detached_child_leads_its_session_and_stays_killable_as_a_group() {
        let mut command = Command::new("sh");
        // Wait for the grandchild itself to confirm it inherited stdout.
        command
            .args(["-c", "sh -c 'echo ready; exec sleep 30' & wait"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true);
        detach_from_terminal(&mut command);
        let mut child = command.spawn().unwrap();
        let pid = child.id().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        let ready = timeout(LIMIT, stdout.read_line(&mut line)).await;
        let ids = session_and_group(pid);

        kill_group_and_reap(&mut child).await;
        ready
            .expect("grandchild was not ready")
            .expect("read ready");
        let bytes = timeout(LIMIT, stdout.read(&mut [0]))
            .await
            .expect("the group kill must reach grandchildren")
            .expect("failed to read the pipe to EOF");

        assert_eq!(line, "ready\n");
        assert_eq!(
            ids,
            (pid as i32, pid as i32),
            "(session, group) of the child"
        );
        assert_eq!(bytes, 0, "expected EOF after the ready line");
    }

    #[tokio::test]
    async fn detaching_twice_still_spawns() {
        let mut command = Command::new("true");
        command.kill_on_drop(true);
        detach_from_terminal(&mut command);
        detach_from_terminal(&mut command);
        let status = timeout(LIMIT, command.status()).await.unwrap().unwrap();
        assert!(status.success());
    }

    #[tokio::test]
    async fn conflicting_process_group_setup_propagates_eperm() {
        let mut command = Command::new("true");
        command.process_group(0).kill_on_drop(true);
        detach_from_terminal(&mut command);
        assert_eq!(
            command.spawn().unwrap_err().raw_os_error(),
            Some(libc::EPERM)
        );
    }

    /// Covers a production spawn path, not only the helper.
    #[tokio::test]
    async fn engine_child_does_not_share_the_app_session() {
        let mut command = Command::new("sleep");
        command.arg("30");
        let mut spawned = spawn_piped_acp(&mut command, "sleep", &std::env::temp_dir()).unwrap();
        let pid = spawned.child.id().unwrap();
        let ids = session_and_group(pid);

        kill_group_and_reap(&mut spawned.child).await;

        assert_eq!(
            ids,
            (pid as i32, pid as i32),
            "(session, group) of the child"
        );
    }
}
