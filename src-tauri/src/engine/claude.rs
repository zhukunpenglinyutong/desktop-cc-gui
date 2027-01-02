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
            compact_post_tokens: Mutex::new(None),
            stopped_task_result_pending: Mutex::new(false),
        }
    }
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
            "assistant" => self.on_assistant(&value, out),
            "user" => self.on_user(&value, out),
            "result" => self.on_result(&value, out),
            "prompt_suggestion" => {
                let session_id = match value.get("session_id") {
                    None => None,
                    Some(Value::String(id)) if !id.trim().is_empty() => Some(id.clone()),
                    Some(_) => return,
                };
                out.push(EngineEvent::PromptSuggestion {
                    text: super::prompt_suggestions::normalize(
                        value.get("suggestion").and_then(Value::as_str),
                    ),
                    session_id,
                });
            }
            "control_response" => {
                let response = value.get("response");
                let is_init = response
                    .and_then(|r| r.get("request_id"))
                    .and_then(Value::as_str)
                    == Some(super::prompt_suggestions::CLAUDE_INIT_REQUEST_ID);
                if is_init
                    && response
                        .and_then(|r| r.get("subtype"))
                        .and_then(Value::as_str)
                        != Some("success")
                {
                    out.push(EngineEvent::PromptSuggestionInitRejected);
                }
            }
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
