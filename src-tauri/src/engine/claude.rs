use super::{
    command_for_binary, images, push_session_id, tool_call_message_with_id,
    tool_call_patch_with_id, BuiltCommand, Engine, EngineEvent, SendRequest,
};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;

mod messages;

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
    // A roster omission projects a stop but can still be followed by the
    // CLI's real notification and its zero-turn receipt.
    stop_notified: bool,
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
    last_stop: Option<(String, Option<String>)>,
    // A known run is final even when the next report names a different
    // call. Without a native run id the call itself identifies the run.
    retired: std::collections::VecDeque<(String, TaskReport)>,
}

const MAX_LIVE_TASKS: usize = 256;

impl TaskLedger {
    fn retire(&mut self, id: &str, task: TaskReport) {
        if self.retired.len() == MAX_LIVE_TASKS {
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
                        && !value[&key].is_null()
                        && value[&key] != field
                    {
                        return false;
                    }
                    value[key] = field;
                }
            }
        }
        let Some(id) = value["task_id"]
            .as_str()
            .filter(|id| !id.trim().is_empty())
            .map(str::to_owned)
        else {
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
            // An earlier run can have used the very same call. A sparse
            // terminal cannot choose between them, even after one retired.
            let ambiguous = run.is_none()
                && self.retired.iter().any(|(prior_id, prior)| {
                    prior_id == &id
                        && prior.run != old.run
                        && match &call {
                            Some(_) => prior.call == call,
                            // An authoritative roster replacement already
                            // closed the predecessor. A run-only successor
                            // is then the sole candidate for a bare result.
                            None => prior.live() && old.run.is_some(),
                        }
                });
            if ambiguous && !(subtype == "task_updated" && value["status"].is_null()) {
                return false;
            }
            if run.is_some() && run == old.run && call.is_none() {
                call.clone_from(&old.call);
                if let Some(call) = &call {
                    value["tool_use_id"] = Value::String(call.clone());
                }
            }
            // Conflicting updates cannot replace a known generation. A
            // complementary live sighting only suspends control until a
            // subsequent report supplies both identifiers.
            let different_run = run.is_some() && old.run.is_some() && run != old.run;
            let different_call = old.call.is_some() && call != old.call;
            if different_call && run.is_some() && run == old.run {
                return false;
            }
            if run.is_none() && call == old.call && (call.is_some() || (!roster && !started)) {
                run.clone_from(&old.run);
                if let Some(run) = &run {
                    value["run_id"] = Value::String(run.clone());
                }
            }
            // Only a shared run or a shared call proves enrichment. When
            // the first row contains just a call and the second just a run
            // (or vice versa), forward the sparse sighting without merging.
            // The first explicit stop can add the missing run or call
            // after an inferred roster removal. Require a shared identifier.
            let completes_identity = subtype == "task_notification"
                && value["status"] == "stopped"
                && matches!(old.status.as_str(), "stopped" | "killed")
                && ((run.is_some() && run == old.run) || (call.is_some() && call == old.call));
            replacing = different_run
                || different_call
                || (old.run.is_some() && run.is_none())
                || (started && !old.live() && run.is_none() && call.is_none())
                || (!old.live() && !completes_identity && (run != old.run || call != old.call));
            let sparse_sighting = complementary_ids(
                old.run.as_deref(),
                old.call.as_deref(),
                run.as_deref(),
                call.as_deref(),
            ) && (subtype == "task_progress" || value["status"] == "running");
            if replacing && !(started || roster || sparse_sighting) {
                // An explicit terminal for a superseded run can still settle
                // its own card. It never arms a stop or changes the live run.
                if let Some(status @ ("completed" | "failed" | "stopped")) =
                    value["status"].as_str()
                {
                    if run.is_some()
                        && self.retired.iter().any(|(prior_id, prior)| {
                            prior_id == &id
                                && prior.run == run
                                && (call.is_none() || call == prior.call)
                        })
                    {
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
        let arm_stop = subtype == "task_notification"
            && status == "stopped"
            && previous.is_none_or(|old| {
                !old.stop_notified
                    && (old.live() || matches!(old.status.as_str(), "stopped" | "killed"))
            });
        let task = TaskReport {
            run,
            call,
            status: status.to_owned(),
            stop_notified: arm_stop || same.is_some_and(|old| old.stop_notified),
            background: roster
                || task_backgrounded(&value)
                    .unwrap_or_else(|| same.is_some_and(|old| old.background)),
        };
        let retired = self.retired.iter().any(|(prior_id, prior)| {
            prior_id == &id
                && match (&prior.run, &task.run) {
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
        if arm_stop {
            // A later different run may legitimately reuse this call.
            if let Some(old) = same.filter(|old| !old.live()) {
                if let Some((_, prior)) = self.retired.iter_mut().rev().find(|(key, prior)| {
                    key == &id && prior.run == old.run && prior.call == old.call
                }) {
                    *prior = task.clone();
                }
            }
            self.last_stop = Some((id.clone(), value["session_id"].as_str().map(str::to_owned)));
        }
        if let Some(old) = previous.filter(|old| replacing && old.live()) {
            let mut prior = old.clone();
            if roster
                && !complementary_ids(
                    old.run.as_deref(),
                    old.call.as_deref(),
                    task.run.as_deref(),
                    task.call.as_deref(),
                )
            {
                old.stopped(&id, out);
                prior.status = "stopped".into();
            }
            self.retire(&id, prior);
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
        // A legacy roster can re-list a task without any identity after
        // an empty snapshot. That makes input available again, but never
        // resurrects the old task's control rights.
        let pending = tasks.iter().filter(|row| {
            let anonymous = ["run_id", "tool_use_id"].iter().all(|key| {
                row[*key].as_str().is_none_or(|s| s.trim().is_empty())
            });
            row["status"].as_str().is_none_or(|s| s == "running")
                && (anonymous || row["task_id"].as_str().and_then(|id| self.current.get(id))
                    .is_some_and(|t| t.background && t.status == "running"))
        }).count();
        out.push(EngineEvent::BackgroundTasks { pending });
        out.extend(changes);
    }
}

pub(super) fn complementary_ids(
    prior_run: Option<&str>,
    prior_call: Option<&str>,
    run: Option<&str>,
    call: Option<&str>,
) -> bool {
    matches!(
        (prior_run, prior_call, run, call),
        (Some(_), None, None, Some(_)) | (None, Some(_), Some(_), None)
    )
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
    // Roster omission and metadata-only updates can project a stopped
    // status. Neither is fresh evidence that a stop request succeeded.
    // The reader strips this private marker before publishing the row.
    if status == "stopped" && value["status"].is_null() {
        details.insert("event".into(), Value::from("inferred_stop"));
    }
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
        let mut preapproved = self.configure_permissions(&mut cmd, req);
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
            mcp_servers.insert(
                spec.name.clone(),
                crate::computer_use::mcp_server_json(&spec),
            );
            preapproved.push("mcp__ccgui-computer");
        }
        if let Some(bot_id) = req.memory_bot.as_deref() {
            let spec = crate::memory::mcp::bound_spec(bot_id)?;
            mcp_servers.insert(
                spec.name.clone(),
                crate::computer_use::mcp_server_json(&spec),
            );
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
        configure_model(&mut cmd, req);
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

fn configure_model(cmd: &mut tokio::process::Command, req: &SendRequest) {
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
}

impl ClaudeEngine {
    fn configure_permissions(
        &self,
        cmd: &mut tokio::process::Command,
        req: &SendRequest,
    ) -> Vec<&'static str> {
        let mut preapproved = Vec::new();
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
        preapproved
    }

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
            "system" => self.on_system(&value, out),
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
            "assistant" => self.on_assistant(&value, out),
            "user" => self.on_user(&value, out),
            "result" => self.on_result(&value, out),
            "control_request" => messages::on_control_request(&value, out),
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
    out.push(tool_call_message_with_id(
        name,
        input,
        tool_call_id.as_deref(),
    ));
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
mod tests;
