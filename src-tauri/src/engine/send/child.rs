use super::*;

pub(super) async fn send_child(
    run: ChatRun<'_>,
    prepared: PreparedSend,
    workspace_path: String,
    followup: Option<registry::FollowupPrefs>,
    computer_use: Option<bool>,
) -> Result<SendResult, String> {
    let (next, signature) = configure_command(&run, prepared, computer_use).await?;
    let mut prepared = next;
    run.check_active()?;
    if run.engine == "codex" && codex::wsl_app_server(&prepared.launch.req) {
        // configure_command already wrapped the server and staged its cleanup
        // marker. The remote script has cd'd into the workspace, so "." works
        // for both the local ssh process and the remote JSON-RPC cwd.
        prepared.launch.req.workspace = wsl_transport::fallback_cwd().to_path_buf();
        return send_host_stream(run, prepared.launch, prepared.artifacts, None);
    }
    if run.engine == "codebuddy" && resume_codebuddy(&run, &prepared.launch, signature).await? {
        return Ok(SendResult {
            run_id: run.run_id,
            session_id: prepared.launch.req.session_id,
        });
    }
    let spawned = spawn_registered(&run, &mut prepared.launch)?;
    let session_id = prepared.launch.built.preassigned_session_id.clone();
    read_child(
        &run,
        prepared,
        spawned,
        followup,
        signature.map(|value| (value, workspace_path)),
    );
    Ok(SendResult {
        run_id: run.run_id,
        session_id,
    })
}

async fn configure_command(
    run: &ChatRun<'_>,
    mut prepared: PreparedSend,
    computer_use: Option<bool>,
) -> Result<(PreparedSend, Option<[u8; 32]>), String> {
    let engine = run.engine.as_str();
    let mut launch = prepared.launch;
    let wsl_tp = &prepared.wsl_tp;
    let skip_local_cwd = if let Some(tp) = wsl_tp {
        // 注入的是本机 .omp/mcp.json 与本机 exe:WSL 远端 omp 都用不上,
        // 先恢复再拒绝,不留下被改过的工作区文件。

        if prepared.artifacts.restore.is_some() {
            return Err("操作电脑/记忆工具不支持远程工作区(WSL):注入的是本机程序".into());
        }
        // 依赖本机 staging 文件的引擎(grok 等 cleanup_files 非空):
        // 远端 CLI 读不到本机文件,直接拒绝而非跑出莫名其妙的失败;
        // 已写盘的 staging 文件顺手清掉,不 strand。

        if !prepared.artifacts.files.is_empty() {
            return Err(format!(
                "引擎 {engine} 不支持远程工作区(WSL):依赖本机临时文件"
            ));
        }

        let wrapped = wsl_transport::wrap(launch.built.command, tp).await?;
        launch.built.command = wrapped.command;
        prepared.artifacts.files.extend(wrapped.cleanup_files);
        wrapped.skip_local_cwd
    } else {
        false
    };
    let command = &mut launch.built.command;
    // 本地 env 不跨 ssh:WSL 分支的 command 是本地 ssh 进程,apply 无意义
    // (还白跑一次登录 shell 解析);远端 codex 用发行版自己的配置。
    if engine == "codex" && wsl_tp.is_none() {
        // v1.0.0 switched codex to `codex exec --json`: a CLI that predates
        // the exec transport exits 1 before any event, surfacing as a bare
        // "exit code: 1" banner. Fail fast with an actionable message.
        codex::check_exec_support(&launch.bin, launch.req.session_id.is_some()).await?;
        codex_provider_env::apply(command).await;

        limit_codex_rollout_if_needed(engine, false, command, &launch.req).await?;
    }
    command
        .stdin(
            if launch.built.stdin_payload.is_some() || launch.built.keep_stdin_open {
                std::process::Stdio::piped()
            } else {
                std::process::Stdio::null()
            },
        )
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    // 远程工作区路径在本机不存在 → cwd 落本地当前目录(wsl.exe/ssh 不关心)。
    if skip_local_cwd {
        command.current_dir(wsl_transport::fallback_cwd());
    } else {
        command.current_dir(&launch.req.workspace);
    }
    // Own process group so interrupt can kill the whole tree (grandchildren
    // inherit the stdout pipe and would otherwise block EOF forever).
    #[cfg(unix)]
    crate::engine::detach_from_terminal(command);
    #[cfg(windows)]
    hide_console(command);
    // Shebang shims (`#!/usr/bin/env node`) need the CLI search dirs in
    // PATH: when adopt_login_shell_path failed/timed out, the process PATH
    // is a stale launchd snapshot and an absolute shim path alone cannot
    // find the interpreter. Same dirs find_cli_binary searched; appended
    // after the process PATH, so normal resolution order is unchanged.
    // Harmless for the WSL/ssh-wrapped command (local env doesn't cross).
    command.env("PATH", &prepared.child_search_path);

    let signature = (engine == "codebuddy"
        && wsl_tp.is_none()
        && Arc::ptr_eq(&run.sink, &run.state.sink)
        && computer_use != Some(true)
        && launch.req.memory_bot.is_none())
    .then(|| codebuddy::launch_signature(command, &prepared.artifacts.files))
    .flatten();

    prepared.launch = launch;
    Ok((prepared, signature))
}

async fn resume_codebuddy(
    run: &ChatRun<'_>,
    launch: &Launch,
    signature: Option<[u8; 32]>,
) -> Result<bool, String> {
    let Some(session_id) = launch.req.session_id.as_deref() else {
        return Ok(false);
    };
    let idle = run.state.processes.4.lock().ok().and_then(|mut pool| {
        let idle = pool.get_mut(session_id)?;
        let resume = idle
            .resume
            .take()
            .filter(|_| signature == Some(idle.signature));
        Some((resume, idle.exited.clone()))
    });
    if let Some((resume, mut exited)) = idle {
        if let (Some(resume), Some(payload)) = (resume, launch.built.stdin_payload.as_ref()) {
            let (accept, accepted) = tokio::sync::oneshot::channel();
            let turn = codebuddy::ResumeTurn {
                run_id: run.run_id.clone(),
                session_id: session_id.to_string(),
                // The launch payload starts with the one-time CLI handshake.
                payload: payload.rsplit('\n').next().unwrap_or(payload).to_owned(),
                killed: Arc::clone(&run.killed),
                reader_abort: Arc::clone(&run.reader_abort),
                comparison_model: launch.comparison_model.clone(),
                accept,
            };
            if resume.send(turn).is_ok() && accepted.await.is_ok() {
                return Ok(true);
            }
        }
        // Reap a stale process before resuming from disk.
        if tokio::time::timeout(reader::READER_SETTLE_GRACE, exited.changed())
            .await
            .is_err()
        {
            return Err("Timed out waiting for the previous CodeBuddy process to exit".into());
        }
    }

    Ok(false)
}

struct SpawnedChild {
    claude_prediction_initialized: bool,
    child: Arc<TokioMutex<tokio::process::Child>>,
    pid: u32,
    stdout: tokio::process::ChildStdout,
    stderr: tokio::process::ChildStderr,
    #[cfg(windows)]
    tree_guard: Option<Arc<job::KillOnCloseJob>>,
}

fn spawn_registered(run: &ChatRun<'_>, launch: &mut Launch) -> Result<SpawnedChild, String> {
    run.check_active()?;
    let mut child = launch
        .built
        .command
        .spawn()
        .map_err(|error| format!("failed to spawn {}: {error}", launch.bin))?;
    // Join a kill-on-close job before the run can settle: an orphaned
    // grandchild (claude's pwsh.exe/conhost.exe) must die with the run's
    // context, not accumulate outside every tree taskkill can still walk.
    #[cfg(windows)]
    let tree_guard = job::assign_kill_on_close(&child);
    let pid = child.id().unwrap_or(0);
    // Detach both pipes while we still own the child outright. A missing pipe
    // after spawn is fatal: kill the child so it cannot run unobserved and
    // unregistered.
    let (stdout, stderr) = {
        let pipes = child.stdout.take().zip(child.stderr.take());
        match pipes {
            Some(pair) => pair,
            None => {
                let _ = child.start_kill();
                return Err("missing stdout/stderr pipe after spawn".to_string());
            }
        }
    };

    let mut claude_prediction_initialized = false;
    let mut pending = Some(child);
    let result = run.state.processes.activate_launch(
        &run.run_id,
        &run.killed,
        launch.built.preassigned_session_id.as_deref(),
        |entry| {
            let mut child = pending.take().expect("reservation activated once");
            // 只有新进程需要初始化，复用时按回合更新临时开关。
            if run.engine == "claude"
                && launch.built.stdin_payload.is_some()
                && run
                    .state
                    .processes
                    .activate_prediction(&run.run_id, run.prediction_generation)
            {
                claude_prediction_initialized = true;
                launch.built.stdin_payload = launch
                    .built
                    .stdin_payload
                    .take()
                    .map(|payload| prompt_suggestions::claude_payload(&payload));
            }
            entry.stdin = spawn_stdin_writer(
                &mut child,
                launch.built.stdin_payload.take(),
                launch.built.keep_stdin_open,
            );
            let child = Arc::new(TokioMutex::new(child));
            entry.child = Some(Arc::clone(&child));
            entry.pid = pid;
            child
        },
    );
    if let Some(mut child) = pending {
        // Stop won while spawn was in progress. Only terminate our child.
        if let Some(pid) = child.id() {
            kill_process_group(pid);
        }
        let _ = child.start_kill();
    }
    Ok(SpawnedChild {
        claude_prediction_initialized,
        child: result?,
        pid,
        stdout,
        stderr,
        #[cfg(windows)]
        tree_guard,
    })
}

fn read_child(
    run: &ChatRun<'_>,
    prepared: PreparedSend,
    spawned: SpawnedChild,
    followup: Option<registry::FollowupPrefs>,
    signature: Option<([u8; 32], String)>,
) {
    let PreparedSend {
        mut launch,
        mut artifacts,
        slash_catalog,
        ..
    } = prepared;
    let SpawnedChild {
        claude_prediction_initialized,
        child,
        pid,
        stdout,
        stderr,
        #[cfg(windows)]
        tree_guard,
    } = spawned;
    let engine = run.engine.as_str();
    let (stderr_buf, stderr_reset) = if signature.is_some() || followup.is_some() {
        let (buffer, reset) = reader::spawn_reusable_stderr_capture(stderr);
        (buffer, Some(reset))
    } else {
        (spawn_stderr_capture(stderr), None)
    };
    let initial_model = if engine == "claude" {
        launch
            .req
            .model
            .clone()
            .or_else(|| Some(models::resolve_claude_launch_model("default")))
            .filter(|m| !m.is_empty())
    } else {
        launch.req.model.clone()
    };
    let initial_effort = launch.req.effort.clone().filter(|e| !e.trim().is_empty());
    // MCP runtime snapshots are workspace-scoped; the event dispatcher only
    // has the run id, so remember the mapping for the run's lifetime.
    crate::mcp::register_run(&run.run_id, &launch.req.workspace.to_string_lossy());

    artifacts.transfer(&mut launch.built);
    let ctx = RunContext {
        // 进程初始化能力与当前授权独立。关闭开关可能恰好发生在启动和创建读取器之间。
        core: TurnCore {
            prompt_suggestions: claude_prediction_initialized,
            ..run.core(followup)
        },
        engine_impl: launch.engine_impl,
        pid,
        preassigned_session_id: launch.built.preassigned_session_id.clone(),
        initial_model,
        comparison_model: launch.comparison_model,
        initial_effort,
        child,
        killed: Arc::clone(&run.killed),
        cleanup_files: launch.built.cleanup_files,
        mcp_restore: launch.built.mcp_restore,
        stderr_buf,
        stdout_plain_buf: Arc::new(Mutex::new(String::new())),
        #[cfg(windows)]
        _tree_guard: tree_guard,
    };
    let reader = tokio::spawn(run_process_reader(
        stdout,
        ctx,
        signature,
        stderr_reset,
        slash_catalog,
        #[cfg(windows)]
        agy::creation_workspace(engine, &launch.req, prepared.wsl_tp.is_some()),
    ));
    // Registration order is unchanged (entries land before the task can
    // settle); the OnceLock just hands kill()/kill_all() the handle.
    let _ = run.reader_abort.set(reader.abort_handle());
}
