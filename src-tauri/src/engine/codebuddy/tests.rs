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
    std::fs::File::create(&path)
        .unwrap()
        .set_len(5 * 1024 * 1024)
        .unwrap();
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
    let source = include_str!("../codebuddy.rs");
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
        let dir =
            std::env::temp_dir().join(format!("ccgui-codebuddy-{tag}-{}", uuid::Uuid::new_v4()));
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
    assert_eq!(engine.supported_permissions(), &["auto", "plan", "bypass"]);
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
        assert!(!listed.contains(&tool), "whitelist must not contain {tool}");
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
        assert!(denied.iter().any(|a| a == tool), "missing deny for {tool}");
    }

    // An explicitly allowed tool must not also be denied.
    let args = args_of(vec!["Bash".to_string()]);
    let denied = &args[args.iter().position(|a| a == "--disallowedTools").unwrap() + 1..];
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
    let dir = std::env::temp_dir().join(format!("ccgui-codebuddy-stage-{}", uuid::Uuid::new_v4()));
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
    let dir = std::env::temp_dir().join(format!("ccgui-codebuddy-model-{}", uuid::Uuid::new_v4()));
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

#[test]
fn constrained_launch_preserves_the_order_of_flags_and_the_resume_id() {
    let mut req = sample_req();
    req.allowed_tools = Some(vec!["Read".into(), "  ".into(), " Bash ".into()]);
    req.additional_dirs = vec![
        "  extra ".into(),
        "extra".into(),
        " ".into(),
        req.workspace.to_string_lossy().into_owned(),
    ];
    req.permission = Some("bypass".into());
    req.session_id = Some("test-id".into());

    let built = CodeBuddyEngine::new()
        .build_command(&req, "codebuddy")
        .unwrap();
    let args: Vec<_> = built
        .command
        .as_std()
        .get_args()
        .map(|arg| arg.to_str().unwrap())
        .collect();
    let start = args.iter().position(|s| *s == "-p").unwrap();
    assert_eq!(
        &args[start..],
        &[
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--permission-mode",
            "plan",
            "--tools",
            "Read,Bash",
            "--allowedTools",
            "Read",
            "Bash",
            "--disallowedTools",
            "PowerShell",
            "Edit",
            "Write",
            "NotebookEdit",
            "Task",
            "Agent",
            "Workflow",
            "TeamCreate",
            "--model",
            "hy4-preview",
            "--effort",
            "high",
            "--add-dir",
            "extra",
            "-r",
            "test-id",
        ]
    );
    assert_eq!(built.preassigned_session_id, req.session_id);
}
