use super::{
    command_for_binary, images, push_session_id, tool_call_message_with_id,
    tool_call_patch_with_id, BuiltCommand, Engine, EngineEvent, SendRequest,
};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;

pub struct ClaudeEngine {
    /// Per-block partial JSON for tool_use inputs. Streamed as
    /// `input_json_delta` after a name-only `content_block_start`.
    pending_tool_json: Mutex<HashMap<u64, PendingTool>>,
    /// tool_use id -> tool name, recorded at `content_block_start` so a
    /// later `tool_result` (user message) can be attributed to its call.
    tool_names: Mutex<HashMap<String, String>>,
    /// tool_use id -> structured path argument, recorded at
    /// `content_block_stop` once the input JSON is complete. Permission
    /// denials resolve the real denied path from here instead of scraping
    /// the free-text error.
    tool_paths: Mutex<HashMap<String, String>>,
    tasks: Mutex<TaskLedger>,
    /// Post-compaction remaining context tokens from `compact_boundary` event,
    /// used to report accurate post-compaction usage instead of the turn's billing usage.
    compact_post_tokens: Mutex<Option<i64>>,
    /// A `task_notification` with status `stopped` was just seen: a resumed
    /// process stops its predecessor's background task and reports that as an
    /// empty zero-turn `result` before it answers the new message. That result
    /// ends nothing the user asked for.
    stopped_task_result_pending: Mutex<bool>,
}

struct PendingTool {
    name: String,
    id: Option<String>,
    json: String,
    tool_call_id: Option<String>,
}

/// Why the host denied a tool call. The model reads the deny text and its next
/// step differs: the user said no, nobody answered, or nobody was asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolDenial {
    /// The user pressed Deny on the approval card.
    User,
    /// The card got no answer before the host's deadline.
    Timeout,
    /// No card was shown: no chat UI, plan exit, or the visible turn had ended.
    Unshown,
}

/// Reply using the exact input parked by the host.
pub(crate) fn tool_permission_response(
    request_id: &str,
    tool_name: &str,
    reply: Result<&Value, ToolDenial>,
) -> Value {
    let response = match reply {
        Ok(input) => serde_json::json!({ "behavior": "allow", "updatedInput": input }),
        Err(denial) => {
            let message = match denial {
                ToolDenial::User => format!("The user denied permission for this {tool_name} call."),
                ToolDenial::Timeout => format!(
                    "Nobody answered the permission prompt for this {tool_name} call in time, so it was denied. Work around it, or tell the user what you would have run so they can approve it."
                ),
                ToolDenial::Unshown => format!(
                    "The {tool_name} call was denied automatically because its permission request could not be shown to the user. Work around it, or tell the user what you would have run so they can approve it another way."
                ),
            };
            serde_json::json!({ "behavior": "deny", "message": message })
        }
    };
    serde_json::json!({
        "type": "control_response",
        "response": { "subtype": "success", "request_id": request_id, "response": response },
    })
}

impl ClaudeEngine {
    pub fn new() -> Self {
        Self {
            pending_tool_json: Mutex::new(HashMap::new()),
            tool_names: Mutex::new(HashMap::new()),
            tool_paths: Mutex::new(HashMap::new()),
            tasks: Mutex::default(),
            compact_post_tokens: Mutex::new(None),
            stopped_task_result_pending: Mutex::new(false),
        }
    }

}

/// Process-local lifecycle data. A task id is reusable, and a run id may
/// disappear from snapshots. Never borrow a different call's identity.
#[derive(Clone, Debug)]
struct TaskReport {
    run: Option<String>,
    call: Option<String>,
    status: String,
    background: bool,
}

impl TaskReport {
    fn live(&self) -> bool {
        matches!(self.status.as_str(), "running" | "paused")
    }

    fn stopped(&self, id: &str, out: &mut Vec<EngineEvent>) {
        let mut value = serde_json::json!({"task_id": id, "run_id": self.run, "tool_use_id": self.call});
        value["is_backgrounded"] = Value::Bool(self.background);
        push_task_report(&value, "stopped", None, out);
    }
}

#[derive(Default)]
struct TaskLedger {
    current: HashMap<String, TaskReport>,
    // A known run is final even when the next report names a different
    // call. Without a native run id the call itself identifies the run.
    retired: std::collections::VecDeque<(String, TaskReport)>,
}

const MAX_LIVE_TASKS: usize = 256;

impl TaskLedger {
    fn retire(&mut self, id: &str, task: TaskReport) {
        if self.retired.len() == 256 {
            let (expired, old) = self.retired.pop_front().unwrap();
            if self.current.get(&expired).is_some_and(|t| {
                !t.live() && t.run == old.run && t.call == old.call
            }) {
                self.current.remove(&expired);
            }
        }
        self.retired.push_back((id.into(), task));
    }

    fn report(&mut self, mut value: Value, roster: bool, out: &mut Vec<EngineEvent>) -> bool {
        let subtype = value["subtype"].as_str().unwrap_or_default().to_owned();
        let started = subtype == "task_started";
        if subtype == "task_updated" {
            if let Some(Value::Object(patch)) = value.get_mut("patch").map(Value::take) {
                for (key, field) in patch {
                    if matches!(key.as_str(), "task_id" | "run_id" | "tool_use_id")
                        && !value[&key].is_null() && value[&key] != field
                    {
                        return false;
                    }
                    value[key] = field;
                }
            }
        }
        let Some(id) = value["task_id"].as_str().filter(|id| !id.trim().is_empty()).map(str::to_owned) else {
            return false;
        };
        let nonempty = |key: &str| {
            value[key]
                .as_str()
                .map(str::trim)
                .filter(|field| !field.is_empty())
                .map(str::to_owned)
        };
        let mut run = nonempty("run_id");
        let mut call = nonempty("tool_use_id");
        let previous = self.current.get(&id);
        let mut replacing = false;
        if let Some(old) = previous {
            if run.is_some() && run == old.run && call.is_none() {
                call.clone_from(&old.call);
                if let Some(call) = &call {
                    value["tool_use_id"] = Value::String(call.clone());
                }
            }
            // Starts and explicit roster replacements may establish a new
            // generation. Progress, patches and notifications never can.
            let different_run = run.is_some() && old.run.is_some() && run != old.run;
            let different_call = old.call.is_some() && call != old.call;
            if different_call && ((roster && call.is_none() && !different_run)
                || (run.is_some() && run == old.run)) {
                return false;
            }
            if run.is_none() && call == old.call && (call.is_some() || (!roster && !started)) {
                run.clone_from(&old.run);
                if let Some(run) = &run {
                    value["run_id"] = Value::String(run.clone());
                }
            }
            replacing = different_run || different_call || (run.is_none() && old.run.is_some())
                || (started && !old.live() && run.is_none() && call.is_none())
                || (!old.live() && (run != old.run || call != old.call));
            if replacing && !(started || roster) {
                // An explicit terminal for a superseded run can still settle
                // its own card. It never arms a stop or changes the live run.
                if let Some(status @ ("completed" | "failed" | "stopped")) = value["status"].as_str() {
                    if run.is_some() && self.retired.iter().any(|(prior_id, prior)| {
                        prior_id == &id && prior.run == run && (call.is_none() || call == prior.call)
                    }) {
                        push_task_report(&value, status, None, out);
                    }
                }
                return false;
            }
        }
        let same = previous.filter(|_| !replacing);
        let status = if started || subtype == "task_progress" {
            "running"
        } else if let Some(status) = value["status"].as_str() {
            status
        } else if roster {
            "running"
        } else if let Some(old) = same.filter(|_| subtype == "task_updated") {
            &old.status
        } else {
            return false;
        };
        let task = TaskReport {
            run,
            call,
            status: status.to_owned(),
            background: roster || task_backgrounded(&value)
                .unwrap_or_else(|| same.is_some_and(|old| old.background)),
        };
        let retired = self.retired.iter().any(|(prior_id, prior)| {
            prior_id == &id && match (&prior.run, &task.run) {
                (Some(a), Some(b)) => a == b,
                _ => task.call.is_some() && task.call == prior.call,
            }
        });
        if retired && (task.live() || same.is_none_or(|old| old.live())) {
            return false;
        }
        if task.live() && same.is_some_and(|old| !old.live()) {
            return false;
        }
        // Terminal reports stay in current for deduplication. Only a live
        // predecessor already occupies a slot, including a paused task.
        if task.live()
            && !previous.is_some_and(TaskReport::live)
            && self.current.values().filter(|task| task.live()).count() >= MAX_LIVE_TASKS
        {
            return false;
        }
        let arm_stop = subtype == "task_notification" && status == "stopped"
            && previous.is_none_or(|old| old.live());
        if let Some(old) = previous.filter(|old| replacing && old.live()) {
            if roster {
                old.stopped(&id, out);
            }
            self.retire(&id, old.clone());
        }
        if !task.live() && !retired {
            self.retire(&id, task.clone());
        }
        push_task_report(&value, &task.status, roster.then_some(true), out);
        self.current.insert(id, task);
        arm_stop
    }

    fn roster(&mut self, tasks: &[Value], out: &mut Vec<EngineEvent>) {
        let mut listed = std::collections::HashSet::new();
        // A malformed or duplicate row cannot prove any other task ended.
        if !tasks.iter().all(|t| t["task_id"].as_str().is_some_and(|id| {
            !id.trim().is_empty() && listed.insert(id)
        })) {
            return;
        }
        let mut changes = Vec::new();
        let mut removed = Vec::new();
        for (id, task) in &mut self.current {
            if task.background && task.status == "running" && !listed.contains(id.as_str()) {
                task.stopped(id, &mut changes);
                task.status = "stopped".into();
                removed.push((id.clone(), task.clone()));
            }
        }
        for (id, task) in removed {
            self.retire(&id, task);
        }
        for task in tasks {
            self.report(task.clone(), true, &mut changes);
        }
        let pending = self.current.values().filter(|t| t.background && t.status == "running").count();
        out.push(EngineEvent::BackgroundTasks { pending });
        out.extend(changes);
    }
}

fn task_backgrounded(value: &Value) -> Option<bool> {
    // Old task lifecycle payloads omit the flag. local_bash is background
    // shell work; local_agent may run in the foreground. Unknown types need
    // explicit evidence (the flag or membership in a background roster).
    value["is_backgrounded"].as_bool().or_else(|| match value["task_type"].as_str() {
        Some("local_bash") => Some(true),
        Some("local_agent") => Some(false),
        _ => None,
    })
}

fn push_task_report(value: &Value, status: &str, backgrounded: Option<bool>, out: &mut Vec<EngineEvent>) {
    let Some(task_id) = value.get("task_id").and_then(Value::as_str) else {
        return;
    };
    let mut details = serde_json::Map::new();
    if let Some(event) = value.get("subtype").and_then(Value::as_str) {
        if event == "task_started" {
            details.insert("event".into(), Value::String("started".into()));
        } else if event == "task_progress" {
            details.insert("event".into(), Value::String("progress".into()));
        }
    }
    for key in ["description", "summary", "task_type", "last_tool_name", "tool_use_id", "run_id"] {
        if let Some(text) = value
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            details.insert(key.into(), Value::String(text.to_string()));
        }
    }
    if let Some(backgrounded) = backgrounded.or_else(|| task_backgrounded(value)) {
        details.insert("is_backgrounded".into(), Value::Bool(backgrounded));
    }
    out.push(EngineEvent::ClaudeTask {
        id: task_id.to_string(),
        status: status.to_string(),
        details,
    });
}

impl Engine for ClaudeEngine {
    fn id(&self) -> &'static str {
        "claude"
    }

    /// Every assistant snapshot names the model that produced it.
    fn reports_served(&self) -> bool {
        true
    }

    fn supports_images(&self) -> bool {
        true
    }
    fn supports_computer_use(&self) -> bool {
        true
    }
    fn supports_memory(&self) -> bool {
        true
    }
    /// 按需条目经私有文件交给 `--mcp-config`：同名时它覆盖用户/项目/本地
    /// 作用域的定义（整条替换），只对这一次进程生效。`--mcp-config` 是可
    /// 重复的列表参数，追加在末尾不会吞掉别的参数。
    fn mount_on_demand(
        &self,
        built: &mut BuiltCommand,
        servers: &[crate::mcp::launch::OnDemandServer],
        _workspace: &std::path::Path,
    ) -> Result<(), String> {
        let path = crate::mcp::launch::stage_claude_config(servers, "claude-staging")?;
        built.cleanup_files.push(path.clone());
        built.command.arg("--mcp-config").arg(path);
        Ok(())
    }
    fn supports_effort(&self) -> bool {
        true
    }
    fn supported_permissions(&self) -> &'static [&'static str] {
        &["auto", "manual", "plan", "bypass"]
    }

    /// 只读工具约束：claude 的 plan 模式会拒绝一切编辑/命令，再叠加
    /// 逐次 --allowedTools 白名单与显式 --disallowedTools。
    fn supports_tool_constraints(&self) -> bool {
        true
    }

    /// 零工具轮次：`--tools ""` 卸掉全部内置工具，`--strict-mcp-config`
    /// 且不给 `--mcp-config` 就不连任何 MCP 服务器。
    fn supports_no_tools(&self) -> bool {
        true
    }

    fn build_command(&self, req: &SendRequest, bin: &str) -> Result<BuiltCommand, String> {
        let mut cmd = command_for_binary(bin);
        cmd.arg("-p");
        cmd.arg("--input-format");
        cmd.arg("stream-json");
        cmd.arg("--output-format");
        cmd.arg("stream-json");
        cmd.arg("--verbose");
        cmd.arg("--include-partial-messages");
        // SDK control protocol over stdin/stdout: permission asks — including
        // AskUserQuestion, whose dialog is this client's job — arrive as
        // can_use_tool control_requests. Without the flag the CLI treats
        // every ask as terminal and never mounts AskUserQuestion at all.
        cmd.arg("--permission-prompt-tool");
        cmd.arg("stdio");
        // Explicit tool allowlists are applied before any host approval prompt.
        let mut preapproved: Vec<&str> = Vec::new();
        if req.no_tools {
            // 纯文本轮次（插件介绍翻译）：输入是不可信的第三方文本，模型手里
            // 不能有任何工具。prepare_launch 已保证不带白名单/电脑操控/记忆，
            // 所以下面的 --mcp-config / --allowedTools 都不会出现。会话不落盘：
            // 这类轮次从不续接，也不该出现在历史里。
            cmd.arg("--tools");
            cmd.arg("");
            cmd.arg("--strict-mcp-config");
            cmd.arg("--permission-mode");
            cmd.arg("default");
            cmd.arg("--no-session-persistence");
        } else if let Some(tools) = req.allowed_tools.as_deref() {
            // 任务工作台的只读约束：plan 模式拒绝任何编辑/命令，再叠加
            // 白名单；headless -p 下未列入 --allowedTools 的工具会被拒。
            // 已知写工具额外显式 deny，防止模式解析差异。
            cmd.arg("--permission-mode");
            cmd.arg("plan");
            cmd.arg("--allowedTools");
            for tool in tools {
                cmd.arg(tool);
            }
            cmd.arg("--disallowedTools");
            for tool in ["Bash", "Edit", "Write", "NotebookEdit", "Task"] {
                if !tools.iter().any(|allowed| allowed == tool) {
                    cmd.arg(tool);
                }
            }
        } else {
            match self.resolve_permission(req.permission.as_deref()) {
                "bypass" => {
                    cmd.arg("--dangerously-skip-permissions");
                }
                mode => {
                    cmd.arg("--permission-mode");
                    cmd.arg(match mode {
                        "manual" => "default",
                        "plan" => "plan",
                        _ => "acceptEdits",
                    });
                    if mode == "auto" {
                        // acceptEdits pre-approves file edits only; WebSearch and
                        // WebFetch still ask, and headless -p cannot prompt, so
                        // the CLI would deny every web call outright. Pre-approve
                        // the two read-only network tools in auto mode.
                        preapproved.extend(["WebSearch", "WebFetch"]);
                    }
                }
            }
        }
        // App-served MCP children, one --mcp-config carrying all of them.
        // Computer use: the screenshot/input driver (see computer_use.rs),
        // pre-approved because a click-per-approval loop is unusable; the
        // user opted in via the computer-use dialog and the driver itself
        // fails closed on missing OS grants. Memory: the per-bot memory tool
        // (memory/mcp.rs), pre-approved because remembering is a background
        // bookkeeping act the user opted into per bot — the write gate is the
        // scan/capacity check in the server, not a per-call prompt.
        let mut mcp_servers = serde_json::Map::new();
        if req.computer_use == Some(true) {
            let spec = crate::computer_use::computer_use_spec()?;
            mcp_servers.insert(spec.name.clone(), crate::computer_use::mcp_server_json(&spec));
            preapproved.push("mcp__ccgui-computer");
        }
        if let Some(bot_id) = req.memory_bot.as_deref() {
            let spec = crate::memory::mcp::bound_spec(bot_id)?;
            mcp_servers.insert(spec.name.clone(), crate::computer_use::mcp_server_json(&spec));
            preapproved.push("mcp__ccgui-memory");
        }
        if !mcp_servers.is_empty() {
            let config = serde_json::json!({ "mcpServers": mcp_servers });
            cmd.arg("--mcp-config");
            cmd.arg(config.to_string());
        }
        if !preapproved.is_empty() {
            cmd.arg("--allowedTools");
            for tool in preapproved {
                cmd.arg(tool);
            }
        }
        if let Some(model) = req.model.as_deref() {
            cmd.arg("--model");
            // prepare_launch resolves aliases against the selected channel;
            // reading native settings here would remap independent channels.
            cmd.arg(model);
        }
        if let Some(effort) = req.effort.as_deref() {
            cmd.arg("--effort");
            cmd.arg(effort);
            cmd.env("CLAUDE_CODE_EFFORT_LEVEL", effort);
            // Token budget is a side channel for older CLIs; it must not rewrite the effort string.
            match effort {
                "medium" => {
                    cmd.env("MAX_THINKING_TOKENS", "16384");
                }
                "high" => {
                    cmd.env("MAX_THINKING_TOKENS", "65536");
                }
                "xhigh" => {
                    cmd.env("MAX_THINKING_TOKENS", "131072");
                }
                "max" | "ultra" => {
                    cmd.env("MAX_THINKING_TOKENS", "262144");
                }
                _ => {}
            }
        }
        // CLI 只能在启动时设置授权目录，目录变更后下一次发送会重新启动。
        let mut seen_dirs = std::collections::HashSet::new();
        for dir in &req.additional_dirs {
            let dir = dir.trim();
            if dir.is_empty()
                || dir == req.workspace.to_string_lossy()
                || !seen_dirs.insert(dir.to_string())
            {
                continue;
            }
            cmd.arg("--add-dir");
            cmd.arg(dir);
        }
        if let Some(session_id) = req.session_id.as_deref() {
            cmd.arg("--resume");
            cmd.arg(session_id);
        }
        let stdin_payload = images::claude_stdin_message(&req.prompt, &req.images, &req.workspace)?;
        Ok(BuiltCommand {
            command: cmd,
            stdin_payload: Some(stdin_payload),
            keep_stdin_open: true,
            cleanup_files: Vec::new(),
            mcp_restore: None,
            preassigned_session_id: None,
        })
    }

    fn parse_line(&self, line: &str, out: &mut Vec<EngineEvent>) {
        self.parse_line_with(line, out, true);
    }
}

impl ClaudeEngine {
    /// Parse one line of the Claude-style stdout protocol (CodeBuddy speaks it
    /// too). `drop_subagent_lines` opts into the `parent_tool_use_id` filter:
    /// Claude shares subagent (Task/Agent) lines with the main turn but they
    /// are not main-turn output — parsing them leaks subagent deltas and tool
    /// rows into the main timeline and makes a parked background run look like
    /// its follow-up started (`turn_resumed`) the moment the subagent does
    /// anything (#1641). CodeBuddy reports *foreground* subagents the same way
    /// and their writes must stay in the main timeline, so it passes `false`
    /// (#1647).
    pub(crate) fn parse_line_with(
        &self,
        line: &str,
        out: &mut Vec<EngineEvent>,
        drop_subagent_lines: bool,
    ) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let event_type = value.get("type").and_then(Value::as_str).unwrap_or("");
        if drop_subagent_lines
            && matches!(event_type, "assistant" | "user" | "stream_event")
            && value
                .get("parent_tool_use_id")
                .and_then(Value::as_str)
                .is_some_and(|id| !id.trim().is_empty())
        {
            return;
        }
        match event_type {
            "system" => {
                push_session_id(&value, "session_id", out);
                let subtype = value.get("subtype").and_then(Value::as_str);
                if subtype == Some("api_retry") {
                    // Live progress, not an error: the CLI backs off for
                    // minutes (10 attempts, 30s+ delays) and then continues.
                    // The run status line shows "重试中 x/y"; the detail
                    // rides along for its tooltip.
                    out.push(EngineEvent::Retry {
                        attempt: value.get("attempt").and_then(Value::as_u64).unwrap_or(0),
                        max: value
                            .get("max_retries")
                            .and_then(Value::as_u64)
                            .unwrap_or(0),
                        message: format_api_retry(&value),
                    });
                } else if subtype == Some("init") {
                    // The CLI only expands built-in, plugin and MCP-prompt
                    // commands in this session's parser; they have no file
                    // under `commands/` or `skills/`, so the `/` picker would
                    // never discover them on its own. Capture the advertised
                    // names here and let the catalog merge them.
                    if let Some(items) = value.get("slash_commands").and_then(Value::as_array) {
                        let commands: Vec<_> = items
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::trim)
                            .filter(|name| !name.is_empty())
                            .map(str::to_string)
                            .collect();
                        // [] explicitly disables commands. Missing or malformed
                        // data is not an authoritative update to the catalog.
                        if items.is_empty() || !commands.is_empty() {
                            out.push(EngineEvent::SlashCommands(commands));
                        }
                    }
                    // `system/init` is the only place the CLI reports which MCP
                    // servers it actually loaded. Capture it as an engine event
                    // (session-scoped snapshot for the MCP settings page); its
                    // `tools` list lets us attribute `mcp__<server>__<tool>`
                    // names back to each server.
                    let servers = value
                        .get("mcp_servers")
                        .or_else(|| value.get("mcpServers"))
                        .and_then(Value::as_array)
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(|item| {
                                    let name = item
                                        .get("name")
                                        .and_then(Value::as_str)
                                        .map(str::trim)
                                        .filter(|name| !name.is_empty())?;
                                    let status = item
                                        .get("status")
                                        .and_then(Value::as_str)
                                        .map(str::trim)
                                        .filter(|status| !status.is_empty())
                                        .map(str::to_string);
                                    Some((name.to_string(), status))
                                })
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    if !servers.is_empty() {
                        let tools = value
                            .get("tools")
                            .and_then(Value::as_array)
                            .map(|items| {
                                items
                                    .iter()
                                    .filter_map(Value::as_str)
                                    .map(str::to_string)
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_default();
                        out.push(EngineEvent::McpServers { servers, tools });
                    }
                } else if matches!(subtype, Some("task_started" | "task_progress" | "task_updated" | "task_notification")) {
                    let arm_stop = self.tasks.lock().unwrap_or_else(|e| e.into_inner())
                        .report(value, false, out);
                    if arm_stop {
                        *self.stopped_task_result_pending.lock().unwrap_or_else(|e| e.into_inner()) = true;
                    }
                } else if subtype == Some("background_tasks_changed") {
                    if let Some(tasks) = value.get("tasks").and_then(Value::as_array) {
                        self.tasks.lock().unwrap_or_else(|e| e.into_inner()).roster(tasks, out);
                    }
                } else if subtype == Some("compact_boundary") {
                    if let Some(post_tokens) = value
                        .get("compactMetadata")
                        .and_then(|m| m.get("postTokens").or_else(|| m.get("post_tokens")))
                        .and_then(Value::as_i64)
                    {
                        if let Ok(mut lock) = self.compact_post_tokens.lock() {
                            *lock = Some(post_tokens);
                        }
                        let usage_obj = serde_json::json!({
                            "input_tokens": post_tokens,
                            "total_tokens": post_tokens,
                        });
                        out.push(EngineEvent::Usage(usage_obj));
                    }
                }
            }
            "stream_event" => parse_stream_event(
                &self.pending_tool_json,
                &self.tool_names,
                &self.tool_paths,
                &value,
                out,
            ),
            "control_response" => {
                let response = &value["response"];
                if let Some(id) = response["request_id"]
                    .as_str()
                    .filter(|id| id.starts_with("ccgui-task-"))
                {
                    let result = if response["subtype"] == "success" {
                        Ok(response["response"].clone())
                    } else {
                        Err(response["error"].as_str().unwrap_or("Task control failed").to_string())
                    };
                    out.push(EngineEvent::TaskControlReply {
                        request_id: id.to_string(),
                        result,
                    });
                }
            }
            "assistant" => {
                // Full message snapshot; used as session-id and actual model source.
                push_session_id(&value, "session_id", out);
                let reported_model = value
                    .get("message")
                    .and_then(|m| m.get("model"))
                    .or_else(|| value.get("model"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let reported_effort = value
                    .get("message")
                    .and_then(|m| m.get("thinking_effort").or_else(|| m.get("effort")))
                    .or_else(|| value.get("thinking_effort"))
                    // Only use effort explicitly present in this streamed assistant
                    // payload. Local transcript metadata is not response evidence.
                    .or_else(|| value.get("effort"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                // `<synthetic>` marks messages the CLI fabricated locally
                // (errors, interrupts, local commands): not a served model,
                // and it must not replace the displayed model either.
                let served_model = reported_model.filter(|model| !model.starts_with('<'));
                if let Some(model) = served_model.clone() {
                    out.push(EngineEvent::Model(model));
                }
                if let Some(effort) = reported_effort.clone() {
                    out.push(EngineEvent::Effort(effort));
                }
                // The response's own account of what ran.
                if served_model.is_some() || reported_effort.is_some() {
                    out.push(EngineEvent::Served {
                        model: served_model,
                        effort: reported_effort,
                    });
                }
            }
            "user" => {
                // tool_result blocks carry permission denials as is_error
                // text (headless cannot prompt). Surface them so the UI can
                // offer a directory grant instead of letting the model
                // narrate a terminal prompt that does not exist.
                for (id, text) in tool_result_permission_denials(&value) {
                    // The denied call's structured input is authoritative:
                    // resolve the real path argument by tool_use id and only
                    // fall back to scraping the free-text error when the call
                    // was never seen (e.g. resumed transcript) or carries no
                    // path argument (e.g. Bash).
                    let tool = id
                        .as_ref()
                        .and_then(|id| self.tool_names.lock().ok()?.get(id).cloned());
                    if is_question_tool(tool.as_deref()) {
                        continue;
                    }
                    let path = id
                        .as_ref()
                        .and_then(|id| self.tool_paths.lock().ok()?.get(id).cloned())
                        .or_else(|| extract_absolute_path(&text));
                    out.push(EngineEvent::PermissionDenied {
                        tool,
                        path,
                        message: text,
                        tool_use_id: id,
                    });
                }
                // Tool result output emitted in response to tool_use. The
                // tool name is resolved from the tool_use_id recorded at
                // content_block_start, so the result patch lands on the
                // matching row even when tool calls run in parallel.
                if let Some(content) = value
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_array)
                {
                    for block in content {
                        if block.get("type").and_then(Value::as_str) == Some("tool_result") {
                            let tool_call_id = block.get("tool_use_id").and_then(Value::as_str);
                            let name = tool_call_id
                                .and_then(|id| {
                                    self.tool_names
                                        .lock()
                                        .ok()
                                        .and_then(|map| map.get(id).cloned())
                                })
                                .unwrap_or_default();
                            // Error blocks are surfaced as permission denials
                            // above (or narrated by the model); denial-shaped
                            // text without is_error stays silent for the same
                            // reason. Keep both out of the timeline panel to
                            // avoid double-reporting — but the call is over
                            // (a failed command is is_error), so tell the
                            // run-activity panel to stop listing it as running.
                            let is_error = block
                                .get("is_error")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            let is_permission_denial =
                                is_claude_permission_denial(&tool_result_block_text(block));
                            if is_error && !is_permission_denial {
                                let result = serde_json::json!({
                                    "isError": true,
                                    "aggregatedOutput": tool_result_block_text(block),
                                });
                                out.push(super::tool_result_patch_with_id(name, Some(&result), tool_call_id));
                                continue;
                            } else if is_error || is_permission_denial {
                                out.push(super::tool_settled(name, tool_call_id));
                                continue;
                            }
                            let res = value.get("toolUseResult").or_else(|| block.get("content"));
                            out.push(super::tool_result_patch_with_id(name, res, tool_call_id));
                        }
                    }
                }
            }
            "result" => {
                let stopped_task_result = self
                    .stopped_task_result_pending
                    .lock()
                    .map(|mut lock| std::mem::take(&mut *lock))
                    .unwrap_or(false);
                if stopped_task_result
                    && value.get("num_turns").and_then(Value::as_u64) == Some(0)
                    && value.get("is_error").and_then(Value::as_bool) != Some(true)
                    // Absent or blank: a CLI variant that omits `result` on
                    // this bookkeeping line must not resurrect the old bug.
                    && value
                        .get("result")
                        .and_then(Value::as_str)
                        .map_or(true, |text| text.trim().is_empty())
                {
                    return;
                }
                // Structured fallback: the final result lists every denial
                // of the turn. The frontend dedupes against the tool_result
                // signal above (same path), so double-reporting is harmless.
                if let Some(denials) = value.get("permission_denials").and_then(Value::as_array) {
                    for denial in denials {
                        let tool = denial
                            .get("tool_name")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|t| !t.is_empty())
                            .map(str::to_string);
                        if is_question_tool(tool.as_deref()) {
                            continue;
                        }
                        let path = denial.get("tool_input").and_then(super::tool_path_arg);
                        let tool_use_id = denial
                            .get("tool_use_id")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|id| !id.is_empty())
                            .map(str::to_string);
                        if tool.is_some() || path.is_some() {
                            out.push(EngineEvent::PermissionDenied {
                                tool,
                                path,
                                message: String::new(),
                                tool_use_id,
                            });
                        }
                    }
                }
                let session_id = value
                    .get("session_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let raw_usage = value.get("usage").cloned();
                let usage = if let Ok(mut lock) = self.compact_post_tokens.lock() {
                    match lock.take() {
                        Some(post_tokens) => Some(compact_usage(post_tokens, raw_usage.as_ref())),
                        None => raw_usage,
                    }
                } else {
                    raw_usage
                }
                .map(|usage| attach_reported_context_window(usage, &value));
                let is_error = value
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let subtype = value.get("subtype").and_then(Value::as_str).unwrap_or("");
                let localized_result = value
                    .get("result")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|text| !text.is_empty());
                if is_error || subtype.starts_with("error") {
                    out.push(EngineEvent::Error(
                        localized_result.unwrap_or("claude turn failed").to_string(),
                    ));
                } else {
                    // Local-only commands (`/usage`, `/context`, `/model`, ...)
                    // finish with `num_turns: 0` and no stream events: the
                    // CLI's answer exists only in `result`. Surface it as a
                    // settled assistant message so selecting one is not a
                    // blank turn. The stopped-task bookkeeping line returned
                    // above (empty result), and model turns count at least one
                    // turn.
                    if value.get("num_turns").and_then(Value::as_u64) == Some(0) {
                        if let Some(text) = localized_result {
                            out.push(EngineEvent::Message {
                                role: "assistant".to_string(),
                                text: text.to_string(),
                                path: None,
                                todos: None,
                                args: None,
                                result: None,
                                patch: false,
                                tool_call_id: None,
                            });
                        }
                    }
                    out.push(EngineEvent::Done { session_id, usage });
                }
            }
            "control_request" => {
                // SDK control protocol asks. AskUserQuestion surfaces to the
                // UI; tool approvals are dispatched separately. MCP elicitation
                // and unknown subtypes receive an immediate response.
                let request = value.get("request");
                let subtype = request
                    .and_then(|r| r.get("subtype"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let request_id = value
                    .get("request_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if request_id.is_empty() {
                    return;
                }
                if subtype == "can_use_tool" {
                    let tool_name = request
                        .and_then(|r| r.get("tool_name"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if tool_name == "AskUserQuestion" {
                        out.push(EngineEvent::Question {
                            request_id: request_id.to_string(),
                            tool_use_id: request
                                .and_then(|r| r.get("tool_use_id"))
                                .and_then(Value::as_str)
                                .map(str::to_string),
                            input: request
                                .and_then(|r| r.get("input"))
                                .cloned()
                                .unwrap_or(Value::Null),
                        });
                    } else {
                        out.push(EngineEvent::ControlPermission {
                            request_id: request_id.to_string(),
                            tool_name,
                            tool_use_id: request
                                .and_then(|r| r.get("tool_use_id"))
                                .and_then(Value::as_str)
                                .map(str::to_string),
                            input: request
                                .and_then(|r| r.get("input"))
                                .cloned()
                                .unwrap_or(Value::Null),
                        });
                    }
                } else if subtype == "elicitation" {
                    // MCP elicitation (form input / confirmation from an MCP
                    // server). No form UI here: decline so the MCP tool call
                    // settles instead of hanging the turn (issue #1432).
                    out.push(EngineEvent::ElicitationDecline {
                        request_id: request_id.to_string(),
                    });
                } else {
                    out.push(EngineEvent::ControlRequestError {
                        request_id: request_id.to_string(),
                        subtype: subtype.to_string(),
                    });
                }
            }
            "control_cancel_request" => {
                if let Some(request_id) = value.get("request_id").and_then(Value::as_str) {
                    out.push(EngineEvent::QuestionSettled {
                        request_id: request_id.to_string(),
                    });
                }
            }
            _ => {}
        }
    }
}

/// Fold the CLI's reported context window into a turn's usage.
///
/// Claude's `result` line carries the window per model under `modelUsage`
/// (`{ "<model>": { contextWindow, maxOutputTokens, … } }`); it never sends
/// `model_context_window`, which is the key the rest of the app reads. Without
/// this, every Claude turn fell through to the UI's assumed 200k — wrong for
/// the 1M `[1m]` variants, and unverifiable for the rest.
///
/// A turn can name several models (a subagent on a cheap model, background
/// work). The one that actually ran the turn is the one with the most tokens,
/// so its window wins; entries without a usable window are ignored.
fn attach_reported_context_window(mut usage: Value, source: &Value) -> Value {
    if usage.get("model_context_window").is_some() {
        return usage;
    }
    let Some(models) = source.get("modelUsage").and_then(Value::as_object) else {
        return usage;
    };
    let busiest = models
        .values()
        .filter_map(|model| {
            let window = model.get("contextWindow").and_then(Value::as_i64)?;
            if window <= 0 {
                return None;
            }
            let tokens: i64 = [
                "inputTokens",
                "outputTokens",
                "cacheReadInputTokens",
                "cacheCreationInputTokens",
            ]
            .iter()
            .filter_map(|key| model.get(*key).and_then(Value::as_i64))
            .sum();
            Some((tokens, window))
        })
        .max_by_key(|(tokens, _)| *tokens);
    let Some((_, window)) = busiest else {
        return usage;
    };
    if let Some(object) = usage.as_object_mut() {
        object.insert("model_context_window".to_string(), Value::from(window));
    }
    usage
}

/// Usage snapshot for a compacted turn. Occupancy is the post-compaction
/// remainder (`post_tokens`), not the turn's billing input, but the turn's
/// output still enters the context afterwards and the reported context
/// window is carried over so the breakdown keeps its segments and scale
/// (total = post_tokens + output_tokens).
fn compact_usage(post_tokens: i64, raw: Option<&Value>) -> Value {
    let output = raw
        .and_then(|u| u.get("output_tokens"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let mut usage = serde_json::json!({
        "input_tokens": post_tokens,
        "output_tokens": output,
        "total_tokens": post_tokens + output,
    });
    if let (Some(raw), Some(obj)) = (raw, usage.as_object_mut()) {
        if let Some(window) = raw.get("model_context_window") {
            obj.insert("model_context_window".to_string(), window.clone());
        }
    }
    usage
}

/// A declined or skipped question is the user's own answer, not a permission
/// the user could grant here: never surface it as a grant card (CodeBuddy
/// lists a declined AskUserQuestion in the result's `permission_denials`).
fn is_question_tool(tool: Option<&str>) -> bool {
    tool == Some("AskUserQuestion")
}

fn is_claude_permission_denial(message: &str) -> bool {
    // Tool output can contain OS errors or arbitrary prose. Match the known
    // Claude refusal template here; other denials use result.permission_denials.
    let normalized = message.trim().trim_end_matches('.').to_ascii_lowercase();
    normalized.starts_with("claude requested permissions to ")
        && (normalized.ends_with(", but you haven't granted it yet")
            || normalized.ends_with(", but you have not granted it yet"))
}

/// First absolute-path-looking token in free text: Windows `C:\…` / `C:/…`
/// or POSIX `/…`, with surrounding quotes and punctuation trimmed.
fn extract_absolute_path(text: &str) -> Option<String> {
    for token in text.split_whitespace() {
        let cleaned = token.trim_matches(|c: char| {
            matches!(
                c,
                '"' | '\'' | '`' | ',' | ';' | ')' | '(' | '[' | ']' | '{' | '}' | '.'
            )
        });
        let bytes = cleaned.as_bytes();
        if cleaned.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'\\' || bytes[2] == b'/')
        {
            return Some(cleaned.to_string());
        }
        if cleaned.starts_with('/') && cleaned.len() > 1 {
            return Some(cleaned.to_string());
        }
    }
    None
}

/// Text payload of a single tool_result block: plain string or joined text
/// parts.
fn tool_result_block_text(block: &Value) -> String {
    match block.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter(|p| p.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// (tool_use id, denial text) pairs of tool_result blocks in a "user" stream line.
fn tool_result_permission_denials(value: &Value) -> Vec<(Option<String>, String)> {
    let mut out = Vec::new();
    let Some(content) = value
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
    else {
        return out;
    };
    for block in content {
        if block.get("type").and_then(Value::as_str) != Some("tool_result") {
            continue;
        }
        if !block
            .get("is_error")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            continue;
        }
        let text = tool_result_block_text(block);
        if is_claude_permission_denial(&text) {
            let id = block
                .get("tool_use_id")
                .and_then(Value::as_str)
                .map(str::to_string);
            out.push((id, text.trim().chars().take(500).collect()));
        }
    }
    out
}

/// Human-readable line for a `system/api_retry` event.
fn format_api_retry(value: &Value) -> String {
    let attempt = value.get("attempt").and_then(Value::as_u64).unwrap_or(0);
    let max = value
        .get("max_retries")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let delay_ms = value
        .get("retry_delay_ms")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let detail = value
        .get("error")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|e| !e.is_empty() && *e != "unknown");
    let mut msg = match value.get("error_status").and_then(Value::as_u64) {
        Some(code) => match detail {
            Some(detail) => format!("API error (HTTP {code}: {detail})"),
            None => format!("API error (HTTP {code})"),
        },
        None => match detail {
            Some(detail) => format!("API error: {detail}"),
            None => "API error".to_string(),
        },
    };
    msg.push_str(&format!(
        "; retrying ({attempt}/{max}) in {:.1}s",
        delay_ms as f64 / 1000.0
    ));
    msg
}

/// Anthropic SSE wrapped events (requires --include-partial-messages).
fn parse_stream_event(
    pending: &Mutex<HashMap<u64, PendingTool>>,
    tool_names: &Mutex<HashMap<String, String>>,
    tool_paths: &Mutex<HashMap<String, String>>,
    value: &Value,
    out: &mut Vec<EngineEvent>,
) {
    let Some(event) = value.get("event") else {
        return;
    };
    match event.get("type").and_then(Value::as_str) {
        Some("message_start") => out.push(EngineEvent::Generation { active: true }),
        // Decode window closes after the last block (tool arguments included).
        Some("message_stop") => out.push(EngineEvent::Generation { active: false }),
        Some("content_block_delta") => parse_content_block_delta(pending, event, out),
        // Tool calls surface at block start with `input: {}`; the real
        // arguments stream in as `input_json_delta` and flush on stop.
        Some("content_block_start") => {
            parse_content_block_start(pending, tool_names, tool_paths, event, out)
        }
        Some("content_block_stop") => parse_content_block_stop(pending, tool_paths, event, out),
        _ => {}
    }
}

fn parse_content_block_delta(
    pending: &Mutex<HashMap<u64, PendingTool>>,
    event: &Value,
    out: &mut Vec<EngineEvent>,
) {
    let Some(delta) = event.get("delta") else {
        return;
    };
    match delta.get("type").and_then(Value::as_str) {
        Some("text_delta") | Some("thinking_delta") => {
            let is_thinking = delta.get("type").and_then(Value::as_str) == Some("thinking_delta");
            let key = if is_thinking { "thinking" } else { "text" };
            let Some(text) = delta.get(key).and_then(Value::as_str) else {
                return;
            };
            if text.is_empty() {
                return;
            }
            if is_thinking {
                out.push(EngineEvent::Thinking(text.to_string()));
            } else {
                out.push(EngineEvent::Delta(text.to_string()));
            }
        }
        Some("input_json_delta") => {
            let Some(partial) = delta.get("partial_json").and_then(Value::as_str) else {
                return;
            };
            if partial.is_empty() {
                return;
            }
            let Some(index) = event.get("index").and_then(Value::as_u64) else {
                return;
            };
            if let Ok(mut map) = pending.lock() {
                if let Some(tool) = map.get_mut(&index) {
                    tool.json.push_str(partial);
                }
            }
        }
        _ => {}
    }
}

fn parse_content_block_start(
    pending: &Mutex<HashMap<u64, PendingTool>>,
    tool_names: &Mutex<HashMap<String, String>>,
    tool_paths: &Mutex<HashMap<String, String>>,
    event: &Value,
    out: &mut Vec<EngineEvent>,
) {
    let Some(block) = event.get("content_block") else {
        return;
    };
    let block_type = block.get("type").and_then(Value::as_str).unwrap_or("");
    // Activity marker for the run-status panel: a thinking block can run for
    // minutes without a single visible delta (omitted thinking display), and
    // only its start tells the user the model is working rather than stalled.
    out.push(EngineEvent::Block {
        kind: Some(match block_type {
            "thinking" | "redacted_thinking" => "thinking",
            "text" => "text",
            "tool_use" => "tool_input",
            _ => "other",
        }),
    });
    if block_type != "tool_use" {
        return;
    }
    let name = block
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("tool")
        .to_string();
    let input = block.get("input");
    if let Some(id) = block.get("id").and_then(Value::as_str) {
        if let Ok(mut map) = tool_names.lock() {
            map.insert(id.to_string(), name.clone());
        }
        // Non-streaming lines carry the full input at block start; record
        // its path argument immediately (partial streams patch it at stop).
        if let Some(path) = input.and_then(super::tool_path_arg) {
            if let Ok(mut map) = tool_paths.lock() {
                map.insert(id.to_string(), path);
            }
        }
    }
    let tool_call_id = block.get("id").and_then(Value::as_str).map(str::to_string);
    if let Some(index) = event.get("index").and_then(Value::as_u64) {
        if let Ok(mut map) = pending.lock() {
            map.insert(
                index,
                PendingTool {
                    name: name.clone(),
                    id: block.get("id").and_then(Value::as_str).map(str::to_string),
                    json: String::new(),
                    tool_call_id: tool_call_id.clone(),
                },
            );
        }
    }
    // Name-only start so the timeline can show the tool immediately; args
    // patch in when the JSON stream completes (or if input is already full).
    out.push(tool_call_message_with_id(name, input, tool_call_id.as_deref()));
}

fn parse_content_block_stop(
    pending: &Mutex<HashMap<u64, PendingTool>>,
    tool_paths: &Mutex<HashMap<String, String>>,
    event: &Value,
    out: &mut Vec<EngineEvent>,
) {
    out.push(EngineEvent::Block { kind: None });
    let Some(index) = event.get("index").and_then(Value::as_u64) else {
        return;
    };
    let Some(tool) = pending.lock().ok().and_then(|mut map| map.remove(&index)) else {
        return;
    };
    let trimmed = tool.json.trim();
    if trimmed.is_empty() {
        return;
    }
    let Ok(args) = serde_json::from_str::<Value>(trimmed) else {
        return;
    };
    if let (Some(id), Some(path)) = (tool.id.as_ref(), super::tool_path_arg(&args)) {
        if let Ok(mut map) = tool_paths.lock() {
            map.insert(id.clone(), path);
        }
    }
    out.push(tool_call_patch_with_id(
        tool.name,
        Some(&args),
        tool.tool_call_id.as_deref(),
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_event_reports_mcp_servers_and_tools() {
        let line = serde_json::json!({
            "type": "system",
            "subtype": "init",
            "session_id": "s-1",
            "mcp_servers": [
                { "name": "alpha", "status": "connected" },
                { "name": "broken", "status": "failed" },
                { "name": "  " }
            ],
            "tools": ["Bash", "mcp__alpha__search", 7]
        })
        .to_string();
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(&line, &mut out);
        let (servers, tools) = out
            .iter()
            .find_map(|event| match event {
                EngineEvent::McpServers { servers, tools } => Some((servers, tools)),
                _ => None,
            })
            .expect("init must emit an MCP snapshot event");
        assert_eq!(
            servers,
            &vec![
                ("alpha".to_string(), Some("connected".to_string())),
                ("broken".to_string(), Some("failed".to_string())),
            ]
        );
        assert_eq!(
            tools,
            &vec!["Bash".to_string(), "mcp__alpha__search".to_string()]
        );

        // 没有 mcp_servers 的 init 不产生事件（不凭空造快照）。
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(
            &serde_json::json!({
                "type": "system",
                "subtype": "init",
                "session_id": "s-2",
                "mcp_servers": []
            })
            .to_string(),
            &mut out,
        );
        assert!(!out
            .iter()
            .any(|event| matches!(event, EngineEvent::McpServers { .. })));
    }

    #[test]
    fn init_event_reports_advertised_slash_commands() {
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(
            &serde_json::json!({
                "type": "system",
                "subtype": "init",
                "session_id": "s-3",
                "slash_commands": ["loop", "  ", 7, "superpowers:brainstorming"]
            })
            .to_string(),
            &mut out,
        );
        let commands = out
            .iter()
            .find_map(|event| match event {
                EngineEvent::SlashCommands(commands) => Some(commands),
                _ => None,
            })
            .expect("init must emit the advertised command list");
        assert_eq!(
            commands,
            &vec!["loop".to_string(), "superpowers:brainstorming".to_string()]
        );

        // An init payload without the field advertises nothing.
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(
            &serde_json::json!({
                "type": "system",
                "subtype": "init",
                "session_id": "s-4"
            })
            .to_string(),
            &mut out,
        );
        assert!(!out
            .iter()
            .any(|event| matches!(event, EngineEvent::SlashCommands(_))));
    }

    #[test]
    fn subagent_stream_does_not_change_parent_tool_state() {
        use serde_json::json;
        let engine = ClaudeEngine::new();
        let mut out = Vec::new();
        // 主、子代理共用块序号 0。子代理的增量和 stop 都不能改写主工具。
        let stream = |parent: Value, event: Value| {
            json!({"type":"stream_event","parent_tool_use_id":parent,"event":event}).to_string()
        };
        let start = |id: &str| {
            json!({"type":"content_block_start","index":0,
            "content_block":{"type":"tool_use","id":id,"name":"Read","input":{}}})
        };
        let input = |path: &str| {
            json!({"type":"content_block_delta","index":0,
            "delta":{"type":"input_json_delta","partial_json":json!({"file_path":path}).to_string()}})
        };
        let stop = json!({"type":"content_block_stop","index":0});
        engine.parse_line(&stream(Value::Null, start("parent")), &mut out);
        engine.parse_line(&stream(Value::Null, input("/parent")), &mut out);
        out.clear();
        for event in [
            json!({"type":"message_start","message":{"id":"sub"}}),
            start("child"),
            input("/child"),
            stop.clone(),
            json!({"type":"content_block_delta","index":1,
                "delta":{"type":"thinking_delta","thinking":"child thought"}}),
            json!({"type":"content_block_delta","index":2,
                "delta":{"type":"text_delta","text":"child answer"}}),
            json!({"type":"message_stop"}),
        ] {
            let line = stream(json!("agent1"), event);
            engine.parse_line(&line, &mut out);
            assert!(out.is_empty(), "{line}");
        }
        assert!(!engine.tool_names.lock().unwrap().contains_key("child"));
        engine.parse_line(&stream(Value::Null, stop), &mut out);
        assert_eq!(engine.tool_paths.lock().unwrap()["parent"], "/parent");
        assert!(engine.pending_tool_json.lock().unwrap().is_empty());
    }

    #[test]
    fn subagent_content_filter_preserves_control_requests() {
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(
            &serde_json::json!({
                "type":"control_request", "request_id":"bg", "parent_tool_use_id":"agent1",
                "request":{"subtype":"can_use_tool","tool_name":"Read","input":{}}
            })
            .to_string(),
            &mut out,
        );
        assert!(
            matches!(out.as_slice(), [EngineEvent::ControlPermission { request_id, .. }] if request_id == "bg")
        );
    }

    #[test]
    fn slash_commands_distinguish_disabled_from_malformed_reports() {
        for (payload, disabled) in [
            (serde_json::json!([]), true),
            (serde_json::json!(null), false),
            (serde_json::json!("invalid"), false),
            (serde_json::json!([7, "  "]), false),
        ] {
            let mut events = Vec::new();
            ClaudeEngine::new().parse_line(
                &serde_json::json!({
                    "type": "system", "subtype": "init", "slash_commands": payload
                }).to_string(),
                &mut events,
            );
            let report = events.iter().find_map(|event| match event {
                EngineEvent::SlashCommands(names) => Some(names.as_slice()),
                _ => None,
            });
            assert_eq!(report, disabled.then_some(&[][..]), "{payload}");
        }
    }

    #[test]
    fn local_command_output_reaches_the_chat() {
        // 本地命令不走模型：文本只在 `<synthetic>` assistant 快照与 result.result 里。
        let engine = ClaudeEngine::new();
        let mut out = Vec::new();
        for line in [
            serde_json::json!({
                "type": "assistant",
                "session_id": "s-local",
                "message": {
                    "id": "m1", "model": "<synthetic>", "role": "assistant", "type": "message",
                    "content": [{"type": "text", "text": "Estimated cost: $0.0000"}]
                }
            }),
            serde_json::json!({
                "type": "result", "subtype": "success", "is_error": false,
                "num_turns": 0, "session_id": "s-local",
                "result": "Estimated cost: $0.0000"
            }),
        ] {
            engine.parse_line(&line.to_string(), &mut out);
        }
        let shown = out.iter().any(|event| match event {
            EngineEvent::Delta(text) => text.contains("Estimated cost"),
            EngineEvent::Message { role, text, .. } => {
                role == "assistant" && text.contains("Estimated cost")
            }
            _ => false,
        });
        assert!(shown, "本地命令的输出没有产生任何文字事件：{out:?}");
        assert!(
            !out.iter()
                .any(|event| matches!(event, EngineEvent::Model(model) if model.starts_with('<'))),
            "`<synthetic>` 不应替换会话的模型显示：{out:?}"
        );
    }

    #[test]
    fn assistant_snapshot_reports_the_served_selection() {
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(
            &serde_json::json!({
                "type": "assistant",
                "session_id": "s-1",
                "message": { "model": "claude-opus-4", "thinking_effort": "high" }
            })
            .to_string(),
            &mut out,
        );
        assert!(
            out.iter().any(|e| matches!(
                e,
                EngineEvent::Served { model: Some(model), effort: Some(effort) }
                    if model == "claude-opus-4" && effort == "high"
            )),
            "got {out:?}"
        );

        // `<synthetic>` marks a message the CLI fabricated locally (an error
        // or an interrupt): not a served model, so no evidence is emitted.
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(
            &serde_json::json!({
                "type": "assistant",
                "message": { "model": "<synthetic>" }
            })
            .to_string(),
            &mut out,
        );
        assert!(
            !out.iter().any(|e| matches!(e, EngineEvent::Served { .. })),
            "got {out:?}"
        );

        // A top-level level is accepted only when the streamed assistant
        // event explicitly carries it.
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(
            &serde_json::json!({
                "type": "assistant",
                "session_id": "s-1",
                "effort": "max",
                "message": { "model": "claude-opus-4" }
            })
            .to_string(),
            &mut out,
        );
        assert!(
            out.iter().any(|e| matches!(e, EngineEvent::Effort(level) if level == "max")),
            "got {out:?}"
        );
        assert!(
            out.iter().any(|e| matches!(
                e,
                EngineEvent::Served { model: Some(_), effort: Some(effort) } if effort == "max"
            )),
            "got {out:?}"
        );
    }

    #[test]
    fn assistant_message_reports_actual_thinking_effort() {
        let line = serde_json::json!({
            "type": "assistant",
            "session_id": "s-1",
            "message": { "model": "claude-opus-4", "thinking_effort": "high" }
        })
        .to_string();
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(&line, &mut out);
        assert!(
            out.iter()
                .any(|e| matches!(e, EngineEvent::Effort(level) if level == "high")),
            "got {out:?}"
        );

        // Top-level fallback; blank values are ignored.
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(
            &serde_json::json!({ "type": "assistant", "thinking_effort": " low " }).to_string(),
            &mut out,
        );
        assert!(
            out.iter()
                .any(|e| matches!(e, EngineEvent::Effort(level) if level == "low")),
            "got {out:?}"
        );
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(
            &serde_json::json!({ "type": "assistant", "thinking_effort": "  " }).to_string(),
            &mut out,
        );
        assert!(
            !out.iter().any(|e| matches!(e, EngineEvent::Effort(_))),
            "got {out:?}"
        );
    }

    #[test]
    fn assistant_snapshot_without_effort_keeps_it_unreported() {
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(
            &serde_json::json!({
                "type": "assistant",
                "session_id": "s-1",
                "message": { "model": "claude-opus-4" }
            })
            .to_string(),
            &mut out,
        );
        assert!(
            out.iter().any(|event| matches!(
                event,
                EngineEvent::Served { model: Some(model), effort: None }
                    if model == "claude-opus-4"
            )),
            "model remains reported while effort stays unknown: {out:?}"
        );
        assert!(
            !out.iter().any(|event| matches!(event, EngineEvent::Effort(_))),
            "missing stream effort must not be inferred: {out:?}"
        );
    }

    #[test]
    fn task_control_replies_and_lifecycle_keep_native_task_identity() {
        let engine = ClaudeEngine::new();
        let mut events = Vec::new();
        engine.parse_line(r#"{"type":"system","subtype":"task_started","task_id":"job1","tool_use_id":"call1","task_type":"local_bash","is_backgrounded":true}"#, &mut events);
        match &events[0] {
            EngineEvent::ClaudeTask { id, status, details } => {
                assert_eq!(id, "job1");
                assert_eq!(status, "running");
                assert_eq!(details["tool_use_id"], "call1");
                assert_eq!(details["is_backgrounded"], true);
            }
            event => panic!("unexpected task start: {event:?}"),
        }
        engine.parse_line(r#"{"type":"control_response","response":{"request_id":"ccgui-task-1","subtype":"success","response":{"output":"log"}}}"#, &mut events);
        match &events[1] {
            EngineEvent::TaskControlReply { request_id, result: Ok(result) } => {
                assert_eq!(request_id, "ccgui-task-1");
                assert_eq!(result["output"], "log");
            }
            event => panic!("unexpected task reply: {event:?}"),
        }
    }

    #[test]
    fn ask_user_question_control_request_emits_question() {
        let line = serde_json::json!({
            "type": "control_request",
            "request_id": "req-1",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "AskUserQuestion",
                "tool_use_id": "call_1",
                "requires_user_interaction": true,
                "input": { "questions": [ { "question": "Q?", "header": "H",
                    "options": [ {"label": "A", "description": "a"}, {"label": "B", "description": "b"} ] } ] }
            }
        })
        .to_string();
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(&line, &mut out);
        assert_eq!(out.len(), 1);
        match &out[0] {
            EngineEvent::Question {
                request_id,
                tool_use_id,
                input,
            } => {
                assert_eq!(request_id, "req-1");
                assert_eq!(tool_use_id.as_deref(), Some("call_1"));
                assert_eq!(input["questions"][0]["header"], "H");
            }
            other => panic!("expected question event, got {other:?}"),
        }
    }

    #[test]
    fn tool_permission_response_is_scoped_to_one_request() {
        let input = serde_json::json!({ "command": "pwd", "description": "Show working directory" });
        let allow = super::tool_permission_response("approval-1", "Bash", Ok(&input));
        assert_eq!(allow["response"]["request_id"], "approval-1");
        assert_eq!(
            allow["response"]["response"],
            serde_json::json!({ "behavior": "allow", "updatedInput": input })
        );
        let deny = super::tool_permission_response("approval-1", "Bash", Err(super::ToolDenial::User));
        assert_eq!(deny["response"]["response"]["behavior"], "deny");
        assert!(deny["response"]["response"].get("updatedInput").is_none());
    }

    #[test]
    fn tool_denial_text_tells_the_model_who_refused() {
        let message = |denial| {
            super::tool_permission_response("r", "Bash", Err(denial))["response"]["response"]["message"]
                .as_str()
                .unwrap()
                .to_string()
        };
        let user = message(super::ToolDenial::User);
        let timeout = message(super::ToolDenial::Timeout);
        let unshown = message(super::ToolDenial::Unshown);
        assert_eq!(user, "The user denied permission for this Bash call.");
        assert!(timeout.starts_with("Nobody answered the permission prompt for this Bash call"));
        assert!(unshown.contains("could not be shown to the user"));
        // Only the user's own refusal may claim the user refused.
        for automatic in [&timeout, &unshown] {
            assert!(!automatic.contains("user denied"), "{automatic}");
            assert!(automatic.contains("Work around it"), "{automatic}");
        }
    }

    #[test]
    fn tool_permission_request_preserves_input_for_approval() {
        let line = serde_json::json!({
            "type": "control_request",
            "request_id": "req-2",
            "request": { "subtype": "can_use_tool", "tool_name": "Bash", "input": { "command": "pwd" } }
        })
        .to_string();
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(&line, &mut out);
        match &out[..] {
            [EngineEvent::ControlPermission {
                request_id,
                tool_name,
                input,
                ..
            }] => {
                assert_eq!(request_id, "req-2");
                assert_eq!(tool_name, "Bash");
                assert_eq!(input, &serde_json::json!({ "command": "pwd" }));
            }
            other => panic!("expected tool permission request, got {other:?}"),
        }
    }

    #[test]
    fn control_cancel_request_settles_the_question() {
        let line = serde_json::json!({
            "type": "control_cancel_request",
            "request_id": "req-3"
        })
        .to_string();
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(&line, &mut out);
        match &out[..] {
            [EngineEvent::QuestionSettled { request_id }] => assert_eq!(request_id, "req-3"),
            other => panic!("expected settled event, got {other:?}"),
        }
    }

    #[test]
    fn mcp_elicitation_control_request_declines_in_place() {
        let line = serde_json::json!({
            "type": "control_request",
            "request_id": "req-elicit-1",
            "request": {
                "subtype": "elicitation",
                "mcp_server_name": "elicit-demo",
                "message": "Continue?",
                "requested_schema": { "type": "object", "properties": { "ok": { "type": "boolean" } } }
            }
        })
        .to_string();
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(&line, &mut out);
        match &out[..] {
            [EngineEvent::ElicitationDecline { request_id }] => {
                assert_eq!(request_id, "req-elicit-1");
            }
            other => panic!("expected elicitation decline event, got {other:?}"),
        }
    }

    #[test]
    fn unknown_control_request_subtypes_error_in_place() {
        let line = serde_json::json!({
            "type": "control_request",
            "request_id": "req-unknown-1",
            "request": { "subtype": "future_ask", "payload": {} }
        })
        .to_string();
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(&line, &mut out);
        match &out[..] {
            [EngineEvent::ControlRequestError { request_id, subtype }] => {
                assert_eq!(request_id, "req-unknown-1");
                assert_eq!(subtype, "future_ask");
            }
            other => panic!("expected control error event, got {other:?}"),
        }
    }

    #[test]
    fn control_request_without_id_is_ignored() {
        let line = serde_json::json!({
            "type": "control_request",
            "request": { "subtype": "elicitation", "message": "Continue?" }
        })
        .to_string();
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(&line, &mut out);
        assert!(out.is_empty(), "no request_id, nothing to answer: {out:?}");
    }

    #[test]
    fn stream_message_boundaries_open_and_close_the_generation_window() {
        let engine = ClaudeEngine::new();
        let start = serde_json::json!({
            "type": "stream_event",
            "event": { "type": "message_start", "message": { "id": "msg_1" } }
        })
        .to_string();
        let stop = serde_json::json!({
            "type": "stream_event",
            "event": { "type": "message_stop" }
        })
        .to_string();
        let mut out = Vec::new();
        engine.parse_line(&start, &mut out);
        engine.parse_line(&stop, &mut out);
        assert_eq!(out.len(), 2);
        assert!(matches!(&out[0], EngineEvent::Generation { active: true }));
        assert!(matches!(&out[1], EngineEvent::Generation { active: false }));
    }

    #[test]
    fn tool_use_block_start_emits_tool_message() {
        let line = serde_json::json!({
            "type": "stream_event",
            "event": {
                "type": "content_block_start",
                "index": 1,
                "content_block": { "type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {} }
            }
        })
        .to_string();
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(&line, &mut out);
        assert_eq!(out.len(), 2);
        assert!(matches!(&out[0], EngineEvent::Block { kind: Some("tool_input") }));
        match &out[1] {
            EngineEvent::Message {
                role,
                text,
                args,
                tool_call_id,
                ..
            } => {
                assert_eq!(role, "tool");
                assert_eq!(text, "Bash");
                assert!(args.is_none());
                assert_eq!(tool_call_id.as_deref(), Some("toolu_1"));
            }
            _ => panic!("expected tool message"),
        }
    }

    #[test]
    fn tool_use_input_json_delta_patches_args() {
        let engine = ClaudeEngine::new();
        let start = serde_json::json!({
            "type": "stream_event",
            "event": {
                "type": "content_block_start",
                "index": 1,
                "content_block": { "type": "tool_use", "id": "toolu_1", "name": "Read", "input": {} }
            }
        })
        .to_string();
        let delta = serde_json::json!({
            "type": "stream_event",
            "event": {
                "type": "content_block_delta",
                "index": 1,
                "delta": { "type": "input_json_delta", "partial_json": "{\"file_path\":\"src/a.ts\"}" }
            }
        })
        .to_string();
        let stop = serde_json::json!({
            "type": "stream_event",
            "event": { "type": "content_block_stop", "index": 1 }
        })
        .to_string();
        let mut out = Vec::new();
        engine.parse_line(&start, &mut out);
        engine.parse_line(&delta, &mut out);
        assert_eq!(out.len(), 2, "block marker + name-only tool row");
        out.clear();
        engine.parse_line(&stop, &mut out);
        assert_eq!(out.len(), 2);
        assert!(matches!(&out[0], EngineEvent::Block { kind: None }));
        match &out[1] {
            EngineEvent::Message {
                text,
                path,
                args,
                patch,
                tool_call_id,
                ..
            } => {
                assert_eq!(text, "Read");
                assert_eq!(path.as_deref(), Some("src/a.ts"));
                assert_eq!(args, &Some(serde_json::json!({"file_path": "src/a.ts"})));
                assert!(*patch);
                assert_eq!(tool_call_id.as_deref(), Some("toolu_1"));
            }
            _ => panic!("expected patched tool message"),
        }
    }

    #[test]
    fn tool_result_is_attributed_via_tool_use_id() {
        let engine = ClaudeEngine::new();
        let start = serde_json::json!({
            "type": "stream_event",
            "event": {
                "type": "content_block_start",
                "index": 0,
                "content_block": { "type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {} }
            }
        })
        .to_string();
        let user = serde_json::json!({
            "type": "user",
            "message": {
                "content": [
                    { "type": "tool_result", "tool_use_id": "toolu_1", "content": "On branch main" }
                ]
            }
        })
        .to_string();
        let mut out = Vec::new();
        engine.parse_line(&start, &mut out);
        out.clear();
        engine.parse_line(&user, &mut out);
        let patch = out
            .iter()
            .find(|e| {
                matches!(
                    e,
                    EngineEvent::Message {
                        patch: true,
                        result: Some(_),
                        ..
                    }
                )
            })
            .expect("expected a tool result patch");
        match patch {
            EngineEvent::Message {
                text,
                result,
                patch,
                tool_call_id,
                ..
            } => {
                assert_eq!(text, "Bash");
                assert_eq!(result, &Some(serde_json::json!("On branch main")));
                assert!(*patch);
                assert_eq!(tool_call_id.as_deref(), Some("toolu_1"));
            }
            _ => unreachable!(),
        }
    }

    /// Live wire: TaskCreate and TaskGet both answer with a `toolUseResult`
    /// of `{task:{id,subject,...}}`. Only the creation names a new todo id;
    /// reading a task must not patch the list (it used to reset it to pending).
    #[test]
    fn task_create_result_carries_the_id_and_task_get_patches_nothing() {
        let engine = ClaudeEngine::new();
        let start = |id: &str, name: &str| {
            serde_json::json!({
                "type": "stream_event",
                "event": {
                    "type": "content_block_start",
                    "index": 0,
                    "content_block": { "type": "tool_use", "id": id, "name": name, "input": {} }
                }
            })
            .to_string()
        };
        let answer = |id: &str, envelope: Value, text: &str| {
            serde_json::json!({
                "type": "user",
                "message": { "content": [
                    { "type": "tool_result", "tool_use_id": id, "content": text }
                ]},
                "toolUseResult": envelope
            })
            .to_string()
        };
        let result_todos = |out: &[EngineEvent]| {
            out.iter()
                .find_map(|e| match e {
                    EngineEvent::Message { patch: true, result: Some(_), todos, .. } => Some(todos.clone()),
                    _ => None,
                })
                .expect("expected a tool result patch")
        };

        let mut out = Vec::new();
        engine.parse_line(&start("toolu_c", "TaskCreate"), &mut out);
        out.clear();
        engine.parse_line(
            &answer(
                "toolu_c",
                serde_json::json!({"task": {"id": "1", "subject": "A"}}),
                "Task #1 created successfully: A",
            ),
            &mut out,
        );
        let created = result_todos(&out).expect("TaskCreate result is a todo fact");
        assert_eq!(created.items[0].id.as_deref(), Some("1"));
        assert_eq!(created.items[0].content, "A");

        out.clear();
        engine.parse_line(&start("toolu_g", "TaskGet"), &mut out);
        out.clear();
        engine.parse_line(
            &answer(
                "toolu_g",
                serde_json::json!({"task": {"id": "1", "subject": "A", "description": "",
                    "status": "completed", "blocks": [], "blockedBy": []}}),
                "Task #1: A\nStatus: completed\nDescription: ",
            ),
            &mut out,
        );
        assert!(result_todos(&out).is_none(), "TaskGet must not patch the todo list");
    }

    #[test]
    fn api_retry_system_event_reports_progress_without_settling() {
        let line = serde_json::json!({
            "type": "system",
            "subtype": "api_retry",
            "attempt": 3,
            "max_retries": 10,
            "retry_delay_ms": 9560,
            "error_status": 529,
            "error": "overloaded",
            "session_id": "s-1"
        })
        .to_string();
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(&line, &mut out);
        assert_eq!(out.len(), 2);
        match &out[1] {
            EngineEvent::Retry {
                attempt,
                max,
                message,
            } => {
                assert_eq!((*attempt, *max), (3, 10));
                assert!(message.contains("529"), "{message}");
                assert!(message.contains("9.6s"), "{message}");
            }
            other => panic!("expected retry progress, got {other:?}"),
        }
    }

    #[test]
    fn api_retry_without_status_falls_back_to_error_text() {
        let line = serde_json::json!({
            "type": "system",
            "subtype": "api_retry",
            "attempt": 1,
            "max_retries": 10,
            "retry_delay_ms": 1000,
            "error_status": null,
            "error": "unknown"
        })
        .to_string();
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(&line, &mut out);
        match &out[0] {
            EngineEvent::Retry { message, .. } => {
                assert!(message.starts_with("API error;"), "{message}")
            }
            other => panic!("expected retry progress, got {other:?}"),
        }
    }

    #[test]
    fn text_block_start_emits_only_the_activity_marker() {
        let line = serde_json::json!({
            "type": "stream_event",
            "event": {
                "type": "content_block_start",
                "index": 0,
                "content_block": { "type": "text", "text": "" }
            }
        })
        .to_string();
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(&line, &mut out);
        // No timeline content, only the run-activity marker.
        assert_eq!(out.len(), 1);
        assert!(matches!(&out[0], EngineEvent::Block { kind: Some("text") }));
    }

    #[test]
    fn thinking_block_start_marks_silent_thinking() {
        let line = serde_json::json!({
            "type": "stream_event",
            "event": {
                "type": "content_block_start",
                "index": 0,
                "content_block": { "type": "thinking", "thinking": "" }
            }
        })
        .to_string();
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(&line, &mut out);
        assert_eq!(out.len(), 1);
        assert!(matches!(&out[0], EngineEvent::Block { kind: Some("thinking") }));
    }

    #[test]
    fn tool_result_permission_denial_surfaces_path() {
        let line = serde_json::json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": "toolu_1",
                    "is_error": true,
                    "content": [{
                        "type": "text",
                        "text": "Claude requested permissions to read from C:\\dev\\frontend, but you haven't granted it yet."
                    }]
                }]
            }
        })
        .to_string();
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(&line, &mut out);
        assert_eq!(out.len(), 2, "the denial card plus the call's activity settle marker");
        assert!(matches!(
            &out[1],
            EngineEvent::ToolSettled { tool_call_id: Some(id), .. } if id == "toolu_1"
        ));
        match &out[0] {
            EngineEvent::PermissionDenied {
                tool,
                path,
                message,
                ..
            } => {
                assert_eq!(*tool, None);
                assert_eq!(path.as_deref(), Some(r"C:\dev\frontend"));
                assert!(message.contains("requested permissions"));
            }
            _ => panic!("expected permission denial"),
        }
    }

    #[test]
    fn tool_result_denial_resolves_path_from_tool_input() {
        let engine = ClaudeEngine::new();
        let start = serde_json::json!({
            "type": "stream_event",
            "event": {
                "type": "content_block_start",
                "index": 0,
                "content_block": { "type": "tool_use", "id": "toolu_9", "name": "Read", "input": {} }
            }
        })
        .to_string();
        let delta = serde_json::json!({
            "type": "stream_event",
            "event": {
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "input_json_delta", "partial_json": "{\"file_path\":\"/etc/hosts\"}" }
            }
        })
        .to_string();
        let stop = serde_json::json!({
            "type": "stream_event",
            "event": { "type": "content_block_stop", "index": 0 }
        })
        .to_string();
        // Pathless denial text: nothing for extract_absolute_path to find.
        let denial = serde_json::json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": "toolu_9",
                    "is_error": true,
                    "content": "Claude requested permissions to read this file, but you haven't granted it yet."
                }]
            }
        })
        .to_string();
        let mut out = Vec::new();
        for line in [&start, &delta, &stop, &denial] {
            engine.parse_line(line, &mut out);
        }
        let denial = out
            .iter()
            .find(|e| matches!(e, EngineEvent::PermissionDenied { .. }))
            .expect("expected permission denial");
        match denial {
            EngineEvent::PermissionDenied {
                tool,
                path,
                tool_use_id,
                ..
            } => {
                assert_eq!(tool.as_deref(), Some("Read"));
                assert_eq!(path.as_deref(), Some("/etc/hosts"));
                assert_eq!(tool_use_id.as_deref(), Some("toolu_9"));
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn tool_result_failures_keep_status_and_permission_denials_stay_out_of_timeline() {
        for (is_error, text) in [
            (
                false,
                "Claude requested permissions to read from /etc, but you haven't granted it yet.",
            ),
            (true, "file not found: /tmp/missing.txt"),
            (true, "mv: /tmp/a: Permission denied"),
            (true, "permission denied: docker"),
            (
                true,
                "Exit code 1\nThe operation requires approval outside workspace",
            ),
            (
                true,
                "Exit code 1\nClaude requested permissions to run Bash, but you haven't granted it yet.",
            ),
        ] {
            let line = serde_json::json!({
                "type": "user",
                "message": {
                    "role": "user",
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": "toolu_1",
                        "is_error": is_error,
                        "content": text
                    }]
                }
            })
            .to_string();
            let mut out = Vec::new();
            ClaudeEngine::new().parse_line(&line, &mut out);
            let is_permission_denial = is_claude_permission_denial(text);
            if is_error && !is_permission_denial {
                assert!(matches!(
                    &out[..],
                    [EngineEvent::Message {
                        patch: true,
                        tool_call_id: Some(id),
                        result: Some(result),
                        ..
                    }] if id == "toolu_1" && result["isError"] == true
                ), "failed tool results must retain their failure fact: {out:?}");
            } else {
                assert!(matches!(
                    &out[..],
                    [EngineEvent::ToolSettled { tool_call_id: Some(id), .. }] if id == "toolu_1"
                ), "permission denials settle without a duplicate result row: {out:?}");
            }
        }
    }

    #[test]
    fn failed_tool_result_ends_the_call_in_run_activity() {
        // A failing command comes back as an is_error tool_result (real
        // transcripts: "Exit code 1\n…"). The timeline skips it, but the
        // run-activity panel must not keep listing the call as running.
        let engine = ClaudeEngine::new();
        let id = "claude-failed-tool-activity";
        let lines = [
            serde_json::json!({"type": "stream_event", "event": {"type": "message_start", "message": {}}}),
            serde_json::json!({"type": "stream_event", "event": {
                "type": "content_block_start", "index": 0,
                "content_block": {"type": "tool_use", "id": "toolu_f", "name": "Bash", "input": {}}
            }}),
            serde_json::json!({"type": "stream_event", "event": {
                "type": "content_block_delta", "index": 0,
                "delta": {"type": "input_json_delta", "partial_json": "{\"command\":\"pnpm test\"}"}
            }}),
            serde_json::json!({"type": "stream_event", "event": {"type": "content_block_stop", "index": 0}}),
            serde_json::json!({"type": "stream_event", "event": {"type": "message_stop"}}),
        ];
        let mut feed = |line: &Value| {
            let mut out = Vec::new();
            engine.parse_line(&line.to_string(), &mut out);
            for event in &out {
                super::super::activity::observe(id, "claude", event);
            }
        };
        for line in &lines {
            feed(line);
        }
        let running = super::super::activity::snapshot(&[id.to_string()]);
        assert_eq!(running[0].tools.len(), 1, "the command is running");
        feed(&serde_json::json!({"type": "user", "message": {"role": "user", "content": [{
            "type": "tool_result", "tool_use_id": "toolu_f", "is_error": true,
            "content": "Exit code 1\nFAIL"
        }]}}));
        let settled = super::super::activity::snapshot(&[id.to_string()]);
        super::super::activity::end(id);
        assert!(settled[0].tools.is_empty(), "a failed command is no longer running");
    }

    #[test]
    fn task_ledger_caps_live_generations_even_when_a_retired_id_is_reused() {
        let mut ledger = TaskLedger::default();
        let mut out = Vec::new();
        let report = |id: usize, run: &str, status: &str| serde_json::json!({
            "task_id": id.to_string(), "run_id": run, "status": status,
        });
        ledger.report(report(256, "old", "completed"), true, &mut out);
        for id in 0..256 {
            let status = if id == 0 { "paused" } else { "running" };
            ledger.report(report(id, "a", status), true, &mut out);
        }
        let live = |ledger: &TaskLedger| ledger.current.values().filter(|t| t.live()).count();
        assert_eq!(live(&ledger), 256);
        out.clear();
        ledger.report(report(257, "new", "running"), true, &mut out);
        ledger.report(report(256, "new", "running"), true, &mut out);
        assert!(out.is_empty());
        assert!(!ledger.current.contains_key("257"));
        assert_eq!(ledger.current["256"].run.as_deref(), Some("old"));

        // Replacing a live generation consumes no extra slot. Its old run
        // cannot reclaim ownership even when a later terminal frees space.
        ledger.report(report(1, "b", "running"), true, &mut out);
        assert_eq!(ledger.current["1"].run.as_deref(), Some("b"));
        assert_eq!(live(&ledger), 256);
        ledger.report(report(0, "a", "completed"), true, &mut out);
        assert_eq!(live(&ledger), 255);
        ledger.report(report(1, "a", "running"), true, &mut out);
        ledger.report(report(256, "old", "running"), true, &mut out);
        assert_eq!(ledger.current["1"].run.as_deref(), Some("b"));
        assert_eq!(live(&ledger), 255);
        ledger.report(report(256, "new", "running"), true, &mut out);
        assert_eq!(ledger.current["256"].run.as_deref(), Some("new"));
        assert_eq!(live(&ledger), 256);
    }

    #[test]
    fn late_task_terminal_does_not_clear_reused_task_id_run() {
        let engine = ClaudeEngine::new();
        let parse = |value: Value| {
            let mut out = Vec::new();
            engine.parse_line(&value.to_string(), &mut out);
            out
        };
        parse(serde_json::json!({"type":"system","subtype":"task_started","task_id":"task1","run_id":"runA","is_backgrounded":true}));
        parse(serde_json::json!({"type":"system","subtype":"task_started","task_id":"task1","run_id":"runB","is_backgrounded":true}));
        let late = parse(serde_json::json!({"type":"system","subtype":"task_notification","task_id":"task1","run_id":"runA","status":"completed"}));
        assert!(matches!(late.as_slice(), [EngineEvent::ClaudeTask { status, details, .. }] if status == "completed" && details["run_id"] == "runA"));
        let absent = parse(serde_json::json!({"type":"system","subtype":"background_tasks_changed","tasks":[]}));
        assert!(absent.iter().any(|event| matches!(event, EngineEvent::ClaudeTask { id, status, details } if id == "task1" && status == "stopped" && details["run_id"] == "runB")));
    }

    #[test]
    fn late_task_status_and_stopped_notification_do_not_leak_to_reused_task_id() {
        let engine = ClaudeEngine::new();
        let parse = |value: Value| {
            let mut out = Vec::new();
            engine.parse_line(&value.to_string(), &mut out);
            out
        };
        parse(serde_json::json!({"type":"system","subtype":"task_started","task_id":"task1","run_id":"runA","is_backgrounded":true}));
        parse(serde_json::json!({"type":"system","subtype":"task_updated","task_id":"task1","run_id":"runA","patch":{"status":"failed"}}));
        parse(serde_json::json!({"type":"system","subtype":"task_started","task_id":"task1","run_id":"runB","is_backgrounded":true}));
        parse(serde_json::json!({"type":"system","subtype":"task_updated","task_id":"task1","run_id":"runA","patch":{"status":"failed"}}));
        parse(serde_json::json!({"type":"system","subtype":"task_notification","task_id":"task1","run_id":"runA","status":"stopped"}));
        assert!(
            !*engine.stopped_task_result_pending.lock().unwrap(),
            "late stopped notification from runA must not arm stopped_task_result_pending while runB owns task1"
        );

        let desc_with_run = parse(serde_json::json!({
            "type": "system", "subtype": "task_updated", "task_id": "task1",
            "run_id": "runB", "patch": { "description": "new" }
        }));
        assert!(
            matches!(desc_with_run.as_slice(), [EngineEvent::ClaudeTask { status, details, .. }] if status == "running" && details["description"] == "new"),
            "metadata-only update on runB must stay running: {desc_with_run:?}"
        );

        let desc_no_run = parse(serde_json::json!({
            "type": "system", "subtype": "task_updated", "task_id": "task1",
            "patch": { "description": "newer" }
        }));
        assert!(
            matches!(desc_no_run.as_slice(), [EngineEvent::ClaudeTask { status, details, .. }] if status == "running" && details["description"] == "newer"),
            "metadata-only update without run_id must resolve runB status rather than stale runA failure: {desc_no_run:?}"
        );
    }
    #[test]
    fn run_id_less_task_terminal_clears_owned_run_and_blocks_stale_progress() {
        for (terminal_subtype, include_run_id) in [
            ("task_notification", true),
            ("task_notification", false),
            ("task_updated", true),
            ("task_updated", false),
        ] {
            let engine = ClaudeEngine::new();
            let parse = |value: Value| {
                let mut out = Vec::new();
                engine.parse_line(&value.to_string(), &mut out);
                out
            };
            let started_a = parse(serde_json::json!({
                "type": "system", "subtype": "task_started", "task_id": "task1",
                "run_id": "runA", "is_backgrounded": true
            }));
            assert!(matches!(started_a.as_slice(), [EngineEvent::ClaudeTask { status, details, .. }]
                if status == "running" && details.get("run_id").and_then(Value::as_str) == Some("runA")));

            let terminal = if terminal_subtype == "task_notification" {
                let mut frame = serde_json::json!({
                    "type": "system", "subtype": "task_notification",
                    "task_id": "task1", "status": "failed"
                });
                if include_run_id { frame["run_id"] = serde_json::json!("runA"); }
                frame
            } else {
                let mut frame = serde_json::json!({
                    "type": "system", "subtype": "task_updated", "task_id": "task1",
                    "patch": { "status": "failed" }
                });
                if include_run_id { frame["run_id"] = serde_json::json!("runA"); }
                frame
            };
            let terminal_events = parse(terminal);
            assert!(matches!(terminal_events.as_slice(), [EngineEvent::ClaudeTask { status, details, .. }]
                if status == "failed" && details.get("run_id").and_then(Value::as_str) == Some("runA")),
                "{terminal_subtype} include_run_id={include_run_id}: {terminal_events:?}");
            assert!(
                !engine.tasks.lock().unwrap().current["task1"].live(),
                "{terminal_subtype} include_run_id={include_run_id}: terminal must clear the running task"
            );
            assert_eq!(
                engine.tasks.lock().unwrap().current.get("task1")
                    .filter(|task| task.run.as_deref() == Some("runA"))
                    .map(|task| task.status.as_str()),
                Some("failed"),
                "{terminal_subtype} include_run_id={include_run_id}: terminal must be recorded under runA"
            );

            let started_b = parse(serde_json::json!({
                "type": "system", "subtype": "task_started", "task_id": "task1",
                "run_id": "runB", "is_backgrounded": true
            }));
            assert!(matches!(started_b.as_slice(), [EngineEvent::ClaudeTask { status, details, .. }]
                if status == "running" && details.get("run_id").and_then(Value::as_str) == Some("runB")));
            assert_eq!(
                engine.tasks.lock().unwrap().current.get("task1")
                    .filter(|task| task.background && task.live()).map(|task| task.run.clone()),
                Some(Some("runB".to_string())),
                "{terminal_subtype} include_run_id={include_run_id}: runB must own the task"
            );

            let stale = parse(serde_json::json!({
                "type": "system", "subtype": "task_progress", "task_id": "task1", "run_id": "runA"
            }));
            assert!(
                !stale.iter().any(|event| matches!(event, EngineEvent::ClaudeTask { status, details, .. }
                    if status == "running" && details.get("run_id").and_then(Value::as_str) == Some("runA"))),
                "{terminal_subtype} include_run_id={include_run_id}: stale runA progress emitted a running event: {stale:?}"
            );
            assert!(
                stale.is_empty(),
                "{terminal_subtype} include_run_id={include_run_id}: stale runA progress must be dropped: {stale:?}"
            );
        }
    }

    #[test]
    fn task_updates_and_complete_rosters_settle_background_state() {
        let engine = ClaudeEngine::new();
        let parse = |value: Value| {
            let mut out = Vec::new();
            engine.parse_line(&value.to_string(), &mut out);
            out
        };

        let started = parse(serde_json::json!({
            "type": "system", "subtype": "task_started", "task_id": "bg-1",
            "description": "long-running command", "is_backgrounded": true
        }));
        assert!(matches!(started.as_slice(), [EngineEvent::ClaudeTask { status, .. }] if status == "running"));

        let paused = parse(serde_json::json!({
            "type": "system", "subtype": "task_updated", "task_id": "bg-1",
            "patch": { "status": "paused" }
        }));
        assert!(matches!(paused.as_slice(), [EngineEvent::ClaudeTask { status, .. }] if status == "paused"));

        let absent_from_roster = parse(serde_json::json!({
            "type": "system", "subtype": "background_tasks_changed", "tasks": []
        }));
        assert!(matches!(
            absent_from_roster.as_slice(),
            [EngineEvent::BackgroundTasks { pending: 0 }]
        ), "a paused task is already non-running and is not resurrected as stopped: {absent_from_roster:?}");

        parse(serde_json::json!({
            "type": "system", "subtype": "task_started", "task_id": "bg-2", "is_backgrounded": true
        }));
        let ended = parse(serde_json::json!({
            "type": "system", "subtype": "background_tasks_changed", "tasks": []
        }));
        assert!(matches!(
            ended.as_slice(),
            [EngineEvent::BackgroundTasks { pending: 0 }, EngineEvent::ClaudeTask { id, status, .. }]
                if id == "bg-2" && status == "stopped"
        ), "an omitted running task must settle: {ended:?}");
    }

    #[test]
    fn description_only_task_updates_preserve_failed_paused_and_stopped_statuses() {
        let engine = ClaudeEngine::new();
        let parse = |value: Value| {
            let mut out = Vec::new();
            engine.parse_line(&value.to_string(), &mut out);
            out
        };

        for (task_id, status) in [("failed-task", "failed"), ("paused-task", "paused"), ("stopped-task", "stopped")] {
            parse(serde_json::json!({ "type": "system", "subtype": "task_started", "task_id": task_id }));
            let terminal = parse(serde_json::json!({
                "type": "system", "subtype": "task_updated", "task_id": task_id,
                "patch": { "status": status }
            }));
            assert!(matches!(terminal.as_slice(), [EngineEvent::ClaudeTask { status: actual, .. }] if actual == status));

            let described = parse(serde_json::json!({
                "type": "system", "subtype": "task_updated", "task_id": task_id,
                "patch": { "description": "updated description" }
            }));
            assert!(matches!(described.as_slice(), [EngineEvent::ClaudeTask { status: actual, details, .. }]
                if actual == status && details["description"] == "updated description"),
                "description-only patch must preserve {status}: {described:?}");
        }
    }

    #[test]
    fn background_roster_does_not_stop_foreground_agents_and_tracks_promotion() {
        let engine = ClaudeEngine::new();
        let parse = |value: Value| {
            let mut out = Vec::new();
            engine.parse_line(&value.to_string(), &mut out);
            out
        };
        parse(serde_json::json!({ "type": "system", "subtype": "task_started", "task_id": "fg",
            "task_type": "local_agent", "is_backgrounded": false }));
        let roster = parse(serde_json::json!({ "type": "system", "subtype": "background_tasks_changed",
            "tasks": [{ "task_id": "bg" }] }));
        assert!(!roster.iter().any(|e| matches!(e, EngineEvent::ClaudeTask { id, .. } if id == "fg")));
        parse(serde_json::json!({ "type": "system", "subtype": "task_updated", "task_id": "fg",
            "patch": { "is_backgrounded": true } }));
        let empty = parse(serde_json::json!({ "type": "system", "subtype": "background_tasks_changed", "tasks": [] }));
        for task in ["fg", "bg"] {
            assert!(empty.iter().any(|e| matches!(e, EngineEvent::ClaudeTask { id, status, .. } if id == task && status == "stopped")));
        }
    }

    #[test]
    fn legacy_task_started_without_background_flag_tracks_known_background_and_not_foreground() {
        let engine = ClaudeEngine::new();
        let parse = |value: Value| {
            let mut out = Vec::new();
            engine.parse_line(&value.to_string(), &mut out);
            out
        };
        let started = parse(serde_json::json!({ "type": "system", "subtype": "task_started", "task_id": "legacy-bg",
            "task_type": "local_bash" }));
        assert!(started.iter().any(|e| matches!(e, EngineEvent::ClaudeTask { id, status, details } if id == "legacy-bg" && status == "running" && details["is_backgrounded"] == true)));
        let removed = parse(serde_json::json!({ "type": "system", "subtype": "background_tasks_changed", "tasks": [] }));
        assert!(removed.iter().any(|e| matches!(e, EngineEvent::ClaudeTask { id, status, .. } if id == "legacy-bg" && status == "stopped")));

        parse(serde_json::json!({ "type": "system", "subtype": "task_started", "task_id": "legacy-fg",
            "task_type": "local_agent" }));
        parse(serde_json::json!({ "type": "system", "subtype": "task_started", "task_id": "explicit-fg",
            "task_type": "local_bash", "is_backgrounded": false }));
        parse(serde_json::json!({ "type": "system", "subtype": "task_started", "task_id": "unknown" }));
        let foreground_removed = parse(serde_json::json!({ "type": "system", "subtype": "background_tasks_changed", "tasks": [] }));
        assert!(!foreground_removed.iter().any(|e| matches!(e, EngineEvent::ClaudeTask { status, .. } if status == "stopped")));

        // Roster membership is sufficient evidence for an otherwise
        // unclassified legacy task.
        parse(serde_json::json!({ "type": "system", "subtype": "background_tasks_changed",
            "tasks": [{ "task_id": "listed-agent" }] }));
        parse(serde_json::json!({ "type": "system", "subtype": "task_started", "task_id": "listed-agent" }));
        let removed = parse(serde_json::json!({ "type": "system", "subtype": "background_tasks_changed", "tasks": [] }));
        assert!(removed.iter().any(|e| matches!(e, EngineEvent::ClaudeTask { id, status, .. } if id == "listed-agent" && status == "stopped")));
    }

    #[test]
    fn failed_foreground_tool_result_carries_failure_into_timeline_row() {
        let engine = ClaudeEngine::new();
        let start = serde_json::json!({ "type": "stream_event", "event": {
            "type": "content_block_start", "index": 0,
            "content_block": { "type": "tool_use", "id": "toolu_fail", "name": "Bash", "input": {} }
        }});
        let mut out = Vec::new();
        engine.parse_line(&start.to_string(), &mut out);
        let failed_result = serde_json::json!({ "type": "user", "message": { "role": "user", "content": [{
            "type": "tool_result", "tool_use_id": "toolu_fail", "is_error": true,
            "content": "Exit code 2\\ncommand failed"
        }] }});
        let mut out = Vec::new();
        engine.parse_line(&failed_result.to_string(), &mut out);
        assert!(matches!(
            out.as_slice(),
            [EngineEvent::Message { patch: true, tool_call_id: Some(id), result: Some(result), .. }]
                if id == "toolu_fail" && result["isError"] == true && result["aggregatedOutput"].as_str().unwrap().contains("Exit code 2")
        ), "failed command result must reach the corresponding tool row: {out:?}");

        let success = serde_json::json!({ "type": "result", "subtype": "success", "is_error": false });
        let mut out = Vec::new();
        engine.parse_line(&success.to_string(), &mut out);
        assert!(out.iter().any(|event| matches!(event, EngineEvent::Done { .. })));
    }

    #[test]
    fn successful_tool_output_with_permission_language_reaches_the_tool_row() {
        let text = "permission denied and requires approval are examples in this file";
        let line = serde_json::json!({
            "type": "user",
            "message": { "content": [{
                "type": "tool_result",
                "tool_use_id": "toolu_1",
                "is_error": false,
                "content": text
            }] }
        })
        .to_string();
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(&line, &mut out);
        assert!(
            matches!(
                out.as_slice(),
                [EngineEvent::Message {
                    patch: true,
                    tool_call_id: Some(id),
                    result: Some(Value::String(result)),
                    ..
                }] if id == "toolu_1" && result == text
            ),
            "{out:?}"
        );
    }

    #[test]
    fn result_permission_denials_emit_structured_events() {
        let line = serde_json::json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "session_id": "s-1",
            "permission_denials": [{
                "tool_name": "Read",
                "tool_use_id": "toolu_1",
                "tool_input": { "file_path": "/Users/x/secrets/key.pem" }
            }]
        })
        .to_string();
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(&line, &mut out);
        assert_eq!(out.len(), 2);
        match &out[0] {
            // The same call's mid-turn copy carries this id too: the
            // frontend matches the two by it.
            EngineEvent::PermissionDenied {
                tool,
                path,
                tool_use_id,
                ..
            } => {
                assert_eq!(tool.as_deref(), Some("Read"));
                assert_eq!(path.as_deref(), Some("/Users/x/secrets/key.pem"));
                assert_eq!(tool_use_id.as_deref(), Some("toolu_1"));
            }
            _ => panic!("expected permission denial"),
        }
        assert!(matches!(out[1], EngineEvent::Done { .. }));
    }

    /// A declined AskUserQuestion is the user's answer, not a grantable
    /// permission. CodeBuddy 2.179 lists it in `permission_denials` (shape
    /// copied from a real run) and its mid-turn result reads "Permission
    /// denied by SDK"; neither may raise a "permission required" card.
    #[test]
    fn declined_question_never_surfaces_as_permission_denial() {
        let engine = ClaudeEngine::new();
        let start = serde_json::json!({
            "type": "stream_event",
            "event": {
                "type": "content_block_start",
                "index": 0,
                "content_block": {
                    "type": "tool_use", "id": "call_ask_1", "name": "AskUserQuestion", "input": {}
                }
            }
        })
        .to_string();
        let stop = serde_json::json!({
            "type": "stream_event",
            "event": { "type": "content_block_stop", "index": 0 }
        })
        .to_string();
        let declined = serde_json::json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": "call_ask_1",
                    "is_error": true,
                    "content": [{ "type": "text", "text": "Permission denied by SDK" }]
                }]
            }
        })
        .to_string();
        let result = serde_json::json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "session_id": "s-1",
            "permission_denials": [{
                "tool_name": "AskUserQuestion",
                "tool_use_id": "call_ask_1",
                "tool_input": { "questions": [{ "question": "Which color?", "header": "Color" }] }
            }]
        })
        .to_string();
        let mut out = Vec::new();
        for line in [&start, &stop, &declined, &result] {
            engine.parse_line(line, &mut out);
        }
        assert!(
            !out.iter()
                .any(|e| matches!(e, EngineEvent::PermissionDenied { .. })),
            "declined question surfaced as a permission denial: {out:?}"
        );
        assert!(matches!(out.last(), Some(EngineEvent::Done { .. })));
    }

    #[test]
    fn extract_absolute_path_handles_windows_and_posix() {
        assert_eq!(
            extract_absolute_path("read from C:\\dev\\proj, but"),
            Some(r"C:\dev\proj".to_string())
        );
        assert_eq!(
            extract_absolute_path("write to \"/etc/hosts\"."),
            Some("/etc/hosts".to_string())
        );
        assert_eq!(extract_absolute_path("no path here"), None);
    }

    fn compact_result_line() -> String {
        serde_json::json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "session_id": "s-1",
            "usage": {
                "input_tokens": 30190,
                "output_tokens": 1200,
                "total_tokens": 31390,
                "model_context_window": 200000
            }
        })
        .to_string()
    }

    #[test]
    fn compact_boundary_emits_usage_and_overrides_turn_result_once() {
        let engine = ClaudeEngine::new();
        let boundary = serde_json::json!({
            "type": "system",
            "subtype": "compact_boundary",
            "compactMetadata": { "preTokens": 30190, "postTokens": 8038, "durationMs": 4207 }
        })
        .to_string();
        let mut out = Vec::new();
        engine.parse_line(&boundary, &mut out);
        assert_eq!(out.len(), 1);
        match &out[0] {
            EngineEvent::Usage(usage) => {
                assert_eq!(usage["input_tokens"], 8038);
                assert_eq!(usage["total_tokens"], 8038);
            }
            _ => panic!("expected usage event"),
        }

        // The following result's billing usage is replaced by the
        // post-compaction occupancy, keeping output and the context window.
        let mut out = Vec::new();
        engine.parse_line(&compact_result_line(), &mut out);
        match &out[0] {
            EngineEvent::Done { usage, .. } => {
                let usage = usage.as_ref().expect("usage");
                assert_eq!(usage["input_tokens"], 8038);
                assert_eq!(usage["output_tokens"], 1200);
                assert_eq!(usage["total_tokens"], 8038 + 1200);
                assert_eq!(usage["model_context_window"], 200000);
            }
            _ => panic!("expected done event"),
        }

        // Single-shot: the next turn without a boundary keeps billing usage.
        let mut out = Vec::new();
        engine.parse_line(&compact_result_line(), &mut out);
        match &out[0] {
            EngineEvent::Done { usage, .. } => {
                assert_eq!(usage.as_ref().expect("usage")["input_tokens"], 30190);
            }
            _ => panic!("expected done event"),
        }
    }

    #[test]
    fn result_without_compact_boundary_keeps_billing_usage() {
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(&compact_result_line(), &mut out);
        match &out[0] {
            EngineEvent::Done { usage, .. } => {
                let usage = usage.as_ref().expect("usage");
                assert_eq!(usage["input_tokens"], 30190);
                assert_eq!(usage["total_tokens"], 31390);
            }
            _ => panic!("expected done event"),
        }
    }

    #[test]
    fn compact_boundary_without_metadata_stays_silent() {
        let line = serde_json::json!({
            "type": "system",
            "subtype": "compact_boundary"
        })
        .to_string();
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(&line, &mut out);
        assert!(out.is_empty());
    }

    /// The UI's context gauge divided by a hardcoded 200k because nothing
    /// read the window the CLI reports per model. The result line carries it
    /// under `modelUsage`; the model that did the work is the busiest one, so
    /// a cheap subagent's window must not win a mixed turn.
    #[test]
    fn result_reports_the_window_of_the_model_that_did_the_work() {
        let line = serde_json::json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "session_id": "s-1",
            "usage": { "input_tokens": 900000, "output_tokens": 2000, "total_tokens": 902000 },
            "modelUsage": {
                "claude-haiku-4-5": {
                    "inputTokens": 300, "outputTokens": 40, "contextWindow": 200000
                },
                "claude-opus-5[1m]": {
                    "inputTokens": 880000, "outputTokens": 1250, "contextWindow": 1000000
                }
            }
        })
        .to_string();
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(&line, &mut out);
        match &out[0] {
            EngineEvent::Done { usage, .. } => {
                let usage = usage.as_ref().expect("usage");
                assert_eq!(usage["model_context_window"], 1_000_000);
                // The billing figures stay the CLI's own.
                assert_eq!(usage["input_tokens"], 900000);
            }
            _ => panic!("expected done event"),
        }
    }

    /// Nothing usable reported ⇒ no key at all, so the UI keeps its own
    /// explicit fallback instead of this layer inventing a number.
    #[test]
    fn result_without_a_reported_window_adds_nothing() {
        for models in [
            None,
            Some(serde_json::json!({})),
            Some(serde_json::json!({
                "m": { "inputTokens": 10, "contextWindow": 0 }
            })),
        ] {
            let mut value = serde_json::json!({
                "type": "result",
                "subtype": "success",
                "is_error": false,
                "session_id": "s-1",
                "usage": { "input_tokens": 10, "output_tokens": 1, "total_tokens": 11 }
            });
            if let Some(models) = models {
                value["modelUsage"] = models;
            }
            let mut out = Vec::new();
            ClaudeEngine::new().parse_line(&value.to_string(), &mut out);
            match &out[0] {
                EngineEvent::Done { usage, .. } => {
                    assert!(usage
                        .as_ref()
                        .expect("usage")
                        .get("model_context_window")
                        .is_none());
                }
                _ => panic!("expected done event"),
            }
        }
    }

    /// An explicitly reported window is the more specific statement and must
    /// survive the per-model map.
    #[test]
    fn explicit_context_window_beats_the_model_map() {
        let line = serde_json::json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "session_id": "s-1",
            "usage": {
                "input_tokens": 10, "output_tokens": 1, "total_tokens": 11,
                "model_context_window": 500000
            },
            "modelUsage": { "m": { "inputTokens": 10, "contextWindow": 200000 } }
        })
        .to_string();
        let mut out = Vec::new();
        ClaudeEngine::new().parse_line(&line, &mut out);
        match &out[0] {
            EngineEvent::Done { usage, .. } => {
                assert_eq!(
                    usage.as_ref().expect("usage")["model_context_window"],
                    500000
                );
            }
            _ => panic!("expected done event"),
        }
    }

    /// A compacted turn's usage is rebuilt from the boundary, so the window
    /// has to be re-attached there too — that path dropped it before.
    #[test]
    fn compacted_turn_keeps_the_reported_window() {
        let engine = ClaudeEngine::new();
        let boundary = serde_json::json!({
            "type": "system",
            "subtype": "compact_boundary",
            "compactMetadata": { "preTokens": 900000, "postTokens": 40000, "durationMs": 1000 }
        })
        .to_string();
        let mut out = Vec::new();
        engine.parse_line(&boundary, &mut out);

        let result = serde_json::json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "session_id": "s-1",
            "usage": { "input_tokens": 900000, "output_tokens": 50, "total_tokens": 900050 },
            "modelUsage": { "claude-opus-5[1m]": { "inputTokens": 900000, "contextWindow": 1000000 } }
        })
        .to_string();
        let mut out = Vec::new();
        engine.parse_line(&result, &mut out);
        match &out[0] {
            EngineEvent::Done { usage, .. } => {
                let usage = usage.as_ref().expect("usage");
                assert_eq!(usage["input_tokens"], 40000);
                assert_eq!(usage["model_context_window"], 1_000_000);
            }
            _ => panic!("expected done event"),
        }
    }

    #[test]
    fn build_command_passes_effort_flag() {
        let engine = ClaudeEngine::new();
        let mut request = SendRequest {
            session_id: None,
            prompt: "hi".into(),
            prompt_contributions: vec![],
            native_compact: false,
            images: vec![],
            workspace: std::path::PathBuf::from("/tmp"),
            model: None,
            effort: Some("xhigh".into()),
            service_tier: None,
            permission: None,
            additional_dirs: vec![],
            provider_id: None,
            computer_use: None,
            memory_bot: None,
            allowed_tools: None,
            no_tools: false,
            workspace_extensions: false,
        };
        let built = engine.build_command(&request, "claude").unwrap();
        let args: Vec<String> = built
            .command
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(args.windows(2).any(|w| w == ["--effort", "xhigh"]));

        request.effort = Some("ultra".into());
        let built = engine.build_command(&request, "claude").unwrap();
        let args: Vec<String> = built
            .command
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(args.windows(2).any(|w| w == ["--effort", "ultra"]));
        assert_eq!(
            built
                .command
                .as_std()
                .get_envs()
                .find(|(k, _)| *k == "CLAUDE_CODE_EFFORT_LEVEL")
                .and_then(|(_, v)| v),
            Some(std::ffi::OsStr::new("ultra"))
        );
    }

    /// 任务工作台只读节点：必须真正落到启动参数（plan 模式 + 白名单 +
    /// 显式拒绝写工具），不允许只靠节点名假装。
    #[test]
    fn read_only_tool_constraints_force_plan_mode_and_whitelist() {
        let engine = ClaudeEngine::new();
        assert!(engine.supports_tool_constraints());
        let request = SendRequest {
            session_id: None,
            prompt: "hi".into(),
            prompt_contributions: Vec::new(),
            native_compact: false,
            images: vec![],
            workspace: std::path::PathBuf::from("/tmp"),
            model: None,
            effort: None,
            service_tier: None,
            permission: Some("auto".into()),
            additional_dirs: vec![],
            provider_id: None,
            computer_use: None,
            memory_bot: None,
            allowed_tools: Some(vec!["Read".into(), "Grep".into()]),
            no_tools: false,
            workspace_extensions: false,
        };
        let built = engine.build_command(&request, "claude").unwrap();
        let args: Vec<String> = built
            .command
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(args.windows(2).any(|w| w == ["--permission-mode", "plan"]));
        assert!(args.windows(2).any(|w| w == ["--allowedTools", "Read"]));
        let deny_at = args
            .iter()
            .position(|a| a == "--disallowedTools")
            .expect("deny list");
        for tool in ["Bash", "Edit", "Write", "NotebookEdit", "Task"] {
            assert!(
                args[deny_at + 1..].iter().any(|a| a == tool),
                "{tool} must be explicitly denied"
            );
        }
        // 普通权限参数不应同时出现（避免 mode 冲突）。
        assert!(!args
            .windows(2)
            .any(|w| w == ["--permission-mode", "acceptEdits"]));
    }

    /// 子代理（`parent_tool_use_id` 非空）的流事件不属于主轮次：不得产出
    /// delta / 工具行 / 模型报告，否则后台 subagent 会把已落定的主轮次重新
    /// 拉回 streaming，并把它的工具输出混进主时间线（issue #1641）。
    #[test]
    fn subagent_stream_lines_are_ignored() {
        let agent = "toolu_subagent_parent";
        let lines = [
            serde_json::json!({
                "type": "stream_event",
                "event": {"type": "message_start", "message": {"id": "msg_sub"}},
                "parent_tool_use_id": agent,
            }),
            serde_json::json!({
                "type": "stream_event",
                "event": {
                    "type": "content_block_start", "index": 0,
                    "content_block": {
                        "type": "tool_use", "id": "toolu_sub_bash", "name": "Bash"
                    }
                },
                "parent_tool_use_id": agent,
            }),
            serde_json::json!({
                "type": "stream_event",
                "event": {
                    "type": "content_block_delta", "index": 0,
                    "delta": {
                        "type": "input_json_delta",
                        "partial_json": "{\"command\":\"echo sub\"}"
                    }
                },
                "parent_tool_use_id": agent,
            }),
            serde_json::json!({
                "type": "stream_event",
                "event": {"type": "content_block_stop", "index": 0},
                "parent_tool_use_id": agent,
            }),
            serde_json::json!({
                "type": "stream_event",
                "event": {
                    "type": "content_block_delta", "index": 1,
                    "delta": {"type": "text_delta", "text": "subagent answer"}
                },
                "parent_tool_use_id": agent,
            }),
            serde_json::json!({
                "type": "assistant",
                "message": {"role": "assistant", "model": "claude-haiku-sub"},
                "parent_tool_use_id": agent,
            }),
            serde_json::json!({
                "type": "user",
                "message": {"role": "user", "content": [{
                    "type": "tool_result",
                    "tool_use_id": "toolu_sub_bash",
                    "content": "sub output"
                }]},
                "parent_tool_use_id": agent,
            }),
        ];
        let engine = ClaudeEngine::new();
        for line in lines {
            let mut out = Vec::new();
            engine.parse_line(&line.to_string(), &mut out);
            assert!(
                out.is_empty(),
                "subagent line leaked into main turn: {line} -> {out:?}"
            );
        }

        // 主轮次（parent_tool_use_id 为 null）仍照常解析。
        let mut out = Vec::new();
        engine.parse_line(
            &serde_json::json!({
                "type": "stream_event",
                "event": {
                    "type": "content_block_delta", "index": 0,
                    "delta": {"type": "text_delta", "text": "main"}
                },
                "parent_tool_use_id": null,
            })
            .to_string(),
            &mut out,
        );
        assert!(
            matches!(out.as_slice(), [EngineEvent::Delta(text)] if text == "main"),
            "{out:?}"
        );
    }

    #[test]
    fn claude_unbound_restart_revokes_the_old_call_even_without_a_terminal() {
        use crate::engine::activity;
        for ended in [true, false] {
            let chat = "claude-unbound-restart";
            let engine = ClaudeEngine::new();
            activity::begin(chat, "claude", 42);
            let feed = |mut frame: Value| {
                frame["type"] = "system".into();
                frame["task_id"] = "t".into();
                let mut events = Vec::new();
                engine.parse_line(&frame.to_string(), &mut events);
                for event in &events {
                    activity::observe(chat, "claude", event);
                }
                events
            };
            let owner = || activity::claude_task_owner(chat, "t").unwrap();
            feed(serde_json::json!({"subtype":"task_started","tool_use_id":"a"}));
            let first = owner();
            if ended {
                feed(serde_json::json!({"subtype":"task_notification","tool_use_id":"a","status":"failed"}));
            }
            let new = feed(serde_json::json!({"subtype":"task_started"}));
            assert!(matches!(new.as_slice(), [EngineEvent::ClaudeTask { details, .. }]
                if !details.contains_key("tool_use_id") && !details.contains_key("run_id")));
            let second = owner();
            assert_ne!(first.generation, second.generation);
            assert_eq!(second.tool_use_id, None);
            assert!(feed(serde_json::json!({"subtype":"task_progress","tool_use_id":"a"})).is_empty());
            assert_eq!(owner(), second);
            activity::end(chat);
        }
    }

    #[test]
    fn claude_reused_task_id_does_not_resolve_a_stale_call_to_the_latest_run() {
        let engine = ClaudeEngine::new();
        let parse = |value: Value| {
            let mut events = Vec::new();
            engine.parse_line(&value.to_string(), &mut events);
            events
        };
        for call in ["a", "b"] {
            parse(serde_json::json!({"type":"system","subtype":"task_started","task_id":"t",
                "tool_use_id":call,"run_id":call,"is_backgrounded":true}));
        }
        for stale in [
            serde_json::json!({"type":"system","subtype":"task_updated","task_id":"t",
                "tool_use_id":"a","patch":{"status":"stopped"}}),
            serde_json::json!({"type":"system","subtype":"task_notification","task_id":"t","status":"failed"}),
            serde_json::json!({"type":"system","subtype":"task_progress","task_id":"t","tool_use_id":"a"}),
        ] {
            assert!(parse(stale).is_empty());
        }
        let empty = parse(serde_json::json!({"type":"system","subtype":"background_tasks_changed","tasks":[]}));
        assert!(matches!(empty.as_slice(), [EngineEvent::BackgroundTasks { pending: 0 },
            EngineEvent::ClaudeTask { status, details, .. }] if status == "stopped"
            && details["run_id"] == "b" && details["tool_use_id"] == "b"));
    }

    #[test]
    fn claude_call_identity_survives_partial_rosters_and_pause_but_not_completion() {
        use crate::engine::activity;
        let run = "claude-call-identity";
        let engine = ClaudeEngine::new();
        activity::begin(run, "claude", 42);
        let feed = |mut frame: Value| {
            frame["type"] = Value::String("system".into());
            let mut events = Vec::new();
            engine.parse_line(&frame.to_string(), &mut events);
            for event in &events {
                activity::observe(run, "claude", event);
            }
            events
        };
        let owner = || activity::claude_task_owner(run, "t");
        let start = serde_json::json!({"subtype":"task_started","task_id":"t","run_id":"r","tool_use_id":"c","is_backgrounded":true});
        feed(start.clone());
        let original = owner().unwrap();
        let roster = serde_json::json!({"subtype":"background_tasks_changed","tasks":[{"task_id":"t","tool_use_id":"c"}]});
        let snapshot = feed(roster.clone());
        assert!(matches!(snapshot.as_slice(), [EngineEvent::BackgroundTasks { pending: 1 },
            EngineEvent::ClaudeTask { status, details, .. }] if status == "running" && details["run_id"] == "r"));
        for invalid in [
            serde_json::json!({"subtype":"task_notification","task_id":"t","status":"stopped"}),
            serde_json::json!({"subtype":"task_notification","task_id":"t","tool_use_id":"other","status":"failed"}),
            serde_json::json!({"subtype":"task_updated","task_id":"t","tool_use_id":"c","patch":{"tool_use_id":"other","status":"completed"}}),
            serde_json::json!({"subtype":"background_tasks_changed","tasks":[{}]}),
        ] {
            assert!(feed(invalid).is_empty());
            assert_eq!(owner().as_ref(), Some(&original));
        }
        assert!(!*engine.stopped_task_result_pending.lock().unwrap());
        let update = |s: &str| serde_json::json!({"subtype":"task_updated","task_id":"t","tool_use_id":"c","patch":{"status":s}});
        feed(serde_json::json!({"subtype":"task_updated","task_id":"t","run_id":"r","patch":{"status":"paused"}}));
        assert!(owner().is_none());
        feed(serde_json::json!({"subtype":"task_progress","task_id":"t","run_id":"r"}));
        assert_eq!(owner().as_ref(), Some(&original));
        feed(update("paused"));
        assert!(owner().is_none());
        feed(serde_json::json!({"subtype":"background_tasks_changed","tasks":[]}));
        feed(update("running"));
        assert_eq!(owner().as_ref(), Some(&original));
        feed(update("completed"));
        for stale in [update("running"), start, roster] {
            assert!(!feed(stale).iter().any(|e| matches!(e, EngineEvent::ClaudeTask { status, .. } if status == "running")));
            assert!(owner().is_none());
        }
        activity::end(run);
    }

    #[test]
    fn run_id_less_terminal_clears_ambiguous_none_owner() {
        use crate::engine::activity;

        let run = "claude-rt2-none-owner";
        let engine = ClaudeEngine::new();
        activity::begin(run, "claude", 1);
        let feed = |engine: &ClaudeEngine, value: serde_json::Value| {
            let mut out = Vec::new();
            engine.parse_line(&value.to_string(), &mut out);
            for ev in &out {
                activity::observe(run, "claude", ev);
            }
            out
        };

        feed(&engine, serde_json::json!({
            "type": "system",
            "subtype": "task_started",
            "task_id": "task1",
            "run_id": "runA",
            "is_backgrounded": true,
        }));
        feed(&engine, serde_json::json!({
            "type": "system",
            "subtype": "background_tasks_changed",
            "tasks": [{ "task_id": "task1" }],
        }));
        assert!(activity::owns_claude_task(run, "task1", None));

        let out = feed(&engine, serde_json::json!({
            "type": "system",
            "subtype": "task_notification",
            "task_id": "task1",
            "status": "completed",
        }));
        let owns_none = activity::owns_claude_task(run, "task1", None);
        let owns_a = activity::owns_claude_task(run, "task1", Some("runA"));
        activity::end(run);

        assert!(out.iter().any(|ev| matches!(
            ev,
            EngineEvent::ClaudeTask { id, status, details }
                if id == "task1" && status == "completed" && details.get("run_id").is_none()
        )), "expected run_id-less terminal, got {out:?}");
        assert!(!owns_none);
        assert!(!owns_a);
    }

    #[test]
    fn roster_run_switch_updates_latest_and_blocks_stale_progress() {
        use crate::engine::activity;

        let run = "claude-rt2-roster-switch";
        let engine = ClaudeEngine::new();
        activity::begin(run, "claude", 1);
        let feed = |engine: &ClaudeEngine, value: serde_json::Value| {
            let mut out = Vec::new();
            engine.parse_line(&value.to_string(), &mut out);
            for ev in &out {
                activity::observe(run, "claude", ev);
            }
            out
        };

        feed(&engine, serde_json::json!({
            "type": "system",
            "subtype": "task_started",
            "task_id": "task1",
            "run_id": "runA",
            "is_backgrounded": true,
        }));
        feed(&engine, serde_json::json!({
            "type": "system",
            "subtype": "background_tasks_changed",
            "tasks": [{ "task_id": "task1", "run_id": "runB" }],
        }));
        let late = feed(&engine, serde_json::json!({
            "type": "system",
            "subtype": "task_progress",
            "task_id": "task1",
            "run_id": "runA",
            "is_backgrounded": true,
        }));
        assert!(late.is_empty(), "late runA progress should be dropped, got {late:?}");

        let done = feed(&engine, serde_json::json!({
            "type": "system",
            "subtype": "task_notification",
            "task_id": "task1",
            "status": "completed",
        }));
        let owns_b = activity::owns_claude_task(run, "task1", Some("runB"));
        activity::end(run);

        assert!(done.iter().any(|ev| matches!(
            ev,
            EngineEvent::ClaudeTask { id, status, details }
                if id == "task1" && status == "completed" && details.get("run_id").and_then(Value::as_str) == Some("runB")
        )), "expected terminal attributed to runB, got {done:?}");
        assert!(!owns_b);
    }
}
