use super::*;

use std::sync::atomic::{AtomicBool, Ordering};
mod child;
mod host;
mod staging;
use child::send_child;
use host::send_host_stream;
pub(super) use staging::LaunchArtifacts;

struct ChatRun<'a> {
    state: &'a crate::AppState,
    sink: Arc<event_sink::EventSink>,
    engine: String,
    run_id: String,
    killed: Arc<AtomicBool>,
    reader_abort: Arc<std::sync::OnceLock<tokio::task::AbortHandle>>,
}

impl ChatRun<'_> {
    fn check_active(&self) -> Result<(), String> {
        if self.killed.load(Ordering::SeqCst) {
            return Err("send cancelled".into());
        }
        Ok(())
    }

    fn core(&self, followup: Option<registry::FollowupPrefs>) -> TurnCore {
        TurnCore {
            sink: Arc::clone(&self.sink),
            registry: Arc::clone(&self.state.processes),
            engine_id: self.engine.clone(),
            run_id: self.run_id.clone(),
            db: Some(Arc::clone(&self.state.db)),
            followup,
        }
    }
}

/// If preparation, a daemon handoff, or the command future is cancelled, no
/// pid-zero reservation may survive. A successful handoff already has its own
/// reader guard, and a newer launch has a different cancellation token.
struct Reservation<'a> {
    registry: &'a ProcessRegistry,
    key: String,
    killed: Arc<AtomicBool>,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        self.registry.release_launch(&self.key, &self.killed);
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) async fn send_message_inner_with_sink(
    state: &crate::AppState,
    sink: Arc<event_sink::EventSink>,
    engine: String,
    workspace_path: String,
    session_id: Option<String>,
    prompt: String,
    prompt_contributions: Vec<PromptContribution>,
    native_compact: Option<bool>,
    image_paths: Option<Vec<String>>,
    model: Option<String>,
    effort: Option<String>,
    permission: Option<String>,
    provider_id: Option<String>,
    run_id: Option<String>,
    computer_use: Option<bool>,
    memory_bot: Option<String>,
    allowed_tools: Option<Vec<String>>,
    no_tools: bool,
) -> Result<SendResult, String> {
    // The empty native-rewind marker is removed by bound_contributions.
    // Ordinary sends (including stdin follow-ups) have no rewind text cap.
    let rewind_attachments = prompt::uses_rewind_attachment_budget(&prompt_contributions);
    if rewind_attachments {
        prompt::validate_visible_prompt(&prompt)?;
    }
    let prompt_contributions = prompt::bound_contributions(prompt_contributions);
    let run_id = run_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    if run_id.is_empty()
        || run_id.len() > 128
        || !run_id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    {
        return Err("invalid run id".into());
    }
    let session_id = if engine == "omp" {
        session_id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    } else {
        session_id
    };
    let claude_chat = engine == "claude" && Arc::ptr_eq(&sink, &state.sink);
    let parked = session_id
        .as_deref()
        .filter(|_| claude_chat)
        .and_then(|id| state.processes.awaiting_followup(id));
    let (killed, reader_abort) = reserve_chat_run(
        &state.processes,
        &engine,
        session_id.as_deref(),
        &run_id,
        claude_chat && parked.is_none(),
        parked.as_ref().map(|p| p.run_id.as_str()),
    )?;

    let _reservation = Reservation {
        registry: &state.processes,
        key: run_id.clone(),
        killed: Arc::clone(&killed),
    };
    let run = ChatRun {
        state,
        sink,
        engine,
        run_id,
        killed,
        reader_abort,
    };
    let reserved = run.run_id.clone();
    let result = send_reserved(
        run,
        parked,
        workspace_path,
        session_id,
        prompt,
        prompt_contributions,
        native_compact,
        image_paths,
        rewind_attachments,
        model,
        effort,
        permission,
        provider_id,
        computer_use,
        memory_bot,
        allowed_tools,
        no_tools,
    )
    .await;
    if result.is_err() {
        snapshot::discard(&reserved);
    }
    result
}
/// Reserve a chat run id atomically before the first await: the placeholder
/// owns the run's killed/reader_abort handles so Stop landing during launch
/// still settles the turn; every error path drops the reservation.
pub(super) fn reserve_chat_run(
    processes: &registry::ProcessRegistry,
    engine: &str,
    session_id: Option<&str>,
    run_id: &str,
    require_idle: bool,
    replacing: Option<&str>,
) -> Result<
    (
        Arc<std::sync::atomic::AtomicBool>,
        Arc<std::sync::OnceLock<tokio::task::AbortHandle>>,
    ),
    String,
> {
    let killed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reader_abort = Arc::new(std::sync::OnceLock::new());
    let mut map = processes.0.lock().map_err(|e| e.to_string())?;
    processes.ensure_session_not_editing(session_id)?;
    if require_idle && session_id.is_some_and(|id| map.contains_key(id)) {
        return Err("CCGUI_FOLLOWUP_CHANGED".into());
    }
    // The session alias spans launch, shared ACP and isolated processes.
    // Do not let another send acquire the transcript during a handoff.
    if engine == "omp" && session_id.is_some_and(|sid| map.contains_key(sid)) {
        return Err("该 OMP 会话正在运行或启动，请等待上一轮结束后重试".into());
    }
    if map.contains_key(run_id) {
        return Err("run id already active".into());
    }
    // The replacement borrows exactly one live slot, including a fallback
    // launch: switch_claude_turn retires the old process before spawning.
    let shares_slot = session_id
        .and_then(|id| map.get(id))
        .is_some_and(|entry| Some(entry.run_id.as_str()) == replacing && entry.pid != 0);
    if registry::active_run_count(&map) >= MAX_CONCURRENT_RUNS + usize::from(shares_slot) {
        return Err(format!(
            "too many concurrent runs ({MAX_CONCURRENT_RUNS}); wait for one to finish"
        ));
    }
    let entry = ChildEntry {
        child: None,
        pid: 0,
        run_id: run_id.to_string(),
        killed: Arc::clone(&killed),
        reader_abort: Arc::clone(&reader_abort),
        stdin: None,
        questions: Arc::new(Mutex::new(HashMap::new())),
        plans: Arc::new(Mutex::new(HashMap::new())),
    };
    if let Some(session_id) = session_id {
        map.entry(session_id.to_string())
            .or_insert_with(|| entry.clone());
    }
    map.insert(run_id.to_string(), entry);
    Ok((killed, reader_abort))
}

// 图片和启动配置已经校验。等待 stdin 期间读取器仍可处理自动续答，领取后
// 交给同一个读取器裁决，不能由发送端直接向可能已经恢复的进程写入。
pub(super) async fn deliver_to_idle_followup(
    registry: &Arc<ProcessRegistry>,
    parked: &Arc<registry::AwaitingFollowup>,
    run_id: &str,
    payload: Option<String>,
) -> Result<bool, String> {
    let stdin = match registry.get(&parked.run_id).and_then(|entry| entry.stdin) {
        Some(stdin) if payload.is_some() => Some(stdin.lock_owned().await),
        _ => None,
    };
    let (reply, result) = tokio::sync::oneshot::channel();
    let committed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sender = registry
        .take_awaiting_followup(parked)
        .ok_or("CCGUI_FOLLOWUP_CHANGED")?;
    sender
        .send(registry::FollowupRequest {
            run_id: run_id.to_string(),
            payload,
            stdin,
            committed: Arc::clone(&committed),
            reply,
        })
        .map_err(|_| "CCGUI_FOLLOWUP_CHANGED")?;
    let outcome = result
        .await
        .unwrap_or_else(|_| Err("CCGUI_FOLLOWUP_CHANGED".into()));
    if !matches!(outcome, Ok(true)) && committed.load(std::sync::atomic::Ordering::Acquire) {
        // Even an aborted reader cannot safely replay a committed frame.
        return Err("CCGUI_FOLLOWUP_DELIVERY_UNKNOWN".into());
    }
    outcome
}

/// Body of [`send_message_inner`] once the run id is reserved: the caller id
/// is used as-is (never regenerated — the frontend pre-routes events by it),
/// and the placeholder's killed/reader_abort handles carry into the real
/// registry entry so an interrupt from the launch window is honored.
#[allow(clippy::too_many_arguments)]
async fn send_reserved(
    run: ChatRun<'_>,
    parked: Option<Arc<registry::AwaitingFollowup>>,
    workspace_path: String,
    session_id: Option<String>,
    prompt: String,
    prompt_contributions: Vec<PromptContribution>,
    native_compact: Option<bool>,
    image_paths: Option<Vec<String>>,
    rewind_attachments: bool,
    model: Option<String>,
    effort: Option<String>,
    permission: Option<String>,
    provider_id: Option<String>,
    computer_use: Option<bool>,
    memory_bot: Option<String>,
    allowed_tools: Option<Vec<String>>,
    no_tools: bool,
) -> Result<SendResult, String> {
    // WSL 远程工作区:引擎进程经 ssh 在发行版内执行(见 wsl_transport)。
    // 工作区探测、路径解析、配置读取与临时文件落盘都是同步 I/O(Windows 上
    // 还有 npm prefix 探测与二进制元数据读取)，放进 blocking 池，避免卡住
    // Tokio 异步 worker 拖慢其他会话的发送与事件。

    let db = Arc::clone(&run.state.db);
    let engine_for_launch = run.engine.clone();
    let workspace_for_launch = workspace_path.clone();
    let parked_claude = parked.is_some();
    let snapshot_prompt = prompt.clone();

    let prepared = tauri::async_runtime::spawn_blocking(move || -> Result<_, String> {
        let wsl_tp = wsl_transport::transport_for_workspace(&db, &workspace_for_launch);
        let (image_paths, adjusted_images) = match image_paths {
            Some(paths) if rewind_attachments && !paths.is_empty() && wsl_tp.is_none() => {
                let (prepared, adjusted) = images::prepare_turn_images(
                    &paths, Path::new(&workspace_for_launch), &images::pasted_images_dir(),
                )?;
                (Some(prepared), adjusted)
            }
            paths => (paths, 0),
        };
        #[cfg(windows)]
        let prompt_contributions = {
            let mut contributions = prompt_contributions;
            if wsl_tp.is_none() && session_id.is_none() {
                fit_rewind_context_in_argv(&engine_for_launch, &prompt, &mut contributions)?;
            }
            contributions
        };
        // 授权目录通过启动参数传递。无工具轮次不挂载目录。
        let additional_dirs = if no_tools {
            Vec::new()
        } else if parked_claude {
            db.granted_roots()?
        } else {
            db.granted_roots().unwrap_or_default()
        };
        let mut launch = prepare_launch(
            LaunchPurpose::Send(&db),
            &engine_for_launch,
            &workspace_for_launch,
            session_id,
            prompt,
            prompt_contributions,
            native_compact,
            image_paths,
            model,
            effort,
            permission,
            additional_dirs,
            provider_id,
            computer_use,
            memory_bot,
            allowed_tools,
            no_tools,
            wsl_tp.is_some(),
        )?;

        // Hold cleanup in the blocking task's result too: it can complete
        // and be dropped after the caller has gone away.
        let artifacts = LaunchArtifacts::take(&mut launch.built);
        // Capture the local registration before spawn. A late init must
        // never attach to a replacement workspace at the same path.
        let slash_catalog = if engine_for_launch == "claude" && wsl_tp.is_none() {
            crate::files::canonicalize_lenient(&launch.req.workspace)
                .ok()
                .and_then(|root| {
                    crate::slash_commands::snapshot::open(&db, &workspace_for_launch, &root)
                })
        } else {
            None
        };

        Ok((PreparedSend {
            wsl_tp,
            launch,
            artifacts,
            child_search_path: resolve::cli_search_path(),
            slash_catalog,
        }, adjusted_images))
    })
    .await
    .map_err(|e| format!("prepare launch task failed: {e}"))??;

    let (prepared, adjusted_images) = prepared;
    let track_files = prepared.wsl_tp.is_none() && Arc::ptr_eq(&run.sink, &run.state.sink) && !no_tools;
    resume_or_dispatch(run, prepared, workspace_path, parked, computer_use, track_files, &snapshot_prompt)
        .await.map(|result| SendResult { adjusted_images, ..result })
}

async fn resume_or_dispatch(
    run: ChatRun<'_>,
    prepared: PreparedSend,
    workspace_path: String,
    parked: Option<Arc<registry::AwaitingFollowup>>,
    computer_use: Option<bool>,
    track_files: bool,
    snapshot_prompt: &str,
) -> Result<SendResult, String> {
    run.check_active()?;
    let launch = &prepared.launch;
    let followup = (run.engine == "claude" && Arc::ptr_eq(&run.sink, &run.state.sink)).then(|| {
        registry::FollowupPrefs {
            workspace: launch.req.workspace.clone(),
            bin: launch.bin.clone(),
            signature: launch.claude_signature,
            provider_id: launch.req.provider_id.clone(),
        }
    });
    if let Some(waiting) = parked {
        let compatible = followup
            .as_ref()
            .is_some_and(|prefs| waiting.prefs.can_reuse(prefs));
        let payload = if compatible {
            launch.built.stdin_payload.clone()
        } else {
            None
        };

        if compatible && track_files {
            snapshot::start(&run.state.db, &run.run_id, &run.engine, &launch.req.workspace,
                launch.req.session_id.as_deref(), snapshot_prompt, &run.run_id);
        }
        if deliver_to_idle_followup(&run.state.processes, &waiting, &run.run_id, payload).await? {
            return Ok(SendResult {
                adjusted_images: 0,
                run_id: run.run_id,
                session_id: prepared.launch.req.session_id,
            });
        }
        if compatible && track_files {
            snapshot::discard(&run.run_id);
        }
    }
    if track_files {
        snapshot::start(&run.state.db, &run.run_id, &run.engine, &launch.req.workspace,
            launch.req.session_id.as_deref(), snapshot_prompt, &run.run_id);
    }
    dispatch(run, prepared, workspace_path, followup, computer_use).await
}

struct PreparedSend {
    wsl_tp: Option<wsl_transport::WslTransport>,
    launch: Launch,
    artifacts: LaunchArtifacts,
    child_search_path: std::ffi::OsString,
    slash_catalog: Option<Arc<crate::slash_commands::snapshot::Catalog>>,
}

async fn dispatch(
    run: ChatRun<'_>,
    mut prepared: PreparedSend,
    workspace_path: String,
    followup: Option<registry::FollowupPrefs>,
    computer_use: Option<bool>,
) -> Result<SendResult, String> {
    run.check_active()?;
    let engine = run.engine.as_str();
    let launch = &mut prepared.launch;
    let wsl_tp = &prepared.wsl_tp;
    if wsl_tp.is_none() && matches!(engine, "pi" | "omp") {
        // 只向登录 shell 查询当前引擎配置中的变量：PI 用 $VAR，OMP 用裸名字。
        // 只注入这次子进程；WSL 不带本机 env，跳过。
        pi_family_env::apply(&mut launch.built.command, engine).await;
    }
    // Eligible local OMP turns run on the shared long-lived `omp --mode acp`
    // daemon: single process across sessions & workspaces, zero cold start on
    // new chat / session switch / model switch, concurrent sessions supported.
    if omp_daemon::should_use_daemon(engine, &launch.req, wsl_tp.is_some()) {
        prepared.artifacts.cleanup();
        let spec = omp_daemon::OmpDaemonSpec::from_launch(
            launch.bin.clone(),
            &launch.req,
            &launch.built.command,
            Some(prepared.child_search_path),
        )?;

        return send_host_stream(run, prepared.launch, prepared.artifacts, Some(spec));
    }
    // Non-daemon OMP send (including workspace extensions): close any idle
    // handle in the resident daemon so `--resume` never collides with the
    // daemon's session lock file or cached state.
    if engine == "omp" {
        if let Some(sid) = launch.req.session_id.as_deref() {
            run.state
                .omp_daemon
                .release_for_send(sid, &run.killed)
                .await?;
            run.check_active()?;
        }
    }
    // pi/omp: the injected extension observes the provider response's own
    // `model` field and appends it to a per-run sidecar. The reader consults
    // that file when `message_end` has no `upstreamModel`. Remote workspaces
    // run the CLI inside WSL, which cannot write this host-side path; runs
    // without the extension have nothing to write it.
    if wsl_tp.is_none() && pi_family::loads_served_model_bridge(engine, &launch.req) {
        if let Some(path) = pi_family::prepare_served_models_file(&run.run_id) {
            launch.engine_impl.set_served_models_file(&path);
            launch
                .built
                .command
                .env("CCGUI_SERVED_MODEL_FILE", path.as_os_str());
        }
    }
    // Host-stream engines drive their own transport: no child process — the
    // registry entry only routes interrupts to the transport task. Their
    // drivers spawn locally, so a remote workspace either keeps the CLI
    // transport (codex/grok) or has no path at all — 显式拒绝。
    // OMP 的显式计划会话固定走 ACP 传输(elicitation.form 握手 + 计划文件
    // 全文,见 omp_acp.rs);其余 omp/pi 请求保持既有子进程路径,不迁移。
    if launch.engine_impl.transport_for(wsl_tp.is_some()) == Transport::Own
        || (engine == "omp" && pi_family::acp_plan_requested(&launch.req))
    {
        // 本机驱动没有远端路径:远程工作区显式拒绝(与旧行为一致),而不是
        // 静默起一个连不上远端工作区的本地会话。codex/grok 在上面退回 child。
        if wsl_tp.is_some() {
            return Err(format!("引擎 {engine} 不支持远程工作区(WSL)"));
        }
        // The child path resolves codex's provider credentials further down;
        // the app-server driver owns its own process, so it needs them here.
        if engine == "codex" && !codex_read_only::requested(&launch.req) {
            codex_provider_env::apply(&mut launch.built.command).await;
        }

        limit_codex_rollout_if_needed(engine, false, &launch.built.command, &launch.req).await?;
        return send_host_stream(run, prepared.launch, prepared.artifacts, None);
    }
    send_child(run, prepared, workspace_path, followup, computer_use).await
}
pub(super) fn rollout_budget_session<'a>(
    engine: &str,
    local: bool,
    session_id: Option<&'a str>,
) -> Option<&'a str> {
    (engine == "codex" && local)
        .then_some(session_id)
        .flatten()
        .filter(|id| !id.trim().is_empty())
}

async fn limit_codex_rollout_if_needed(
    engine: &str,
    wsl: bool,
    command: &Command,
    req: &SendRequest,
) -> Result<(), String> {
    let Some(session_id) = rollout_budget_session(engine, !wsl, req.session_id.as_deref()) else {
        return Ok(());
    };
    let home = codex_home_for_command(command);
    let reserved =
        crate::history::codex_image_budget::current_attachment_chars(&req.images, &req.workspace);
    crate::history::codex_image_budget::limit_rollout(&home, Some(session_id), reserved).await
}

pub(super) fn codex_home_for_command(command: &Command) -> PathBuf {
    command
        .as_std()
        .get_envs()
        .find_map(|(key, value)| {
            key.to_string_lossy()
                .eq_ignore_ascii_case("CODEX_HOME")
                .then(|| value.map(PathBuf::from))
                .flatten()
        })
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(codex_home)
}
