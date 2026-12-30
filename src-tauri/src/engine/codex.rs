use super::{
    command_for_binary, images, push_session_id, BuiltCommand, Engine, EngineEvent, SendRequest,
    Transport,
};
use serde_json::Value;

/// Codex child transport: `codex exec --json` (verified against codex CLI
/// live). A local workspace sends through the app-server instead — only that
/// protocol carries the model's question tool (`item/tool/requestUserInput`);
/// `codex exec` answers every question itself.
pub struct CodexEngine;

/// Codex 0.180 exec resume ignores priority when the saved tier is standard.
/// Keep exec for the other WSL cases, including its process-only Fast opt-out.
pub(super) fn wsl_app_server(req: &SendRequest) -> bool {
    req.wsl && req.session_id.is_some() && req.service_tier.as_deref() == Some("priority")
}

/// TOML basic-string literal for a `-c key=<value>` override. codex parses
/// the value as TOML, so a Windows path's backslashes would otherwise read
/// as escape sequences.
fn toml_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Mount the app's computer-use driver on this one launch. codex discovers
/// MCP servers from `config.toml`, but `-c key=value` overrides (dotted path,
/// TOML-parsed value) apply to this process only: no file is written, so a
/// crash cannot strand our driver inside the user's config and there is
/// nothing to restore afterwards.
///
/// `-c` is a top-level option, so every caller has to add these BEFORE the
/// subcommand.
fn apply_computer_use(cmd: &mut tokio::process::Command, req: &SendRequest) -> Result<(), String> {
    if req.computer_use != Some(true) {
        return Ok(());
    }
    let spec = crate::computer_use::computer_use_spec()?;
    let name = spec.name;
    let args = spec
        .args
        .iter()
        .map(|arg| toml_string(arg))
        .collect::<Vec<_>>()
        .join(", ");
    let mut overrides = vec![
        format!("mcp_servers.{name}.command={}", toml_string(&spec.command)),
        format!("mcp_servers.{name}.args=[{args}]"),
    ];
    // Overlay control channel: the child reports action targets so the main
    // app's virtual cursor can follow (absent in tests).
    for (key, value) in &spec.env {
        overrides.push(format!(
            "mcp_servers.{name}.env.{key}={}",
            toml_string(value)
        ));
    }
    for value in overrides {
        cmd.arg("-c").arg(value);
    }
    Ok(())
}

/// Mount the per-bot memory tool on this one launch. Same `-c` override
/// mechanism as the computer-use driver above: no file is written, and the
/// Bot id rides in argv so concurrent sessions cannot cross ledgers.
fn apply_memory(cmd: &mut tokio::process::Command, req: &SendRequest) -> Result<(), String> {
    let Some(bot_id) = req.memory_bot.as_deref() else {
        return Ok(());
    };
    let spec = crate::memory::mcp::bound_spec(bot_id)?;
    let name = spec.name;
    let args = spec
        .args
        .iter()
        .map(|arg| toml_string(arg))
        .collect::<Vec<_>>()
        .join(", ");
    let mut overrides = vec![
        format!("mcp_servers.{name}.command={}", toml_string(&spec.command)),
        format!("mcp_servers.{name}.args=[{args}]"),
    ];
    for (key, value) in &spec.env {
        overrides.push(format!(
            "mcp_servers.{name}.env.{key}={}",
            toml_string(value)
        ));
    }
    for value in overrides {
        cmd.arg("-c").arg(value);
    }
    Ok(())
}

const SELECTION_REQUIRED: &str = "CCGUI_CODEX_PROVIDER_SELECTION_REQUIRED";
const INVALID_TOML: &str = "Invalid Codex channel config.toml";

pub(crate) fn channel_document(provider: &Value) -> Result<toml::Table, String> {
    let Some(text) = provider.pointer("/settingsConfig/config") else {
        return Ok(toml::Table::new());
    };
    // Do not put parser diagnostics here: they can contain credentials from TOML.
    toml::from_str(text.as_str().ok_or(INVALID_TOML)?).map_err(|_| INVALID_TOML.into())
}

pub(super) fn channel_config(
    provider: &Value,
    env: &std::collections::HashMap<String, String>,
) -> Result<toml::Table, String> {
    use toml::Value as Toml;
    let mut config = channel_document(provider)?;
    if config.is_empty() {
        if let Some(model) = provider
            .get("model")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            config.insert("model".into(), Toml::String(model.into()));
        }
    }
    if let Some((id, url)) = channel_endpoint(&config, Some(env))? {
        let id = id.to_owned();
        config.insert("model_provider".into(), Toml::String(id.clone()));
        // Keep the selected table's protocol, headers and other options intact.
        let entries = config
            .entry("model_providers")
            .or_insert_with(|| Toml::Table(Default::default()))
            .as_table_mut()
            .ok_or(SELECTION_REQUIRED)?;
        let table = entries.entry(id.clone()).or_insert_with(|| {
            Toml::Table(toml::Table::from_iter([
                (
                    "name".into(),
                    Toml::String(if id == "ccgui" { "CC GUI".into() } else { id }),
                ),
                ("wire_api".into(), Toml::String("responses".into())),
            ]))
        });
        table
            .as_table_mut()
            .ok_or(SELECTION_REQUIRED)?
            .insert("base_url".into(), Toml::String(url));
    }
    Ok(config)
}

// Only a document with no provider declarations can use legacy fields. In
// particular an auth record cannot turn a failed selection into a default.
pub(crate) fn channel_endpoint<'a>(
    config: &'a toml::Table,
    env: Option<&std::collections::HashMap<String, String>>,
) -> Result<Option<(&'a str, String)>, String> {
    let legacy_url = env.and_then(|env| env.get("OPENAI_BASE_URL"));
    let legacy_auth = env.is_some_and(|env| env.contains_key("OPENAI_API_KEY"));
    let providers = config
        .get("model_providers")
        .map(|value| value.as_table().ok_or(SELECTION_REQUIRED))
        .transpose()?;
    let selected = match config.get("model_provider") {
        Some(value) => value.as_str().ok_or(SELECTION_REQUIRED)?,
        None => match providers {
            Some(entries) if entries.len() == 1 => entries.keys().next().unwrap(),
            Some(_) => return Err(SELECTION_REQUIRED.into()),
            None if legacy_url.is_some() || legacy_auth => "ccgui",
            None => return Ok(None),
        },
    };
    if selected.trim().is_empty() || selected.chars().any(char::is_control) {
        return Err(SELECTION_REQUIRED.into());
    }
    match providers.and_then(|entries| entries.get(selected)) {
        Some(entry) => {
            let url = entry
                .get("base_url")
                .and_then(toml::Value::as_str)
                .map(str::trim)
                .filter(|url| !url.is_empty())
                .ok_or(SELECTION_REQUIRED)?;
            Ok(Some((selected, url.to_owned())))
        }
        // A bare native provider ID carries no channel endpoint or credentials.
        // Fork validation can compare its identity. Save and launch still need
        // a concrete destination and must not synthesize one for that ID.
        None if selected != "openai"
            && providers.is_none()
            && env.is_some_and(|env| env.is_empty()) =>
        {
            Ok(None)
        }
        None => {
            let flat = !config.contains_key("model_provider");
            if flat || selected == "openai" {
                // Explicit built-in selection ignores any stale endpoint mirror.
                let base_url = if flat { legacy_url } else { None };
                return Ok(Some((
                    selected,
                    base_url
                        .cloned()
                        .unwrap_or_else(|| "https://api.openai.com/v1".into()),
                )));
            }
            Err(SELECTION_REQUIRED.into())
        }
    }
}

pub(crate) fn codex_config_base_url(config: &toml::Table) -> Result<Option<String>, String> {
    Ok(channel_endpoint(config, None)?.map(|(_, url)| url))
}

fn configure_channel_auth(
    command: &mut tokio::process::Command,
    config: &mut toml::Table,
    env: &std::collections::HashMap<String, String>,
) -> Result<(), String> {
    use toml::Value as Toml;
    let api_key = env.get("OPENAI_API_KEY");
    if let Some(key) = api_key {
        let selected = config
            .get("model_provider")
            .and_then(Toml::as_str)
            .unwrap_or("openai")
            .to_string();
        let providers = config
            .entry("model_providers")
            .or_insert_with(|| Toml::Table(Default::default()))
            .as_table_mut()
            .ok_or("Codex channel model_providers must be a table")?;
        let table = providers
            .entry(selected.clone())
            .or_insert_with(|| Toml::Table(Default::default()))
            .as_table_mut()
            .ok_or("Codex channel provider must be a table")?;
        table
            .entry("name")
            .or_insert_with(|| Toml::String(selected));
        table.insert("env_key".into(), Toml::String("CCGUI_CODEX_API_KEY".into()));
        table.insert("requires_openai_auth".into(), Toml::Boolean(false));
        table.remove("experimental_bearer_token");
        command.env("CCGUI_CODEX_API_KEY", key);
    }
    if let Some(providers) = config
        .get_mut("model_providers")
        .and_then(Toml::as_table_mut)
    {
        for (index, (_, table)) in providers.iter_mut().enumerate() {
            provider_env(command, env, table, index)?;
        }
    }
    Ok(())
}

// Provider documents may authenticate via literal headers or a bearer
// token. Move those to env too, so process listings do not reveal them.
fn provider_env(
    command: &mut tokio::process::Command,
    env: &std::collections::HashMap<String, String>,
    table: &mut toml::Value,
    provider_index: usize,
) -> Result<(), String> {
    use toml::Value as Toml;
    let table = table
        .as_table_mut()
        .ok_or("Codex channel provider must be a table")?;
    if let Some(token) = table.remove("experimental_bearer_token") {
        let token = token
            .as_str()
            .ok_or("Codex channel bearer token must be a string")?;
        let key = format!("CCGUI_CODEX_BEARER_{provider_index}");
        command.env(&key, token);
        table.insert("env_key".into(), Toml::String(key));
        table.insert("requires_openai_auth".into(), Toml::Boolean(false));
    }
    if let Some(headers) = table.remove("http_headers") {
        let headers = headers
            .as_table()
            .ok_or("Codex channel headers must be a table")?;
        let env_headers = table
            .entry("env_http_headers")
            .or_insert_with(|| Toml::Table(Default::default()))
            .as_table_mut()
            .ok_or("Codex channel env headers must be a table")?;
        for (header_index, (header, value)) in headers.iter().enumerate() {
            let value = value
                .as_str()
                .ok_or("Codex channel header must be a string")?;
            let key = env_headers
                .entry(header.clone())
                .or_insert_with(|| {
                    Toml::String(format!(
                        "CCGUI_CODEX_HEADER_{provider_index}_{header_index}"
                    ))
                })
                .as_str()
                .ok_or("Codex channel header env key must be a string")?;
            // Preserve the CLI's env-header-over-literal-header precedence.
            if !env.contains_key(key) && std::env::var_os(key).is_none() {
                command.env(key, value);
            }
        }
    }
    Ok(())
}

/// Process-scoped equivalents of the provider keys formerly written into
/// config.toml/auth.json. Explicit model/effort picks still win.
pub(super) fn apply_channel(
    command: &mut tokio::process::Command,
    provider: &Value,
    env: &std::collections::HashMap<String, String>,
    req: &SendRequest,
) -> Result<(), String> {
    let mut config = channel_config(provider, env)?;
    if config.contains_key("model_provider") && !config.contains_key("model_providers") {
        return Err(SELECTION_REQUIRED.into());
    }
    configure_channel_auth(command, &mut config, env)?;
    // Keep the existing provider contract: unrelated native hooks, trust and
    // MCP settings are inherited, not replaced by a channel's document.
    // `disable_response_storage` is retired by current Codex versions: they
    // log it as an ignored session flag, so saved legacy channels must not
    // keep injecting it as a process override.
    for key in [
        "model",
        "model_provider",
        "model_reasoning_effort",
        "model_context_window",
        "model_auto_compact_token_limit",
        "preferred_auth_method",
        "model_providers",
    ] {
        if (key == "model" && req.model.is_some())
            || (key == "model_reasoning_effort" && req.effort.is_some())
        {
            continue;
        }
        if let Some(value) = config.get(key) {
            command.arg("-c").arg(format!("{key}={value}"));
        }
    }
    Ok(())
}

// Native client identity makes Codex treat the app-server as first-party,
// unlocking skill MCP auto-install. Keep it off on every app-server launch,
// including metadata-only RPCs. Older CLIs ignore unknown feature keys.
pub(super) fn app_server_subcommand(cmd: &mut tokio::process::Command) {
    cmd.arg("-c")
        .arg("features.skill_mcp_dependency_install=false")
        .arg("app-server");
}

impl Engine for CodexEngine {
    fn id(&self) -> &'static str {
        "codex"
    }

    /// Codex's app-server is the only transport that can hand the user a
    /// question: `codex exec` declares `request_user_input is not supported in
    /// exec mode` and picks the answers itself.
    fn drives_own_transport(&self) -> bool {
        true
    }

    /// WSL commands always go through the child path's SSH wrapper first.
    /// Priority resumes hand the wrapped stdio pipes to the app-server driver.
    fn transport_for(&self, wsl: bool) -> Transport {
        if wsl {
            Transport::Child
        } else {
            Transport::Own
        }
    }

    /// The command the driver spawns. Model/effort/provider flags land on it
    /// from [`apply_channel`] like any child; only the app-server's own
    /// switches live here (the question tool on, skill MCP auto-install off).
    fn host_command(&self, req: &SendRequest, bin: &str) -> Result<BuiltCommand, String> {
        let mut cmd = if req.wsl {
            // Use the distro binary. Never resolve a local Windows CLI shim
            // or mount tools backed by host executables on the remote server.
            tokio::process::Command::new(bin)
        } else {
            let mut cmd = command_for_binary(bin);
            apply_computer_use(&mut cmd, req)?;
            apply_memory(&mut cmd, req)?;
            cmd
        };
        app_server_subcommand(&mut cmd);
        // Local chat can ask the user. Preserve non-interactive exec behavior in WSL.
        cmd.arg(if req.wsl { "--disable" } else { "--enable" });
        cmd.arg("default_mode_request_user_input");
        if let Some(tier) = req.service_tier.as_deref() {
            if !matches!(tier, "default" | "priority") {
                return Err("Invalid Codex service tier".to_string());
            }
            // A legacy thread without saved settings can persist even a process
            // default on resume. Defer the override until validation succeeds.
            if req.session_id.is_none() {
                cmd.arg("-c").arg(format!("service_tier=\"{tier}\""));
            }
        }
        if let Some(effort) = req.effort.as_deref() {
            cmd.arg("-c");
            cmd.arg(format!("model_reasoning_effort=\"{effort}\""));
        }
        Ok(BuiltCommand {
            command: cmd,
            stdin_payload: None,
            // The driver answers parked questions on this pipe.
            keep_stdin_open: true,
            cleanup_files: Vec::new(),
            mcp_restore: None,
            // The app-server assigns the thread id; a resume passes
            // thread/resume with the id the conversation already holds.
            preassigned_session_id: None,
        })
    }

    fn supports_images(&self) -> bool {
        true // -i/--image FILE
    }
    /// The driver mounts through `-c mcp_servers.…`, which both the
    /// app-server and the exec subcommand accept (see apply_computer_use).
    fn supports_computer_use(&self) -> bool {
        true
    }
    fn supports_memory(&self) -> bool {
        true
    }
    /// 按需条目：`-c mcp_servers.<name>.command/args` 按键合并到用户定义上，
    /// env/cwd/timeout 等继续继承。`-c` 写在 app-server 之后也生效（同上面
    /// 的 service_tier）。
    fn mount_on_demand(
        &self,
        built: &mut BuiltCommand,
        servers: &[crate::mcp::launch::OnDemandServer],
        _workspace: &std::path::Path,
    ) -> Result<(), String> {
        for server in servers {
            let Some(overrides) = server.codex_overrides(toml_string) else {
                continue;
            };
            for value in overrides {
                built.command.arg("-c").arg(value);
            }
        }
        Ok(())
    }
    fn supports_effort(&self) -> bool {
        true
    }
    fn supported_permissions(&self) -> &'static [&'static str] {
        &["auto", "manual", "bypass", "plan"]
    }

    /// 人工计划审批走 next_turn 生命周期(turn/start collaborationMode.plan
    /// → 完整 plan item → 批准后原子创建一次 default 执行 turn),由本机
    /// app-server 传输兑现(见 codex_app.rs);exec/WSL fallback 没有这条
    /// 协议,在 build_command 里继续受控拒绝。
    fn plan_approval(&self) -> super::plan_review::PlanApproval {
        super::plan_review::PlanApproval::Typed {
            review_kind: super::plan_review::PlanReviewKind::NextTurn,
            evidence: "0.154.0 experimental schema TurnStartParams.collaborationMode + item/completed plan item",
            limitations: "全部相关字段 EXPERIMENTAL；审批点=客户端仲裁；跨重启恢复需重取 plan item 比对",
        }
    }

    fn build_command(&self, req: &SendRequest, bin: &str) -> Result<BuiltCommand, String> {
        if super::codex_read_only::requested(req) {
            return Err("Codex read-only planning requires the local app-server; exec/WSL fallback is forbidden".into());
        }
        // Human plan approval exists only on the app-server transport
        // (collaborationMode turns); the exec/WSL fallback has no such
        // protocol, so an explicit plan request fails closed here instead of
        // silently degrading to an auto run.
        if req.permission.as_deref() == Some("plan") {
            return Err("Codex plan approval runs on the local app-server transport; the exec/WSL fallback cannot honor it".into());
        }
        // This path only serves a remote (WSL) workspace, and the injected
        // driver is the local app's own binary: the distro cannot run it.
        // Refuse before spawning instead of mounting a server that dies.
        if req.computer_use == Some(true) {
            return Err("操作电脑不支持远程工作区(WSL):注入的是本机驱动".into());
        }
        // Same reason: the memory server is this app's own binary.
        if req.memory_bot.is_some() {
            return Err("记忆工具不支持远程工作区(WSL):注入的是本机程序".into());
        }
        if wsl_app_server(req) {
            return self.host_command(req, bin);
        }
        let mut cmd = command_for_binary(bin);
        cmd.arg("exec");
        let mut preassigned = None;
        if let Some(session_id) = req.session_id.as_deref() {
            // `codex exec resume [OPTIONS] [SESSION_ID] [PROMPT]`
            cmd.arg("resume");
            cmd.arg("--json");
            cmd.arg(session_id);
            preassigned = Some(session_id.to_string());
        } else {
            cmd.arg("--json");
        }
        cmd.arg("--skip-git-repo-check");
        // exec auto-declines approval prompts, so "manual" is enforced by the
        // sandbox instead: read-only means nothing can change without the
        // user re-sending in a writable mode. codex exec has no plan mode.
        // Sandbox goes through -c sandbox_mode (not --sandbox): `exec resume`
        // dropped the --sandbox flag, while -c works on both subcommands.
        match self.resolve_permission(req.permission.as_deref()) {
            "bypass" => {
                cmd.arg("--dangerously-bypass-approvals-and-sandbox");
            }
            "manual" => {
                cmd.arg("-c");
                cmd.arg("sandbox_mode=\"read-only\"");
            }
            _ => {
                cmd.arg("-c");
                cmd.arg("sandbox_mode=\"workspace-write\"");
            }
        }
        if let Some(model) = req.model.as_deref() {
            cmd.arg("-m");
            cmd.arg(model);
        }
        // Reasoning effort maps onto codex's config key (TOML value, so the
        // string needs quotes). Pass the level through as-is: current models
        // accept low…ultra (catalog-ordered), including max.
        if let Some(effort) = req.effort.as_deref() {
            cmd.arg("-c");
            cmd.arg(format!("model_reasoning_effort=\"{effort}\""));
        }
        // Fast mode is Codex's service_tier=priority (same id the desktop app
        // uses). Explicit default opts out; None leaves the CLI's config alone.
        if let Some(tier) = req.service_tier.as_deref() {
            if !matches!(tier, "default" | "priority") {
                return Err("Invalid Codex service tier".to_string());
            }
            cmd.arg("-c");
            cmd.arg(format!("service_tier=\"{tier}\""));
            // WSL 走 exec resume，Codex 0.180 不接受 --service-tier，
            // 且会沿用会话保存的 priority。显式关闭时仅对本次进程禁用 Fast。
            if req.session_id.is_some() && tier == "default" {
                cmd.arg("-c").arg("features.fast_mode=false");
            }
        }
        for raw in &req.images {
            if let Some(path) = images::absolutize_image_path(raw, &req.workspace) {
                cmd.arg("-i");
                cmd.arg(path);
            }
        }
        // Prompt travels through stdin (`-`), never argv: on Windows the codex
        // shim is a `.cmd` batch file and cmd.exe cuts a multiline argument at
        // the first newline — every line after the first was dropped (or worse,
        // executed as a command). stdin also dodges cmd's `%VAR%` expansion of
        // quoted args. `codex exec [resume] -` reads the prompt from stdin.
        cmd.arg("-");
        Ok(BuiltCommand {
            command: cmd,
            stdin_payload: Some(req.prompt.clone()),
            keep_stdin_open: false,
            cleanup_files: Vec::new(),
            mcp_restore: None,
            preassigned_session_id: preassigned,
        })
    }

    fn parse_line(&self, line: &str, out: &mut Vec<EngineEvent>) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let event_type = value.get("type").and_then(Value::as_str).unwrap_or("");
        match event_type {
            "thread.started" => {
                push_session_id(&value, "thread_id", out);
            }
            "item.completed" => {
                let Some(item) = value.get("item") else {
                    return;
                };
                match item.get("type").and_then(Value::as_str) {
                    Some("agent_message") => {
                        if let Some(text) = item.get("text").and_then(Value::as_str) {
                            if !text.is_empty() {
                                out.push(super::assistant_message(text.to_string()));
                            }
                        }
                    }
                    Some("reasoning") => {
                        if let Some(text) = item.get("text").and_then(Value::as_str) {
                            if !text.is_empty() {
                                out.push(EngineEvent::Thinking(text.to_string()));
                            }
                        }
                    }
                    // codex exec has no delta events; tool calls surface as
                    // command_execution items.
                    Some("command_execution") => {
                        let name = item
                            .get("command")
                            .and_then(Value::as_str)
                            .unwrap_or("tool");
                        // The command string itself is the payload; wrap it so
                        // the timeline can expand a dedicated args panel.
                        let command = name.to_string();
                        out.push(super::tool_call_message(
                            name.chars().take(120).collect::<String>(),
                            Some(&Value::String(command)),
                        ));
                    }
                    _ => {}
                }
            }
            "turn.completed" => {
                let usage = value
                    .get("usage")
                    .cloned()
                    .map(|usage| attach_context_window(usage, &value));
                out.push(EngineEvent::Done {
                    session_id: None,
                    usage,
                });
            }
            "turn.failed" => {
                out.push(EngineEvent::Error(error_message(&value)));
            }
            // Non-terminal: codex emits `error` for every retry it is about
            // to make ("Reconnecting... 1/5 (...)") and once more with the
            // final message just before `turn.failed`. Verified against a
            // live run: both a retryable stream drop and a terminal 401
            // produce retries, one bare error line, then turn.failed. Only
            // turn.failed ends the turn — treating `error` as terminal
            // settled the UI and killed the CLI on the first reconnect, so
            // the turn died at 1/5 instead of continuing.
            "error" => {
                // codex announces every retry as `Reconnecting... N/M (...)`:
                // that line is live progress for the run status strip, not an
                // error. The bare error right before `turn.failed` (or any
                // other line) stays a non-terminal notice — only turn.failed
                // ends the turn.
                match parse_reconnect_notice(&value) {
                    Some((attempt, max, message)) => out.push(EngineEvent::Retry {
                        attempt,
                        max,
                        message,
                    }),
                    None => out.push(EngineEvent::Warn(error_message(&value))),
                }
            }
            _ => {}
        }
    }
}

fn attach_context_window(mut usage: Value, source: &Value) -> Value {
    if usage.get("model_context_window").is_none() {
        if let Some(window) = source.get("model_context_window").or_else(|| {
            source
                .get("info")
                .and_then(|i| i.get("model_context_window"))
        }) {
            if let Some(obj) = usage.as_object_mut() {
                obj.insert("model_context_window".to_string(), window.clone());
            }
        }
    }
    usage
}

/// codex's reconnect notice: `Reconnecting... 3/5 (stream disconnected …)`.
/// Returns `(attempt, max, reason)` so the run status line can show
/// "重试中 3/5"; `None` for every other error line.
fn parse_reconnect_notice(value: &Value) -> Option<(u64, u64, String)> {
    let text = error_message(value);
    let rest = text.strip_prefix("Reconnecting...")?.trim_start();
    let (counts, reason) = match rest.split_once('(') {
        Some((counts, reason)) => (counts.trim(), reason.trim_end_matches(')').trim()),
        None => (rest.trim(), ""),
    };
    let (attempt, max) = counts.split_once('/')?;
    Some((
        attempt.trim().parse().ok()?,
        max.trim().parse().ok()?,
        reason.to_string(),
    ))
}

/// Message text of a codex error payload: `error.message` when nested,
/// `error` or `message` when flat, with a generic fallback.
fn error_message(value: &Value) -> String {
    value
        .get("error")
        .and_then(|e| e.get("message").or(Some(e)).and_then(Value::as_str))
        .or_else(|| value.get("message").and_then(Value::as_str))
        .unwrap_or("codex turn failed")
        .to_string()
}

const UNSUPPORTED_EXEC_MESSAGE: &str = "当前 codex CLI 版本过旧，不支持 codex exec --json 调用方式（v1.0.0 起本应用改用此方式调用 codex）。请升级后重试：npm i -g @openai/codex@latest";

/// Probe outcomes cached per (bin, resuming) pair: re-probing every send
/// would add a full CLI startup (hundreds of ms through a Windows .cmd
/// shim) to each message. Only successes are cached — a cached failure
/// would keep blocking a user who already upgraded until an app restart.
static PREFLIGHT_CACHE: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, ()>>,
> = std::sync::LazyLock::new(Default::default);

/// Fail fast when the resolved codex binary predates the exec transport
/// (`codex exec --json`, plus `exec resume` for continuing sessions): such
/// CLIs exit 1 before emitting any event, which surfaced as a bare
/// "codex exited with status exit code: 1" banner. Probe flakes (spawn
/// failure, timeout, non-zero help exit) never block the send — the real
/// spawn surfaces its own error then.
pub(crate) async fn check_exec_support(bin: &str, resuming: bool) -> Result<(), String> {
    let key = format!("{bin}\u{0}{resuming}");
    if let Ok(cache) = PREFLIGHT_CACHE.lock() {
        if cache.contains_key(&key) {
            return Ok(());
        }
    }
    let result = match run_help_probe(bin).await {
        Some(help) if !exec_help_supported(&help, resuming) => {
            Err(UNSUPPORTED_EXEC_MESSAGE.to_string())
        }
        _ => Ok(()),
    };
    if result.is_ok() {
        if let Ok(mut cache) = PREFLIGHT_CACHE.lock() {
            cache.insert(key, ());
        }
    }
    result
}

/// `exec --help` output (stdout+stderr), or None on spawn failure/timeout/
/// non-zero exit. Verified live: current CLIs render `--json` under Options
/// and `resume` under Commands.
async fn run_help_probe(bin: &str) -> Option<String> {
    let mut cmd = command_for_binary(bin);
    cmd.args(["exec", "--help"]);
    cmd.stdin(std::process::Stdio::null());
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());
    cmd.kill_on_drop(true);
    #[cfg(windows)]
    super::hide_console(&mut cmd);
    let output = tokio::time::timeout(std::time::Duration::from_secs(8), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    Some(text)
}

/// `--json` is the hard requirement of the exec transport; continuing a
/// session additionally needs the `resume` subcommand.
fn exec_help_supported(help: &str, resuming: bool) -> bool {
    help.contains("--json") && (!resuming || help.contains("resume"))
}

#[cfg(test)]
mod tests;
