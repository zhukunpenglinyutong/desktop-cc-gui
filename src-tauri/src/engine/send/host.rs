use super::*;

/// The driver creates its own VirtualRunGuard on first poll. A task aborted
/// before then still needs to relinquish its registry slots.
struct PendingHost {
    registry: Arc<ProcessRegistry>,
    key: Option<String>,
    pid: u32,
}

impl PendingHost {
    fn register(run: &ChatRun<'_>, session_id: Option<&str>) -> Result<Self, String> {
        let pid = next_virtual_pid();
        run.state
            .processes
            .activate_launch(&run.run_id, &run.killed, session_id, |entry| {
                entry.pid = pid
            })?;
        Ok(Self {
            registry: Arc::clone(&run.state.processes),
            key: Some(run.run_id.clone()),
            pid,
        })
    }

    fn handoff(mut self) {
        self.key.take();
    }
}

impl Drop for PendingHost {
    fn drop(&mut self) {
        if let Some(key) = &self.key {
            self.registry.remove_run_if_pid(key, self.pid);
        }
    }
}

/// Virtual run path for engines that drive their own transport
/// ([`Engine::transport_for`]): register a child-less entry whose
/// `killed` flag and abort handle route interrupts into the transport task,
/// then detach it. The task dispatches the same event kinds as `run_reader`
/// and settles the turn itself (done/error + registry cleanup).
pub(super) fn send_host_stream(
    run: ChatRun<'_>,
    launch: Launch,
    mut artifacts: LaunchArtifacts,
    omp_daemon_spec: Option<omp_daemon::OmpDaemonSpec>,
) -> Result<SendResult, String> {
    let session_id = launch.req.session_id.clone();
    let pending = PendingHost::register(&run, session_id.as_deref())?;
    let pid = pending.pid;
    let core = run.core(None);
    let dsh_host = run.state.dsh_host.clone();
    let opencode_server = run.state.opencode_server.clone();
    let daemon = Arc::clone(&run.state.omp_daemon);
    let engine = run.engine;
    let killed = run.killed;
    let task = tokio::spawn(async move {
        pending.handoff();
        // Only drivers accepting BuiltCommand take ownership of staged files.
        // For the other transports this task keeps the cleanup guard alive.
        match engine.as_str() {
            "dsh" => dsh_session::run_host_turn(core, launch.req, dsh_host, killed, pid).await,
            "opencode" => {
                opencode_session::run_server_turn(
                    core,
                    launch.req,
                    launch.bin,
                    opencode_server,
                    killed,
                    pid,
                )
                .await
            }
            "qoder" | "qoder-cn" => {
                qoder_session::run_acp_turn(core, launch.req, launch.bin, killed, pid).await
            }
            "grok" | "kimi" => {
                grok_acp::run_acp_turn(
                    core,
                    launch.req,
                    artifacts.handoff(launch.built),
                    killed,
                    pid,
                )
                .await
            }
            "minimax" => {
                minimax_acp::run_acp_turn(
                    core,
                    launch.req,
                    artifacts.handoff(launch.built),
                    killed,
                    pid,
                )
                .await
            }
            "codex" => {
                codex_app::run_app_server_turn(
                    core,
                    launch.req,
                    artifacts.handoff(launch.built),
                    killed,
                    pid,
                )
                .await
            }
            "omp" => match omp_daemon_spec {
                Some(spec) => {
                    omp_daemon::run_daemon_turn(core, launch.req, spec, daemon, killed, pid).await
                }
                None => {
                    pi_family::omp_acp::run_acp_turn(
                        core,
                        launch.req,
                        artifacts.handoff(launch.built),
                        killed,
                        pid,
                    )
                    .await
                }
            },
            _ => {
                unreachable!("send_host_stream only routes drives_own_transport engines: {engine}")
            }
        }
    });
    let _ = run.reader_abort.set(task.abort_handle());
    Ok(SendResult {
        run_id: run.run_id,
        session_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn abort_before_first_poll_drops_only_the_registered_host_turn() {
        let registry = Arc::new(ProcessRegistry::default());
        let (token, _) =
            reserve_chat_run(&registry, "dsh", Some("session"), "host", false, None).unwrap();
        let pid = next_virtual_pid();
        registry
            .activate_launch("host", &token, Some("session"), |entry| entry.pid = pid)
            .unwrap();
        let guard = PendingHost {
            registry: Arc::clone(&registry),
            key: Some("host".into()),
            pid,
        };
        let task = tokio::spawn(async move {
            guard.handoff();
        });
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(registry.0.lock().unwrap().is_empty());
    }
}
