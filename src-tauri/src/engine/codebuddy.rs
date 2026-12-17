use super::{
    claude::ClaudeEngine, command_for_binary, images, BuiltCommand, Engine, EngineEvent,
    SendRequest,
};
use serde_json::{json, Value};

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
    let model = model
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .or_else(|| {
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

        let mut preapproved: Vec<&str> = Vec::new();
        // Files staged for this child (private settings / MCP config); removed
        // once the child exits, and swept at startup if the app dies mid-run.
        let mut cleanup_files: Vec<std::path::PathBuf> = Vec::new();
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

        if !allowed.is_empty() {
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
            for tool in &allowed {
                cmd.arg(*tool);
            }
            for tool in &preapproved {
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
        } else {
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
        }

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
    if pool.values().filter(|process| process.resume.is_some()).count() < MAX_IDLE_PROCESSES {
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

fn read_signature_config(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    use std::io::{Error, ErrorKind, Read};

    const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;
    let metadata = std::fs::metadata(path)?;
    if !metadata.is_file() || metadata.len() > MAX_CONFIG_BYTES {
        return Err(Error::new(ErrorKind::InvalidData, "unsupported configuration file"));
    }

    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // A workspace can replace a regular file with a FIFO after metadata().
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_CONFIG_BYTES {
        return Err(Error::new(ErrorKind::InvalidData, "unsupported configuration file"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(Error::new(ErrorKind::InvalidData, "configuration file exceeds size limit"));
    }
    Ok(bytes)
}

/// Compare launch settings without keeping credentials or temporary paths in the pool.
pub(crate) fn launch_signature(
    command: &tokio::process::Command,
    files: &[std::path::PathBuf],
) -> Option<[u8; 32]> {
    use sha2::{Digest, Sha256};
    let command = command.as_std();
    let mut digest = Sha256::new();
    let mut add = |value: &[u8]| {
        digest.update(value.len().to_le_bytes());
        digest.update(value);
    };
    add(command.get_program().as_encoded_bytes());
    let workspace = command.get_current_dir()?;
    add(workspace.as_os_str().as_encoded_bytes());
    let home = super::engine_home(Some("CODEBUDDY_CONFIG_DIR"), ".codebuddy");
    for path in [
        home.join("settings.json"),
        home.join("mcp.json"),
        workspace.join(".mcp.json"),
        workspace.join(".codebuddy/mcp.json"),
        workspace.join(".codebuddy/settings.json"),
        workspace.join(".codebuddy/settings.local.json"),
    ] {
        add(path.as_os_str().as_encoded_bytes());
        match read_signature_config(&path) {
            Ok(bytes) => {
                add(&[1]);
                add(&bytes);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => add(&[0]),
            Err(_) => return None,
        }
    }
    let mut args = command.get_args();
    while let Some(arg) = args.next() {
        if arg == "-r" {
            args.next();
        } else if files.iter().any(|file| file.as_os_str() == arg) {
            add(b"staged-file");
            add(&read_signature_config(std::path::Path::new(arg)).ok()?);
        } else {
            add(arg.as_encoded_bytes());
        }
    }
    for (key, value) in command.get_envs() {
        add(key.as_encoded_bytes());
        add(&[u8::from(value.is_some())]);
        if let Some(value) = value {
            add(value.as_encoded_bytes());
        }
    }
    Some(digest.finalize().into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[cfg(unix)]
    #[test]
    fn codebuddy_signature_skips_fifo_and_oversized_configs() {
        use std::os::unix::ffi::OsStrExt;

        let scratch = ScratchHome::new("signature-file");
        let path = scratch.dir.join(".mcp.json");
        let mut command = tokio::process::Command::new("codebuddy");
        command.current_dir(&scratch.dir);
        assert!(super::launch_signature(&command, &[]).is_some());

        let fifo = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: fifo is NUL-terminated and points to the test's private directory.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(super::launch_signature(&command, &[]).is_none());

        std::fs::remove_file(&path).unwrap();
        std::fs::File::create(&path).unwrap().set_len(5 * 1024 * 1024).unwrap();
        assert!(super::launch_signature(&command, &[]).is_none());
    }

    #[test]
    fn identical_channel_launches_share_a_reuse_signature() {
        let scratch = ScratchHome::new("channel-signature");
        let env: std::collections::HashMap<String, String> = [
            ("CODEBUDDY_API_KEY", "sk-test"),
            ("CODEBUDDY_SMALL_FAST_MODEL", "small"),
            ("HTTPS_PROXY", "http://127.0.0.1:7890"),
            ("NO_PROXY", "localhost"),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect();
        let signatures: std::collections::HashSet<_> = (0..20)
            .map(|_| {
                // A fresh HashMap per launch, like provider_files::channel_env.
                let env = env.clone().into_iter().collect();
                let mut built = BuiltCommand {
                    command: tokio::process::Command::new("codebuddy"),
                    stdin_payload: None,
                    keep_stdin_open: true,
                    cleanup_files: Vec::new(),
                    mcp_restore: None,
                    preassigned_session_id: None,
                };
                built.command.current_dir(&scratch.dir);
                apply_channel(&mut built, &env, None, &scratch.dir.join("staging")).unwrap();
                let signature = launch_signature(&built.command, &built.cleanup_files);
                crate::engine::cleanup_staged_files(&built.cleanup_files);
                signature.unwrap()
            })
            .collect();
        assert_eq!(signatures.len(), 1);
    }

    fn sample_req() -> SendRequest {
        SendRequest {
            session_id: None,
            workspace: PathBuf::from("D:\\ws"),
            prompt: "say hello".to_string(),
            prompt_contributions: Vec::new(),
            native_compact: false,
            images: Vec::new(),
            model: Some("hy4-preview".to_string()),
            effort: Some("high".to_string()),
            service_tier: None,
            permission: Some("auto".to_string()),
            additional_dirs: Vec::new(),
            provider_id: None,
            computer_use: None,
            memory_bot: None,
            allowed_tools: None,
            no_tools: false,
            workspace_extensions: false,
        }
    }

    /// Endpoint security treats a GUI app enumerating the OS credential store
    /// as credential discovery (v1.2.0 was flagged for a hidden `cmdkey /list`).
    /// CodeBuddy's login state stays CLI-owned: this engine never shells out
    /// to a credential-store tool.
    #[test]
    fn never_spawns_credential_store_tools() {
        let source = include_str!("codebuddy.rs");
        for tool in ["cmdkey", "security", "/usr/bin/security", "secret-tool"] {
            let spawn = format!("Command::new(\"{tool}\")");
            assert!(!source.contains(&spawn), "codebuddy.rs spawns {tool}");
        }
    }

    struct ScratchHome {
        dir: PathBuf,
        previous_home: Option<std::ffi::OsString>,
        previous_profile: Option<std::ffi::OsString>,
        _lock: parking_lot::MutexGuard<'static, ()>,
    }

    impl ScratchHome {
        fn new(tag: &str) -> Self {
            let lock = crate::paths::HOME_ENV_LOCK.lock();
            let dir = std::env::temp_dir().join(format!(
                "ccgui-codebuddy-{tag}-{}",
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let previous_home = std::env::var_os("HOME");
            let previous_profile = std::env::var_os("USERPROFILE");
            std::env::set_var("HOME", &dir);
            std::env::set_var("USERPROFILE", &dir);
            Self {
                dir,
                previous_home,
                previous_profile,
                _lock: lock,
            }
        }
    }

    impl Drop for ScratchHome {
        fn drop(&mut self) {
            match &self.previous_home {
                Some(value) => std::env::set_var("HOME", value),
                None => std::env::remove_var("HOME"),
            }
            match &self.previous_profile {
                Some(value) => std::env::set_var("USERPROFILE", value),
                None => std::env::remove_var("USERPROFILE"),
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn failed_private_json_write_removes_the_partial_file() {
        let dir = std::env::temp_dir().join(format!(
            "ccgui-codebuddy-write-failure-{}",
            uuid::Uuid::new_v4()
        ));
        let result = stage_private_json_with_writer(
            &dir,
            "channel",
            &serde_json::json!({"env":{"CODEBUDDY_API_KEY":"secret"}}),
            |file, content| {
                use std::io::Write;
                file.write_all(&content[..content.len() / 2])?;
                Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "injected write failure",
                ))
            },
        );
        assert!(result.unwrap_err().contains("injected write failure"));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn image_payload_failure_cleans_staged_mcp_config() {
        let home = ScratchHome::new("image-cleanup");
        let staging = home.dir.join(".ccgui-next/codebuddy-staging");
        let mut req = sample_req();
        req.computer_use = Some(true);
        req.images = vec!["data:image/png;base64,not-valid-base64".to_string()];

        let error = CodeBuddyEngine::new()
            .build_command(&req, "codebuddy")
            .err()
            .expect("an invalid image must fail command construction");
        assert!(error.contains("invalid base64"));
        assert_eq!(
            std::fs::read_dir(&staging).unwrap().count(),
            0,
            "the staged MCP config (including any overlay token) must not survive a failed launch"
        );
    }

    #[test]
    fn engine_metadata_and_capabilities() {
        let engine = CodeBuddyEngine::new();
        assert_eq!(engine.id(), "codebuddy");
        assert!(engine.supports_images());
        assert!(engine.supports_effort());
        assert!(engine.supports_computer_use());
        assert!(engine.supports_memory());
        assert!(engine.supports_tool_constraints());
        assert_eq!(
            engine.supported_permissions(),
            &["auto", "plan", "bypass"]
        );
    }

    #[test]
    fn build_command_flags() {
        let engine = CodeBuddyEngine::new();
        let mut req = sample_req();
        req.session_id = Some("sess-123".to_string());
        let built = engine.build_command(&req, "codebuddy").unwrap();
        let debug = format!("{:?}", built.command);
        assert!(debug.contains("-p"));
        assert!(debug.contains("--input-format"));
        assert!(debug.contains("stream-json"));
        assert!(debug.contains("--output-format"));
        assert!(debug.contains("--verbose"));
        assert!(debug.contains("--include-partial-messages"));
        assert!(debug.contains("--permission-mode"));
        assert!(debug.contains("auto"));
        assert!(debug.contains("--model"));
        assert!(debug.contains("hy4-preview"));
        assert!(debug.contains("--effort"));
        assert!(debug.contains("high"));
        assert!(debug.contains("-r"));
        assert!(debug.contains("sess-123"));
    }

    #[test]
    fn initializes_question_capability_before_sending_prompt() {
        let engine = CodeBuddyEngine::new();
        let mut req = sample_req();
        req.session_id = Some("existing-session".into());
        let built = engine.build_command(&req, "codebuddy").unwrap();
        assert!(built.keep_stdin_open);
        let payload = built.stdin_payload.unwrap();
        let frames: Vec<Value> = payload
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0]["type"], "control_request");
        assert!(frames[0]["request_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty()));
        assert_eq!(
            frames[0]["request"],
            json!({
                "subtype": "initialize",
                "hasPrompt": true,
                "capabilities": { "askUserQuestion": true },
            })
        );
        assert_eq!(frames[1]["type"], "user");
        assert_eq!(frames[1]["message"]["content"][0]["text"], req.prompt);
    }

    #[test]
    fn question_callback_round_trips_with_codebuddy_response_shape() {
        let engine = CodeBuddyEngine::new();
        let input = json!({"questions": [], "metadata": {"source": "test"}});
        let callback = json!({
            "type": "control_request",
            "request_id": "req",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "AskUserQuestion",
                "tool_use_id": "tool",
                "input": input,
            },
        });
        let mut events = Vec::new();
        engine.parse_line(&callback.to_string(), &mut events);
        let [EngineEvent::Question {
            request_id,
            tool_use_id,
            input: parsed,
        }] = events.as_slice()
        else {
            panic!("expected a question event");
        };
        assert_eq!(parsed, &input);
        let context = json!({"input": parsed, "toolUseId": tool_use_id});
        let frame = question_response(
            request_id,
            &context,
            Some(json!({"单选": "甲", "多选": ["乙", "丙"]})),
        )
        .unwrap();
        assert_eq!(frame["type"], "control_response");
        assert_eq!(frame["response"]["request_id"], "req");
        assert_eq!(
            frame["response"]["response"],
            json!({
                "allowed": true,
                "tool_use_id": "tool",
                "updatedInput": {
                    "questions": [],
                    "metadata": {"source": "test"},
                    "answers": {"单选": "甲", "多选": "乙, 丙"},
                },
            }),
        );
    }

    /// A skip must not be a denial: CodeBuddy lists denied calls in the
    /// turn's `permission_denials`, which surfaced as a bogus "permission
    /// required" card, and the model got an error result. The native skip is
    /// allowed with `answers._action = "skip_question"`. An empty map is a
    /// skip too — allowed with no answers parks the CLI on answers forever.
    #[test]
    fn skipped_question_uses_codebuddys_native_skip_not_a_denial() {
        let context = json!({
            "input": {"questions": [{"question": "Q?"}]},
            "toolUseId": "tool",
        });
        for answers in [None, Some(json!({}))] {
            let frame = question_response("req", &context, answers).unwrap();
            assert_eq!(frame["response"]["request_id"], "req");
            assert_eq!(
                frame["response"]["response"],
                json!({
                    "allowed": true,
                    "tool_use_id": "tool",
                    "updatedInput": {
                        "questions": [{"question": "Q?"}],
                        "answers": {"_action": "skip_question"},
                    },
                }),
            );
        }
    }

    /// Malformed answers fail before a frame is written (the card stays
    /// answerable) instead of silently degrading into a skip or a dropped
    /// label.
    #[test]
    fn malformed_question_answers_are_rejected() {
        let context = json!({"input": {"questions": []}, "toolUseId": "tool"});
        for answers in [
            json!("甲"),
            json!(["甲"]),
            json!({"Q?": 1}),
            json!({"Q?": ["甲", 2]}),
            json!({"Q?": null}),
        ] {
            assert!(
                question_response("req", &context, Some(answers.clone())).is_err(),
                "accepted {answers}"
            );
        }
    }

    #[test]
    fn build_command_ultra_effort_maps_to_max() {
        let engine = CodeBuddyEngine::new();
        let mut req = sample_req();
        req.effort = Some("ultra".to_string());
        let built = engine.build_command(&req, "codebuddy").unwrap();
        let debug = format!("{:?}", built.command);
        assert!(debug.contains("--effort"));
        assert!(debug.contains("max"));
    }

    #[test]
    fn build_command_bypass_uses_dash_y() {
        let engine = CodeBuddyEngine::new();
        let mut req = sample_req();
        req.permission = Some("bypass".to_string());
        let built = engine.build_command(&req, "codebuddy").unwrap();
        let debug = format!("{:?}", built.command);
        assert!(debug.contains("-y"));
    }

    #[test]
    fn read_only_whitelist_denies_shell_and_subagent_tools() {
        let engine = CodeBuddyEngine::new();
        let args_of = |allowed: Vec<String>| {
            let mut req = sample_req();
            req.allowed_tools = Some(allowed);
            let built = engine.build_command(&req, "codebuddy").unwrap();
            built
                .command
                .as_std()
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };

        let args = args_of(vec!["Read".to_string(), "Glob".to_string()]);
        // --tools is the real whitelist: exactly the allowed tools, and
        // nothing else (a comma-separated single argument).
        let whitelist = &args[args
            .iter()
            .position(|a| a == "--tools")
            .expect("--tools must be emitted")
            + 1];
        let listed: Vec<&str> = whitelist.split(',').collect();
        assert_eq!(listed, ["Read", "Glob"]);
        for tool in ["Bash", "Edit", "Write", "PowerShell"] {
            assert!(
                !listed.contains(&tool),
                "whitelist must not contain {tool}"
            );
        }

        let denied = &args[args
            .iter()
            .position(|a| a == "--disallowedTools")
            .expect("--disallowedTools must be emitted")
            + 1..];
        // CodeBuddy's own tool names: PowerShell is the shell tool on
        // Windows; Agent/Workflow/TeamCreate spawn sub-agents. A read-only
        // whitelist must deny both the Claude-named and CodeBuddy-named
        // write/exec/delegate tools.
        for tool in [
            "Bash",
            "PowerShell",
            "Edit",
            "Write",
            "NotebookEdit",
            "Task",
            "Agent",
            "Workflow",
            "TeamCreate",
        ] {
            assert!(
                denied.iter().any(|a| a == tool),
                "missing deny for {tool}"
            );
        }

        // An explicitly allowed tool must not also be denied.
        let args = args_of(vec!["Bash".to_string()]);
        let denied = &args[args
            .iter()
            .position(|a| a == "--disallowedTools")
            .unwrap()
            + 1..];
        assert!(!denied.iter().any(|a| a == "Bash"));
    }

    #[test]
    fn channel_env_rides_staged_settings_file_never_argv() {
        let mut built = BuiltCommand {
            command: tokio::process::Command::new("codebuddy"),
            stdin_payload: None,
            keep_stdin_open: false,
            cleanup_files: Vec::new(),
            mcp_restore: None,
            preassigned_session_id: None,
        };
        let env = std::collections::HashMap::from([
            (
                "CODEBUDDY_BASE_URL".to_string(),
                "https://copilot.tencent.com".to_string(),
            ),
            ("CODEBUDDY_API_KEY".to_string(), "sk-test".to_string()),
            (
                "CODEBUDDY_INTERNET_ENVIRONMENT".to_string(),
                "internal".to_string(),
            ),
        ]);
        let dir = std::env::temp_dir().join(format!(
            "ccgui-codebuddy-stage-{}",
            uuid::Uuid::new_v4()
        ));
        apply_channel(&mut built, &env, None, &dir).unwrap();
        let args: Vec<_> = built
            .command
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args.len(), 2);
        assert_eq!(args[0], "--settings");
        // The API key must never appear on argv: ps, /proc/<pid>/cmdline and
        // diagnostic collectors would expose it for the child's lifetime.
        assert!(
            args.iter().all(|a| !a.contains("sk-test")),
            "api key leaked onto argv: {args:?}"
        );
        assert_eq!(built.cleanup_files.len(), 1);
        let staged_path = &built.cleanup_files[0];
        assert_eq!(args[1], staged_path.to_string_lossy());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(staged_path).unwrap().permissions().mode() & 0o777,
                0o600,
                "staged settings must be private"
            );
        }
        let staged: serde_json::Value =
            serde_json::from_slice(&std::fs::read(staged_path).unwrap()).unwrap();
        assert_eq!(
            staged["env"]["CODEBUDDY_BASE_URL"],
            "https://copilot.tencent.com"
        );
        assert_eq!(staged["env"]["CODEBUDDY_API_KEY"], "sk-test");
        assert_eq!(staged["env"]["CODEBUDDY_INTERNET_ENVIRONMENT"], "internal");
        // Convention keys the channel does not set are masked with empty
        // strings, so a stale native settings.json value cannot win over the
        // channel (--settings has the CLI's highest precedence).
        assert_eq!(staged["env"]["CODEBUDDY_MODEL"], "");
        super::super::cleanup_staged_files(&built.cleanup_files);
        assert!(!staged_path.exists());
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn channel_overlay_mirrors_selected_model() {
        let mut built = BuiltCommand {
            command: tokio::process::Command::new("codebuddy"),
            stdin_payload: None,
            keep_stdin_open: false,
            cleanup_files: Vec::new(),
            mcp_restore: None,
            preassigned_session_id: None,
        };
        let dir = std::env::temp_dir().join(format!(
            "ccgui-codebuddy-model-{}",
            uuid::Uuid::new_v4()
        ));
        apply_channel(
            &mut built,
            &std::collections::HashMap::new(),
            Some(" glm-5.3 "),
            &dir,
        )
        .unwrap();
        let staged_path = built.cleanup_files[0].clone();
        let staged: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&staged_path).unwrap()).unwrap();
        // A selected model must outrank a stale native settings.json `model`.
        assert_eq!(staged["model"], "glm-5.3");
        super::super::cleanup_staged_files(&built.cleanup_files);
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn tool_flags_never_dangle_when_every_deniable_tool_is_allowed() {
        let engine = CodeBuddyEngine::new();
        let mut req = sample_req();
        req.allowed_tools = Some(
            [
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
            .map(str::to_string)
            .collect(),
        );
        let built = engine.build_command(&req, "codebuddy").unwrap();
        let args: Vec<String> = built
            .command
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(!args.iter().any(|a| a == "--disallowedTools"));
        for (index, arg) in args.iter().enumerate() {
            if matches!(
                arg.as_str(),
                "--tools"
                    | "--allowedTools"
                    | "--disallowedTools"
                    | "--model"
                    | "--effort"
                    | "--permission-mode"
            ) {
                let next = args
                    .get(index + 1)
                    .unwrap_or_else(|| panic!("{arg} has no value"));
                assert!(
                    !next.starts_with('-'),
                    "{arg} swallowed the next flag: {next}"
                );
            }
        }
    }

    #[test]
    fn blank_allowed_tools_are_rejected_fail_closed() {
        let engine = CodeBuddyEngine::new();
        let mut req = sample_req();
        req.allowed_tools = Some(vec!["  ".to_string(), String::new()]);
        let error = engine
            .build_command(&req, "codebuddy")
            .err()
            .expect("a present but empty tool whitelist must be rejected");
        assert_eq!(error, "tool constraints must not be empty");
    }

    #[test]
    fn parse_line_delegates_to_claude_parser() {
        let engine = CodeBuddyEngine::new();
        let mut out = Vec::new();
        let sample = r#"{"type":"assistant","uuid":"u1","session_id":"s1","message":{"id":"m1","content":[{"type":"text","text":"hello world"}],"model":"custom:kimi-k3","role":"assistant"}}"#;
        engine.parse_line(sample, &mut out);
        // An assistant snapshot surfaces the session id and the served model
        // (message text arrives via stream_event lines, not this snapshot).
        assert!(out
            .iter()
            .any(|e| matches!(e, EngineEvent::SessionId(id) if id == "s1")));
        assert!(out
            .iter()
            .any(|e| matches!(e, EngineEvent::Model(model) if model == "custom:kimi-k3")));
    }
}
