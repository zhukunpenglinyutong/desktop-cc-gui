use super::{
    command_for_binary, images, safe_prompt_arg, BuiltCommand, Engine, EngineEvent, SendRequest,
    Transport,
};
use serde_json::Value;

pub struct GrokEngine;

/// Grok rewrites config.toml during startup; GROK_CONFIG_PATH is only an
/// overlay. Isolate its writable home, but keep transcripts in the native home.
pub(super) fn isolate_channel(
    built: &mut BuiltCommand,
    provider: &Value,
    req: &SendRequest,
) -> Result<(), String> {
    stage_channel(
        built,
        provider,
        req.model.as_deref(),
        &super::engine_home(Some("GROK_HOME"), ".grok"),
        &crate::paths::app_home().join("grok-staging"),
    )
}

fn stage_channel(
    built: &mut BuiltCommand,
    provider: &Value,
    model: Option<&str>,
    native_home: &std::path::Path,
    directory: &std::path::Path,
) -> Result<(), String> {
    let content = render_channel(native_home, provider, model)?;
    std::fs::create_dir_all(directory).map_err(|e| format!("create grok staging dir: {e}"))?;
    let directory = directory.join(format!("grok-channel-{}", uuid::Uuid::new_v4()));
    #[allow(unused_mut)]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(&directory)
        .map_err(|e| format!("create private grok home: {e}"))?;
    built.cleanup_files.push(directory.clone());
    copy_native_inputs(native_home, &directory)?;
    std::fs::write(directory.join("config.toml"), content)
        .map_err(|e| format!("write grok channel config: {e}"))?;
    let sessions = native_home.join("sessions");
    std::fs::create_dir_all(&sessions).map_err(|e| format!("create grok sessions dir: {e}"))?;
    link_sessions(&sessions, &directory.join("sessions"))
        .map_err(|e| format!("link grok session history: {e}"))?;
    built.command.env("GROK_HOME", directory);
    // An inherited GROK_CONFIG/GROK_CONFIG_PATH would override GROK_HOME
    // inside the CLI and silently un-isolate the channel — the probe tests
    // had to remove them explicitly because a shell can legitimately export
    // them. Strip them on the production path too.
    built.command.env_remove("GROK_CONFIG");
    built.command.env_remove("GROK_CONFIG_PATH");
    Ok(())
}

fn render_channel(
    native_home: &std::path::Path,
    provider: &Value,
    model: Option<&str>,
) -> Result<String, String> {
    let config = native_home.join("config.toml");
    let base = match std::fs::read_to_string(&config) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("read {}: {e}", config.display())),
    };
    let env = crate::provider_files::channel_env("grok", provider)?;
    let content = crate::provider_files::render_grok(&base, provider)?;
    let mut doc: toml::Value = toml::from_str(&content).map_err(|_| "Invalid Grok config TOML")?;
    let model = model
        .or_else(|| env.get("GROK_MODEL").map(String::as_str))
        .or_else(|| doc.get("models")?.get("default")?.as_str())
        .map(str::to_owned);
    if let Some(model) = model {
        let root = doc.as_table_mut().ok_or("Grok config must be a table")?;
        root.entry("models")
            .or_insert_with(|| toml::Value::Table(Default::default()))
            .as_table_mut()
            .ok_or("Grok models must be a table")?
            .insert("default".into(), toml::Value::String(model.clone()));
        let table = root
            .entry("model")
            .or_insert_with(|| toml::Value::Table(Default::default()))
            .as_table_mut()
            .ok_or("Grok model must be a table")?
            .entry(model.clone())
            .or_insert_with(|| toml::Value::Table(Default::default()))
            .as_table_mut()
            .ok_or("Grok model entry must be a table")?;
        table.insert("model".into(), toml::Value::String(model));
        // Per-model routing/credentials outrank global env and native auth.
        if let Some(base) = env.get("GROK_MODELS_BASE_URL") {
            table.insert("base_url".into(), toml::Value::String(base.clone()));
        }
        if let Some(key) = env
            .get("XAI_API_KEY")
            .or_else(|| env.get("GROK_CODE_XAI_API_KEY"))
        {
            table.remove("env_key");
            table.insert("api_key".into(), toml::Value::String(key.clone()));
        }
    }
    toml::to_string(&doc).map_err(|_| "Cannot serialize Grok channel config".to_string())
}

fn copy_native_inputs(
    native_home: &std::path::Path,
    directory: &std::path::Path,
) -> Result<(), String> {
    // Copy configuration inputs, including managed policy and user extensions.
    // Never link these: CLI writes must stay private. Exclude runtime caches.
    // Symlinks are skipped, not followed: a link could point at sensitive
    // paths outside the native config tree, and copied contents would strand
    // in the private staging dir.
    if native_home.exists() {
        for entry in std::fs::read_dir(native_home).map_err(|e| format!("read grok home: {e}"))? {
            let entry = entry.map_err(|e| format!("read grok home entry: {e}"))?;
            let file_type = entry
                .file_type()
                .map_err(|e| format!("read grok home entry type: {e}"))?;
            if file_type.is_symlink() {
                continue;
            }
            let name = entry.file_name();
            let name_text = name.to_string_lossy();
            if (file_type.is_file() && !name_text.ends_with(".lock"))
                || ["skills", "agents", "rules", "hooks", "plugins", "memory"]
                    .contains(&name_text.as_ref())
            {
                copy_config_input(&entry.path(), &directory.join(name), &mut Vec::new())
                    .map_err(|e| format!("copy grok configuration input: {e}"))?;
            }
        }
    }
    Ok(())
}

// Copy configuration inputs as private files. Symlinks are skipped (the
// caller's top-level loop filters them, and nested ones stop here): a link
// could point at sensitive paths outside the native tree. Directory cycles
// are rejected rather than linked back into the native configuration tree.
fn copy_config_input(
    source: &std::path::Path,
    target: &std::path::Path,
    ancestors: &mut Vec<std::path::PathBuf>,
) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(source)?;
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    if meta.is_dir() {
        let canonical = source.canonicalize()?;
        if ancestors.contains(&canonical) {
            return Err(std::io::Error::other(
                "cycle in Grok configuration directories",
            ));
        }
        ancestors.push(canonical);
        std::fs::create_dir(target)?;
        for entry in std::fs::read_dir(source)? {
            let entry = entry?;
            copy_config_input(&entry.path(), &target.join(entry.file_name()), ancestors)?;
        }
        ancestors.pop();
    } else {
        std::fs::copy(source, target)?;
    }
    Ok(())
}

fn link_sessions(source: &std::path::Path, target: &std::path::Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(source, target)
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Junctions work without the symlink privilege. Pass paths as env values,
        // never interpolate user paths into PowerShell source.
        let output = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command",
                "$ErrorActionPreference='Stop'; New-Item -ItemType Junction -Path $env:CCGUI_GROK_LINK -Target $env:CCGUI_GROK_SESSIONS | Out-Null"])
            .env("CCGUI_GROK_LINK", target)
            .env("CCGUI_GROK_SESSIONS", dunce::canonicalize(source)?)
            .creation_flags(0x0800_0000)
            .output()?;
        if output.status.success() {
            Ok(())
        } else {
            Err(std::io::Error::other(
                String::from_utf8_lossy(&output.stderr).into_owned(),
            ))
        }
    }
}

#[cfg(test)]
mod channel_tests;

/// Grok's headless transport also reports decimal units ("1M", "1.25 k").
fn attach_context_window(usage: Value) -> Value {
    super::usage::with_window_parser(usage, None, |s| {
        let s = s.trim();
        let (number, multiplier) = if let Some(n) = s.strip_suffix(['k', 'K']) {
            (n.trim_end(), 1_000.0)
        } else if let Some(n) = s.strip_suffix(['m', 'M']) {
            (n.trim_end(), 1_000_000.0)
        } else {
            (s, 1.0)
        };
        // f64 also accepts exponents and partial decimals, which are not
        // window sizes. Keep the signed-integer fallback for bare "+42".
        let digits = |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
        let decimal = match number.split_once('.') {
            Some((whole, fraction)) => digits(whole) && digits(fraction),
            None => digits(number),
        };
        if !decimal {
            return s.parse().ok();
        }
        Some((number.parse::<f64>().ok()? * multiplier) as i64)
    })
}

impl Engine for GrokEngine {
    fn id(&self) -> &'static str {
        "grok"
    }

    /// grok's native harness is ACP: `grok agent … stdio` speaks ndjson
    /// JSON-RPC over the same pipes the app owns, so the model's question tool
    /// has a channel (`_x.ai/ask_user_question`) that the one-shot headless
    /// launch never had — there it answered the user's questions itself.
    fn drives_own_transport(&self) -> bool {
        true
    }

    /// A remote workspace keeps the CLI child path: the ACP driver spawns the
    /// CLI locally and has no ssh path into the distro.
    fn transport_for(&self, wsl: bool) -> Transport {
        if wsl {
            Transport::Child
        } else {
            Transport::Own
        }
    }

    /// The command the ACP driver spawns, carrying the same model/effort and
    /// auto-approval intent as the headless launch. The ACP session id comes
    /// from the CLI (`session/new`), so there is nothing to preassign.
    fn host_command(&self, req: &SendRequest, bin: &str) -> Result<BuiltCommand, String> {
        let mut cmd = command_for_binary(bin);
        cmd.arg("agent");
        // Same reason as the headless launch: an approval prompt nobody can
        // answer must never block the turn.
        cmd.arg("--always-approve");
        if let Some(model) = req.model.as_deref() {
            cmd.arg("-m");
            cmd.arg(model);
        }
        if let Some(effort) = req
            .effort
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
        {
            cmd.arg("--effort");
            cmd.arg(effort);
        }
        cmd.arg("stdio");
        // Grok 0.2.x has no --no-auto-update flag; disable via env.
        cmd.env("GROK_DISABLE_AUTOUPDATER", "1");
        Ok(BuiltCommand {
            command: cmd,
            stdin_payload: None,
            // The driver writes answers for parked questions to this pipe for
            // the life of the session, so it stays open.
            keep_stdin_open: true,
            cleanup_files: Vec::new(),
            mcp_restore: None,
            preassigned_session_id: None,
        })
    }

    fn supports_images(&self) -> bool {
        true
    }
    fn supports_effort(&self) -> bool {
        true
    }
    fn supported_permissions(&self) -> &'static [&'static str] {
        &["bypass"]
    }

    /// Grok ACP 的人工计划审批走 x.ai/toggle_plan_mode 进入、
    /// x.ai/exit_plan_mode 扩展方法等待(1.0.40 二进制 strings 取证:方法名、
    /// planFileContent/planFileUri/executePlan 字段名、awaiting_plan_approval
    /// 状态与 resume re-park 均可确认)。但 P5 取证无法从二进制还原
    /// ExitPlanModeExtResponse(2 字段)的字段名与批准/修改/放弃编码,也无法
    /// 确认 toggle_plan_mode 进入计划模式的参数编码——没有实机抓报文就接线
    /// 等于编造审批回复,故保持 Unavailable(fail-closed)。当前
    /// supported_permissions 只有 bypass:显式 plan 请求若放行会被静默
    /// 映射成 bypassPermissions——那是最坏的降级,必须受控拒绝。
    fn plan_approval(&self) -> super::plan_review::PlanApproval {
        super::plan_review::PlanApproval::Unavailable {
            reason: "Grok plan review rides ACP x.ai/toggle_plan_mode + x.ai/exit_plan_mode (1.0.40 binary strings), but the ExitPlanModeExtResponse schema is not recoverable from the binary: its 2 field names (decision discriminant and feedback text) and the approve/revise/abandon encoding are unknown, and toggle_plan_mode's enter-plan-mode params encoding is unverified; wiring it without a live frame capture would fabricate the approval reply, and today a plan request would silently degrade to bypassPermissions",
        }
    }

    fn build_command(&self, req: &SendRequest, bin: &str) -> Result<BuiltCommand, String> {
        let mut cmd = command_for_binary(bin);
        cmd.arg("--output-format");
        cmd.arg("streaming-json");
        // The only verified headless behavior: without --always-approve the CLI
        // would block on an approval prompt nobody can answer.
        cmd.arg("--always-approve");
        if let Some(model) = req.model.as_deref() {
            cmd.arg("-m");
            cmd.arg(model);
        }
        if let Some(effort) = req
            .effort
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
        {
            cmd.arg("--effort");
            cmd.arg(effort);
        }
        // `-s` creates a NEW session with a caller-chosen UUID and errors if it
        // already exists; `-r` resumes. Never both.
        let preassigned = match req.session_id.as_deref() {
            Some(existing) => {
                cmd.arg("-r");
                cmd.arg(existing);
                Some(existing.to_string())
            }
            None => {
                let id = uuid::Uuid::new_v4().to_string();
                cmd.arg("-s");
                cmd.arg(&id);
                Some(id)
            }
        };

        let mut cleanup_files = Vec::new();
        match images::grok_prompt_json(&req.prompt, &req.images, &req.workspace)? {
            Some(prompt_json) => {
                // Staging file so base64 payloads never hit ARG_MAX.
                let dir = crate::paths::app_home().join("grok-staging");
                std::fs::create_dir_all(&dir)
                    .map_err(|e| format!("create grok staging dir: {e}"))?;
                let path = dir.join(format!("grok-prompt-{}.json", uuid::Uuid::new_v4()));
                std::fs::write(&path, prompt_json)
                    .map_err(|e| format!("write grok prompt file: {e}"))?;
                cmd.arg("--prompt-file");
                cmd.arg(&path);
                cleanup_files.push(path);
            }
            None => {
                cmd.arg("-p");
                cmd.arg(safe_prompt_arg(&req.prompt));
            }
        }
        // Grok 0.2.x has no --no-auto-update flag; disable via env.
        cmd.env("GROK_DISABLE_AUTOUPDATER", "1");
        Ok(BuiltCommand {
            command: cmd,
            stdin_payload: None,
            keep_stdin_open: false,
            cleanup_files,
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
            "text" => {
                if let Some(text) = value.get("data").and_then(Value::as_str) {
                    if !text.is_empty() {
                        out.push(EngineEvent::Delta(text.to_string()));
                    }
                }
            }
            "thought" => {
                if let Some(text) = value.get("data").and_then(Value::as_str) {
                    if !text.is_empty() {
                        out.push(EngineEvent::Thinking(text.to_string()));
                    }
                }
            }
            "end" => {
                let session_id = value
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let usage = value.get("usage").cloned().map(attach_context_window);
                out.push(EngineEvent::Done { session_id, usage });
            }
            "error" => {
                let message = value
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("grok error")
                    .to_string();
                out.push(EngineEvent::Error(message));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn headless_window_parses_decimal_units_but_preserves_explicit_values() {
        use serde_json::json;
        for (window, expected) in [
            (json!(" 1.25 M "), Some(1_250_000)),
            (json!("128K"), Some(128_000)),
            (json!("+42"), Some(42)),
            (json!("1e3"), None),
            (json!(".5M"), None),
            (json!("1.K"), None),
            (json!("+3M"), None),
            (json!("1.5KiB"), None),
            (json!(0), None),
            (json!(256), Some(256)),
        ] {
            let mut events = Vec::new();
            let line = json!({"type":"end","usage":{"contextWindow":window}});
            GrokEngine.parse_line(&line.to_string(), &mut events);
            let [EngineEvent::Done {
                usage: Some(usage), ..
            }] = &events[..]
            else {
                panic!("expected terminal usage")
            };
            assert_eq!(
                usage.get("model_context_window").and_then(Value::as_i64),
                expected
            );
        }
        let usage = json!({"model_context_window":null,"context_window":"2m"});
        assert_eq!(attach_context_window(usage.clone()), usage);
    }

    #[test]
    fn build_command_passes_effort_flag() {
        let req = SendRequest {
            session_id: Some("s1".into()),
            prompt: "hi".into(),
            workspace: PathBuf::from("/tmp"),
            model: Some("grok-3".into()),
            effort: Some("high".into()),
            ..Default::default()
        };
        let built = GrokEngine.build_command(&req, "grok").unwrap();
        let args: Vec<String> = built
            .command
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(args.windows(2).any(|w| w == ["--effort", "high"]));
    }
}
