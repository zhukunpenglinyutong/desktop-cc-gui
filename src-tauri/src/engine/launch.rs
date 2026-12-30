use super::*;

/// 显式计划请求的能力门禁:计划审批是用户决策,能力不足必须报错,禁止
/// 降级——auto/bypass、resolve_permission 的静默回退和自动批准参数
/// (如 --plan-yolo)都不能代替用户批准(PRD §1 原则 1/4、§3.1)。
/// prepare_launch 在构建命令与 spawn 之前调用;Typed/Legacy 路径放行。
pub(super) fn ensure_plan_approval(
    engine: &str,
    engine_impl: &dyn Engine,
    permission: Option<&str>,
) -> Result<(), String> {
    if permission == Some("plan") {
        if let PlanApproval::Unavailable { reason } = engine_impl.plan_approval() {
            return Err(format!(
                "engine {engine} cannot run a human-approved plan: {reason}"
            ));
        }
    }
    Ok(())
}
/// Resolve once for both command construction and daemon selection. Never
/// inspect a WSL path on the host or attach a host directory to remote argv.
pub(super) fn workspace_extensions_for_launch(
    db: &crate::db::Db,
    engine: &str,
    req: &mut SendRequest,
    wsl: bool,
) -> Result<bool, String> {
    if req.allowed_tools.is_some() || req.no_tools {
        return Ok(false);
    }
    match engine {
        "pi" if !wsl => Ok(crate::workspace_extensions::approve_pi_launch(db, req)),
        "omp" => omp_workspace_extensions_for_launch(db, &req.workspace, wsl),
        _ => Ok(false),
    }
}

pub(super) fn omp_workspace_extensions_for_launch(
    db: &crate::db::Db,
    workspace: &std::path::Path,
    wsl: bool,
) -> Result<bool, String> {
    let path = workspace.to_str().ok_or("invalid workspace path")?;
    if !wsl && crate::workspace_extensions::remote_registration(db, path)? {
        return Err("WSL 工作区连接信息不完整，无法在本机启动 OMP。".into());
    }
    if !crate::workspace_extensions::omp_enabled(db)? {
        return Ok(false);
    }
    if wsl || crate::workspace_extensions::wsl_share(path) {
        return Err(
            "OMP 工作区扩展仅支持本机。请在桌面端关闭 OMP 的工作区扩展后再使用 WSL。".into(),
        );
    }
    Ok(pi_family::omp_workspace_extension_dir(workspace).is_dir())
}

/// Engines that run the host's compact entry as a driver-level command instead
/// of a chat message: omp has a native `compact` rpc, and the codex app-server
/// has `thread/compact/start`. Every other engine still receives `/compact` as
/// a prompt and decides for itself what that means.
pub(super) fn honors_native_compact(engine: &str) -> bool {
    matches!(engine, "omp" | "codex")
}

/// Resolved launch parameters for one send: request, binary, built command.
pub(super) struct Launch {
    pub(super) claude_signature: Option<[u8; 32]>,
    pub(super) comparison_model: Option<Option<String>>,
    pub(super) req: SendRequest,
    pub(super) bin: String,
    pub(super) built: BuiltCommand,
    pub(super) engine_impl: Box<dyn Engine>,
}

pub(super) enum LaunchPurpose<'a> {
    Send(&'a crate::db::Db),
    /// Already checked for a workspace mount before staging any files.
    OmpPrewarm,
}

// Explicit channels own their model default. Only legacy local callers that
// omit both selectors inherit the desktop default; remote CLI config is separate.
pub(super) fn launch_model_selection(
    model: Option<String>,
    provider_id: Option<&str>,
    wsl: bool,
    desktop_default: Option<&String>,
) -> Option<String> {
    model
        .or_else(|| (!wsl && provider_id.is_none()).then(|| desktop_default.cloned()).flatten())
        .filter(|model| !model.trim().is_empty())
}

pub(super) fn launch_provider_selection(provider_id: Option<&str>, wsl: bool) -> Option<&str> {
    if wsl && provider_id.map(str::trim).filter(|id| !id.is_empty()).is_none() {
        Some(crate::config::LOCAL_PROVIDER_ID)
    } else {
        provider_id
    }
}

pub(super) fn resolve_launch_model(
    engine: &str,
    wsl: bool,
    model: Option<String>,
    provider: Option<&Value>,
    channel_env: &HashMap<String, String>,
) -> Option<String> {
    if engine == "claude" && !(wsl && provider.is_none()) {
        claude_channel::resolve_model(model.as_deref(), provider, channel_env)
    } else {
        model
    }
}

struct LaunchChannel {
    provider: Option<Value>,
    env: HashMap<String, String>,
}

impl LaunchChannel {
    fn from_provider(engine: &str, provider: Option<Value>) -> Result<Self, String> {
        let channel_env = provider
            .as_ref()
            .map(|p| crate::provider_files::channel_env(engine, p))
            .transpose()?
            .unwrap_or_default();

        Ok(Self {
            provider,
            env: channel_env,
        })
    }
    fn configure(
        &self,
        engine: &str,
        req: &SendRequest,
        built: &mut BuiltCommand,
    ) -> Result<(), String> {
        let channel_env = &self.env;
        for (key, value) in channel_env {
            built.command.env(key, value);
        }
        if engine == "codex" && codex_read_only::requested(req) {
            codex_read_only::stage(
                req,
                built,
                &codex_home(),
                &crate::paths::app_home().join("codex-plan-staging"),
            )?;
        }
        match (engine, self.provider.as_ref()) {
            ("claude", Some(provider)) => claude_channel::apply(built, provider, channel_env, req),
            ("codebuddy", Some(_)) => codebuddy::apply_channel(
                built,
                channel_env,
                req.model.as_deref(),
                &crate::paths::app_home().join("codebuddy-staging"),
            ),
            ("kimi", Some(_)) => kimi::apply_channel(&mut built.command, channel_env, req),
            ("codex", Some(provider)) => {
                codex::apply_channel(&mut built.command, provider, channel_env, req)
            }
            ("grok", Some(provider)) => grok::isolate_channel(built, provider, req),
            _ => Ok(()),
        }
    }
}

fn checked_tools(
    engine: &str,
    engine_impl: &dyn Engine,
    wsl: bool,
    memory_bot: Option<&str>,
    computer_use: Option<bool>,
    allowed_tools: Option<Vec<String>>,
    no_tools: bool,
) -> Result<Option<Vec<String>>, String> {
    // 记忆工具注入的是本机 exe + 本机数据库,远端(WSL)CLI 拉不起来。
    // 发送时提示词快照已经冻结(里面写着「用 memory 工具」),所以这里显式
    // 拒绝,而不是挂一个起不来的服务器让模型自己发现工具不存在。
    if wsl && memory_bot.is_some_and(|id| !id.trim().is_empty()) {
        return Err("记忆工具不支持远程工作区(WSL):注入的是本机程序".into());
    }
    // 工具白名单是硬约束：引擎不能兑现就直接拒绝启动（不降级为无约束）。
    let allowed_tools = match allowed_tools {
        Some(tools) if !tools.is_empty() => {
            if !engine_impl.supports_tool_constraints() {
                return Err(format!(
                    "engine {engine} does not support per-call tool constraints"
                ));
            }
            Some(
                tools
                    .into_iter()
                    .map(|tool| tool.trim().to_string())
                    .filter(|tool| !tool.is_empty())
                    .take(32)
                    .collect::<Vec<_>>(),
            )
        }
        Some(_) => return Err("tool constraints must not be empty".into()),
        None => None,
    };
    // 零工具轮次与白名单/电脑操控/记忆互斥：它们都会往进程里挂工具。
    if no_tools {
        if !engine_impl.supports_no_tools() {
            return Err(format!("engine {engine} does not support tool-less runs"));
        }
        if allowed_tools.is_some()
            || computer_use == Some(true)
            || memory_bot.is_some_and(|id| !id.trim().is_empty())
        {
            return Err("tool-less runs cannot carry tools, computer use or memory".into());
        }
    }

    Ok(allowed_tools)
}

fn granted_directories(additional_dirs: Vec<String>) -> Vec<String> {
    additional_dirs
        .into_iter()
        .map(|d| d.trim().to_string())
        .filter(|d| !d.is_empty() && Path::new(d).is_absolute())
        .take(32)
        .collect()
}

fn memory_bot_id(engine_impl: &dyn Engine, memory_bot: Option<String>) -> Option<String> {
    // Same rule for the memory tool: a bot id is only useful to an engine
    // that can mount the server. Shape-checked (it becomes argv/env on the
    // child) and capped like the run id.
    memory_bot
        .map(|id| id.trim().to_string())
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 128
                && id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        })
        .filter(|_| engine_impl.supports_memory())
}

pub(super) fn prepare_launch(
    purpose: LaunchPurpose<'_>,
    engine: &str,
    workspace_path: &str,
    session_id: Option<String>,
    prompt: String,
    prompt_contributions: Vec<PromptContribution>,
    native_compact: Option<bool>,
    image_paths: Option<Vec<String>>,
    model: Option<String>,
    effort: Option<String>,
    permission: Option<String>,
    additional_dirs: Vec<String>,
    provider_id: Option<String>,
    computer_use: Option<bool>,
    memory_bot: Option<String>,
    allowed_tools: Option<Vec<String>>,
    no_tools: bool,
    wsl: bool,
) -> Result<Launch, String> {
    let engine_impl = engine_by_id(engine).ok_or_else(|| format!("unknown engine: {engine}"))?;
    // 停用 still gates sending. Channel settings apply to this child below;
    // native CLI files remain the official configuration.
    crate::config::ensure_engine_enabled(engine)?;
    ensure_plan_approval(engine, engine_impl.as_ref(), permission.as_deref())?;

    let allowed_tools = checked_tools(
        engine,
        engine_impl.as_ref(),
        wsl,
        memory_bot.as_deref(),
        computer_use,
        allowed_tools,
        no_tools,
    )?;
    let selected_provider = launch_provider_selection(provider_id.as_deref(), wsl);
    let (channel_id, provider) = if wsl && selected_provider == Some(crate::config::LOCAL_PROVIDER_ID) {
        (crate::config::LOCAL_PROVIDER_ID.to_string(), None)
    } else {
        crate::config::resolve_launch_provider(engine, selected_provider)?
    };
    let channel = LaunchChannel::from_provider(engine, provider)?;
    let settings = crate::settings::read_settings().unwrap_or_default();
    // An explicit empty selection requests the channel's default.
    let model = launch_model_selection(model, provider_id.as_deref(), wsl, settings.default_models.get(engine));
    // WSL Claude resolves aliases in the remote CLI; the desktop map is local-only.
    let model = resolve_launch_model(engine, wsl, model, channel.provider.as_ref(), &channel.env);
    if let Some(id) = model
        .as_deref()
        .filter(|id| !crate::provider_models::is_chat_model_id(id))
    {
        return Err(format!("model {id} is not a chat model"));
    }
    let effort = effort
        .filter(|e| !e.trim().is_empty())
        .or_else(|| settings.default_efforts.get(engine).cloned())
        .filter(|e| !e.trim().is_empty());
    let mut req = SendRequest {
        session_id: session_id.filter(|s| !s.trim().is_empty()),
        workspace: PathBuf::from(workspace_path),
        wsl,
        prompt: effective_prompt(&prompt, prompt_contributions),
        prompt_contributions: Vec::new(),
        native_compact: native_compact.unwrap_or(false) && honors_native_compact(engine),
        images: image_paths.unwrap_or_default(),
        model,
        effort,
        service_tier: match engine {
            "omp" => settings.omp_openai_service_tier.clone(),
            "codex" => settings.codex_service_tier.clone(),
            _ => None,
        },
        permission: permission.filter(|p| !p.trim().is_empty()),
        additional_dirs: granted_directories(additional_dirs),
        provider_id: if channel.provider.is_some() || engine == "claude" {
            Some(channel_id)
        } else {
            provider_id.filter(|id| !id.trim().is_empty())
        },
        // Only honored by engines that can actually mount the driver.
        computer_use: computer_use.filter(|on| *on && engine_impl.supports_computer_use()),
        memory_bot: memory_bot_id(engine_impl.as_ref(), memory_bot),
        allowed_tools,
        no_tools,
        workspace_extensions: false,
    };
    match purpose {
        LaunchPurpose::Send(db) => {
            req.workspace_extensions = workspace_extensions_for_launch(db, engine, &mut req, wsl)?;
        }
        LaunchPurpose::OmpPrewarm if !omp_daemon::should_use_daemon(engine, &req, wsl) => {
            return Err("ineligible OMP prewarm".into());
        }
        LaunchPurpose::OmpPrewarm => {}
    }
    // Remote Codex runs inside the distro. A local codex.exe or cmd wrapper
    // would otherwise become the command name on the other side of SSH.
    let bin = if wsl && engine == "codex" {
        "codex".to_owned()
    } else {
        engine_bin(&settings, engine)
    };

    build_launch(engine, engine_impl, req, bin, channel)
}

fn build_launch(
    engine: &str,
    engine_impl: Box<dyn Engine>,
    req: SendRequest,
    bin: String,
    channel: LaunchChannel,
) -> Result<Launch, String> {
    let wsl = req.wsl;
    // Host-transport engines spawn through their driver instead: codex/grok
    // hand back the real app-server / ACP command the driver spawns verbatim
    // (channel flags and env land on it below, as for any child), while the
    // session-only engines keep the placeholder their driver never touches.
    let mut built = if engine_impl.transport_for(wsl) == Transport::Own {
        let mut own = engine_impl.host_command(&req, &bin)?;
        // The driver spawns this command with the workspace as its cwd.
        own.command.current_dir(&req.workspace);
        own
    } else if engine == "kimi" && channel.provider.is_some() {
        kimi::build_channel_command(&req, &bin)?
    } else {
        engine_impl.build_command(&req, &bin)?
    };
    // 按需启动的 MCP 条目：只对本机工作区、无工具白名单的普通发送生效
    // （远端 CLI 读不到本机 exe；只读/计划隔离要求零 MCP）。
    // 走常驻 OMP ACP 守护进程时，按需 MCP 直接在 ACP `mcpServers` 里包
    // `--mcp-lazy --`，不再写工作区 `.omp/mcp.json`。失败就保持随会话启动。
    if !wsl
        && req.allowed_tools.is_none()
        && !req.no_tools
        && !codex_read_only::requested(&req)
        && !omp_daemon::should_use_daemon(engine, &req, wsl)
    {
        let servers = crate::mcp::launch::on_demand_servers(engine, &req.workspace);
        if !servers.is_empty() {
            if let Err(error) = engine_impl.mount_on_demand(&mut built, &servers, &req.workspace) {
                eprintln!("[mcp-lazy] {engine}: on-demand mount skipped: {error}");
            }
        }
    }

    let configured = channel.configure(engine, &req, &mut built);
    if let Err(error) = configured {
        cleanup_staged_files(&built.cleanup_files);
        if let Some(restore) = &built.mcp_restore {
            restore.restore();
        }
        return Err(error);
    }
    let comparison_model = (engine == "claude").then(|| {
        models::claude_comparison_model(
            req.model.as_deref().unwrap_or("default"),
            &bin,
            channel.provider.as_ref().map(|_| &channel.env),
            &req.workspace,
            wsl,
        )
    });
    let claude_signature = if engine == "claude" && req.computer_use != Some(true) {
        let claude_home = engine_home(Some("CLAUDE_CONFIG_DIR"), ".claude");
        let claude_user_json = crate::mcp::config::claude_user_config_path();
        launch_signature::claude_digest(
            &built.command,
            &built.cleanup_files,
            &req.workspace,
            &claude_home,
            &claude_user_json,
        )
    } else {
        None
    };
    Ok(Launch {
        claude_signature,
        comparison_model,
        req,
        bin,
        built,
        engine_impl,
    })
}
