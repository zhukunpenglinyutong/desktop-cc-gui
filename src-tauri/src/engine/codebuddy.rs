use super::{
    claude::ClaudeEngine, command_for_binary, images, BuiltCommand, Engine, EngineEvent,
    SendRequest,
};
use serde_json::{json, Value};
use std::path::PathBuf;
use tokio::process::Command;

/// CodeBuddy's own "skip these questions" answer: the tool settles with a
/// non-error "the user chose not to answer, continue" result.
const SKIP_QUESTION_ACTION: &str = "skip_question";

/// Reply to a parked AskUserQuestion `can_use_tool` request in CodeBuddy's
/// shape, `{allowed, updatedInput}` (a claude-style `behavior: "allow"` reads
/// as a denial there). Answers are keyed by question text and the CLI's
/// schema takes string values only, so multi-select picks are joined ", ".
///
/// A skip (`None`) is CodeBuddy's native `_action: "skip_question"`, not a
/// denial: a denial lands in the turn's `permission_denials` (a bogus
/// permission card) and hands the model an error result. An empty map is a
/// skip too: allowed with no answers parks the CLI on answers forever.
pub(super) fn question_response(
    request_id: &str,
    context: &Value,
    answers: Option<Value>,
) -> Result<Value, String> {
    let answers = match answers {
        Some(Value::Object(answers)) if !answers.is_empty() => answer_texts(answers)?,
        Some(Value::Object(_)) | None => {
            serde_json::Map::from_iter([("_action".to_string(), json!(SKIP_QUESTION_ACTION))])
        }
        Some(_) => return Err("question answers must be an object".to_string()),
    };
    let mut input = context["input"].as_object().cloned().unwrap_or_default();
    input.insert("answers".into(), Value::Object(answers));
    Ok(json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": request_id,
            "response": {
                "allowed": true,
                "tool_use_id": context["toolUseId"],
                "updatedInput": Value::Object(input),
            },
        },
    }))
}

/// Each answer as the single string CodeBuddy's schema accepts. Malformed
/// values fail before any frame is written, so the card stays answerable.
fn answer_texts(
    answers: serde_json::Map<String, Value>,
) -> Result<serde_json::Map<String, Value>, String> {
    answers
        .into_iter()
        .map(|(question, answer)| {
            let text = match answer {
                Value::String(text) => text,
                Value::Array(labels) => labels
                    .iter()
                    .map(|label| label.as_str().ok_or_else(|| malformed_answer(&question)))
                    .collect::<Result<Vec<_>, _>>()?
                    .join(", "),
                _ => return Err(malformed_answer(&question)),
            };
            Ok((question, Value::String(text)))
        })
        .collect()
}

fn malformed_answer(question: &str) -> String {
    format!("answer to \"{question}\" must be a string or a list of strings")
}

/// Provider-selection env keys a codebuddy channel owns outright once a
/// channel drives the launch. Like the claude adapter (claude_channel.rs),
/// they are masked with empty strings in the `--settings` overlay so a stale
/// key/endpoint in the user's native settings.json cannot silently override
/// the channel: CodeBuddy applies settings.json `env` on top of the inherited
/// process environment, and `--settings` has the CLI's highest precedence.
const CHANNEL_SETTINGS_ENV_KEYS: &[&str] = &[
    "CODEBUDDY_BASE_URL",
    "CODEBUDDY_API_KEY",
    "CODEBUDDY_MODEL",
    "CODEBUDDY_INTERNET_ENVIRONMENT",
];

/// Route a selected channel through a `--settings <path>` overlay (highest
/// precedence) instead of relying on the inherited process env alone, which
/// native settings.json would otherwise beat.
///
/// The overlay carries CODEBUDDY_API_KEY, so it is staged in a private
/// 0600 file (mirroring claude_channel::stage) rather than inlined on argv —
/// an inline JSON would expose the key to `ps`, /proc/<pid>/cmdline, and
/// diagnostic collectors for the process's whole lifetime. The file is
/// removed via cleanup_files once the child exits.
pub(super) fn apply_channel(
    built: &mut BuiltCommand,
    env: &std::collections::HashMap<String, String>,
    model: Option<&str>,
    directory: &std::path::Path,
) -> Result<(), String> {
    let mut overlay = serde_json::Map::new();
    for key in CHANNEL_SETTINGS_ENV_KEYS {
        overlay.insert(key.to_string(), serde_json::Value::String(String::new()));
    }
    // serde_json keeps insertion order: a HashMap walk would make identical
    // launches stage different bytes and miss process reuse.
    for (key, value) in env.iter().collect::<std::collections::BTreeMap<_, _>>() {
        overlay.insert(key.clone(), serde_json::Value::String(value.clone()));
    }
    let mut settings = serde_json::json!({ "env": overlay });
    // A stale top-level `model` in the user's native settings.json survives a
    // `--settings` merge (that is exactly how models/codebuddy.rs reads the
    // configured default). Mirror the selected model, or the channel's own
    // CODEBUDDY_MODEL when no request model was selected, into the overlay.
    let model = model.map(str::trim).filter(|m| !m.is_empty()).or_else(|| {
        env.get("CODEBUDDY_MODEL")
            .map(String::as_str)
            .map(str::trim)
            .filter(|m| !m.is_empty())
    });
    if let Some(model) = model {
        settings["model"] = serde_json::Value::String(model.to_string());
    }
    stage_overlay(built, &settings, directory)
}

fn stage_overlay(
    built: &mut BuiltCommand,
    settings: &serde_json::Value,
    directory: &std::path::Path,
) -> Result<(), String> {
    let path = stage_private_json(directory, "channel", settings)?;
    built.cleanup_files.push(path.clone());
    built.command.arg("--settings").arg(path);
    Ok(())
}

/// Stage a JSON document in a private 0600 file for argv flags that would
/// otherwise expose credentials (`--settings`, `--mcp-config`) to `ps` /
/// `/proc/<pid>/cmdline for the child's whole lifetime.
fn stage_private_json(
    directory: &std::path::Path,
    prefix: &str,
    value: &serde_json::Value,
) -> Result<std::path::PathBuf, String> {
    stage_private_json_with_writer(directory, prefix, value, |file, content| {
        use std::io::Write;
        file.write_all(content)
    })
}

fn stage_private_json_with_writer(
    directory: &std::path::Path,
    prefix: &str,
    value: &serde_json::Value,
    write: impl FnOnce(&mut std::fs::File, &[u8]) -> std::io::Result<()>,
) -> Result<std::path::PathBuf, String> {
    let content = serde_json::to_vec(value)
        .map_err(|_| format!("Cannot serialize CodeBuddy {prefix} settings"))?;
    std::fs::create_dir_all(directory)
        .map_err(|e| format!("create CodeBuddy staging directory: {e}"))?;
    let path = directory.join(format!("{prefix}-{}.json", uuid::Uuid::new_v4()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&path)
        .map_err(|e| format!("create private CodeBuddy settings: {e}"))?;
    if let Err(error) = write(&mut file, &content) {
        // Close before removal so this also works on Windows. The original
        // write error is more useful than a best-effort cleanup error.
        drop(file);
        let _ = std::fs::remove_file(&path);
        return Err(format!("write private CodeBuddy settings: {error}"));
    }
    Ok(path)
}

pub struct CodeBuddyEngine {
    inner: ClaudeEngine,
}

impl CodeBuddyEngine {
    pub fn new() -> Self {
        Self {
            inner: ClaudeEngine::new(),
        }
    }

    fn configure_permissions(
        &self,
        cmd: &mut Command,
        req: &SendRequest,
        cleanup_files: &mut Vec<PathBuf>,
    ) -> Result<(), String> {
        let allowed: Vec<&str> = req
            .allowed_tools
            .as_deref()
            .map(|tools| {
                tools
                    .iter()
                    .map(|t| t.trim())
                    .filter(|t| !t.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        if req.allowed_tools.is_some() && allowed.is_empty() {
            return Err("tool constraints must not be empty".to_string());
        }
        // MCP servers first: their pre-approved tool names must land in the
        // SAME --allowedTools emission as everything else — if the CLI treats
        // a repeated flag as last-wins, a second emission would clobber the
        // user's tool whitelist.
        let mut preapproved = stage_servers(cmd, req, cleanup_files)?;
        if !allowed.is_empty() {
            restrict_tools(cmd, &allowed, &preapproved);
            return Ok(());
        }
        match self.resolve_permission(req.permission.as_deref()) {
            "bypass" => {
                cmd.arg("-y");
            }
            mode => {
                cmd.arg("--permission-mode");
                // "auto" maps to the CLI's own auto classifier (officially
                // supported under -p). The old acceptEdits fallback only
                // auto-approves file edits, so headless Bash/network calls
                // had no one to approve them and were denied outright.
                cmd.arg(match mode {
                    "plan" => "plan",
                    "auto" => "auto",
                    _ => "acceptEdits",
                });
                if mode == "auto" {
                    preapproved.extend(["WebSearch", "WebFetch"]);
                }
            }
        }
        if !preapproved.is_empty() {
            cmd.arg("--allowedTools");
            for tool in preapproved {
                cmd.arg(tool);
            }
        }
        Ok(())
    }
}

fn stage_servers(
    cmd: &mut Command,
    req: &SendRequest,
    cleanup_files: &mut Vec<PathBuf>,
) -> Result<Vec<&'static str>, String> {
    let mut preapproved: Vec<&str> = Vec::new();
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
        // The overlay control token (CCGUI_CU_TOKEN) rides the server's
        // `env`; inline JSON would expose it on argv for the child's whole
        // lifetime, so stage it in a private file like the channel overlay.
        let path = stage_private_json(
            &crate::paths::app_home().join("codebuddy-staging"),
            "mcp",
            &config,
        )?;
        cleanup_files.push(path.clone());
        cmd.arg("--mcp-config").arg(path);
    }
    Ok(preapproved)
}

fn restrict_tools(cmd: &mut Command, allowed: &[&str], preapproved: &[&str]) {
    cmd.arg("--permission-mode");
    cmd.arg("plan");
    // --allowedTools only pre-approves without prompting; it is not a
    // whitelist. The real tool-set restriction is --tools
    // (comma-separated): anything not listed is unavailable to the
    // model, including tools a future CLI version adds.
    cmd.arg("--tools");
    cmd.arg(
        allowed
            .iter()
            .copied()
            .chain(preapproved.iter().copied())
            .collect::<Vec<_>>()
            .join(","),
    );
    cmd.arg("--allowedTools");
    for tool in allowed {
        cmd.arg(*tool);
    }
    for tool in preapproved {
        cmd.arg(*tool);
    }
    // Defense in depth on top of --tools: deny the known write/exec/
    // sub-agent tools explicitly so a read-only whitelist stays
    // read-only even if the whitelist flag is ignored.
    //
    // CodeBuddy names differ from Claude's: PowerShell is the shell
    // tool on Windows and Agent/Workflow/TeamCreate spawn sub-agents.
    // Deny both families so a read-only whitelist stays read-only
    // even when the user's settings.json permissions.allow lists them.
    let denied: Vec<&str> = [
        "Bash",
        "PowerShell",
        "Edit",
        "Write",
        "NotebookEdit",
        "Task",
        "Agent",
        "Workflow",
        "TeamCreate",
    ]
    .into_iter()
    .filter(|tool| !allowed.contains(tool))
    .collect();
    // Never emit a flag with zero values: the next flag would be
    // consumed as its argument.
    if !denied.is_empty() {
        cmd.arg("--disallowedTools");
        for tool in denied {
            cmd.arg(tool);
        }
    }
}

fn apply_options(cmd: &mut Command, req: &SendRequest) {
    if let Some(model) = req.model.as_deref() {
        let trimmed = model.trim();
        if !trimmed.is_empty() {
            cmd.arg("--model");
            cmd.arg(trimmed);
        }
    }

    if let Some(effort) = req.effort.as_deref() {
        let trimmed = effort.trim();
        if !trimmed.is_empty() {
            cmd.arg("--effort");
            // The UI's top level is "ultra"; the CLI names it "max".
            // Other levels (low/medium/high/xhigh/max) pass through as-is:
            // an unsupported value fails loudly in the CLI's own error
            // output rather than being silently remapped to a wrong tier.
            cmd.arg(match trimmed {
                "ultra" => "max",
                other => other,
            });
        }
    }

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
        cmd.arg("-r");
        cmd.arg(session_id);
    }
}

impl Engine for CodeBuddyEngine {
    fn id(&self) -> &'static str {
        "codebuddy"
    }

    fn supports_images(&self) -> bool {
        true
    }

    fn supports_effort(&self) -> bool {
        true
    }

    fn supports_computer_use(&self) -> bool {
        true
    }

    fn supports_memory(&self) -> bool {
        true
    }

    /// 同 Claude：私有文件经 `--mcp-config` 交给 CLI（提示词走 stdin，追加在
    /// 末尾不会被当成位置参数）。
    fn mount_on_demand(
        &self,
        built: &mut BuiltCommand,
        servers: &[crate::mcp::launch::OnDemandServer],
        _workspace: &std::path::Path,
    ) -> Result<(), String> {
        let path = crate::mcp::launch::stage_claude_config(servers, "codebuddy-staging")?;
        built.cleanup_files.push(path.clone());
        built.command.arg("--mcp-config").arg(path);
        Ok(())
    }

    fn supported_permissions(&self) -> &'static [&'static str] {
        // No "manual": CodeBuddy headless does not support
        // --permission-prompt-tool, so a mode that promises "ask every time"
        // would silently deny instead of asking. The picker greys out what
        // is not listed here and falls back to "auto".
        &["auto", "plan", "bypass"]
    }

    fn supports_tool_constraints(&self) -> bool {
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

        // Files staged for this child (private settings / MCP config); removed
        // once the child exits, and swept at startup if the app dies mid-run.
        let mut cleanup_files: Vec<std::path::PathBuf> = Vec::new();
        self.configure_permissions(&mut cmd, req, &mut cleanup_files)?;
        apply_options(&mut cmd, req);

        let user_message = images::claude_stdin_message(&req.prompt, &req.images, &req.workspace)
            .map_err(|error| {
            super::cleanup_staged_files(&cleanup_files);
            error
        })?;
        // CodeBuddy processes the first initialize before the queued user frame.
        let initialize = json!({
            "type": "control_request",
            "request_id": uuid::Uuid::new_v4().to_string(),
            "request": {
                "subtype": "initialize",
                "hasPrompt": true,
                "capabilities": { "askUserQuestion": true },
            },
        });
        Ok(BuiltCommand {
            command: cmd,
            stdin_payload: Some(format!("{initialize}\n{user_message}")),
            keep_stdin_open: true,
            cleanup_files,
            mcp_restore: None,
            preassigned_session_id: req.session_id.clone(),
        })
    }

    fn parse_line(&self, line: &str, out: &mut Vec<EngineEvent>) {
        // CodeBuddy reports foreground subagents (`run_in_background: false`)
        // on this same stdout with a `parent_tool_use_id` too, and their tool
        // rows, file records and session switches belong in the main timeline:
        // keep the pre-#1641 parse. Only Claude opts into the filter (#1647).
        self.inner.parse_line_with(line, out, false);
    }
}

pub(crate) struct IdleProcess {
    pub entry: super::registry::ChildEntry,
    pub signature: [u8; 32],
    pub resume: Option<tokio::sync::oneshot::Sender<ResumeTurn>>,
    pub exited: tokio::sync::watch::Receiver<()>,
    pub parked_at: std::time::Instant,
}

pub(crate) struct ResumeTurn {
    pub user_event: Option<serde_json::Value>,
    pub run_id: String,
    pub session_id: String,
    pub payload: String,
    pub killed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub reader_abort: std::sync::Arc<std::sync::OnceLock<tokio::task::AbortHandle>>,
    pub comparison_model: Option<Option<String>>,
    pub accept: tokio::sync::oneshot::Sender<()>,
}

pub(crate) const IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);
/// An idle CLI holds about 370 MB, so only the most recently used few stay parked.
pub(crate) const MAX_IDLE_PROCESSES: usize = 3;

/// Retire the longest-idle parked process when the pool is full. Dropping its
/// resume sender makes its reader kill the child; entries already being handed
/// off or retired (resume taken) do not count.
pub(crate) fn make_room_for_idle(pool: &mut std::collections::HashMap<String, IdleProcess>) {
    if pool
        .values()
        .filter(|process| process.resume.is_some())
        .count()
        < MAX_IDLE_PROCESSES
    {
        return;
    }
    if let Some(oldest) = pool
        .values_mut()
        .filter(|process| process.resume.is_some())
        .min_by_key(|process| process.parked_at)
    {
        oldest.resume.take();
    }
}

/// Compare launch settings without keeping credentials or temporary paths in the pool.
pub(crate) fn launch_signature(
    command: &tokio::process::Command,
    files: &[std::path::PathBuf],
) -> Option<[u8; 32]> {
    let workspace = command.as_std().get_current_dir()?;
    let home = super::engine_home(Some("CODEBUDDY_CONFIG_DIR"), ".codebuddy");
    super::launch_signature::digest(
        command,
        files,
        workspace,
        "-r",
        [
            home.join("settings.json"),
            home.join("mcp.json"),
            workspace.join(".mcp.json"),
            workspace.join(".codebuddy/mcp.json"),
            workspace.join(".codebuddy/settings.json"),
            workspace.join(".codebuddy/settings.local.json"),
        ],
    )
}

#[cfg(test)]
mod tests;
