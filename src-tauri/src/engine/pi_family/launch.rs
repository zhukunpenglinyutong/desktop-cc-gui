use super::*;

pub(crate) fn omp_workspace_extension_dir(workspace: &std::path::Path) -> std::path::PathBuf {
    workspace.join(".pi").join("extensions")
}

/// Apply the opt-in once for both RPC and ACP launches. Tool constraints
/// always win; turning the switch off leaves native discovery/trust alone.
fn apply_workspace_extensions(engine: &str, req: &SendRequest, cmd: &mut tokio::process::Command) {
    if !req.workspace_extensions || req.no_tools || req.allowed_tools.is_some() {
        return;
    }
    if engine == "pi" {
        cmd.arg("--approve");
    } else if engine == "omp" {
        // prepare_launch already checked the directory. A second stat could
        // disagree with the choice between this command and the shared daemon.
        cmd.arg("--extension")
            .arg(omp_workspace_extension_dir(&req.workspace));
    }
}

/// omp 的显式 plan 请求由 ACP 计划传输承接：mod.rs 据此把该次发送路由进
/// send_host_stream 的 "omp" 臂（acp_turn::run_acp_turn），而不是普通
/// rpc-ui 子进程。
pub(crate) fn acp_plan_requested(req: &SendRequest) -> bool {
    req.permission.as_deref() == Some("plan")
}

/// ACP 计划会话的启动命令：`omp --mode acp`（src/cli/flag-tables.ts:
/// 123-127；`omp acp` 子命令等价，src/commands/acp.ts:30-33）。子进程由
/// omp_acp 驱动 spawn，stdin/stdout 是 JSON-RPC 管道，所以这里没有
/// stdin_payload，也不带 --extension ask 桥（ACP 的提问走 elicitation）。
/// 模型/effort 经 ACP 协议（session/set_config_option model|thinking）
/// 在握手后传入，不在 argv 上重复，保持用户选择不降级。
fn build_omp_acp_plan_command(
    req: &SendRequest,
    mut cmd: tokio::process::Command,
) -> Result<BuiltCommand, String> {
    // 审批点（planModeState/proposal handler）是纯内存状态，session/load
    // 不重注册（acp-agent.ts:670-736 vs 1844-1866）：恢复的会话没有可
    // 核验的人工等待点，spawn 前受控拒绝。
    if req.session_id.is_some() {
        return Err(omp_acp::RESUME_REFUSAL.to_string());
    }
    // 操作电脑的 MCP 注入只针对 rpc 通道验证过；ACP 计划路径未验证，
    // 受控拒绝而非静默降级。
    if req.computer_use == Some(true) {
        return Err(
            "操作电脑与 OMP ACP 计划会话不兼容：.omp/mcp.json 注入未在 ACP 传输验证".to_string(),
        );
    }
    cmd.args(["--mode", "acp"]);
    apply_workspace_extensions("omp", req, &mut cmd);
    // service-tier 没有 ACP 配置等价物，保持启动 flag（与 rpc 路径同一
    // 校验与 gating：仅显式 openai-codex 选择器才传）。在写入工作区前验证。
    apply_omp_service_tier(&mut cmd, req)?;
    // 记忆不受此限：它只是读写本机数据库，没有指针/急停这类绑定 rpc 通道
    // 的状态；同一个 omp 二进制读同一份工作区 mcp.json，omp_acp 驱动在回合
    // 结束时按引用计数恢复（与 rpc 路径同一条链）。
    let mcp_restore = if req.memory_bot.is_some() {
        let bot_id = req.memory_bot.as_deref().unwrap_or_default();
        cmd.env(crate::memory::mcp::BOT_ENV, bot_id);
        crate::computer_use::inject_workspace_mcp(
            &req.workspace,
            &[crate::memory::mcp::server_spec()?],
        )?
    } else {
        None
    };
    Ok(BuiltCommand {
        command: cmd,
        stdin_payload: None,
        keep_stdin_open: false,
        cleanup_files: Vec::new(),
        mcp_restore,
        preassigned_session_id: None,
    })
}

/// All three OMP launch paths (RPC, plan mode and daemon) must agree on
/// whether to send this OpenAI-only flag and which values are valid.
pub(crate) fn omp_service_tier(req: &SendRequest) -> Result<Option<&str>, String> {
    if !req.model.as_deref().is_some_and(|m| {
        m.strip_prefix("openai-codex/")
            .is_some_and(|id| !id.is_empty())
    }) {
        return Ok(None);
    }
    match req.service_tier.as_deref() {
        Some(tier @ ("default" | "priority")) => Ok(Some(tier)),
        Some(_) => Err("Invalid OMP OpenAI service tier".to_string()),
        None => Ok(None),
    }
}

fn apply_omp_service_tier(
    cmd: &mut tokio::process::Command,
    req: &SendRequest,
) -> Result<(), String> {
    if let Some(tier) = omp_service_tier(req)? {
        cmd.args(["--service-tier", tier]);
    }
    Ok(())
}

impl PiFamilyEngine {
    pub(super) fn prepare_command(
        &self,
        req: &SendRequest,
        bin: &str,
    ) -> Result<BuiltCommand, String> {
        let mut cmd = command_for_binary(bin);

        self.apply_tool_constraints(&mut cmd, req)?;
        // OMP 原生 ACP 计划流程（PRD §5-OMP 主方案）：显式 plan 请求改走
        // ACP 传输，omp_acp 驱动接管子进程（stdio JSON-RPC + elicitation
        // 停车）。计划审批是用户决策——这条命令行绝不携带
        // --plan-yolo/--plan-yolo-into/--auto-approve。
        if self.id == "omp" && acp_plan_requested(req) {
            return build_omp_acp_plan_command(req, cmd);
        }

        let rpc_mode = self.apply_transport(&mut cmd, req)?;
        self.apply_model_options(&mut cmd, req)?;
        self.apply_permissions_and_resume(&mut cmd, req, rpc_mode);
        if rpc_mode {
            return self.build_rpc_command(cmd, req);
        }
        // Image attachments as `@<abs path>` file references ahead of the
        // prompt. data: URLs can't be file-referenced; the frontend's paste
        // flow already materializes blobs to files, so anything left is
        // skipped here rather than breaking argv. rpc 模式拒绝 @file 参数,
        // omp 的图片改走 prompt 命令的 base64 字段(见下)。
        for raw in &req.images {
            if let Some(absolute) = images::absolutize_image_path(raw, &req.workspace) {
                cmd.arg(format!("@{}", absolute.display()));
            }
        }
        // Prompt travels through stdin, never argv: on Windows the pi shim is a
        // `.cmd` batch file spawned via `cmd /c`, and cmd.exe cuts a multiline
        // argument at the first newline - every line after the first was
        // dropped. pi joins piped stdin into the initial message
        // (`readPipedStdin` -> `buildInitialMessage`), so the prompt rides
        // stdin verbatim, matching codex; `@<abs path>` image refs stay in argv.
        Ok(BuiltCommand {
            command: cmd,
            stdin_payload: Some(req.prompt.clone()),
            keep_stdin_open: false,
            cleanup_files: Vec::new(),
            mcp_restore: None,
            preassigned_session_id: None,
        })
    }

    fn apply_tool_constraints(
        &self,
        cmd: &mut tokio::process::Command,
        req: &SendRequest,
    ) -> Result<(), String> {
        if req.no_tools {
            if self.id != "pi" || req.allowed_tools.is_some() || req.computer_use == Some(true) {
                return Err(
                    "tool-less runs are only supported on Pi without tool lists or computer use"
                        .into(),
                );
            }
            cmd.args(["--no-tools", "--no-mcp", "--no-extensions", "--no-session"]);
        } else if let Some(tools) = req.allowed_tools.as_deref() {
            if self.id != "pi"
                || tools.is_empty()
                || tools
                    .iter()
                    .any(|tool| !matches!(tool.as_str(), "read" | "grep" | "find" | "ls"))
                || req.computer_use == Some(true)
            {
                return Err("read-only tool constraints require Pi built-in read/grep/find/ls tools without computer use".into());
            }
            if req.session_id.as_deref().is_some_and(|session| {
                session.contains('/') || session.contains('\\') || session.ends_with(".jsonl")
            }) {
                return Err(
                    "read-only Pi runs accept session IDs, not writable session file paths".into(),
                );
            }
            cmd.args(["--no-extensions", "--tools", &tools.join(",")]);
        }

        Ok(())
    }

    fn apply_transport(
        &self,
        cmd: &mut tokio::process::Command,
        req: &SendRequest,
    ) -> Result<bool, String> {
        // pi 与 omp 都走 rpc:提问对话框以 extension_ui_request 帧到达、应答
        // 写回 stdin。omp 用 rpc-ui(hasUI 打开 CLI 内置 ask);pi 用 rpc 加
        // 自带的 ask 桥扩展(pi 没有内置提问工具)。
        let rpc_ui = self.id == "omp";
        let rpc_mode = rpc_ui || self.id == "pi";
        if rpc_ui {
            cmd.arg("--mode");
            cmd.arg("rpc-ui");
            cmd.arg("--extension");
            cmd.arg(ensure_pi_ask_bridge()?);
        } else if rpc_mode {
            cmd.arg("--mode");
            cmd.arg("rpc");
            if req.allowed_tools.is_none() && !req.no_tools {
                cmd.arg("--extension");
                cmd.arg(ensure_pi_ask_bridge()?);
            }
        } else {
            cmd.arg("--print");
            cmd.arg("--mode");
            cmd.arg("json");
        }
        apply_workspace_extensions(self.id, req, cmd);

        Ok(rpc_mode)
    }

    fn apply_model_options(
        &self,
        cmd: &mut tokio::process::Command,
        req: &SendRequest,
    ) -> Result<(), String> {
        if let Some(model) = req.model.as_deref() {
            cmd.arg("--model");
            cmd.arg(model);
        }
        // Only explicit OpenAI-Codex selectors opt into this per-app preference.
        // Never leak it to pi, another provider or an unknown CLI default.

        if self.id == "omp" {
            apply_omp_service_tier(cmd, req)?;
        }
        // Let the CLI encode thinking for the selected provider; adding generic
        // effort fields in the bridge breaks Responses and other strict APIs.
        if let Some(effort) = req.effort.as_deref() {
            cmd.arg("--thinking");
            cmd.arg(effort);
        }

        Ok(())
    }

    fn apply_permissions_and_resume(
        &self,
        cmd: &mut tokio::process::Command,
        req: &SendRequest,
        rpc_mode: bool,
    ) {
        match self.resolve_permission(req.permission.as_deref()) {
            // Skips every approval tier for this run, and also sets the
            // session's explicit auto-approve flag (not just the setting), so
            // the ACP permission gate stands down too.
            "bypass" => {
                cmd.arg("--auto-approve");
            }
            // "auto": leave the CLI's own tools.approvalMode alone. omp 的
            // 显式 plan 请求已在上面改走 ACP 命令（build_omp_acp_plan_command
            // 在 prepare_launch 的门禁之后），到不了这个 rpc 分支；pi 的
            // plan 请求被 ensure_plan_approval 在构建命令前受控拒绝。
            _ => {}
        }
        if let Some(session_id) = req.session_id.as_deref() {
            if !session_id.starts_with('-') {
                // rpc 模式的 resume:omp 用 `--resume`(接受 id 前缀),pi 用
                // `--session <id>`(--session-id 在 pi 是「给新会话指派
                // id」,不是恢复)。pi 的 json 一次性模式才走 --session-id。
                if self.id == "omp" {
                    cmd.arg("--resume");
                } else if rpc_mode {
                    cmd.arg("--session");
                } else {
                    cmd.arg("--session-id");
                }
                cmd.arg(session_id);
            }
        }
    }

    fn rpc_payload(&self, req: &SendRequest) -> Result<String, String> {
        // rpc 模式的 prompt 是 stdin 上的 NDJSON 命令(位置参数不派发)。
        // 命令按序执行:get_state 拿 sessionId(json 模式的 session 头帧
        // 在 rpc 没有等价物)→下发任务;omp 额外先协商 v2 分片。早写无
        // 害:输入循环在 session 就绪后才启动,管道会缓冲这些行。
        let is_omp_compact = self.id == "omp" && req.native_compact && req.images.is_empty();
        // OMP 将 /compact 作为本地 RPC 命令处理。用普通 prompt 会得到
        // agentInvoked:false 和 command_output,但不会发 agent_end,宿主因此
        // 永远等不到回合终态。原生命令的 response 在压缩完成后才返回。
        let request = if is_omp_compact {
            serde_json::json!({ "id": "ccgui-compact", "type": "compact" })
        } else {
            let mut prompt = serde_json::json!({
                "id": "ccgui-prompt",
                "type": "prompt",
                "message": req.prompt,
            });
            if !req.images.is_empty() {
                let mut payloads = Vec::new();
                for raw in &req.images {
                    let (mime, data) = images::load_image(raw, &req.workspace)?;
                    payloads.push(serde_json::json!({
                        "type": "image",
                        "data": data,
                        "mimeType": mime,
                    }));
                }
                prompt["images"] = Value::Array(payloads);
            }
            prompt
        };
        // v2 分片协商是 omp 的 fork 自加;pi 只有 v1(超大帧截断降级,
        // 不影响会话)。json 模式的 session 头帧在 rpc 没有等价物,
        // get_state 响应带回 sessionId。
        let mut lines = Vec::new();
        if self.id == "omp" {
            lines.push(serde_json::json!({"id": "ccgui-negotiate", "type": "negotiate_protocol", "protocolVersion": 2}).to_string());
        }
        if let Some(effort) = req
            .effort
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
        {
            lines.push(serde_json::json!({"id": "ccgui-effort", "type": "set_thinking_level", "level": effort}).to_string());
        }
        lines.push(serde_json::json!({"id": "ccgui-state", "type": "get_state"}).to_string());
        lines.push(request.to_string());
        let payload = lines.join("\n");

        Ok(payload)
    }

    fn build_rpc_command(
        &self,
        mut cmd: tokio::process::Command,
        req: &SendRequest,
    ) -> Result<BuiltCommand, String> {
        let payload = self.rpc_payload(req)?;
        // omp 没有 --mcp-config 启动参数(MCP 只从固定文件发现):
        // 注入工作区 .omp/mcp.json,回合结束按引用计数恢复,崩溃残留
        // 由下次启动的 sweep 兜底(见 computer_use::inject_workspace_mcp)。
        // 文档里不带每次运行的 Bot id:并发的不同 Bot 会话共用这一个文件，
        // 身份靠父进程环境变量传给各自拉起的 MCP 子进程。
        let mut specs = Vec::new();
        if req.computer_use == Some(true) && self.id == "omp" {
            specs.push(crate::computer_use::computer_use_spec()?);
        }
        if let Some(bot_id) = req.memory_bot.as_deref() {
            cmd.env(crate::memory::mcp::BOT_ENV, bot_id);
            specs.push(crate::memory::mcp::server_spec()?);
        }
        let mcp_restore = crate::computer_use::inject_workspace_mcp(&req.workspace, &specs)?;
        Ok(BuiltCommand {
            command: cmd,
            stdin_payload: Some(payload),
            // 提问应答(extension_ui_response)在同一根 stdin 上回写;
            // Done 事件落定时 reader 会关闭它,rpc 进程随之 drain 退出。
            keep_stdin_open: true,
            cleanup_files: Vec::new(),
            mcp_restore,
            preassigned_session_id: None,
        })
    }
}
